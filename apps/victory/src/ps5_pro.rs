//! The PS5 Pro quality profile (`--console ps5-pro`, `victory play --ps5-pro`, the F1 menu's console row):
//! the Series X picture and render path, with the detail fields of a console profile written to the title's
//! settings manager through `VICTORY_TITLE_SETTINGS_LIVE` (`victory_gpu::quality`). It is not a console
//! type: the title sees a Series X, and only these settings differ (texture, shadow, reflection, water,
//! hair, volumetric and particle quality, tessellation, variable-rate shading, vehicle detail and the
//! like, raised to high or ultra where the Series X profile of the title has lower values).
//!
//! The fields are facts of the title (offsets in its settings block and the values), kept in the title
//! folder as lists of `<offset, hex>:<f|i|b>:<value>` (the form `VICTORY_TITLE_SETTINGS_LIVE` reads):
//!
//! - `profile.ps5pro.detail`: always written;
//! - `profile.ps5pro.rt`: the ray-tracing fields, written only when the title's structures are built
//!   (host ray tracing is on, or `VICTORY_BVH_BUILDER` or `VICTORY_RT_NATIVE` is 1): without it they ask the title for structures
//!   that nothing here builds.
//!
//! Without the facts the profile is plain Series X and says so. Fields the user already put in
//! `VICTORY_TITLE_SETTINGS_LIVE` are applied after these and win. The profile asks for about 1 GiB more
//! video memory and more card time (the launcher of the profile's author budgets 950 to 1,100 MiB); not
//! measured here.
//!
//! Idea and field list: the PS5 Pro profile of VODKA 0.8 (skuzadev), whose list came from tequila
//! (recompdev) and LMB; all GPL-3.0-or-later.

const LIVE: &str = "VICTORY_TITLE_SETTINGS_LIVE";

fn flag(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

/// The fields of the profile, comma separated, for the facts and switches of this run.
fn fields() -> Option<String> {
    use victory_core::title::strict_list;
    let mut all: Vec<&str> = strict_list("profile.ps5pro.detail")?;
    #[cfg(windows)]
    let host_rays = victory_gpu::bvh::on();
    #[cfg(not(windows))]
    let host_rays = false;
    if host_rays || flag("VICTORY_BVH_BUILDER") || flag("VICTORY_RT_NATIVE") {
        all.extend(strict_list("profile.ps5pro.rt").unwrap_or_default());
    }
    (!all.is_empty()).then(|| all.join(","))
}

/// Puts the profile's fields in `VICTORY_TITLE_SETTINGS_LIVE`, before the title runs. Called once, from the
/// thread that starts the title.
pub(crate) fn apply() {
    let Some(mut text) = fields() else {
        println!("console        PS5 Pro profile: the title facts have no fields for it; this is a plain Series X");
        return;
    };
    let count = text.split(',').count();
    if let Ok(theirs) = std::env::var(LIVE)
        && !theirs.trim().is_empty()
    {
        text = format!("{text},{theirs}");
    }
    // SAFETY: before the title runs; nothing here reads the environment from another thread meanwhile.
    unsafe { std::env::set_var(LIVE, text) };
    println!("console        PS5 Pro profile: {count} detail fields go to the title's settings (VICTORY_TITLE_SETTINGS_LIVE)");
}
