//! The F1 settings menu. F1 shows and hides it while our window has the
//! focus; Up/Down pick a setting, Left/Right change it, Enter runs the line
//! picked (save, save and restart, preload shaders, reset, close), Esc
//! closes. Preloading saves, ends this run and has the launcher make every
//! shader before the title starts again (`VICTORY_PRELOAD=1`, `victory
//! preload`); it asks for a second Enter first. While it is
//! shown the title sees no keyboard (`crate::SETTINGS_MENU_OPEN`, read by the
//! input module); a pad still works.
//!
//! The settings are read once at start, so a change is saved to the file
//! `VICTORY_MENU_FILE` names (`scripts\play-foxhound.ps1` sets it to
//! `victory-settings.txt` in the repository's folder and applies it at every
//! start) and takes effect at the next start; "SAVE AND RESTART" starts the
//! launcher again (`VICTORY_MENU_PLAY`, with `VICTORY_MENU_ARGS`) and ends
//! this run. The `VICTORY_MENU_...` settings are the launcher's own choices
//! (DLSS mode, frame generation, frame rate, console, picture size), which it
//! turns into the layer's switches; the others are the switches themselves.
//!
//! After the settings come the keys of the keyboard's stand-in pad
//! (`crate::keybinds`): Enter on one waits for the next key pressed and
//! makes it that control's key at once (Esc gives up), Left/Right put the
//! default back. The keys, the mouse choices and the button icons are the
//! controls: they apply at once (the mouse on or off at the next start) and are
//! saved at once, in the controls file the launcher's Controles tab shows too,
//! so they need no Save. PageDown and PageUp jump between the sections.
//!
//! In every build, as the stats panel is. Drawn as
//! that panel is: white text on a black box, copied onto the swap chain's
//! buffer, in the middle of the picture.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_DOWN, VK_ESCAPE, VK_F1, VK_F12, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::font::{colours, glyph};
use crate::keybinds::{self, BINDS};
use super::{Host, HostList, transition};

const GLYPH: (u32, u32) = (5, 7);
const CELL: (u32, u32) = (6, 9);
const COLUMNS: u32 = 60;
/// Lines of the box: a title, a help line, a blank, the settings shown, a
/// blank and a note.
const ROWS: usize = 20;
const LINES: u32 = ROWS as u32 + 8;
/// The action that preloads shaders, and what is said of it while it is picked
/// (three lines under the settings, blank for any other line).
const PRELOAD: usize = 2;
const ABOUT_PRELOAD: [&str; 3] = [
    "MAKES EVERY SHADER AHEAD, THEN STARTS THE GAME AGAIN.",
    "TAKES A WHILE: MAYBE A LONG TIME, DEPENDING ON HARDWARE.",
    "A LATER UPDATE OF THIS BUILD MAY NEED A NEW PRELOAD.",
];
/// What is said of the frame pacer while its line is picked: what it costs, and when it stands
/// down.
const ABOUT_PACER: [&str; 3] = [
    "EARLY FRAMES WAIT A BIT. OFF WITH FRAME GEN, REFLEX, V-SYNC.",
    "DELAY: ABOUT 7 MS, 1 IN 20 OVER 15, AT MOST HALF A FRAME.",
    "ATRASO: UNS 7 MS, 1 EM 20 PASSA DE 15, NO MAX. MEIO QUADRO.",
];
/// The note after the first Enter on it: the second one does it.
const CONFIRM_PRELOAD: &str = "ENTER AGAIN: SAVE, CLOSE THE GAME AND PRELOAD";
const RIM: u32 = 4;
const UPLOADS: usize = 4;

/// The value of `VICTORY_LEAVE_OUT` that is the item's first: the shaders of `menu.leave_out` of the
/// title's facts ([`victory_core::title`]), which the menu shows and keeps under this name, so that
/// no shader hash is written here. Without the facts it stands for the empty value.
const LEFT_OUT: &str = victory_policy::LEFT_OUT;

/// The text a setting holds in the environment and the settings file, for the value the menu shows.
fn real_value(var: &str, value: &str) -> String {
    if var == "VICTORY_LEAVE_OUT" && value == LEFT_OUT {
        return victory_core::title::text("menu.leave_out").unwrap_or_default().to_owned();
    }
    value.to_owned()
}

/// The value the menu shows for the text a setting holds.
fn shown_value(var: &str, value: String) -> String {
    let dlss_mode = std::env::var("VICTORY_DLSS_MODE").ok();
    let flags = victory_policy::MenuEnvFlags {
        xess_fg: crate::switch::on("VICTORY_XESS_FG"),
        xess_adaptive: crate::switch::on("VICTORY_XESS_ADAPTIVE"),
        xess_sr: crate::switch::on("VICTORY_XESS_SR"),
        dlss_active: crate::switch::on("VICTORY_DLSS") || crate::dlss::ngx_asked() || crate::switch::on("VICTORY_XESS_SR"),
        dlss_mode: dlss_mode.as_deref(),
        title_leave_out: victory_core::title::text("menu.leave_out"),
    };
    let value = victory_policy::project_menu_value(var, value, flags);
    // A factor saved before the unlock existed shows as what runs (`crate::mfg::kept`).
    if var == "VICTORY_MENU_FRAMEGEN"
        && let Ok(factor @ 3..) = value.parse::<u32>()
    {
        return crate::mfg::kept(factor).to_string();
    }
    value
}

/// A setting: the variable, its name in the menu, the values it takes
/// (`""`: not set, the build's own default), and whether a change applies at once.
struct Item {
    var: &'static str,
    label: &'static str,
    values: &'static [(&'static str, &'static str)],
    live: bool,
}

const ON_UNSET: &[(&str, &str)] = &[("1", "ON"), ("", "OFF")];
const UNSET_ON: &[(&str, &str)] = &[("", "OFF"), ("1", "ON")];
const STAGES: &[(&str, &str)] = &[("2", "2"), ("1", "1"), ("0", "0 OFF")];

/// The first value of each is what the launcher starts with.
#[rustfmt::skip]
const ITEMS: &[Item] = &[
    // The launcher's own choices.
    Item { var: "VICTORY_MENU_DLSS", label: "SUPER RESOLUTION MODE", values: &[("quality", "QUALITY"), ("balanced", "BALANCED"), ("performance", "PERFORMANCE"), ("dlaa", "NATIVE"), ("off", "OFF")], live: false },
    Item { var: "VICTORY_MENU_SR", label: "SUPER RESOLUTION PROVIDER", values: &[("dlss", "NVIDIA DLSS"), ("xess", "INTEL XESS")], live: false },
    Item { var: "VICTORY_MENU_FRAMEGEN", label: "FRAME GENERATION", values: &[("0", "OFF"), ("2", "DLSS 2X"), ("3", "DLSS 3X"), ("4", "DLSS 4X"), ("5", "DLSS 5X"), ("6", "DLSS 6X"), ("xess", "XESS 2X"), ("xess-adaptive", "XESS ADAPTIVE")], live: false },
    Item { var: "VICTORY_XESS_UI", label: "XESS FG HUD", values: &[("auto", "AUTO"), ("interpolate", "INTERPOLATE")], live: false },
    Item { var: "VICTORY_XESS_DEFER_TAG", label: "XESS DEFERRED TAG (EXPERIMENTAL)", values: &[("0", "OFF"), ("1", "ON")], live: false },
    Item { var: "VICTORY_MENU_FPS", label: "FRAME RATE CAP", values: &[("1000", "NONE"), ("120", "120"), ("60", "60"), ("30", "30 (THE GAME)")], live: false },
    // Steady frame pacing (`crate::pacer`): a finished frame that came early is held to an even beat, which adds delay.
    // Read once, and the swap chain it needs is made at the start, so a change applies at the next one.
    Item { var: "VICTORY_FRAME_PACER", label: "SMOOTH FRAMES (ADDS DELAY)", values: UNSET_ON, live: false },
    Item { var: "VICTORY_FPS_LINE", label: "FPS AT THE TOP", values: &[("1", "BOX, LEFT"), ("2", "CLEAR, RIGHT"), ("0", "OFF")], live: true },
    Item { var: "VICTORY_PANEL", label: "STATS PANEL (F3)", values: &[("0", "OFF"), ("1", "ON")], live: true },
    // Photos (`photo.rs`: F12, the action below, or the title's photo mode): the PNG is always saved; these add the colour
    // before tone mapping, as a float EXR and an auto-metered 16-bit TIFF (large files; needs DLSS on). Read at each photo.
    Item { var: "VICTORY_PHOTO_EXR", label: "PHOTO: HDR EXR (BIG)", values: UNSET_ON, live: true },
    Item { var: "VICTORY_PHOTO_TIFF", label: "PHOTO: 16-BIT TIFF (BIG)", values: UNSET_ON, live: true },
    Item { var: "VICTORY_FULLSCREEN", label: "FULLSCREEN (NO BORDER)", values: UNSET_ON, live: false },
    // The controls: kept in the controls file (`keybinds::SETTINGS`) the moment they change, never in the settings file.
    Item { var: "VICTORY_PROMPTS", label: "BUTTON ICONS", values: &[("auto", "AUTO (PLAYSTATION AT START)"), ("xbox", "XBOX"), ("ps", "PLAYSTATION"), ("keys", "KEYBOARD")], live: false },
    Item { var: "VICTORY_MOUSE", label: "MOUSE LOOK AND CAPTURE", values: &[("1", "ON"), ("0", "OFF")], live: false },
    Item { var: "VICTORY_MOUSE_SENS", label: "MOUSE SENSITIVITY", values: &[("1", "1 SLOW"), ("2", "2"), ("3", "3 (DEFAULT)"), ("4", "4"), ("5", "5 FAST")], live: true },
    Item { var: "VICTORY_MOUSE_INVERT_Y", label: "MOUSE INVERT Y", values: &[("", "NO"), ("1", "YES")], live: true },
    Item { var: "VICTORY_IME_ENGLISH", label: "ENGLISH KEYBOARD", values: UNSET_ON, live: false },
    Item { var: "VICTORY_MENU_CONSOLE", label: "CONSOLE", values: &[("series-x", "SERIES X"), ("series-s", "SERIES S (FASTER)"), ("ps5-pro", "PS5 PRO (+1 GB VRAM)")], live: false },
    Item { var: "VICTORY_MENU_RES", label: "SERIES X PICTURE", values: &[("1440", "2560X1440"), ("1080to1440", "1080P TO 1440P"), ("4k", "3840X2160"), ("wide", "5120X1440 (32:9)"), ("ultrawide", "3440X1440 (21:9)")], live: false },
    // The layer's switches.
    // Both HDR items apply at the next start: the title is asked about HDR once at start and the swap chain's
    // format is fixed then. The paper white is the level the interface, intro videos and F1/F3 text sit at.
    Item { var: "VICTORY_HDR", label: "HDR10 (WINDOWS HDR ON)", values: UNSET_ON, live: false },
    Item { var: "VICTORY_HDR_WHITE", label: "HDR PAPER WHITE (NITS)", values: &[("", "203"), ("120", "120"), ("160", "160"), ("250", "250"), ("300", "300")], live: false },
    // the wide picture's runner defaults this to 16x9, and an empty saved value means unset, so the launcher drops the
    // key and the runner's default stands (16x9 is what the runner exports, so it shows the same); 0 is read by compose::ui_aspect as no letterbox.
    Item { var: "VICTORY_UI_LETTERBOX", label: "INTERFACE ON A WIDE PICTURE", values: &[("", "16:9 IN THE MIDDLE"), ("0", "STRETCHED"), ("16x9", "16:9 IN THE MIDDLE")], live: false },
    Item { var: "VICTORY_DLSS_PRESET", label: "DLSS MODEL", values: &[("", "DEFAULT"), ("e", "E (CNN FAST)"), ("k", "K"), ("j", "J"), ("m", "M"), ("l", "L")], live: false },
    // Picture quality (sampler.rs, read once when the first sampler is made, so a change shows at the next start; off by default, unproven):
    // texture sharpness for DLSS by the mode's scale, and a forced anisotropy for the material samplers.
    Item { var: "VICTORY_UPSCALE_MIP_BIAS", label: "TEXTURE SHARPNESS (UNPROVEN)", values: &[("", "TITLE DEFAULT"), ("auto", "BY DLSS MODE")], live: false },
    Item { var: "VICTORY_FORCE_ANISO", label: "ANISOTROPIC (UNPROVEN)", values: &[("", "TITLE DEFAULT"), ("4", "4X"), ("8", "8X"), ("16", "16X")], live: false },
    // The interface plane at the back buffer's size with frame generation (fg.rs, read once).
    Item { var: "VICTORY_FRAME_GEN_UI", label: "INTERFACE SIZE WITH FRAME GEN", values: &[("1", "SCREEN SIZE"), ("0", "TITLE DEFAULT")], live: false },
    // DLSS Ray Reconstruction (`streamline`, `VICTORY_DLSS_RR`): its plugin loads and reports beside DLSS; it does not draw yet
    // (the title's guide buffers are not identified), so Super Resolution still does the upscaling. Needs DLSS on.
    Item { var: "VICTORY_DLSS_RR", label: "RAY RECONSTRUCTION (LOADS ONLY)", values: UNSET_ON, live: false },
    Item { var: "VICTORY_AMBIENT", label: "LIGHT ESTIMATE", values: &[("0.8", "0.8"), ("1", "1"), ("0.5", "0.5"), ("", "OFF")], live: false },
    Item { var: "VICTORY_AMBIENT_SPECULAR", label: "REFLECTION ESTIMATE", values: ON_UNSET, live: false },
    Item { var: "VICTORY_AMBIENT_AIR", label: "FOG CAP", values: &[("1.5", "1.5"), ("1", "1"), ("2", "2"), ("", "NONE")], live: false },
    // The sun's colour and the picture's colour temperature taken towards white (`sunlight`): a choice of taste, off by
    // default. Live when this run placed its hooks (they go in only when the variable is set at the start), else the
    // choice is kept for the next start. Not offered when the title folder has no places for it.
    Item { var: "VICTORY_WHITER_SUNLIGHT", label: "WHITER SUNLIGHT", values: &[("", "OFF"), ("25", "25 %"), ("50", "50 %"), ("75", "75 %"), ("100", "100 %")], live: false },
    Item { var: "VICTORY_BVH_BUILDER", label: "RAY TRACING (SLOW, BROKEN)", values: UNSET_ON, live: false },
    // The same builder, with the title's calls of it through `victory_hle::modules::bvh_builder`.
    Item { var: "VICTORY_RT_NATIVE", label: "RAY TRACING NATIVE (UNTESTED)", values: UNSET_ON, live: false },
    // Reflex by itself (`streamline::reflex`): its sleep and the frame's own markers. Needs DLSS or frame
    // generation on, which load Streamline.
    Item { var: "VICTORY_REFLEX", label: "REFLEX (LESS EVEN)", values: &[("", "OFF"), ("on", "ON"), ("boost", "ON + BOOST")], live: false },
    Item { var: "VICTORY_WATER_LIGHT", label: "WATER LIGHT", values: &[("", "OFF (NO DARK BLOCKS)"), ("1", "ON (GREEN, DARK BLOCKS)")], live: false },
    Item { var: "VICTORY_LEAVE_OUT", label: "HEAT HAZE AND DECAL DEFRAG", values: &[(LEFT_OUT, "LEFT OUT"), ("", "RUN (SLOWER, SMEARS)")], live: false },
    Item { var: "VICTORY_EARLY_DEPTH", label: "EARLY DEPTH TEST", values: ON_UNSET, live: false },
    Item { var: "VICTORY_WC_NO_BACK", label: "SKIP BIG COPY-BACKS", values: ON_UNSET, live: false },
    Item { var: "VICTORY_SOFT_VIEWS", label: "SOFT VIEWS (NO CUT FREEZES)", values: &[("copies", "ON"), ("", "OFF")], live: false },
    Item { var: "VICTORY_TEXTURE_NO_WAIT", label: "TEXTURE NO WAIT", values: ON_UNSET, live: false },
    Item { var: "VICTORY_RELAY", label: "RELAY (SPEED, TRIANGLES)", values: STAGES, live: false },
    Item { var: "VICTORY_CARD_STEPS", label: "CARD STEPS", values: STAGES, live: false },
    Item { var: "VICTORY_INDIRECT_BATCH", label: "INDIRECT BATCH", values: STAGES, live: false },
    Item { var: "VICTORY_CARD_BUFFERS_MIN_KB", label: "CARD COMPARES FROM (KB)", values: &[("64", "64"), ("1024", "1024")], live: false },
    Item { var: "VICTORY_PORT_CONSTANTS", label: "CONSTANTS HEAP IN PLACE", values: UNSET_ON, live: false },
];
/// The lines after the settings.
const ACTIONS: [&str; 7] = [
    "SAVE AND RESTART NOW",
    "SAVE FOR NEXT START",
    "PRELOAD SHADERS (RESTARTS THE GAME)",
    "RESET ALL TO PLAY DEFAULTS",
    "RESET THE KEYS TO DEFAULT",
    "TAKE A PHOTO (F12)",
    "CLOSE",
];

fn get(var: &str) -> String {
    if keybinds::SETTINGS.iter().any(|s| s.0 == var) {
        return keybinds::setting(var).unwrap_or_default();
    }
    std::env::var(var).unwrap_or_default()
}

/// Whether `var` is one of the controls kept in the controls file.
fn is_control(var: &str) -> bool {
    keybinds::SETTINGS.iter().any(|s| s.0 == var)
}

/// Whether a change of `item` shows at once. Frame generation does when this run started with
/// it ready (the launcher asks for that whenever Streamline is there).
fn live(item: &Item, value: &str) -> bool {
    item.live || (item.var == "VICTORY_WHITER_SUNLIGHT" && crate::sunlight::hooked()) || (item.var == "VICTORY_MENU_FRAMEGEN" && !value.starts_with("xess") && !crate::switch::on("VICTORY_XESS_FG") && !crate::switch::on("VICTORY_XESS_SR") && crate::streamline::framegen_live())
}

/// How the frame-rate line is shown at the top while the menu is closed (`VICTORY_FPS_LINE`; the
/// menu changes it): `0` not, `2` letters half seen through in the right corner (`fps.rs`), anything
/// else or unset the box in the left corner.
fn fps_line_as() -> &'static AtomicU8 {
    static AS: OnceLock<AtomicU8> = OnceLock::new();
    AS.get_or_init(|| AtomicU8::new(fps_mode(&get("VICTORY_FPS_LINE"))))
}

fn fps_mode(value: &str) -> u8 {
    match value {
        "0" => 0,
        "2" => CLEAR,
        _ => 1,
    }
}

const CLEAR: u8 = 2;

/// The SDK reports submitted present counts, not physical scanouts or latency.
/// A missing status anywhere in a sampling interval makes its rate unknown.
fn generated_delta(before: (u64, u64, u64), after: (u64, u64, u64)) -> Option<u64> {
    let bases = after.0.checked_sub(before.0)?;
    let counted = after.1.checked_sub(before.1)?;
    let shown = after.2.checked_sub(before.2)?;
    (bases > 0 && bases == counted).then_some(())?;
    shown.checked_sub(counted)
}

pub(super) fn xess_generated_rate() -> Option<f64> {
    type Sample = (Instant, (u64, u64, u64), Option<f64>);
    static SAMPLE: OnceLock<Mutex<Sample>> = OnceLock::new();
    let mut sample = SAMPLE.get_or_init(|| Mutex::new((Instant::now(), crate::xess::presentation_all_totals(), None)))
        .lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let elapsed = now.duration_since(sample.0).as_secs_f64();
    if elapsed >= 1.0 {
        let totals = crate::xess::presentation_all_totals();
        let rate = generated_delta(sample.1, totals).map(|generated| generated as f64 / elapsed);
        *sample = (now, totals, rate);
    }
    sample.2
}

/// The clear line's text: the rates and, while any are being made, the shaders' count.
fn clear_line() -> Option<String> {
    let fps = f64::from(super::METER_FPS_TENTHS.load(Ordering::Relaxed)) / 10.0;
    if fps <= 0.0 || super::panel::shown().load(Ordering::Relaxed) {
        return None;
    }
    let generated = match crate::streamline::shown_per_frame() {
        1 => crate::fg::shown_rate().filter(|shown| *shown > fps * 1.2),
        per => Some(fps * f64::from(per)),
    };
    let mut line = if crate::present_backend::active() == crate::present_backend::ActivePresentBackend::Xess {
        xess_generated_rate().map_or_else(|| format!("{fps:.0} BASE FPS / GEN N/A"), |rate| format!("{fps:.0} BASE / {rate:.0} GEN FPS"))
    } else {
        generated.map_or_else(|| format!("{fps:.0} FPS"), |shown| format!("{fps:.0} / {shown:.0} FPS"))
    };
    let making = crate::pipeline::making();
    if making > 0 {
        line.push_str(&format!("  {making} SHADERS"));
    }
    // `VICTORY_AB_SHADERS`: where the comparison of shader sets stands.
    #[cfg(feature = "ab")]
    if let Some(said) = crate::pipeline::ab_shaders::screen() {
        line.push_str(&format!("  {said}"));
    }
    Some(line)
}

/// That line: the frames rendered a second and, while frame generation shows more, those shown.
/// It also carries the loading lines (`crate::loading`).
fn fps_line() -> Option<String> {
    if fps_line_as().load(Ordering::Relaxed) != 1 {
        return None;
    }
    // The stats panel has that corner (F3), and says the same.
    if super::panel::shown().load(Ordering::Relaxed) {
        return None;
    }
    let fps = f64::from(super::METER_FPS_TENTHS.load(Ordering::Relaxed)) / 10.0;
    if fps <= 0.0 {
        return None;
    }
    let mut line = if crate::present_backend::active() == crate::present_backend::ActivePresentBackend::Xess {
        xess_generated_rate().map_or_else(|| format!("BASE FPS: {fps:.1}\nSDK GEN FPS: N/A"), |rate| format!("BASE FPS: {fps:.1}\nSDK GEN FPS: {rate:.1}"))
    } else { match crate::present_backend::active_backend().shown_multiplier() {
        1 => format!("FPS: {fps:.1}"),
        per => format!("FPS: {fps:.1}  FG: {:.1}", fps * f64::from(per)),
    }};
    // a second line under it while host pipelines are still being made:
    // draws that need one are dropped until it is, so a dark or patchy
    // picture with this count up is the cache warming, not a fault (run 10:
    // 600 queued at world entry after a translator change, a black screen
    // for about a minute).
    let making = crate::pipeline::making();
    if making > 0 {
        line.push_str(&format!("\nSHADERS: {making}"));
    }
    // then what the title is loading or streaming, one line each and only
    // while its number is not zero (taken once a second by the meter, so this
    // is four atomic loads): directstorage rate and queue, textures waiting
    // for upload, uploads in flight. they are part of this line, so
    // VICTORY_FPS_LINE=0 and the stats panel hide them with it.
    line.push_str(&crate::loading::lines());
    #[cfg(feature = "ab")]
    if let Some(said) = crate::pipeline::ab_shaders::screen() {
        line.push_str(&format!("\n{said}"));
    }
    Some(line)
}

/// The index of `value` among the item's values (an unknown value: shown as
/// itself, at the end).
fn index_of(item: &Item, value: &str) -> Option<usize> {
    item.values.iter().position(|(v, _)| *v == value)
}

/// The menu waits for a key to give a control of the stand-in pad: the key
/// thread then also reports every key pressed, as `CAPTURED | vk`.
static CAPTURE: AtomicBool = AtomicBool::new(false);
/// Marks a key in the pressed list as one seen while [`CAPTURE`] was set.
const CAPTURED: u16 = 0x100;

/// Keys pressed, gathered on a thread of their own every 10 ms: a frame
/// lasts 50 ms and more, and a short press would fall between two frames.
fn keys() -> &'static Mutex<Vec<u16>> {
    static KEYS: OnceLock<Mutex<Vec<u16>>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let _ = std::thread::Builder::new().name("settings menu keys".into()).spawn(|| {
            const WATCHED: [u16; 10] = [VK_F1, VK_F12, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN, VK_ESCAPE, VK_NEXT, VK_PRIOR];
            let mut was = [false; WATCHED.len()];
            // while capturing, every key the input module reports; the
            // first scan only takes the keys' state, so that the Enter that
            // started the capture is not taken as the new key
            let mut all_was = [false; 256];
            let mut scanning = false;
            loop {
                std::thread::sleep(Duration::from_millis(10));
                let mut process = 0;
                // SAFETY: plain queries; room for the answer.
                unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
                let ours = process == std::process::id();
                for (i, &vk) in WATCHED.iter().enumerate() {
                    // SAFETY: a plain query.
                    let down = ours && unsafe { GetAsyncKeyState(i32::from(vk)) } < 0;
                    if down && !was[i] {
                        keys().lock().unwrap_or_else(|e| e.into_inner()).push(vk);
                    }
                    was[i] = down;
                }
                // about 240 queries every 10 ms, only while the menu waits for a key
                if ours && CAPTURE.load(Ordering::Relaxed) {
                    for vk in (0x08..=0xFE_u8).filter(|&vk| keybinds::usable(vk) || vk == 0x1B) {
                        // SAFETY: a plain query.
                        let down = unsafe { GetAsyncKeyState(i32::from(vk)) } < 0;
                        if scanning && down && !all_was[usize::from(vk)] {
                            keys().lock().unwrap_or_else(|e| e.into_inner()).push(CAPTURED | u16::from(vk));
                        }
                        all_was[usize::from(vk)] = down;
                    }
                    scanning = true;
                } else {
                    scanning = false;
                }
            }
        });
        Mutex::new(Vec::new())
    })
}

/// The box's size in pixels.
const fn size(scale: u32) -> (u32, u32) {
    ((COLUMNS * CELL.0 + 2 * RIM) * scale, (LINES * CELL.1 + 2 * RIM) * scale)
}

fn lit(lines: &[String], x: u32, y: u32) -> bool {
    let (Some(x), Some(y)) = (x.checked_sub(RIM), y.checked_sub(RIM)) else {
        return false;
    };
    if x % CELL.0 >= GLYPH.0 || y % CELL.1 >= GLYPH.1 || x / CELL.0 >= COLUMNS {
        return false;
    }
    let Some(&c) = lines.get((y / CELL.1) as usize).and_then(|l| l.as_bytes().get((x / CELL.0) as usize)) else {
        return false;
    };
    (glyph(c.to_ascii_uppercase())[(y % CELL.1) as usize] >> (GLYPH.0 - 1 - x % CELL.0)) & 1 != 0
}

fn painted(lines: &[String], scale: u32, colours: [&[u8]; 2], pitch: usize) -> Vec<u8> {
    let (width, height) = size(scale);
    let bytes = colours[0].len();
    let mut out = vec![0; pitch * height as usize];
    for y in 0..height / scale {
        let top = pitch * (y * scale) as usize;
        for x in 0..width / scale {
            let colour = colours[usize::from(lit(lines, x, y))];
            for i in 0..scale {
                let at = top + (x * scale + i) as usize * bytes;
                out[at..at + bytes].copy_from_slice(colour);
            }
        }
        for i in 1..scale as usize {
            out.copy_within(top..top + pitch, top + i * pitch);
        }
    }
    out
}

struct Buffers {
    format: DXGI_FORMAT,
    scale: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    turn: usize,
    fresh: bool,
    /// The card's buffer was copied into before (it is in the copy-source state;
    /// at first it is in the common state, promoted by the first copy).
    used: bool,
}

// SAFETY: free-threaded resources, and memory only written under the presenter's lock.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, format: DXGI_FORMAT, scale: u32) -> Option<Buffers> {
        let (width, height) = size(scale);
        let pitch = (width * colours(format)?[0].len() as u32).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);
        let uploads = (0..UPLOADS).map(|_| host.upload_buffer(bytes)).collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut card)
                .ok()?;
        }
        Some(Buffers { format, scale, pitch, uploads, card: card?, turn: 0, fresh: false, used: false })
    }

    fn write(&mut self, lines: &[String]) {
        let Some(colours) = colours(self.format) else { return };
        let picture = painted(lines, self.scale, colours, self.pitch as usize);
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: a mapped upload buffer of the picture's size, which the card read frames ago.
        unsafe { std::ptr::copy_nonoverlapping(picture.as_ptr(), self.uploads[self.turn].1, picture.len()) };
        self.fresh = true;
    }
}

/// The menu of a presenter.
pub(super) struct Menu {
    /// The values chosen, by item (as at start until changed).
    values: Vec<String>,
    /// The values at start.
    started: Vec<String>,
    /// The line picked: an item, or an action after them.
    at: usize,
    note: String,
    changed: bool,
    /// What the buffer holds: the frame-rate line, or (none) the menu's lines.
    painted: Option<String>,
    buffers: Option<Buffers>,
    /// The clear frame-rate line's pipeline (`Some(None)`: it could not be made).
    clear: Option<Option<super::fps::FpsLine>>,
    failed: bool,
    /// The control (a place in `BINDS`) waiting for its new key.
    capturing: Option<usize>,
    /// The frame-generation line was changed and the choice is not noted yet.
    fg_picked: bool,
}

/// Lines of the menu: the settings, the keys, then the actions.
const TOTAL: usize = ITEMS.len() + BINDS.len() + ACTIONS.len();

/// The control of a line, if it is one of the keys' lines.
fn bind_at(row: usize) -> Option<usize> {
    row.checked_sub(ITEMS.len()).filter(|&j| j < BINDS.len())
}

/// The first line of each section (the settings, the keys, the actions), for PageUp and PageDown.
const SECTIONS: [usize; 3] = [0, ITEMS.len(), ITEMS.len() + BINDS.len()];

impl Menu {
    pub(super) fn new() -> Menu {
        // Start the key thread now: F1 must be seen while the menu is closed.
        let _ = keys();
        // `VICTORY_MENU_OPEN=1`: shown from the start (to look at it in a run nobody presses keys in).
        if std::env::var_os("VICTORY_MENU_OPEN").is_some_and(|v| v == "1") {
            crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
        }
        let values: Vec<String> = ITEMS.iter().map(|i| shown_value(i.var, get(i.var))).collect();
        Menu { started: values.clone(), values, at: 0, note: String::new(), changed: true, painted: None, buffers: None, clear: None, failed: false, capturing: None, fg_picked: false }
    }

    fn open() -> bool {
        crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed)
    }

    fn lines(&self) -> Vec<String> {
        let total = TOTAL;
        let first = self.at.saturating_sub(ROWS / 2).min(total.saturating_sub(ROWS));
        let mut out = vec![
            "SETTINGS                       F1 OR ESC CLOSES".to_owned(),
            "UP/DOWN PICK  LEFT/RIGHT CHANGE  PGUP/PGDN SECTION".to_owned(),
            String::new(),
        ];
        for row in first..(first + ROWS).min(total) {
            let cursor = if row == self.at { '>' } else { ' ' };
            let line = if let Some(item) = ITEMS.get(row) {
                let value = &self.values[row];
                let shown = index_of(item, value).map_or(value.to_ascii_uppercase(), |i| item.values[i].1.to_owned());
                let mark = if *value != self.started[row] { if live(item, value) { " *LIVE" } else { " *" } } else if live(item, value) { " LIVE" } else { "" };
                format!("{cursor} {:<27} < {shown} >{mark}", item.label)
            } else if let Some(j) = bind_at(row) {
                // the keys apply and are saved at once; one that is not the default is starred, and one
                // that another control has too says which
                let vk = keybinds::key(j);
                let shown = if self.capturing == Some(j) { "PRESS A KEY".to_owned() } else { keybinds::name(vk) };
                let mark = match keybinds::conflict(j, vk) {
                    Some(k) => format!(" ALSO {}", BINDS[k].label.trim_start_matches("KEY: ")),
                    None if vk != BINDS[j].default => " *".to_owned(),
                    None => String::new(),
                };
                format!("{cursor} {:<27} < {shown} >{mark}", BINDS[j].label)
            } else {
                format!("{cursor} {}", ACTIONS[row - ITEMS.len() - BINDS.len()])
            };
            out.push(line.chars().take(COLUMNS as usize).collect());
        }
        while out.len() < 3 + ROWS {
            out.push(String::new());
        }
        out.push(String::new());
        let held = ITEMS.get(self.at).filter(|item| item.var == "VICTORY_MENU_FRAMEGEN").and_then(|_| crate::mfg::held());
        if let Some(why) = held {
            // Why the card stays at 2x (`mfg.txt`'s line), over the three lines.
            let text: Vec<char> = format!("HELD AT 2X: {}", why.to_ascii_uppercase()).chars().collect();
            let mut lines = text.chunks(COLUMNS as usize).map(|c| c.iter().collect::<String>());
            out.extend((0..3).map(|_| lines.next().unwrap_or_default()));
        } else if self.at == ITEMS.len() + BINDS.len() + PRELOAD {
            out.extend(ABOUT_PRELOAD.map(str::to_owned));
        } else if ITEMS.get(self.at).is_some_and(|item| item.var == "VICTORY_FRAME_PACER") {
            out.extend(ABOUT_PACER.map(str::to_owned));
        } else if let Some([times, delay]) = super::pace_thread::menu_lines() {
            // While frames are paced: the true ready times beside the shown ones.
            out.extend([times, delay, String::new()]);
        } else {
            out.extend([""; 3].map(str::to_owned));
        }
        out.push(if self.note.is_empty() { if bind_at(self.at).is_some() { "ENTER, THEN THE NEW KEY. LEFT/RIGHT: DEFAULT. SAVED AT ONCE".to_owned() } else { "* = CHANGED: APPLIES AT THE NEXT START UNLESS LIVE".to_owned() } } else { self.note.chars().take(COLUMNS as usize).collect() });
        out
    }

    /// Changes item `i` by `step` (+1 / -1) through its values.
    fn change(&mut self, i: usize, step: isize) {
        let item = &ITEMS[i];
        let n = item.values.len() as isize;
        let now = index_of(item, &self.values[i]).map_or(-1, |x| x as isize);
        let mut next = if now < 0 { if step > 0 { 0 } else { n - 1 } } else { (now + step).rem_euclid(n) };
        // The PS5 Pro profile is the Series X with detail fields of the title facts: without them it is not offered.
        if item.var == "VICTORY_MENU_CONSOLE" && !victory_core::title::has("profile.ps5pro.detail") && item.values[next as usize].0 == "ps5-pro" {
            next = (next + step).rem_euclid(n);
        }
        if item.var == "VICTORY_WHITER_SUNLIGHT" && !victory_core::title::has("sunlight.frame") {
            self.note = "NOT AVAILABLE: THE TITLE FACTS HAVE NO PLACES FOR IT".to_owned();
            return;
        }
        let selected = |var| ITEMS.iter().position(|item| item.var == var).map(|j| self.values[j].as_str());
        if (item.var == "VICTORY_MENU_SR" || item.var.starts_with("VICTORY_XESS_") || (item.var == "VICTORY_MENU_FRAMEGEN"
            && (self.values[i].starts_with("xess") || item.values[next as usize].0.starts_with("xess"))))
            && std::env::var_os("VICTORY_MENU_FILE").is_none()
        {
            self.note = "CHANGE XESS SETTINGS IN THE LAUNCHER".to_owned();
            return;
        }
        let xess_sr = selected("VICTORY_MENU_SR") == Some("xess");
        let selected_fg = selected("VICTORY_MENU_FRAMEGEN").unwrap_or("0");
        let reason = |value: &str| if item.var == "VICTORY_MENU_FRAMEGEN" && value.starts_with("xess") {
            if !xess_sr && !crate::dlss::built_in() {
                Some("XESS FG NEEDS XESS SR OR NGX DLSS")
            } else if selected("VICTORY_MENU_DLSS") == Some("off") {
                Some("XESS FG NEEDS SUPER RESOLUTION")
            } else {
                None
            }
        } else if item.var == "VICTORY_MENU_FRAMEGEN" && xess_sr && value != "0" {
            Some("NVIDIA FG NEEDS DLSS SUPER RESOLUTION")
        } else if item.var == "VICTORY_MENU_SR" && value == "xess" && selected_fg != "0" && !selected_fg.starts_with("xess") {
            Some("TURN NVIDIA FRAME GENERATION OFF FIRST")
        } else if item.var == "VICTORY_MENU_SR" && value == "dlss" && selected_fg.starts_with("xess") && !crate::dlss::built_in() {
            Some("TURN XESS FRAME GENERATION OFF FIRST")
        } else if item.var == "VICTORY_MENU_DLSS" && value == "off" && selected_fg.starts_with("xess") {
            Some("TURN FRAME GENERATION OFF BEFORE SUPER RESOLUTION")
        } else if item.var.starts_with("VICTORY_XESS_") && !selected_fg.starts_with("xess") {
            Some("NEEDS XESS FRAME GENERATION")
        } else {
            None
        };
        let disabled = reason(item.values[next as usize].0);
        if item.var == "VICTORY_MENU_FRAMEGEN" {
            // Cycle only through what can be chosen here: compatible providers,
            // no XeSS where no settings file is kept, no DLSS factor above what
            // this card was found to generate (`crate::mfg`). Off always can.
            let most = crate::mfg::most();
            let can = |value: &str| {
                reason(value).is_none()
                    && !(value.starts_with("xess") && std::env::var_os("VICTORY_MENU_FILE").is_none())
                    && !most.is_some_and(|most| value.parse::<u32>().is_ok_and(|f| f > most))
            };
            for _ in 0..n {
                if can(item.values[next as usize].0) {
                    break;
                }
                next = (next + step).rem_euclid(n);
            }
            if !can(item.values[next as usize].0) {
                self.note = disabled.unwrap_or_default().to_owned();
                return;
            }
        } else if disabled.is_some() {
            self.note = disabled.unwrap_or_default().to_owned();
            return;
        }
        let unofficial = item.var == "VICTORY_MENU_FRAMEGEN"
            && item.values[next as usize].0.parse::<u32>().is_ok_and(|f| victory_policy::gpu::unofficial(crate::mfg::card().arch, f));
        self.values[i] = item.values[next as usize].0.to_owned();
        self.fg_picked |= item.var == "VICTORY_MENU_FRAMEGEN";
        if is_control(item.var) {
            // kept for the next start now; shown at once unless it is read at start only
            keybinds::set_setting(item.var, Some(&self.values[i]));
            self.note = if keybinds::save() { if live(item, &self.values[i]) { "SAVED".to_owned() } else { "SAVED. APPLIES AT THE NEXT START".to_owned() } } else { "COULD NOT SAVE THE CONTROLS FILE".to_owned() };
        } else {
            if live(item, &self.values[i]) {
                self.apply_live(i);
            }
            self.note.clear();
            if unofficial {
                self.note = "UNOFFICIAL: NEEDS A HIGH FRAME RATE, ADDS LATENCY".to_owned();
            }
        }
        if let Some(reason) = disabled {
            self.note = reason.to_owned();
        }
    }

    /// A frame-generation factor picked here counts as chosen
    /// (`crate::mfg::kept`): the one the menu closes or saves with, not those
    /// it was cycled through.
    fn note_framegen(&mut self) {
        if std::mem::take(&mut self.fg_picked)
            && let Some(i) = ITEMS.iter().position(|i| i.var == "VICTORY_MENU_FRAMEGEN")
            && let Ok(factor) = self.values[i].parse()
        {
            crate::mfg::chose(factor);
        }
    }

    /// Gives control `j` the key `vk` (or its default, for `None`), at once, keeps it for the
    /// next start, and says which other control has the same key if one does.
    fn bind(&mut self, j: usize, vk: Option<u8>) {
        let vk = vk.unwrap_or(BINDS[j].default);
        keybinds::set(j, vk);
        let saved = keybinds::save();
        // the same key on two controls presses both; allowed, but said
        self.note = match keybinds::conflict(j, vk) {
            Some(k) => format!("{} IS ALSO {}", keybinds::name(vk), BINDS[k].label.trim_start_matches("KEY: ")),
            None if saved => format!("{} IS NOW {}", BINDS[j].label.trim_start_matches("KEY: "), keybinds::name(vk)),
            None => "COULD NOT SAVE THE CONTROLS FILE".to_owned(),
        };
    }

    /// A key pressed while the menu waited for one for control `j`.
    fn captured(&mut self, j: usize, vk: u8) {
        self.stop_capture();
        if vk == 0x1B {
            self.note = "KEY NOT CHANGED".to_owned();
        } else if keybinds::usable(vk) {
            self.bind(j, Some(vk));
        } else {
            self.note = "THAT KEY CANNOT BE USED".to_owned();
        }
    }

    /// Stops waiting for a key.
    fn stop_capture(&mut self) {
        self.capturing = None;
        CAPTURE.store(false, Ordering::Relaxed);
    }

    /// A setting the build reads at each use: changed in this run's environment at once.
    fn apply_live(&self, i: usize) {
        let (var, value) = (ITEMS[i].var, &self.values[i]);
        // SAFETY: the variables changed here are read by this build with
        // std::env::var at each use; Windows' environment block is locked by
        // the process heap's routines, and std holds its own lock.
        unsafe {
            let value = real_value(var, value);
            if value.is_empty() {
                std::env::remove_var(var);
            } else {
                std::env::set_var(var, value);
            }
        }
        match var {
            // Off (0) or the frames shown for each one rendered, from the next present on.
            "VICTORY_MENU_FRAMEGEN" => crate::streamline::set_framegen(value.parse().unwrap_or(0)),
            "VICTORY_FPS_LINE" => fps_line_as().store(fps_mode(value), Ordering::Relaxed),
            "VICTORY_PANEL" => super::panel::shown().store(value == "1", Ordering::Relaxed),
            "VICTORY_WHITER_SUNLIGHT" => crate::sunlight::set_percent(value.parse().unwrap_or(0.0)),
            _ => {}
        }
    }

    /// Writes the changed values over those in the settings file.
    fn save(&mut self) -> bool {
        let path = std::env::var_os("VICTORY_MENU_FILE")
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from);
        self.save_to(path.as_deref())
    }

    fn save_to(&mut self, path: Option<&std::path::Path>) -> bool {
        let Some(path) = path else {
            self.note = "NOT SAVED: THIS START KEEPS NO SETTINGS FILE. USE THE LAUNCHER".to_owned();
            return false;
        };
        let mut kept: Vec<(String, String)> = std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('=').map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned())))
            .filter(|(k, _)| k.starts_with("VICTORY_"))
            .collect();
        // the settings, by the same places as `values` (the controls are in the controls file)
        let xess_restart = ITEMS.iter().enumerate().any(|(i, item)| (item.var == "VICTORY_MENU_FRAMEGEN" || item.var == "VICTORY_MENU_SR") && (self.started[i].starts_with("xess") || self.values[i].starts_with("xess")));
        for (i, var) in ITEMS.iter().map(|i| i.var).enumerate() {
            // A provider change restarts with `play <exe>`; preserve the console,
            // resolution, SR mode and FPS passed to the original CLI too.
            let keep_choice = xess_restart && (var.starts_with("VICTORY_MENU_") || var.starts_with("VICTORY_XESS_"));
            if (self.values[i] == self.started[i] && !keep_choice) || is_control(var) {
                continue;
            }
            kept.retain(|(k, _)| k != var);
            kept.push((var.to_owned(), real_value(var, &self.values[i])));
        }
        let mut text = String::from("# Saved by the F1 menu; applied over the play settings at every start (an empty value: unset).\r\n");
        for (k, v) in &kept {
            text.push_str(&format!("{k}={v}\r\n"));
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::write(path, text) {
            Ok(()) => {
                tracing::info!(path = %path.display(), "settings menu: saved");
                self.started = self.values.clone();
                self.note_framegen();
                self.note = "SAVED. APPLIES AT THE NEXT START".to_owned();
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, id = "E-GPU-HOST-MENU-SETTINGS-MENU-SAVED", "settings menu: not saved");
                self.note = "COULD NOT SAVE THE SETTINGS FILE".to_owned();
                false
            }
        }
    }

    /// Starts the launcher again in a new console, a few seconds on, and ends this run.
    /// `preload`: the launcher makes every shader first (`VICTORY_PRELOAD=1`, for that start alone;
    /// `victory play` reads it before it clears the `VICTORY_...` variables).
    fn restart(&mut self, preload: bool) {
        use std::os::windows::process::CommandExt;
        let Some(play) = std::env::var_os("VICTORY_MENU_PLAY") else {
            self.note = "SAVED. START THE LAUNCHER AGAIN YOURSELF".to_owned();
            return;
        };
        let play = play.to_string_lossy().into_owned();
        let args = get("VICTORY_MENU_ARGS");
        // Pass play path and args via env vars instead of interpolating into -Command code.
        // JSON string arrays preserve spaces/quotes; plain tokens fall back to whitespace splitting (no shell evaluation).
        let script = "Start-Sleep 3; $p = $env:VICTORY_RESTART_PLAY; $a = @(); if ($env:VICTORY_RESTART_ARGS) { if ($env:VICTORY_RESTART_ARGS.StartsWith('[')) { $a = @($env:VICTORY_RESTART_ARGS | ConvertFrom-Json | ForEach-Object { [string]$_ }) } else { $a = @($env:VICTORY_RESTART_ARGS -split '\\s+' | Where-Object { $_ }) } }; & $p @a";
        const CREATE_NEW_CONSOLE: u32 = 0x10;
        let mut cmd = std::process::Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", script])
            .env("VICTORY_RESTART_PLAY", &play)
            .env("VICTORY_RESTART_ARGS", &args)
            .creation_flags(CREATE_NEW_CONSOLE);
        if preload {
            cmd.env("VICTORY_PRELOAD", "1");
        }
        match cmd.spawn() {
            Ok(_) => {
                tracing::info!(play, args, preload, "settings menu: restarting");
                if let Some(last) = super::ON_QUIT.get() {
                    last();
                }
                // Ended at once: std::process::exit runs the DLLs' unloading, which with
                // Streamline loaded did not come back (a windowless leftover process).
                // SAFETY: this process, with nothing of its own left to save.
                unsafe {
                    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
                    TerminateProcess(GetCurrentProcess(), 0);
                }
                std::process::exit(0);
            }
            Err(e) => {
                tracing::warn!(error = %e, id = "E-GPU-HOST-MENU-SETTINGS-MENU-RESTART-FAILED", "settings menu: restart failed");
                self.note = "SAVED, BUT THE RESTART FAILED".to_owned();
            }
        }
    }

    /// Removes the settings file: the launcher's own settings at the next start.
    fn reset(&mut self) {
        let path = std::env::var_os("VICTORY_MENU_FILE")
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from);
        self.reset_at(path.as_deref());
    }

    fn reset_at(&mut self, path: Option<&std::path::Path>) {
        let Some(path) = path else {
            self.note = "NOT RESET: NO SETTINGS FILE. USE THE LAUNCHER".to_owned();
            return;
        };
        match std::fs::remove_file(path) {
            Ok(()) => {
                tracing::info!(path = %path.display(), "settings menu: reset");
                self.note = "RESET. PLAY DEFAULTS AT THE NEXT START".to_owned();
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.note = "RESET. PLAY DEFAULTS AT THE NEXT START".to_owned();
            }
            Err(e) => {
                tracing::warn!(error = %e, path = %path.display(), "settings menu: not reset");
                self.note = "COULD NOT REMOVE THE SETTINGS FILE".to_owned();
            }
        }
    }

    /// Asks for a photo of the next frame (the menu is drawn after the copy, so it is not in it).
    fn photo(&mut self) {
        self.note = match crate::photo::request() {
            Ok(stem) => format!("PHOTO ASKED: {stem}").to_ascii_uppercase(),
            Err(why) => why.to_ascii_uppercase(),
        };
        self.changed = true;
    }

    /// A frame was presented: the keys pressed since the last one.
    pub(super) fn frame(&mut self) {
        let pressed = std::mem::take(&mut *keys().lock().unwrap_or_else(|e| e.into_inner()));
        if pressed.is_empty() {
            return;
        }
        let total = TOTAL;
        for vk in pressed {
            let open = Self::open();
            // waiting for a key: only the keys the capture saw count, and F1
            if let Some(j) = self.capturing {
                if vk & CAPTURED != 0 {
                    self.captured(j, (vk & 0xFF) as u8);
                    self.changed = true;
                    continue;
                }
                if vk != VK_F1 {
                    continue;
                }
                self.stop_capture();
            }
            // (one seen by a capture that has just ended)
            if vk & CAPTURED != 0 {
                continue;
            }
            if vk == VK_F1 || (open && vk == VK_ESCAPE) {
                if open {
                    self.note_framegen();
                }
                crate::SETTINGS_MENU_OPEN.store(!open && vk == VK_F1, Ordering::Relaxed);
                self.note.clear();
                self.changed = true;
                continue;
            }
            // F12 takes a photo, with the menu open or closed (saved by the photo thread, `photo.rs`).
            if vk == VK_F12 {
                self.photo();
                continue;
            }
            if !open {
                continue;
            }
            // Only an Enter right after the first one starts a preload.
            let confirmed = self.note == CONFIRM_PRELOAD;
            if confirmed {
                self.note.clear();
            }
            match vk {
                VK_UP => self.at = (self.at + total - 1) % total,
                VK_DOWN => self.at = (self.at + 1) % total,
                // the first line of the next section (or of the one before, from the middle of one)
                VK_NEXT => self.at = SECTIONS.iter().copied().find(|&s| s > self.at).unwrap_or(0),
                VK_PRIOR => self.at = SECTIONS.iter().rev().copied().find(|&s| s < self.at).unwrap_or(SECTIONS[2]),
                VK_LEFT if self.at < ITEMS.len() => self.change(self.at, -1),
                VK_RIGHT if self.at < ITEMS.len() => self.change(self.at, 1),
                VK_RETURN if self.at < ITEMS.len() => self.change(self.at, 1),
                VK_LEFT | VK_RIGHT if bind_at(self.at).is_some() => self.bind(self.at - ITEMS.len(), None),
                VK_RETURN if bind_at(self.at).is_some() => {
                    self.capturing = bind_at(self.at);
                    CAPTURE.store(true, Ordering::Relaxed);
                    self.note = "PRESS THE NEW KEY. ESC KEEPS THE OLD ONE".to_owned();
                }
                VK_RETURN => match self.at - ITEMS.len() - BINDS.len() {
                    0 => {
                        if self.save() {
                            self.restart(false);
                        }
                    }
                    1 => {
                        self.save();
                    }
                    PRELOAD if !confirmed => self.note = CONFIRM_PRELOAD.to_owned(),
                    PRELOAD => {
                        if self.save() {
                            self.restart(true);
                        }
                    }
                    3 => self.reset(),
                    4 => {
                        keybinds::reset_all();
                        self.note = if keybinds::save() { "ALL KEYS BACK TO DEFAULT".to_owned() } else { "COULD NOT SAVE THE CONTROLS FILE".to_owned() };
                    }
                    5 => self.photo(),
                    _ => {
                        self.note_framegen();
                        crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed);
                    }
                },
                _ => {}
            }
            self.changed = true;
        }
    }

    /// Records the copy of the box onto `back` (in the copy-destination state).
    pub(super) fn draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, (width, height): (u32, u32), format: DXGI_FORMAT) {
        // Closed: the frame-rate line in a top corner, if it is wanted and there is a rate.
        let open = Self::open();
        if !open && fps_line_as().load(Ordering::Relaxed) == CLEAR {
            let Some(line) = clear_line() else { return };
            #[cfg(feature = "diagnostics")]
            let _ours = crate::replay::record::unrecorded();
            if self.clear.as_ref().is_none_or(|c| c.as_ref().is_some_and(|c| !c.fits(format))) {
                std::mem::forget(self.clear.take());
                self.clear = Some(super::fps::FpsLine::new(host, format).ok());
            }
            if let Some(Some(clear)) = &self.clear {
                clear.draw(host, list, back, (width, height), &line);
            }
            return;
        }
        if self.failed {
            return;
        }
        let line = if open { None } else { fps_line() };
        if !open && line.is_none() {
            return;
        }
        // Our own copies are not part of a recorded frame (the recorder is in diagnostics builds).
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = (height / 540).max(1);
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.scale) != (format, scale)) {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, format, scale);
            self.failed = self.buffers.is_none();
            self.changed = true;
        }
        if self.painted != line {
            self.painted = line.clone();
            self.changed = true;
        }
        // (the corner line may hold a second line, split at its newline)
        let lines = if self.changed {
            Some(line.as_ref().map_or_else(|| self.lines(), |l| l.split('\n').map(String::from).collect()))
        } else {
            None
        };
        let Some(buffers) = &mut self.buffers else { return };
        if let Some(lines) = lines {
            self.changed = false;
            buffers.write(&lines);
        }
        // The whole box in the middle, or of it the first line's part in the corner.
        let (w, h) = match &line {
            Some(l) => {
                // as wide as its longest line, as tall as its lines
                let widest = l.split('\n').map(str::len).max().unwrap_or(0) as u32;
                let rows = l.split('\n').count() as u32;
                ((widest * CELL.0 + 2 * RIM) * scale, (rows * CELL.1 + 2 * RIM) * scale)
            }
            None => size(scale),
        };
        let (w, h) = (w.min(width), h.min(height));
        let (x, y) = if line.is_some() { (0, 0) } else { ((width - w) / 2, (height - h) / 2) };
        let list = &list.list;
        // SAFETY: an open list and live resources; the box lies within both.
        unsafe {
            if std::mem::take(&mut buffers.fresh) {
                if std::mem::replace(&mut buffers.used, true) {
                    list.ResourceBarrier(&[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
                }
                list.CopyResource(&buffers.card, &buffers.uploads[buffers.turn].0);
                list.ResourceBarrier(&[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffers.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: size(scale).0, Height: size(scale).1, Depth: 1, RowPitch: buffers.pitch },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let part = D3D12_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
            list.CopyTextureRegion(&to, x, y, 0, &from, Some(&part));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keybinds::control as bind;

    #[test]
    fn every_line_fits_and_every_character_has_a_picture() {
        let mut menu = Menu { values: vec![String::new(); ITEMS.len()], started: Vec::new(), at: 0, note: String::new(), changed: false, painted: None, buffers: None, clear: None, failed: false, capturing: None, fg_picked: false };
        menu.started = menu.values.clone();
        for at in 0..TOTAL {
            menu.at = at;
            // a key's line both as it is and while it waits for a key
            menu.capturing = bind_at(at);
            for line in menu.lines() {
                assert!(line.len() <= COLUMNS as usize, "{line}");
                for c in line.bytes() {
                    assert_ne!(glyph(c.to_ascii_uppercase()), glyph(b'#'), "{line}: {}", c as char);
                }
            }
        }
    }

    #[test]
    fn only_the_preload_and_the_pacer_are_explained_each_while_picked() {
        let mut menu = Menu { values: vec![String::new(); ITEMS.len()], started: Vec::new(), at: 0, note: String::new(), changed: false, painted: None, buffers: None, clear: None, failed: false, capturing: None, fg_picked: false };
        menu.started = menu.values.clone();
        for at in 0..TOTAL {
            menu.at = at;
            let lines = menu.lines();
            assert_eq!(lines.len(), LINES as usize);
            let about = &lines[lines.len() - 4..lines.len() - 1];
            if at == ITEMS.len() + BINDS.len() + PRELOAD {
                assert_eq!(about, ABOUT_PRELOAD);
            } else if ITEMS.get(at).is_some_and(|item| item.var == "VICTORY_FRAME_PACER") {
                assert_eq!(about, ABOUT_PACER);
            } else {
                assert!(about.iter().all(String::is_empty), "{about:?}");
            }
        }
        assert_eq!(ACTIONS[PRELOAD], "PRELOAD SHADERS (RESTARTS THE GAME)");
        assert!(CONFIRM_PRELOAD.len() <= COLUMNS as usize);
        assert!(ABOUT_PRELOAD.iter().chain(&ABOUT_PACER).all(|l| l.len() <= COLUMNS as usize));
        // Every character of what is said of the pacer has a picture.
        assert!(ABOUT_PACER.iter().flat_map(|l| l.bytes()).all(|c| c == b'#' || glyph(c) != glyph(b'#')));
    }

    #[test]
    fn loading_lines_have_a_picture_for_every_character() {
        // constructed numbers, all four lines shown
        let text = crate::loading::render([1234, 5, 6, 7]);
        for c in text.bytes().filter(|&c| c != b'\n') {
            assert_ne!(glyph(c.to_ascii_uppercase()), glyph(b'#'), "{}", c as char);
        }
        let longest = text.split('\n').map(|l| l.chars().count()).max().unwrap_or(0);
        assert!(longest <= COLUMNS as usize, "{text}");
    }

    #[test]
    fn generated_frames_require_complete_sdk_counts() {
        assert_eq!(generated_delta((100, 95, 170), (160, 155, 260)), Some(30));
        assert_eq!(generated_delta((100, 95, 170), (160, 154, 260)), None);
        assert_eq!(generated_delta((100, 95, 170), (160, 155, 230)), Some(0));
        assert_eq!(generated_delta((100, 95, 170), (100, 95, 170)), None);
        assert_eq!(generated_delta((100, 95, 170), (160, 155, 229)), None);
        assert_eq!(generated_delta((100, 95, 170), (2, 2, 3)), None);
    }

    #[test]
    fn values_cycle_both_ways() {
        let mut menu = Menu { values: ITEMS.iter().map(|i| i.values[0].0.to_owned()).collect(), started: Vec::new(), at: 0, note: String::new(), changed: false, painted: None, buffers: None, clear: None, failed: false, capturing: None, fg_picked: false };
        menu.started = menu.values.clone();
        let n = ITEMS[0].values.len();
        for _ in 0..n {
            menu.change(0, 1);
        }
        assert_eq!(menu.values[0], ITEMS[0].values[0].0);
        menu.change(0, -1);
        assert_eq!(menu.values[0], ITEMS[0].values[n - 1].0);
    }

    #[test]
    fn every_key_name_and_note_has_a_picture() {
        let mut menu = Menu { values: vec![String::new(); ITEMS.len()], started: Vec::new(), at: 0, note: String::new(), changed: false, painted: None, buffers: None, clear: None, failed: false, capturing: None, fg_picked: false };
        menu.started = menu.values.clone();
        // each usable key on the longest label, and the note it leaves
        for vk in (0..=0xFF_u8).filter(|&vk| keybinds::usable(vk)) {
            keybinds::set(bind::RIGHT_STICK_RIGHT, vk);
            menu.at = ITEMS.len() + bind::RIGHT_STICK_RIGHT;
            menu.note = format!("{} IS ALSO {}", keybinds::name(vk), "RIGHT STICK RIGHT");
            for line in menu.lines() {
                assert!(line.len() <= COLUMNS as usize, "{line}");
                for c in line.bytes() {
                    assert_ne!(glyph(c.to_ascii_uppercase()), glyph(b'#'), "{line}: {}", c as char);
                }
            }
        }
    }

    #[test]
    fn the_sections_are_where_page_down_jumps() {
        assert_eq!(SECTIONS, [0, ITEMS.len(), ITEMS.len() + BINDS.len()]);
        assert!(bind_at(SECTIONS[1]) == Some(0) && bind_at(SECTIONS[2]).is_none());
        // every control the menu shows is one the controls file keeps
        for var in ["VICTORY_PROMPTS", "VICTORY_MOUSE", "VICTORY_MOUSE_SENS", "VICTORY_MOUSE_INVERT_Y"] {
            let item = ITEMS.iter().find(|i| i.var == var).unwrap_or_else(|| panic!("{var}"));
            assert!(is_control(var));
            let kept = keybinds::SETTINGS.iter().find(|s| s.0 == var).unwrap().1;
            assert!(item.values.iter().all(|(v, _)| kept.contains(v)), "{var}");
        }
    }

    #[test]
    fn reset_and_save_report_honest_status_and_fit_glyph_columns() {
        let mut menu = Menu {
            values: ITEMS.iter().map(|i| i.values[0].0.to_owned()).collect(),
            started: Vec::new(),
            at: 0,
            note: String::new(),
            changed: false,
            painted: None,
            buffers: None,
            clear: None,
            failed: false,
            capturing: None,
            fg_picked: false,
        };
        menu.started = menu.values.clone();
        let assert_note_fits = |note: &str| {
            assert!(note.len() <= COLUMNS as usize, "{note}");
            for c in note.bytes() {
                assert_ne!(glyph(c.to_ascii_uppercase()), glyph(b'#'), "{note}: {}", c as char);
            }
        };

        // Unset VICTORY_MENU_FILE must not claim a reset succeeded.
        menu.reset_at(None);
        assert_eq!(menu.note, "NOT RESET: NO SETTINGS FILE. USE THE LAUNCHER");
        assert_note_fits(&menu.note);

        let dir = std::env::temp_dir().join(format!("victory-menu-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nested = dir.join("nested").join("victory-settings.txt");

        // Saving creates parent folders, writes the changed value, and clears the dirty marker.
        let dlss_idx = ITEMS.iter().position(|i| i.var == "VICTORY_MENU_DLSS").unwrap();
        menu.values[dlss_idx] = "performance".to_owned();
        assert!(menu.save_to(Some(&nested)));
        assert_eq!(menu.started[dlss_idx], "performance");
        assert_note_fits(&menu.note);
        let written = std::fs::read_to_string(&nested).unwrap();
        assert!(written.contains("VICTORY_MENU_DLSS=performance"), "{written}");

        // Reset deletes an existing file and confirms success.
        menu.reset_at(Some(&nested));
        assert!(!nested.exists());
        assert_eq!(menu.note, "RESET. PLAY DEFAULTS AT THE NEXT START");
        assert_note_fits(&menu.note);

        // Reset on an already-absent file still succeeds.
        menu.reset_at(Some(&nested));
        assert_eq!(menu.note, "RESET. PLAY DEFAULTS AT THE NEXT START");

        // Reset on a directory fails honestly instead of confirming success.
        let blocker = dir.join("not-a-file");
        std::fs::create_dir_all(&blocker).unwrap();
        menu.reset_at(Some(&blocker));
        assert_eq!(menu.note, "COULD NOT REMOVE THE SETTINGS FILE");
        assert_note_fits(&menu.note);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
