use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

#[path = "native_1440p.rs"]
mod native_1440p;

#[cfg(any(windows, test))]
const SKIP_CPU_CHECK_ENV: &str = "VICTORY_SKIP_CPU_CHECK";

#[cfg(any(windows, test))]
fn skip_cpu_check(value: Option<&str>) -> bool {
    value == Some("1")
}

#[cfg(any(windows, test))]
fn check_cpu_features_with(has_avx2: bool, skip_env: Option<&str>) -> Result<()> {
    if has_avx2 || skip_cpu_check(skip_env) {
        return Ok(());
    }
    anyhow::bail!(
        "this CPU does not support AVX2, which Xbox Series titles require; \
         set {SKIP_CPU_CHECK_ENV}=1 to bypass this check (for example under CPU emulation such as Intel SDE)"
    );
}

/// The title loads the controller-icon movie once, so this choice is made
/// before its first thread runs. The draw-time fallback remains for other modes.
fn playstation_movie_at_start(choice: Option<&str>, sony_connected: bool) -> bool {
    match choice.unwrap_or("auto").trim().to_ascii_lowercase().as_str() {
        "ps" | "playstation" => true,
        "auto" => sony_connected,
        _ => false,
    }
}

/// A bare filename has an empty parent, not a usable directory path.
#[cfg(any(windows, test))]
fn title_directory(exe: &Path) -> &Path {
    exe.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[cfg(test)]
mod title_directory_tests {
    use super::title_directory;
    use std::path::Path;

    #[test]
    fn bare_executable_resolves_for_canonical_title_dll_loading() {
        let dir = title_directory(Path::new("game.exe"));
        assert_eq!(dir, Path::new("."));
        assert_eq!(std::fs::canonicalize(dir).unwrap(), std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap());
    }

    #[test]
    fn explicit_parent_is_preserved() {
        let exe = Path::new("sub").join("game.exe");
        assert_eq!(title_directory(&exe), Path::new("sub"));
        let exe = std::env::temp_dir().join("game.exe");
        assert_eq!(title_directory(&exe), std::env::temp_dir());
    }
}

/// Pre-flight check before executing title code: Xbox Series binaries are
/// compiled for Zen 2 and require AVX2.
#[cfg(windows)]
fn check_cpu_features() -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let has_avx2 = true;
    let skip = std::env::var(SKIP_CPU_CHECK_ENV).ok();
    check_cpu_features_with(has_avx2, skip.as_deref())
}

#[cfg(windows)]
pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
) -> Result<()> {
    use std::sync::Arc;
    use victory_hle::{HleResolver, HostPolicy};
    use victory_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    if execute {
        check_cpu_features()?;
    }
    // A title that relaunched itself: the old process must be gone first.
    victory_hle::modules::lifecycle::wait_for_previous();
    let cfg = victory_core::Config::load()?;
    // DLSS and frame generation (`VICTORY_DLSS`, `VICTORY_FRAMEGEN`): Streamline
    // is loaded before anything of the title or the host GPU, and fails soft;
    // only if it offers one of them does the title render through its
    // FidelityFX path, which DLSS takes over (`native_1440p::prepare_upscaler`).
    let asked = victory_hle::streamline::Asked::from_env().map_err(anyhow::Error::msg)?;
    let xess = std::env::var_os("VICTORY_XESS_FG").is_some_and(|v| v == "1");
    let xess_sr = victory_gpu::xess::sr::asked();
    let ngx = std::env::var_os("VICTORY_DLSS").is_some_and(|v| v == "ngx");
    if xess || xess_sr {
        // XeSS owns the DXGI swap chain and uses XeLL. Streamline's manual
        // hooks need their own Present, even for SR, so use native NGX SR.
        anyhow::ensure!(!xess_sr || !ngx, "Select exactly one SR backend: XeSS SR or DLSS NGX");
        anyhow::ensure!(!xess || xess_sr || (ngx && victory_gpu::dlss::built_in()), "XeSS-FG needs XeSS SR or a build with native DLSS NGX (VICTORY_DLSS=ngx)");
        anyhow::ensure!(
            !asked.any() && !asked.present_hook && asked.reflex.is_none() && !asked.rr
                && std::env::var_os("VICTORY_FRAME_GEN").is_none_or(|v| v != "1"),
            "XeSS-FG cannot share presentation or latency reduction with Streamline, DLSS-FG or Reflex"
        );
        if xess_sr {
            println!("upscaling      Intel XeSS SR requested");
        }
        if xess {
            println!("frame generation Intel XeSS-FG and XeLL requested (validated when the swap chain is made)");
        }
    }
    // Native Frame Warp qualification must not let Streamline initialize.
    // Actual native startup is deferred until all environment settings have
    // been established below, before the first SR query.
    let warp_requested = std::env::var_os("VICTORY_FRAME_WARP_RUNTIME_DIR").is_some();
    let native_reflex_requested = victory_gpu::native_reflex::requested();
    anyhow::ensure!(!native_reflex_requested || warp_requested,
        "native Reflex currently requires the Frame Warp qualification path");
    if warp_requested {
        anyhow::ensure!(ngx, "Frame Warp qualification requires VICTORY_DLSS=ngx");
        anyhow::ensure!(console.series_x(), "Frame Warp qualification requires the Series X render path");
        anyhow::ensure!(!asked.any() && !asked.present_hook && asked.reflex.is_none() && !asked.rr && !xess && !xess_sr,
            "Frame Warp qualification cannot share Streamline, Reflex or XeSS ownership");
    }
    let available = if warp_requested { Default::default() } else { victory_hle::streamline::init(&asked) };
    // `VICTORY_FSR_PATH=1`: the title's FidelityFX path at VICTORY_DLSS_MODE's
    // scale with its own FidelityFX upscaling (no Streamline): DLSS's
    // comparison, and on Series X what that path alone looks like.
    let fsr_path = std::env::var_os("VICTORY_FSR_PATH").is_some_and(|v| v == "1");
    let upscaler = (available.dlss || available.framegen || fsr_path || xess || xess_sr || warp_requested).then_some(asked.mode);
    if fsr_path && !asked.any() {
        println!("upscaling      the title's own FidelityFX at the {} scale (VICTORY_FSR_PATH=1)", asked.mode.name());
    }
    if asked.any() {
        println!(
            "upscaling      DLSS {}, frame generation {}{}",
            if available.dlss { "on" } else if asked.dlss { "asked, not available" } else { "off" },
            if available.framegen { "on" } else if asked.framegen { "asked, not available" } else { "off" },
            upscaler.map(|m| format!(", scene at the {} scale ({})", m.name(), m.scale())).unwrap_or_default()
        );
    }
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let mut prepared = victory_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    let prompts_build_known = prepared.is_known_build();
    // The tree names no build (`victory_game::KNOWN_BUILDS` is empty): a build is known by the title folder, whose
    // facts (`image.build`) are of one hash. "unknown" for every player was only this line, not a failed check.
    match victory_game::identify(&hash) {
        Some(build) => println!("build          {} ({hash})", build.label),
        None if prepared.is_known_build() => println!("build          the one the title facts describe ({hash})"),
        None if victory_core::title::text("image.build").is_some() => println!(
            "build          not the one the title facts describe ({hash}): its places and patches stay off"
        ),
        None => println!("build          {hash} (the title facts name no build: nothing is known of it)"),
    }

    // A 1440p output instead of the Series X's 4K one (`native_1440p`): the
    // patched image goes to a folder of its own, beside the stock one.
    let render_1080p = std::env::var("VICTORY_RENDER_1080P").as_deref() == Ok("1");
    // `VICTORY_DISPLAY_WIDE=WxH` is read once, here. A bad value is an error
    // for every run that sets it, not only the 1440p ones.
    let asked_wide = native_1440p::wide_asked()?;
    // a wide output is a 1440p-class output (same patch, same Series X
    // image), so asking for it is asking for the path; before this, `-Res 4k`
    // or a missing VICTORY_NATIVE_1440P left VICTORY_DISPLAY_WIDE silently
    // ignored.
    let native_1440p = render_1080p
        || asked_wide.is_some()
        || std::env::var("VICTORY_NATIVE_1440P").as_deref() == Ok("1");
    // `VICTORY_DLSS=ngx`: the title is made to upscale with FSR, whose calls DLSS
    // serves straight through NGX, at the mode's render size; its changed image
    // has a folder of its own. (`VICTORY_DLSS=1` is the Streamline path above.)
    // For XeSS on Series X use the same verified output and scene patches
    // as Streamline SR, instead of the older Series S NGX-only image patch.
    let legacy_ngx_image = ngx && !warp_requested && !(xess && console.series_x());
    anyhow::ensure!(
        !legacy_ngx_image || !std::env::var("VICTORY_DISPLAY_WIDE").is_ok_and(|s| s.trim().eq_ignore_ascii_case("host")),
        "monitor-native output needs the Series X output patch, not the legacy NGX image"
    );
    let images = if let Some(mode) = legacy_ngx_image.then(crate::upscale::Mode::from_env).transpose()?.flatten() {
        crate::upscale::prepare(&mut prepared, mode)?;
        cfg.cache_subdir(&format!("images/dlss-{}", mode.name()))?
    } else if native_1440p {
        anyhow::ensure!(console.series_x(), "1440p output needs the Series X profile");
        if upscaler.is_some() && render_1080p {
            println!("display        VICTORY_RENDER_1080P is left out: VICTORY_DLSS_MODE sets the scene's size");
        }
        // `VICTORY_DISPLAY_WIDE=5120x1440`: the output patched to that size
        // in place of 2560x1440 (`native_1440p::wide_asked`); a patched image
        // of another size goes to a folder of its own (`wide`, empty at 16:9).
        let (out_w, out_h) = asked_wide.unwrap_or((native_1440p::WIDTH, native_1440p::HEIGHT));
        let is_wide = (out_w, out_h) != (native_1440p::WIDTH, native_1440p::HEIGHT);
        let wide = if is_wide { format!("-{out_w}x{out_h}") } else { String::new() };
        if is_wide && render_1080p {
            println!("display        VICTORY_RENDER_1080P is left out: VICTORY_DISPLAY_WIDE's scene is the output's size");
        }
        let (w, h) = native_1440p::prepare_sized(&mut prepared, (out_w, out_h), render_1080p && upscaler.is_none() && !is_wide)?;
        // SAFETY: nothing else runs yet; the title and the display mode list
        // read these later.
        unsafe {
            std::env::set_var("VICTORY_DISPLAY_MODE", format!("{out_w}x{out_h}"));
            std::env::set_var("VICTORY_NATIVE_1440P", "1");
            if asked_wide.is_some() {
                // Resolve "host" to the exact output for window and UI aspect calculations.
                std::env::set_var("VICTORY_DISPLAY_WIDE", format!("{out_w}x{out_h}"));
            }
            // the interface is a 16:9 canvas; stretched over 32:9 it is
            // unreadable, so the wide path keeps it at 16:9 in the middle
            // (`crate::compose::ui_band`, used by draw.rs).
            // `VICTORY_UI_LETTERBOX=0` (the F1 menu's STRETCHED) leaves it
            // full width.
            if is_wide && std::env::var_os("VICTORY_UI_LETTERBOX").is_none() {
                std::env::set_var("VICTORY_UI_LETTERBOX", "16x9");
            }
        }
        if is_wide {
            match std::env::var("VICTORY_UI_LETTERBOX").as_deref() {
                Ok("0") => println!("display        interface stretched over the whole width (VICTORY_UI_LETTERBOX=0)"),
                Ok(ratio) => println!("display        interface kept at {ratio} in the middle (VICTORY_UI_LETTERBOX)"),
                Err(_) => {}
            }
        }
        match upscaler.map(|mode| (mode, native_1440p::prepare_upscaler(&mut prepared, mode))) {
            Some((mode, Ok(()))) => {
                let [rw, rh] = mode.render_size([out_w, out_h]);
                println!(
                    "display        {out_w}x{out_h} SDR, scene {rw}x{rh} through the title's FidelityFX path ({})",
                    mode.name()
                );
                cfg.cache_subdir(&format!("images/native-1440p{wide}-upscaler-{}-sdr", mode.name()))?
            }
            other => {
                if let Some((_, Err(e))) = other {
                    if xess || xess_sr || warp_requested {
                        return Err(e.context("The selected native SDK requires the title's FidelityFX render path"));
                    }
                    println!("upscaling      the title's FidelityFX path was not patched in: {e:#}");
                }
                println!("display        {out_w}x{out_h} SDR, scene {w}x{h}");
                cfg.cache_subdir(&if render_1080p && !is_wide {
                    "images/1080p-to-1440p-sdr".to_owned()
                } else {
                    format!("images/native-1440p{wide}-sdr")
                })?
            }
        }
    } else if let Some(mode) = upscaler {
        match native_1440p::prepare_upscaler(&mut prepared, mode) {
            Ok(()) => {
                println!("display        the title's output, scene at {} of it through its FidelityFX path ({})", mode.scale(), mode.name());
                cfg.cache_subdir(&format!("images/upscaler-{}", mode.name()))?
            }
            Err(e) => {
                if xess || xess_sr || warp_requested {
                    return Err(e.context("The selected native SDK requires the title's FidelityFX render path"));
                }
                println!("upscaling      the title's FidelityFX path was not patched in: {e:#}");
                cfg.cache_subdir("images")?
            }
        }
    } else {
        cfg.cache_subdir("images")?
    };
    victory_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    // DirectStorage's decoded results, beside the translations (`VICTORY_DSTORAGE_CACHE=1`, off).
    victory_hle::modules::dstorage::use_cache(cfg.cache_subdir("dstorage")?);
    // Before the card's heap: its table ring is sized by the console. (Series X also reserves its upload space here,
    // above 4 GiB; the title's image is not mapped at its preferred base there in any case: it is relocated.)
    victory_hle::console::set(match console {
        Console::SeriesX | Console::Ps5Pro => victory_hle::console::Console::SeriesX,
        Console::SeriesS => victory_hle::console::Console::SeriesS,
    });
    // `VICTORY_NATIVE_R2`: the card's heap now, not in the title's first allocation.
    victory_hle::modules::xmem::prepare_card_memory();
    let image = victory_loader::load(&prepared, &images)?;
    // Crash reports name the program as the title ships it, not as our copy.
    victory_loader::name_image(image.base(), &exe.file_name().unwrap_or_default().to_string_lossy());
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: run 65's memory map).
    let image_name = prepared.file_name();
    // Kept for the hooks below.
    #[cfg(windows)]
    let original_hash = prepared.original_hash;
    drop(prepared);
    drop(original);
    victory_hle::runtime::set_main_image(image.base());
    victory_hle::title_at(image.base(), image.info().size_of_image as usize);
    victory_hle::runtime::set_image_path(image.base(), exe);
    // `VICTORY_SUBRENDER_WORKERS` (off): more recording threads. Before every other patch of the
    // image: it aims the title's instructions at moved arrays, and a detour's copy of some would not follow.
    #[cfg(windows)]
    {
        crate::subrender::recording_threads(&original_hash.to_hex(), image.base());
        // `VICTORY_RECORD_POOL` (on, `0` off): room in the pool of draw records and an end that does not crash.
        crate::record_room::install(image.base(), image.info().size_of_image as usize, &original_hash);
        // How full the title's other fixed pools get, said in the log as they grow.
        // SAFETY: the image is mapped and no title code runs yet.
        unsafe { victory_loader::title_pools::install(image.base()) };
        // `VICTORY_JOB_CONTEXTS` (4 times; `1`: the title's): the one of them seen full is made larger.
        // SAFETY: as above.
        unsafe { victory_loader::title_pools::enlarge_job_contexts(image.base(), image.info().size_of_image as usize, &original_hash) };
    }
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let title_dir = title_directory(exe);
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = victory_hle::runtime::Title::from_manifest(&manifest);
    // The window: the title's own icon, and its name after ours (`VICTORY_CAPTION`: another text).
    victory_hle::modules::lifecycle::set_icons(&manifest, title_dir);
    if std::env::var_os("VICTORY_CAPTION").is_none() {
        let name = victory_hle::modules::lifecycle::manifest_attribute(&manifest, "DefaultDisplayName").filter(|n| !n.starts_with("ms-resource"));
        // SAFETY: nothing else runs yet; the window's caption reads this later.
        unsafe { std::env::set_var("VICTORY_CAPTION", name.map_or_else(|| "Butuca's Build".to_owned(), |n| format!("Butuca's Build | {n}"))) };
    }
    // All launch environment settings have now been established. The SR
    // SDK may start its own threads, so never mutate env after this point.
    if native_reflex_requested {
        anyhow::ensure!(execute, "native Reflex qualification requires an executing run");
        anyhow::ensure!(victory_gpu::native_reflex::startup_from_env().map_err(anyhow::Error::msg)?,
            "native Reflex driver initialization was not admitted");
        println!("reflex         native NVAPI admitted; sleep is enabled only by certified input, full frame markers not qualified");
    }
    if warp_requested {
        anyhow::ensure!(execute, "Frame Warp qualification requires an executing run");
        anyhow::ensure!(victory_gpu::dlss::latewarp_startup_from_env().map_err(anyhow::Error::msg)?,
            "native Frame Warp runtime was not admitted");
        victory_gpu::dlss::available().map_err(anyhow::Error::msg)?;
        println!("frame warp     native runtime admitted; qualification only, ordinary presentation until exact camera, resource and UI provenance is established");
    }
    if xess_sr {
        victory_gpu::xess::sr::available().map_err(anyhow::Error::msg)?;
        let output = if native_1440p {
            let (w, h) = asked_wide.unwrap_or((native_1440p::WIDTH, native_1440p::HEIGHT));
            [w, h]
        } else if console.series_x() {
            [3840, 2160]
        } else {
            [1920, 1080]
        };
        victory_gpu::xess::sr::validate_size(asked.mode.render_size(output), output).map_err(anyhow::Error::msg)?;
        println!("upscaling      XeSS SR device and render-size preflight passed");
    }
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    victory_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    victory_hle::modules::files::mount_at('T', &temp);
    victory_hle::runtime::set_title(victory_hle::runtime::Title { storage, ..title });
    if console == Console::Ps5Pro {
        crate::ps5_pro::apply();
    }
    println!("console        {}", victory_hle::console::current().name());
    for (line, warning) in victory_hle::pagefile::report() {
        println!("{}{line}", if warning { "WARNING        " } else { "memory         " });
    }
    let dlls = victory_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        victory_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }
    let imported: Vec<&str> = image
        .info()
        .imports
        .iter()
        .map(|m| m.dll.as_str())
        .collect();
    let mapped: Vec<&str> = dlls.iter().map(|(name, _)| name.as_str()).collect();
    let absent = absent_title_dlls(&imported, &mapped, &wanted);
    if !absent.is_empty() {
        let message = format!(
            "{} not in {}, and neither the host nor VIctory provides {}: the package is \
             incomplete; copy every file of the package next to the executable",
            absent.join(", "),
            title_dir.display(),
            if absent.len() == 1 { "it" } else { "them" },
        );
        println!("missing dlls   {message}");
        // None of their imports can be bound, so the title stops at its first
        // call into one (the title, during
        // System Init, #930) with nothing saying why. Stubs only if asked for.
        if execute && matches!(unimplemented, Unimplemented::Trap) {
            anyhow::bail!(
                "the title's own DLLs are missing: {message} (`--unimplemented zero` runs it anyway)"
            );
        }
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    // The title's Bink exports go through the movie skipper when
    // VICTORY_SKIP_BINK asks for it (bound as before otherwise); beneath
    // the FidelityFX interposer, which only looks at its own DLL.
    let with_dlls = victory_hle::modules::bink::SkipMovies { inner: &with_dlls };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    // The title's FidelityFX calls go through ours when DLSS or frame
    // generation is on (bound as before otherwise).
    let interposed = victory_hle::modules::fidelityfx::Interpose { inner: &with_dlls };
    // The title's calls of its ray-tracing structure builder go through ours
    // with `VICTORY_RT_NATIVE=1` (bound as before otherwise), and go to the
    // host ray tracing with `VICTORY_RT_HOST=1`, when everything is there.
    #[cfg(windows)]
    if execute && victory_gpu::bvh::on() {
        let size = image.info().size_of_image as usize;
        if !victory_gpu::bvh::supported() {
            println!("host ray tracing (VICTORY_RT_HOST): installed 0 hooks, the device has no ray tracing of tier 1.1");
        } else if !victory_hle::modules::bvh_builder::host_imports_there(&interposed) {
            println!("host ray tracing (VICTORY_RT_HOST): installed 0 hooks, the title's DLL lacks one of the four calls");
        // SAFETY: the image is mapped, nothing of it has run, and each hook has the signature of
        // what it stands for.
        } else if unsafe { rt_host_memory(image.base(), size, &original_hash) } {
            victory_hle::modules::bvh_builder::host_replace();
            victory_gpu::bvh::substitute();
        } else {
            println!("host ray tracing (VICTORY_RT_HOST): installed 0 hooks, no facts of this build under rt_host.*");
        }
    }
    let interposed = victory_hle::modules::bvh_builder::Interpose { inner: &interposed };
    show(&exe_name, image.bind_imports(&interposed, policy)?);
    victory_hle::modules::bvh_builder::host_bound();
    if execute {
        // The complete PlayStation prompt set is drawn into the title's own
        // Scaleform icon movie. Its two hook addresses are per-build facts
        // outside Git; a wrong build or missing fact leaves the movie intact.
        let choice = victory_gpu::keybinds::setting("VICTORY_PROMPTS");
        let auto = choice.as_deref().is_none_or(|s| s.trim().eq_ignore_ascii_case("auto"));
        let found = auto && victory_hle::modules::gameinput::playstation_pad_present();
        if playstation_movie_at_start(choice.as_deref(), found) {
            let facts = (
                victory_core::title::number("prompts.movie_address_builder_rva")
                    .and_then(|r| u32::try_from(r).ok()),
                victory_core::title::number("prompts.string_assign_rva")
                    .and_then(|r| u32::try_from(r).ok()),
            );
            match (prompts_build_known, facts) {
                (true, (Some(pointer), Some(assign))) => {
                    let offsets = victory_game::prompts::HookOffsets {
                        movie_address_builder: victory_game::prompts::PointerOffset(pointer),
                        string_assign: victory_game::prompts::CodeOffset(assign),
                    };
                    // SAFETY: the offsets belong to this verified build and
                    // its imports are bound; no title thread has run yet.
                    match unsafe { victory_game::prompts::hook::install(
                        &image,
                        offsets,
                        victory_game::prompts::Style::PlayStation,
                        victory_gpu::set_prompt_movie_installed,
                    ) } {
                        Ok(()) => {
                            println!("prompts        complete PlayStation movie hook installed (restart to change icon mode)");
                        }
                        Err(error) => println!("prompts        PlayStation movie hook refused: {error}; draw-time prompts remain"),
                    }
                }
                _ => println!("prompts        PlayStation movie hook needs matching image.build and prompts.* title facts; draw-time prompts remain"),
            }
        }
    }
    if execute {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped, and nothing of it has run yet.
        unsafe { victory_loader::write_sites::apply_asked(&image_name, image.base(), size) };
    }
    // `VICTORY_SLOT_DEFER`, `VICTORY_RAIN_RANGE`, `VICTORY_PHASE_WAIT` (each off unless 1, read here once):
    // hooks of title orderings (`victory_gpu::title_races`).
    #[cfg(windows)]
    if execute {
        title_race_hooks(&image, &original_hash);
        // SAFETY: the image stays mapped, and nothing of it has run yet.
        unsafe { victory_loader::node_lock::install(image.base(), image.info().size_of_image as usize, &original_hash) };
        sunlight_hooks(&image, &original_hash);
        heap_feed_hooks(&image, &original_hash);
        job_time_hook(&image, &original_hash);
        let pager = stream_hooks(&image, &original_hash)?;
        // SAFETY: all ownership entries are still quiescent. Check the
        // observer before pieces replaces any of its overlapping entries.
        let ownership = unsafe { victory_loader::ownership_observer::prepare(image.base(), image.info().size_of_image as usize, &original_hash) };
        let pieces = crate::pieces::install(&image, &original_hash, pager)?;
        if let Some(ownership) = ownership {
            // SAFETY: same quiescent image, pieces reports its actual result.
            unsafe { victory_loader::ownership_observer::finish(ownership, pieces) };
        }
        // `VICTORY_COPYBACK`, `VICTORY_VIDEO_PLANES`, `VICTORY_CAPACITIES` (each off unless 1).
        crate::port_hooks::install(&image, &original_hash, pager);
        // `VICTORY_TITLE_TABLES`, `VICTORY_TABLE_FILL`, `VICTORY_GLOBAL_TABLES` (each off unless 1):
        // hooks of the title's descriptor tables (`victory_gpu::title_tables`).
        title_table_hooks(&image, &original_hash);
        // Diagnostic semantic observation, independently of host RT.
        // SAFETY: the title is mapped and has not begun executing.
        unsafe { rt_observe::install(image.base(), image.info().size_of_image as usize, &original_hash) };
    }
    // `VICTORY_CB_ALIGN256=1` (off by default, read here once): the title's constant blocks start on
    // 256 bytes (its allocator asked for 16), so a constant buffer view can read one where it lies
    // (`VICTORY_TABLES_INPLACE`). Costs the padding in the title's chunks (see `victory_loader::cb_align`).
    // `=1`: the callers that name 16; `=2`: the allocator, for every request of 16.
    #[cfg(windows)]
    #[cfg(windows)]
    if execute && let Ok(mode) = std::env::var("VICTORY_CB_ALIGN256") {
        use victory_loader::cb_align::{Patched, apply, apply_allocator, sites};
        let size = image.info().size_of_image as usize;
        match mode.trim() {
            "1" => {
                // SAFETY: the image stays mapped and nothing of it has run yet.
                let done = unsafe { apply(image.base(), size, sites()) };
                let patched = done.iter().filter(|d| **d == Patched::Done).count();
                println!("constant blocks: {patched} of {} allocations of the title aligned to 256 bytes", sites().len());
            }
            "2" => {
                // SAFETY: as above.
                let done = unsafe { apply_allocator(image.base(), size) };
                println!("constant blocks: the title's allocator gives 256 for 16: {done:?}");
            }
            _ => {}
        }
    }
    // Renderer port #2 (VICTORY_PORT_DESCRIPTORS=1): the title's stores of
    // descriptor records tell the layer their slots.
    #[cfg(windows)]
    if execute && victory_hle::port_descriptors::on() {
        use victory_loader::descriptor_sites::{Hooked, apply, sites};
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped, nothing of it has run yet, and the
        // marks are a static.
        let done = unsafe { apply(image.base(), size, victory_hle::port_descriptors::marks_address(), sites()) };
        let patched = done.iter().filter(|d| **d == Hooked::Done).count();
        println!("renderer port 2: {patched} of {} descriptor record stores of the title patched", sites().len());
        victory_hle::port_descriptors::hooked(image.base(), size, patched, sites().len());
    }

    // The title's graphics settings (VICTORY_TITLE_SETTINGS, off without
    // it), seen and changed before it applies them.
    #[cfg(windows)]
    if execute && let Some(ours) = victory_hle::settings_entry() {
        // SAFETY: the image stays mapped and nothing of it has run yet; the
        // entry is a function of victory-gpu.
        match unsafe { victory_loader::title_settings::enter_through(image.base(), image.info().size_of_image as usize, ours) } {
            Some(at) => victory_hle::settings_apply_at(at),
            None => println!("title settings: left alone, the bytes there are not the ones expected (another build, or nothing known of it?)"),
        }
    }

    // The frame rate (VICTORY_FRAME_INTERVAL_MS, or the launcher's
    // VICTORY_FRAME_INTERVAL_US; off without either): our frame clock ticks
    // at that interval (victory-gpu), and the title is given the matching
    // rate in place of its setting's 30, so its timers step by the time a
    // frame took and not by 1/30 s (VICTORY_TITLE_FPS overrides it; `off`
    // leaves the title alone).
    #[cfg(windows)]
    if execute && let Some(ms) = victory_loader::frame_rate::asked_interval_ms() {
        use victory_loader::frame_rate::{Patched, apply, sites, title_interval_us, title_rate};
        let asked = std::env::var("VICTORY_TITLE_FPS").ok();
        match title_rate(ms, asked.as_deref()) {
            Some(rate) => {
                let size = image.info().size_of_image as usize;
                // VICTORY_FRAME_DT_FIX=1 (off by default, read here once):
                // the title's frame rate getter reads the rate frames really
                // begin at (victory-gpu's `frame`) instead of 1e6 / the
                // limiter's frame time, which for no limit said 1000 (and 60
                // for 16.667) to its scripts and frame count scaler while
                // frames took 33 ms; the timers' shortest step is held to
                // 1/240 s. Delta time itself was already the real one.
                let fix = std::env::var("VICTORY_FRAME_DT_FIX").is_ok_and(|v| v.trim() == "1");
                // SAFETY: the image stays mapped and nothing of it has run yet.
                let mut done = unsafe { apply(image.base(), size, rate, if fix { &sites()[..sites().len().min(2)] } else { sites() }) };
                if fix {
                    // SAFETY: as above; the cell is a static of victory-gpu.
                    done.extend(unsafe {
                        victory_loader::frame_rate::apply_dt_fix(image.base(), size, rate, victory_hle::measured_fps_address())
                    });
                }
                let patched = done.iter().filter(|d| **d == Patched::Done).count();
                println!(
                    "frame rate: our clock {ms} ms; the title's rate {rate} ({patched} of {} reads of its setting patched{}; it asks for {} us at 60 Hz)",
                    done.len(),
                    if fix { ", measured rate for its getter (VICTORY_FRAME_DT_FIX)" } else { "" },
                    title_interval_us(rate, false)
                );
            }
            None => println!("frame rate: our clock {ms} ms; the title's own rate (30) left as it is"),
        }
    }
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    #[cfg(windows)]
    {
        let ((loaded, requested), (retained, graphics_requested)) = victory_gpu::pipeline::prepare_critical();
        if requested != 0 { println!("critical compute: {loaded}/{requested} live PSOs retained before title startup"); }
        if graphics_requested != 0 { println!("critical graphics: {retained}/{graphics_requested} live PSOs retained before title startup"); }
    }
    // Which processors title threads run on, before anything starts one (`VICTORY_PLACEMENT`).
    #[cfg(windows)]
    victory_hle::modules::placement::start();
    victory_loader::report_crashes();
    victory_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    victory_hle::runtime::use_console_timers();
    #[cfg(feature = "diagnostics")]
    diagnostics(&image, &cfg);
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    victory_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // `VICTORY_PLACEMENT` (off): the title's main thread is placed first thing.
    #[cfg(windows)]
    let first: fn() = victory_hle::modules::placement::title_thread;
    #[cfg(not(windows))]
    let first: fn() = || {};
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls, first)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    #[cfg(windows)]
    rt_observe::report();
    println!("title exited with {code}");
    Ok(())
}

/// The hooks of `victory_gpu::title_tables` that are asked for, at the places of the title's facts
/// (`table_fill.*`, `tables.*`), each set all or none.
#[cfg(windows)]
fn title_table_hooks(image: &victory_loader::LoadedImage, hash: &blake3::Hash) {
    use victory_core::{table_fill, title};
    use victory_hle::title_tables as tables;
    use victory_loader::title_detour::{entry, present};
    let (base, size) = (image.base(), image.info().size_of_image as usize);
    let rva = |key: &str, len: usize| {
        title::number(key).and_then(|n| usize::try_from(n).ok()).filter(|&at| at.saturating_add(len) <= size)
    };
    let said = |what: &str, placed: Option<usize>| match placed {
        Some(hooks) => println!("title tables:  {what}: installed {hooks} hooks"),
        None => println!("title tables:  {what} asked for and not hooked (facts missing or bytes differ)"),
    };
    // Detours both functions of a pair, or neither.
    let pair = |keys: [&str; 2], hooks: [usize; 2], originals: &[std::sync::atomic::AtomicUsize; 2]| {
        // SAFETY: the image stays mapped, nothing of it has run yet, and each hook has the signature
        // of what it stands for.
        unsafe {
            keys.iter().all(|key| present(base, size, hash, key))
                && keys.iter().zip(hooks).zip(originals).all(|((key, hook), original)| entry(base, size, hash, key, hook, original))
        }
    };
    if table_fill::on() || table_fill::described_on() {
        let places = (|| {
            Some((
                rva("tables.objects", 8)?,
                usize::try_from(title::number("tables.count")?).ok().filter(|&n| n <= 4096)?,
                rva("tables.made", 1)?,
                usize::try_from(title::number("tables.layout_at")?).ok()?,
                usize::try_from(title::number("tables.table_at")?).ok()?,
            ))
        })();
        let placed = places.filter(|&(objects, count, ..)| objects + 8 * count <= size).filter(|_| {
            let fills = [tables::filled_gfx as *const () as usize, tables::filled_compute as *const () as usize];
            pair(["table_fill.0", "table_fill.1"], fills, &tables::FILLS)
        });
        if let Some((objects, count, made, layout_at, table_at)) = placed {
            table_fill::persistent_tables(base + objects, count, base + made, layout_at, table_at);
        }
        said("table fills", placed.map(|_| 2));
    }
    if tables::global_tables_on() {
        let places = (|| {
            let blocks = usize::try_from(title::number("tables.global_blocks")?).ok().filter(|&n| n <= 4096)?;
            Some((rva("tables.global_written", blocks)?, blocks))
        })();
        let placed = places.filter(|&(written, blocks)| {
            tables::global_tables_at(base + written, blocks);
            let binds = [tables::bound_gfx as *const () as usize, tables::bound_compute as *const () as usize];
            pair(["tables.global_bind.0", "tables.global_bind.1"], binds, &tables::BINDS)
        });
        said("global table binds", placed.map(|_| 2));
    }
}

/// `VICTORY_WHITER_SUNLIGHT` (off unless set, read here once; `victory_gpu::sunlight`): the two hooks on the
/// title's light update, both or neither, at the places of the title facts (`sunlight.*`). Unset,
/// or with the facts missing or the bytes different, the title runs untouched.
#[cfg(windows)]
fn sunlight_hooks(image: &victory_loader::LoadedImage, hash: &blake3::Hash) {
    use victory_gpu::sunlight;
    use victory_loader::title_detour::{entry, present};
    let Some(percent) = sunlight::asked() else { return };
    let (base, size) = (image.base(), image.info().size_of_image as usize);
    let Some(places) = sunlight::Places::from_facts().filter(|p| p.frame < size && p.names < size && p.name_count < size) else {
        println!("sunlight       asked for and not hooked (the title facts have no places for it); the light stays as it is");
        return;
    };
    // SAFETY: the image stays mapped, nothing of it has run yet, and each hook has the signature of what
    // it stands for (a pass number; nothing).
    let placed = unsafe {
        present(base, size, hash, "sunlight.layers")
            && present(base, size, hash, "sunlight.grade")
            && entry(base, size, hash, "sunlight.layers", sunlight::layers as *const () as usize, &sunlight::ORIGINAL_LAYERS)
            && entry(base, size, hash, "sunlight.grade", sunlight::grade as *const () as usize, &sunlight::ORIGINAL_GRADE)
    };
    if placed {
        sunlight::set_percent(percent);
        sunlight::mark_hooked(base, places, true);
        println!("sunlight       installed 2 hooks; {percent:.0} % whiter (F1 menu: live)");
    } else {
        println!("sunlight       asked for and not hooked (facts missing or bytes differ); the light stays as it is");
    }
}

/// The hooks of `victory_gpu::title_races` that are asked for, at the places of the title's facts
/// (`races.*`). A hook asked for and not placed is said.
#[cfg(windows)]
fn title_race_hooks(image: &victory_loader::LoadedImage, hash: &blake3::Hash) {
    use victory_hle::title_races as races;
    use victory_loader::title_detour::{call, entry};
    let (base, size) = (image.base(), image.info().size_of_image as usize);
    let said = |what: &str, placed: bool| {
        if placed {
            println!("title races:   {what} hooked");
        } else {
            println!("title races:   {what} asked for and not hooked (facts missing or bytes differ)");
        }
    };
    // The title's watchdog heartbeat, fed while pipelines are finished under a wait of ours (no switch;
    // `victory_gpu::title_races`). A data address has no bytes to compare: only for the build the facts
    // are of.
    if victory_loader::prepare::known_build(hash)
        && let Some(rva) = victory_core::title::number("races.heartbeat").and_then(|n| usize::try_from(n).ok())
        && rva.is_multiple_of(8)
        && rva.saturating_add(8) <= size
    {
        races::heartbeat_at(base + rva);
    } else {
        println!("title races:   no watchdog heartbeat for this build: a frame that waits 30 s for pipelines ends the run");
    }
    // In every block below: the image stays mapped, nothing of it has run yet, and each hook has the
    // signature of what it stands for.
    if races::slot_defer_on() {
        let hook = races::slot_freed as *const () as usize;
        // SAFETY: as above.
        said("freed view slots", unsafe { entry(base, size, hash, "races.slot_free", hook, &races::SLOT_FREE) });
    }
    if races::rain_range_on() {
        let at = victory_core::title::number("races.rain_range_at").and_then(|n| usize::try_from(n).ok());
        let placed = at.is_some_and(|at| {
            races::rain_range_at(at);
            let prepare = races::rain_prepared as *const () as usize;
            let read = races::rain_range_read as *const () as usize;
            // The prepare first: a read moved without it would see a copy never taken.
            // SAFETY: as above.
            unsafe {
                entry(base, size, hash, "races.rain_prepare", prepare, &races::RAIN_PREPARE)
                    && call(base, size, hash, "races.rain_read0", read)
                    && call(base, size, hash, "races.rain_read1", read)
            }
        });
        said("rain height range", placed);
    }
    // `VICTORY_TITLE_SETTINGS_LIVE` (`victory_gpu::quality`).
    if victory_gpu::quality::live_wanted() {
        use victory_gpu::quality::{NEEDS_UPDATE_ORIGINAL, live_hooked, live_ready, needs_update};
        // SAFETY: as above.
        if live_ready() && unsafe { entry(base, size, hash, "settings.live.needs_update", needs_update as *const () as usize, &NEEDS_UPDATE_ORIGINAL) } {
            live_hooked();
        } else {
            println!("title settings live: asked for and not hooked (facts missing or bytes differ)");
        }
    }
    // `VICTORY_REFLEX_TICK` (`victory_gpu::streamline`).
    if victory_gpu::streamline::tick_wanted() {
        use victory_gpu::streamline::{TICK_ORIGINAL, tick_hooked, ticking};
        // SAFETY: as above.
        if unsafe { entry(base, size, hash, "reflex.tick", ticking as *const () as usize, &TICK_ORIGINAL) } {
            tick_hooked();
        } else {
            println!("reflex tick: asked for and not hooked (facts missing or bytes differ); the pad reading opens the simulation");
        }
    }
    // `VICTORY_RANGE_LOCK` (on unless 0): the range allocator's `slot_ensure` under the allocator's lock.
    // The three addresses (lock functions and token) are stored first: the hook cannot run without them.
    if races::range_lock_on() {
        let at = |key: &str| victory_core::title::number(key).and_then(|n| usize::try_from(n).ok()).filter(|rva| *rva < size);
        let placed = [at("races.range_lock_fn"), at("races.range_unlock_fn"), at("races.range_lock")].into_iter().collect::<Option<Vec<_>>>().is_some_and(|a| {
            let hook = races::range_slot_ensuring as *const () as usize;
            races::range_lock_at(base + a[0], base + a[1], base + a[2]);
            // SAFETY: as above.
            unsafe { entry(base, size, hash, "races.range_ensure", hook, &races::RANGE_ENSURE) }
        });
        if placed {
            println!("title races:   range allocator slot_ensure hooked");
        } else {
            println!("title races:   range allocator slot_ensure not hooked (facts missing or bytes differ): its race can hang the title");
        }
    }
    if races::phase_wait_on() {
        let hook = races::phases_created as *const () as usize;
        // SAFETY: as above.
        said("render phase wait", unsafe { entry(base, size, hash, "races.phases", hook, &races::PHASES_CREATE) });
    }
}

/// `VICTORY_HEAP_FEED=1` (off otherwise; `victory_gpu::heap_events::wanted` says why): the title's own statements
/// that a range of its graphics heap is written, heard by seventeen hooks (`victory_gpu::heap_events`, `victory_gpu::heapfeed`). They go in all or none: every
/// place and every structure offset is a fact of the title folder (`heapfeed.*`), and every place is compared before
/// the first is written. With one missing or different nothing is hooked, the layer is not told, and the heap is asked
/// of the write watch as before. A hook placed while a later one fails stays a pass-through (the layer is told only
/// when the last is in).
#[cfg(windows)]
fn heap_feed_hooks(image: &victory_loader::LoadedImage, hash: &blake3::Hash) {
    use victory_gpu::heap_events as feed;
    use victory_loader::title_detour::{entry, present};
    if !feed::wanted() {
        println!("heap feed:     off (VICTORY_HEAP_FEED=1 turns it on); the heap is asked of the write watch");
        return;
    }
    let (base, size) = (image.base(), image.info().size_of_image as usize);
    let hooks = match feed::prepare(base) {
        Ok(hooks) => hooks,
        Err(missing) => {
            println!("heap feed:     not hooked (facts missing: {missing}); the heap is asked of the write watch");
            return;
        }
    };
    // SAFETY: the image is mapped and nothing of it has run; `present` only reads it.
    if let Some(bad) = hooks.iter().find(|h| !unsafe { present(base, size, hash, h.key) }) {
        println!("heap feed:     not hooked (facts missing or bytes differ at {}); the heap is asked of the write watch", bad.key);
        return;
    }
    for hook in &hooks {
        // SAFETY: as above; no title code runs yet, and each hook has the signature of the function it stands for.
        if !unsafe { entry(base, size, hash, hook.key, hook.hook, hook.original) } {
            println!(
                "heap feed:     not hooked ({} could not be placed); the hooks before it only call the title's function, the heap is asked of the write watch",
                hook.key
            );
            return;
        }
    }
    feed::all_placed();
    println!("heap feed:     installed {} hooks (VICTORY_HEAP_FEED=1)", hooks.len());
}

/// `VICTORY_JOB_TIMES=1` (off otherwise): the title's job workers call each job, and its task executor each task's
/// body, through `victory_gpu::job_times`, which says with the frame-rate line what every kind costs. The two calls
/// and the layouts are facts of the title folder (`jobs.*`).
#[cfg(windows)]
fn job_time_hook(image: &victory_loader::LoadedImage, hash: &blake3::Hash) {
    use victory_gpu::job_times;
    if !job_times::wanted() {
        return;
    }
    let (base, size) = (image.base(), image.info().size_of_image as usize);
    match job_times::prepare(base) {
        Ok((job, node)) => {
            use victory_loader::title_detour::{call_through, present};
            // Both or neither: with one alone the rows would name the time wrongly.
            // SAFETY: the image is mapped and nothing of it has run; each hook takes the arguments of the function
            // called there, and the places are the worker's `mov rcx, rbx; call [rbx]` and the executor's
            // `and rcx, -16; call [rbx+0x50]`, whose `rdx` is the node.
            let done = unsafe {
                present(base, size, hash, "jobs.call")
                    && present(base, size, hash, "jobs.node")
                    && call_through(base, size, hash, "jobs.call", job)
                    && call_through(base, size, hash, "jobs.node", node)
            };
            if done {
                println!("job times:     installed (VICTORY_JOB_TIMES=1)")
            } else {
                println!("job times:     not hooked (jobs.call or jobs.node missing or bytes differ)")
            }
        }
        Err(missing) => println!("job times:     not hooked (facts missing: {missing})"),
    }
}

/// `VICTORY_STREAM_PAGER=1` (the title's streaming pager replaced by `victory_hle::modules::pager`, and with it the
/// title's mip functions, `crate::mips`) and `VICTORY_TEXTURE_DROP=1|2` (`victory_hle::modules::stream_band`), each
/// off without it, read once here. Places are title facts (`pager.*`, `mips.*`, `stream_band.*`). The pager's and
/// the mip functions' hooks go in as one unit, all or none: every place of both is compared before the first is
/// written, and a failure after that stops the run (hand-outs would go to two allocators).
#[cfg(windows)]
fn stream_hooks(image: &victory_loader::LoadedImage, hash: &blake3::Hash) -> anyhow::Result<bool> {
    use victory_hle::modules::{pager, stream_band};
    use victory_loader::title_detour::{entry, present};
    let (base, size) = (image.base(), image.info().size_of_image as usize);
    // A replaced function is never run as it was.
    static UNUSED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    // SAFETY: the image stays mapped, nothing of it has run yet, and each hook has the signature of what it
    // stands for.
    let place = |key: &str, hook: usize| unsafe { entry(base, size, hash, key, hook, &UNUSED) };
    if stream_band::asked() > 0 {
        let placed = place("stream_band", stream_band::stream_band as *const () as usize);
        println!("texture drop:  {}", if placed { "installed 1 hook" } else { "asked for and not hooked (facts missing or bytes differ)" });
    }
    if !std::env::var("VICTORY_STREAM_PAGER").is_ok_and(|v| v.trim() == "1") {
        return Ok(false);
    }
    let hooks = [
        ("pager.init", pager::pager_init as *const () as usize),
        ("pager.alloc_map", pager::pager_alloc_map as *const () as usize),
        ("pager.free_map", pager::pager_free_map as *const () as usize),
        ("pager.span_encode", pager::pager_span_encode as *const () as usize),
        ("pager.readback_dest", pager::readback_dest as *const () as usize),
    ];
    let at = |key: &str| {
        let rva = victory_core::title::number(&format!("pager.{key}")).and_then(|n| usize::try_from(n).ok());
        rva.filter(|rva| *rva < size)
    };
    let globals: Option<Vec<usize>> = [
        "lock", "lock_fn", "unlock_fn", "used", "budget", "starved", "peak", "categories", "window_a", "window_size",
        "window_b", "prereserved", "prereserved_size", "substitute", "blocks", "bits", "getter", "set_getter",
        "copy_wanted", "new16", "plain_size",
    ]
    .iter()
    .map(|key| at(key))
    .collect();
    // SAFETY: the image stays mapped and nothing of it has run yet.
    let all_there = |taken: &str| hooks.iter().all(|(key, _)| *key == taken || unsafe { present(base, size, hash, key) });
    // `VICTORY_RT_HOST` hooks the title's release of a resource map first (`rt_host.pager_free`, the same place as
    // `pager.free_map`): the two are composed, the ray tracing's hook running the pager's release as its original.
    let rva = |key: &str| victory_core::title::number(key);
    // SAFETY: as above.
    let shared = PAGER_FREE.load(std::sync::atomic::Ordering::Acquire) != 0
        && rva("pager.free_map.rva") == rva("rt_host.pager_free.rva")
        && !unsafe { present(base, size, hash, "pager.free_map") };
    let taken = if shared { "pager.free_map" } else { "" };
    let Some(g) = globals.filter(|_| all_there(taken)) else {
        println!("stream pager:  asked for and not hooked (facts missing or bytes differ); the title's pager stays");
        return Ok(false);
    };
    // The replaced init builds neither the node table nor the page pool of the title's block allocator, and mip
    // streaming takes and gives back blocks of it past the replaced map functions (a null read at the first mip load
    // without its replacement). Every other user of that state was traced in the title's code: it is reached only
    // through these replacements, or behind a test that stays false with them (no pool view, no span of pool pages).
    let mips = match crate::mips::ready(image, hash) {
        Ok(mips) => mips,
        Err(why) => {
            victory_gpu::mips::refused(&why);
            println!("stream pager:  asked for and refused: the mip functions cannot be replaced with it ({why}); the title's pager stays");
            return Ok(false);
        }
    };
    pager::configure(pager::Title {
        lock: base + g[0],
        lock_fn: base + g[1],
        unlock_fn: base + g[2],
        used: base + g[3],
        budget: base + g[4],
        starved: base + g[5],
        peak: base + g[6],
        categories: base + g[7],
    });
    let calls = pager::ReadbackCalls {
        substitute: g[13],
        blocks: g[14],
        bits: g[15],
        getter: g[16],
        set_getter: g[17],
        copy_wanted: g[18],
        new16: g[19],
        plain_size: g[20],
    };
    pager::configure_calls(base, calls, [base + g[8], base + g[9], base + g[10], base + g[11], base + g[12]]);
    for (key, hook) in hooks {
        if key == taken {
            PAGER_FREE.store(pager_replaced as *const () as usize, std::sync::atomic::Ordering::Release);
            continue;
        }
        anyhow::ensure!(place(key, hook), "stream pager: {key} not hooked after its bytes were compared; the pager would be half replaced");
    }
    println!("stream pager:  installed {} hooks", hooks.len());
    crate::mips::install(mips, image, hash);
    Ok(true)
}

/// The debugging aids (README): scheduled stack dumps, watched values and
/// memory saved on a crash.
#[cfg(all(windows, feature = "diagnostics"))]
fn diagnostics(image: &victory_loader::LoadedImage, cfg: &victory_core::Config) {
    victory_loader::dump_stacks_on_schedule();
    victory_loader::profile_on_schedule(victory_hle::frame_phase);
    victory_hle::modules::audio::capture::start();
    watch(image.base(), image.info().size_of_image as usize);
    timers(image.base(), image.info().size_of_image as usize);
    poke(image.base(), image.info().size_of_image as usize);
    // Debugging aid: `VICTORY_CRASH_SAVE=<rva>:<len>,...` (hex) writes those
    // title ranges to `crash-<rva>.bin` in the cache dir on a crash.
    let size = image.info().size_of_image as usize;
    let ranges = std::env::var("VICTORY_CRASH_SAVE").unwrap_or_default();
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    victory_loader::save_on_crash(
        ranges
            .split(',')
            .filter_map(|r| r.split_once(':'))
            .filter_map(|(rva, len)| Some((hex(rva)?, hex(len)?)))
            .filter(|&(rva, len)| rva.checked_add(len).is_some_and(|end| end <= size))
            .map(|(rva, len)| {
                let file = cfg.cache_dir.join(format!("crash-{rva:x}.bin"));
                (image.base() + rva, len, file)
            })
            .collect(),
    );
}

/// Debugging aid: `VICTORY_WATCH=<rva>,...` (hex) logs the u32 at each
/// title+rva whenever it changes, polled every 5 ms (an engine's state, say).
#[cfg(all(windows, feature = "diagnostics"))]
fn watch(base: usize, size: usize) {
    let Ok(list) = std::env::var("VICTORY_WATCH") else {
        return;
    };
    let rvas: Vec<usize> = list
        .split(',')
        .filter_map(|r| usize::from_str_radix(r.trim().trim_start_matches("0x"), 16).ok())
        .filter(|&rva| rva + 4 <= size)
        .collect();
    std::thread::spawn(move || {
        let mut seen = vec![None; rvas.len()];
        loop {
            for (&rva, seen) in rvas.iter().zip(&mut seen) {
                // SAFETY: four bytes inside the mapped image, checked above.
                let value = unsafe { ((base + rva) as *const u32).read_volatile() };
                if *seen != Some(value) {
                    eprintln!("VIctory: title+{rva:#x} = {value:#x}");
                    *seen = Some(value);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
}

/// Debugging aid: `VICTORY_TIMER_LOG=1` logs the title's timers once a
/// second (`victory_loader::frame_rate`): its frame time and limiter flag,
/// and each timer's two times, step in seconds and in milliseconds. Whether
/// game time keeps to the wall clock at any frame rate is read from these.
#[cfg(all(windows, feature = "diagnostics"))]
fn timers(base: usize, size: usize) {
    use victory_loader::frame_rate::{frame_us, limiter_on, timers as title_timers};
    if std::env::var("VICTORY_TIMER_LOG").ok().as_deref() != Some("1") {
        return;
    }
    let (Some(frame_us), Some(limiter_on)) = (frame_us(), limiter_on()) else {
        return;
    };
    let timer_list = title_timers();
    if timer_list.iter().chain([&frame_us, &limiter_on]).any(|&rva| rva + 0x14 > size) {
        return;
    }
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let u32_at = |rva: usize| {
            // SAFETY: inside the mapped image (checked above), title data.
            unsafe { ((base + rva) as *const u32).read_volatile() }
        };
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let timers: Vec<String> = timer_list
                .iter()
                .map(|&t| {
                    let step = f32::from_bits(u32_at(t + 0xc));
                    format!("{} {} {step:.4} {}", u32_at(t), u32_at(t + 4), u32_at(t + 0x10))
                })
                .collect();
            eprintln!(
                "VIctory: the title's timers at {} ms: frame_us {} limiter {} frames {}; timers (time ms, frames, step s, step ms): {}",
                start.elapsed().as_millis(),
                u32_at(frame_us),
                u32_at(limiter_on) & 0xff,
                victory_hle::frames_begun(),
                timers.join(" | ")
            );
        }
    });
}

/// Debugging aid: `VICTORY_POKE=<rva>:<byte>,...` (hex) writes the byte at
/// each title+rva twice a second. A title that ends itself when its main
/// loop has not ticked for a while (the title: 30 s) runs on
/// through slower frames with its tick flag poked. The address must be
/// writable title data.
#[cfg(all(windows, feature = "diagnostics"))]
fn poke(base: usize, size: usize) {
    let Ok(list) = std::env::var("VICTORY_POKE") else {
        return;
    };
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let pokes: Vec<(usize, u8)> = list
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(rva, byte)| Some((hex(rva)?, u8::try_from(hex(byte)?).ok()?)))
        .filter(|&(rva, _)| rva < size)
        .collect();
    std::thread::spawn(move || {
        loop {
            for &(rva, byte) in &pokes {
                // SAFETY: a byte inside the mapped image, checked above.
                unsafe { ((base + rva) as *mut u8).write_volatile(byte) };
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// DLLs the host or our runtime provide are never taken from the title.
#[cfg(windows)]
fn title_dll(host: &victory_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !victory_hle::registry().iter().any(|m| m.serves(dll))
}

/// The DLLs among `imported` (the main image's static imports) that must
/// come from the title's folder (`wanted`) but were not mapped from it:
/// none of their imports can be bound. Each named once, case ignored.
#[cfg(any(windows, test))]
fn absent_title_dlls(
    imported: &[&str],
    mapped: &[&str],
    wanted: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut absent: Vec<String> = Vec::new();
    for &dll in imported {
        let same = |other: &str| {
            match (victory_loader::title_dll_name(dll), victory_loader::title_dll_name(other)) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => dll.eq_ignore_ascii_case(other),
            }
        };
        if wanted(dll) && !mapped.iter().any(|m| same(m)) && !absent.iter().any(|a| same(a)) {
            absent.push(dll.to_owned());
        }
    }
    absent
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
#[cfg(windows)]
struct LateDlls {
    host: victory_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: victory_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, victory_loader::LoadedImage)>>,
    lock: LoaderLock,
}

#[cfg(windows)]
impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, victory_loader::BindReport),
    ) -> Result<Option<usize>> {
        use victory_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = victory_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = victory_hle::HleResolver::new(self.host.clone());
                let old = victory_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = victory_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                // As at startup: Bink imports of DLLs loaded later too
                // (VICTORY_SKIP_BINK; bound as before otherwise).
                let resolver = victory_hle::modules::bink::SkipMovies { inner: &resolver };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[cfg(windows)]
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

#[cfg(windows)]
impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

#[cfg(test)]
mod absent_tests {
    use super::absent_title_dlls;

    #[test]
    fn title_dlls_missing_from_the_folder_are_named_once() {
        // The host provides kernel32, our runtime d3d12_xs; the rest are the
        // title's own (#930: the four DLLs beside the executable missing).
        let wanted = |dll: &str| {
            !["KERNEL32.dll", "d3d12_xs.dll"]
                .iter()
                .any(|h| h.eq_ignore_ascii_case(dll))
        };
        let imported = [
            "KERNEL32.dll",
            "d3d12_xs.dll",
            "XboxBvhBuilder.dll",
            "MSVCP140.dll",
            "Bink2Scarlett.dll",
            "xboxbvhbuilder.dll",
        ];
        let mapped = ["msvcp140.dll"];
        assert_eq!(
            absent_title_dlls(&imported, &mapped, &wanted),
            ["XboxBvhBuilder.dll", "Bink2Scarlett.dll"]
        );
    }

    #[test]
    fn title_dll_aliases_share_one_missing_or_mapped_identity() {
        let wanted = |_: &str| true;
        assert!(absent_title_dlls(&["./Own.dll"], &["own.dll"], &wanted).is_empty());
        assert_eq!(absent_title_dlls(&["./Own.dll", "own.dll"], &[], &wanted), ["./Own.dll"]);
        assert_eq!(absent_title_dlls(&["../own.dll"], &["own.dll"], &wanted), ["../own.dll"]);
    }

    #[test]
    fn a_complete_package_has_nothing_absent() {
        let wanted = |dll: &str| dll.starts_with("Title");
        assert!(absent_title_dlls(&["Title.dll", "Host.dll"], &["TITLE.DLL"], &wanted).is_empty());
        assert!(absent_title_dlls(&[], &[], &wanted).is_empty());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::{Arc, Mutex};

    #[test]
    fn loader_lock_is_reentrant_and_exclusive() {
        let lock = Arc::new(super::LoaderLock::default());
        assert_eq!(lock.hold(|| lock.hold(|| 7)), 7);
        let order = Arc::new(Mutex::new(Vec::new()));
        let other = lock.hold(|| {
            let (theirs, their_order) = (lock.clone(), order.clone());
            let other = std::thread::spawn(move || {
                theirs.hold(|| their_order.lock().unwrap().push(2));
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            order.lock().unwrap().push(1);
            other
        });
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn cpu_feature_check_matches_host() {
        let skip = std::env::var(super::SKIP_CPU_CHECK_ENV).ok();
        #[cfg(target_arch = "x86_64")]
        let expected_ok =
            std::arch::is_x86_feature_detected!("avx2") || skip.as_deref() == Some("1");
        #[cfg(not(target_arch = "x86_64"))]
        let expected_ok = true;
        assert_eq!(super::check_cpu_features().is_ok(), expected_ok);
    }
}

#[cfg(test)]
mod cpu_check_tests {
    use super::{SKIP_CPU_CHECK_ENV, check_cpu_features_with};

    #[test]
    fn avx2_present_passes() {
        assert!(check_cpu_features_with(true, None).is_ok());
        assert!(check_cpu_features_with(true, Some("0")).is_ok());
        assert!(check_cpu_features_with(true, Some("1")).is_ok());
    }

    #[test]
    fn avx2_missing_fails_with_clear_error() {
        for skip in [None, Some(""), Some("0"), Some("true")] {
            let err = check_cpu_features_with(false, skip).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("AVX2"), "unexpected error: {msg}");
            assert!(msg.contains("Xbox Series"), "unexpected error: {msg}");
            assert!(msg.contains(SKIP_CPU_CHECK_ENV), "unexpected error: {msg}");
        }
    }

    #[test]
    fn skip_env_var_bypasses_missing_avx2() {
        assert!(check_cpu_features_with(false, Some("1")).is_ok());
    }
}

#[cfg(test)]
mod prompt_choice_tests {
    use super::playstation_movie_at_start;

    #[test]
    fn playstation_movie_choice_is_fixed_or_detected_on_start() {
        assert!(playstation_movie_at_start(Some("ps"), false));
        assert!(playstation_movie_at_start(Some("PlayStation"), false));
        assert!(playstation_movie_at_start(Some("auto"), true));
        assert!(playstation_movie_at_start(None, true));
        assert!(!playstation_movie_at_start(Some("auto"), false));
        assert!(!playstation_movie_at_start(Some("keys"), true));
        assert!(!playstation_movie_at_start(Some("xbox"), true));
    }
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: Unimplemented, _: bool, _: bool, _: Console) -> Result<()> {
    anyhow::bail!("running titles requires Windows")
}

#[cfg(windows)]
#[path = "rt_observe.rs"]
mod rt_observe;

/// The title's two functions every block of its structure memory comes from and goes back
/// through, as they were.
#[cfg(windows)]
static BVH_ALLOC: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(windows)]
static BVH_FREE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// In place of the title's allocation of structure memory (`size` bytes): a host buffer's card
/// address, or what the function as it was makes.
#[cfg(windows)]
extern "system" fn bvh_alloc(size: u64) -> u64 {
    victory_gpu::bvh::structure_block(size, |size| {
        // SAFETY: the function as it was, which takes the size and returns the address.
        let original: extern "system" fn(u64) -> u64 =
            unsafe { std::mem::transmute(BVH_ALLOC.load(std::sync::atomic::Ordering::Acquire)) };
        original(size)
    })
}

/// In place of the title's free of structure memory: the layer ends what it holds there, then
/// the function as it was gives the memory back unless it was a buffer of the layer's. The
/// title reads nothing back from it.
#[cfg(windows)]
extern "system" fn bvh_freed(memory: u64) -> u64 {
    if !victory_gpu::bvh::structure_freed(memory) {
        return 0;
    }
    // SAFETY: the function as it was, which takes the address; its `rax` is passed back.
    let original: extern "system" fn(u64) -> u64 =
        unsafe { std::mem::transmute(BVH_FREE.load(std::sync::atomic::Ordering::Acquire)) };
    original(memory)
}

/// The title's release of a streamed resource map, as it was.
#[cfg(windows)]
static PAGER_FREE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The stream pager's release of a resource map, as [`pager_freed`] calls it when both are on.
#[cfg(windows)]
extern "system" fn pager_replaced(cmds: usize, map: *const u8) -> u64 {
    // SAFETY: the title's map, as it passes it.
    unsafe { victory_hle::modules::pager::pager_free_map(cmds, map.cast_mut()) };
    0
}

/// In place of the title's release of a streamed resource map: the layer ends the structures in
/// the chunks given back, then the function as it was.
#[cfg(windows)]
extern "system" fn pager_freed(cmds: usize, map: *const u8) -> u64 {
    // SAFETY: the title's map, as it passes it.
    unsafe { victory_gpu::bvh::streamed_released(map) };
    // SAFETY: the function as it was, with the title's arguments; its `rax` is passed back.
    let original: extern "system" fn(usize, *const u8) -> u64 =
        unsafe { std::mem::transmute(PAGER_FREE.load(std::sync::atomic::Ordering::Acquire)) };
    original(cmds, map)
}

/// Detours the three (title folder facts `rt_host.*`), and tells `victory_gpu::bvh` where the
/// title's structure arena and its count of failed allocations are. True when both are in
/// place; one placed alone runs the function as it was, as nothing is hooked then.
///
/// # Safety
/// `base` is the mapped image of `size` bytes whose original BLAKE3 is `hash`, and no title
/// code is running yet.
#[cfg(windows)]
unsafe fn rt_host_memory(base: usize, size: usize, hash: &blake3::Hash) -> bool {
    use victory_loader::title_detour::entry;
    let rva = |key: &str| {
        victory_core::title::number(key).and_then(|n| usize::try_from(n).ok()).filter(|&n| n < size)
    };
    let Some(arena) = rva("rt_host.arena") else { return false };
    let Some(window) = rva("rt_host.window").filter(|&n| n + 16 <= size) else { return false };
    // SAFETY: the caller's.
    let placed = unsafe {
        entry(base, size, hash, "rt_host.alloc", bvh_alloc as *const () as usize, &BVH_ALLOC)
            && entry(base, size, hash, "rt_host.free", bvh_freed as *const () as usize, &BVH_FREE)
            && entry(base, size, hash, "rt_host.pager_free", pager_freed as *const () as usize, &PAGER_FREE)
    };
    if placed {
        victory_gpu::bvh::arena_at(base + arena, rva("rt_host.alloc_fail").map(|n| base + n));
        victory_gpu::bvh::window_at(base + window);
    }
    placed
}
