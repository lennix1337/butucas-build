//! A 2560x1440 SDR display for the supported Series X retail image: the title presents at 3840x2160 on Series X, its scene drawn at
//! 2560x1440 and scaled up by its own temporal pass. With 1440p asked for
//! (`VICTORY_NATIVE_1440P=1`, or `VICTORY_RENDER_1080P=1` for a 1920x1080
//! scene scaled to 1440p), the image's SDR display mode, the scanout+UI
//! reservation, the temporal scene scale and the settings copy are patched
//! before it is mapped: the title then makes a 1440p scene output paired with
//! its 3840x2160 separate UI plane (the same layout Series S uses), so menus
//! and the pause-map reticle keep their authored coordinates and no 4K scene
//! pass runs.
//!
//! Originally ported from DexNom's fork (DexNom/VIctory, `apps/victory/src/native_1440p.rs`,
//! GPL-3.0-or-later); the separate 4K UI pool sizing and settings copy cave
//! follow gamingwithhomie/larp (commits `5a6b1df3` and `8e0097f1`, GPL-3.0-or-later).
//! Every field is checked against the stock bytes first: another build is
//! refused, not patched. The places and the stock bytes are facts of the title,
//! in the user's `title` folder ([`victory_core::title`], keys `display.*`,
//! `upscale.*`, `image.build`); without them the patches are refused.

use anyhow::{Context, Result, ensure};
use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
use victory_hle::streamline::Mode;
use victory_loader::PreparedImage;

use crate::upscale::{place, stock};

pub(super) const WIDTH: u32 = 2560;
pub(super) const HEIGHT: u32 = 1440;
const LEGACY_UI_WIDTH: u32 = 3840;
const LEGACY_UI_HEIGHT: u32 = 2160;
const SETTINGS_COPY_LEN: usize = 11;
const SETTINGS_CAVE_LEN: usize = 59;
/// The SDR display mode record (`display.sdr_mode`), the scanout+UI
/// reservation's load (`display.scanout`), the temporal scene scale
/// (`display.temporal_scale`), the settings collection copy tail
/// (`display.settings_copy`), and the adjacent `int3` padding cave
/// (`display.settings_cave`).
const SDR_MODE: &str = "display.sdr_mode";
const SCANOUT_RESERVATION: &str = "display.scanout";
const TEMPORAL_SCALE: &str = "display.temporal_scale";
const SETTINGS_COPY: &str = "display.settings_copy";
const SETTINGS_CAVE: &str = "display.settings_cave";

/// A display wider than 16:9 asked for with `VICTORY_DISPLAY_WIDE=WxH`
/// (5120x1440 for a 32:9 one): the size the output is patched to in place
/// of 2560x1440, so that the title's own camera, its culling, its motion
/// vectors and its rays are all made for the wide picture, and nothing of
/// ours has to widen a projection on its way to the card (`VICTORY_ASPECT`
/// does that to a copy and leaves the title's own value narrow).
///
/// The height is kept at 1440 (what the other patched fields were worked
/// out for) and the width is a multiple of 8 from 2560 to 7680. `None`
/// without the variable; an error names a value that is not such a size.
pub(super) fn wide_asked() -> Result<Option<(u32, u32)>> {
    let Ok(asked) = std::env::var("VICTORY_DISPLAY_WIDE") else {
        return Ok(None);
    };
    // clancy-larp c34dd8e5: monitor-native output, restricted to the sizes
    // our existing title patch actually supports.
    #[cfg(windows)]
    if asked.trim().eq_ignore_ascii_case("host") {
        let (w, h) = victory_gpu::monitor::current_mode()
            .ok_or_else(|| anyhow::anyhow!("VICTORY_DISPLAY_WIDE=host: the monitor's physical mode is unknown"))?;
        return wide_of(&format!("{w}x{h}")).map(Some);
    }
    wide_of(&asked).map(Some)
}

/// [`wide_asked`]'s reading of the variable's value.
fn wide_of(asked: &str) -> Result<(u32, u32)> {
    let size = asked.trim().split_once(['x', 'X']).and_then(|(w, h)| {
        Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?))
    });
    match size {
        Some((w, HEIGHT)) if (WIDTH..=7680).contains(&w) && w % 8 == 0 => Ok((w, HEIGHT)),
        _ => anyhow::bail!(
            "VICTORY_DISPLAY_WIDE={asked}: not a size this output can be patched to (a width of 2560 to 7680, a multiple of 8, by 1440: 5120x1440)"
        ),
    }
}

/// Patches `image` for a 2560x1440 output; the scene is drawn at 2560x1440,
/// or at 1920x1080 with `render_1080p`. Returns the scene's size. (The
/// runner asks through [`prepare_sized`]; this is the tests' short form.)
#[cfg(test)]
pub(super) fn prepare(image: &mut PreparedImage, render_1080p: bool) -> Result<(u32, u32)> {
    prepare_sized(image, (WIDTH, HEIGHT), render_1080p)
}

/// As [`prepare`], for an output of `output` (2560x1440, or a wider one of
/// [`wide_asked`]). The 1080p scene is one of the 16:9 output alone.
pub(super) fn prepare_sized(image: &mut PreparedImage, output: (u32, u32), render_1080p: bool) -> Result<(u32, u32)> {
    ensure!(image.is_known_build(), "1440p output is only known for the retail build the title's facts are of");
    let (width, height) = output;
    ensure!(
        !render_1080p || output == (WIDTH, HEIGHT),
        "a 1920x1080 scene is only known for the 2560x1440 output"
    );

    let sdr_mode = place(SDR_MODE)?;
    let mode = field::<16>(image, sdr_mode)?;
    ensure!(*mode == stock::<16>(SDR_MODE)?, "unexpected Series X SDR mode");
    mode[..4].copy_from_slice(&width.to_le_bytes());
    mode[4..8].copy_from_slice(&height.to_le_bytes());

    // Two 64 KiB-aligned, tiled RGBA8 scanout buffers at the output size plus
    // two 3840x2160 legacy UI buffers, rounded to 2 MiB to match the title's
    // pool allocation assertion.
    let tiled_surface = |w: u32, h: u32| -> Result<u64> {
        let texture = Texture::new(&TextureDesc {
            dimension: Dimension::Tex2d,
            width: w,
            height: h,
            depth_or_array: 1,
            mips: 1,
            format: 28,
            samples: 1,
            swizzle: Swizzle::SW_64KB_D_X,
        })
        .map_err(|error| anyhow::anyhow!("1440p scanout layout: {error:?}"))?;
        Ok(texture.size.next_multiple_of(64 * 1024))
    };
    let pool_bytes = tiled_surface(LEGACY_UI_WIDTH, LEGACY_UI_HEIGHT)? * 2 + tiled_surface(width, height)? * 2;
    let pool_size = u32::try_from(pool_bytes.next_multiple_of(2 << 20))?;
    let reservation = field::<5>(image, place(SCANOUT_RESERVATION)?)?;
    ensure!(*reservation == stock::<5>(SCANOUT_RESERVATION)?, "unexpected Series X scanout reservation");
    reservation[1..].copy_from_slice(&pool_size.to_le_bytes());

    let scale = field::<4>(image, place(TEMPORAL_SCALE)?)?;
    ensure!(*scale == stock::<4>(TEMPORAL_SCALE)?, "unexpected Series X temporal scene scale");
    // (One scale for both directions: the scene is the output's shape.)
    let (render_width, render_height) = if render_1080p { (1920, 1080) } else { (width, height) };
    *scale = (render_width as f32 / width as f32).to_le_bytes();

    // Every video-settings write passes through the settings copy; steer its
    // tail through a verified int3 cave that enables the title's separate
    // 3840x2160 UI plane (as on Series S) and writes the output size, so menus,
    // Settings previews and the pause-map reticle stay in their authored 4K
    // coordinate space while the scene stays at `output`.
    let copy_at = place(SETTINGS_COPY)?;
    let cave_at = place(SETTINGS_CAVE)?;
    let stock_copy = stock::<SETTINGS_COPY_LEN>(SETTINGS_COPY)?;
    ensure!(*field::<SETTINGS_COPY_LEN>(image, copy_at)? == stock_copy, "unexpected settings copy");
    ensure!(
        *field::<SETTINGS_CAVE_LEN>(image, cave_at)? == [0xcc; SETTINGS_CAVE_LEN],
        "unexpected settings cave padding"
    );
    let cave_code = settings_cave_bytes(copy_at, cave_at, output)?;
    let copy_jump = settings_copy_jump(copy_at, cave_at)?;
    field::<SETTINGS_CAVE_LEN>(image, cave_at)?[..cave_code.len()].copy_from_slice(&cave_code);
    *field::<SETTINGS_COPY_LEN>(image, copy_at)? = copy_jump;
    Ok((render_width, render_height))
}

/// Code for the verified `int3` cave: repeats the settings copy's final store,
/// sets the separate 4K UI flag (`+0x638 = 1`), the 3840x2160 UI size
/// (`+0x63c`), and `output` (`+0x654`), then runs `vzeroupper` and jumps back.
fn settings_cave_bytes(copy_at: u32, cave_at: u32, output: (u32, u32)) -> Result<Vec<u8>> {
    let pair = |w: u32, h: u32| (u64::from(h) << 32 | u64::from(w)).to_le_bytes();
    let mut cave = Vec::with_capacity(SETTINGS_CAVE_LEN);
    cave.extend_from_slice(&[0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]); // vmovdqu [rsi+0x638], ymm0
    cave.extend_from_slice(&[0xc6, 0x86, 0x38, 0x06, 0, 0, 0x01]); // mov byte [rsi+0x638], 1
    cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, legacy UI size
    cave.extend_from_slice(&pair(LEGACY_UI_WIDTH, LEGACY_UI_HEIGHT));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x3c, 0x06, 0, 0]); // mov [rsi+0x63c], rax
    cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, output size
    cave.extend_from_slice(&pair(output.0, output.1));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]); // mov [rsi+0x654], rax
    cave.extend_from_slice(&[0xc5, 0xf8, 0x77]); // vzeroupper
    let back = i64::from(copy_at) + SETTINGS_COPY_LEN as i64 - (i64::from(cave_at) + cave.len() as i64 + 5);
    cave.push(0xe9); // jmp back
    cave.extend_from_slice(&i32::try_from(back)?.to_le_bytes());
    ensure!(cave.len() <= SETTINGS_CAVE_LEN, "settings cave code too long");
    Ok(cave)
}

/// `jmp cave` padded with NOPs over the settings copy's final store.
fn settings_copy_jump(copy_at: u32, cave_at: u32) -> Result<[u8; SETTINGS_COPY_LEN]> {
    let mut site = [0x90; SETTINGS_COPY_LEN];
    site[0] = 0xe9;
    let to = i64::from(cave_at) - (i64::from(copy_at) + 5);
    site[1..5].copy_from_slice(&i32::try_from(to)?.to_le_bytes());
    Ok(site)
}

// The title's renderer selection (`upscale.pick`): the title's own temporal pass, or
// on Series S with the upscaler there the FidelityFX path, 7.
// The FidelityFX path's render size (`upscale.mode`): the console check's result
// (Series S) is noted as the FidelityFX quality mode and picks the scaled branch,
// whose scale multiplies the output size.
// The native branch's load of 1.0 (`upscale.native`), and the scaled branch's of
// the scale (`upscale.scaled`); the scale it loads (`upscale.scale`) is shared
// with other code: not written.

/// Makes the title render through its FidelityFX upscaler path (renderer 7,
/// as Series S does) with the scene at `mode`'s scale of the output, so that
/// DLSS can take its upscale dispatches over (`victory_hle::modules::fidelityfx`).
/// On Series X the stock title uses its own temporal pass instead and never
/// loads its upscaler. The FidelityFX quality mode the title notes is
/// `mode`'s; the temporal scene scale (the title's own pass, and
/// `prepare`'s 1440p patch) is set to the same scale, as the stock Series X
/// image pairs them (2/3 each). Every patched instruction is checked against
/// the stock bytes first; nothing is written if one differs.
///
/// From DexNom's fork (DexNom/VIctory, `apps/victory/src/native_1440p.rs`,
/// `prepare_fsr_4k`, GPL-3.0-or-later), there for a 4K output; kept here
/// with the 1440p one.
pub(super) fn prepare_upscaler(image: &mut PreparedImage, mode: Mode) -> Result<()> {
    ensure!(image.is_known_build(), "the upscaler path is only known for the retail build the title's facts are of");
    let (selection, sizing, native_load, scaled_load) = (place("upscale.pick")?, place("upscale.mode")?, place("upscale.native")?, place("upscale.scaled")?);
    ensure!(*field::<8>(image, selection)? == stock::<8>("upscale.pick")?, "unexpected renderer selection");
    ensure!(*field::<14>(image, sizing)? == stock::<14>("upscale.mode")?, "unexpected upscaler render size selection");
    ensure!(*field::<10>(image, native_load)? == stock::<10>("upscale.native")?, "unexpected upscaler native scale load");
    ensure!(*field::<8>(image, scaled_load)? == stock::<8>("upscale.scaled")?, "unexpected upscaler scaled load");
    ensure!(*field::<4>(image, place("upscale.scale")?)? == stock::<4>("upscale.scale")?, "unexpected upscaler scale");
    let temporal_at = place(TEMPORAL_SCALE)?;
    let temporal = f32::from_le_bytes(*field::<4>(image, temporal_at)?);
    ensure!(
        temporal == 2.0 / 3.0 || temporal == 1.0,
        "unexpected temporal scene scale {temporal} (stock 2/3, or 1 with the 1440p output)"
    );
    // Renderer 7 every time it is asked (the console check has run).
    *field::<8>(image, selection)? = [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90];
    // `mov eax, mode`, then the store of it and the jump to the scaled branch, as the title's facts have them.
    let mut recorded = [0xb8, mode.ffx_mode(), 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    recorded[5..].copy_from_slice(&stock::<9>("upscale.mode_tail")?);
    *field::<14>(image, sizing)? = recorded;
    if mode != Mode::Quality {
        // The jump leaves the native branch unreached: its load's operand
        // becomes a literal of ours, which the scaled branch loads.
        let literal = native_load + 4;
        *field::<4>(image, literal)? = mode.scale().to_le_bytes();
        let displacement = literal as i32 - (scaled_load as i32 + 8);
        *field::<4>(image, scaled_load + 4)? = displacement.to_le_bytes();
    }
    *field::<4>(image, temporal_at)? = mode.scale().to_le_bytes();
    Ok(())
}

fn field<const N: usize>(image: &mut PreparedImage, rva: u32) -> Result<&mut [u8; N]> {
    let offset = image.info.rva_to_file_offset(rva).context("display profile field missing")? as usize;
    image
        .bytes
        .get_mut(offset..offset + N)
        .context("incomplete display profile field")?
        .try_into()
        .context("invalid display profile field length")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With the retail executable named by `VICTORY_DISPLAY_PROFILE_TEST_IMAGE`
    /// (not part of the repository): the four fields hold what a 1440p
    /// output needs, for both scene sizes; without it, nothing is checked.
    #[test]
    fn patches_the_retail_image_for_1440p() {
        let Some(path) = std::env::var_os("VICTORY_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        for (render_1080p, scene) in [(false, (2560, 1440)), (true, (1920, 1080))] {
            let mut image = victory_loader::prepare(&bytes).unwrap();
            assert_eq!(prepare(&mut image, render_1080p).unwrap(), scene);
            let mode = *field::<16>(&mut image, place(SDR_MODE).unwrap()).unwrap();
            assert_eq!(mode[..4], WIDTH.to_le_bytes());
            assert_eq!(mode[4..8], HEIGHT.to_le_bytes());
            let reservation = *field::<5>(&mut image, place(SCANOUT_RESERVATION).unwrap()).unwrap();
            assert_eq!(u32::from_le_bytes(reservation[1..].try_into().unwrap()), 0x05E0_0000);
            let scale = f32::from_le_bytes(*field::<4>(&mut image, place(TEMPORAL_SCALE).unwrap()).unwrap());
            assert_eq!((WIDTH as f32 * scale) as u32, scene.0);
            let copy_at = place(SETTINGS_COPY).unwrap();
            let cave_at = place(SETTINGS_CAVE).unwrap();
            let jump = *field::<SETTINGS_COPY_LEN>(&mut image, copy_at).unwrap();
            assert_eq!(jump[0], 0xe9);
            let disp = i32::from_le_bytes(jump[1..5].try_into().unwrap());
            assert_eq!(copy_at.wrapping_add(5).wrapping_add_signed(disp), cave_at);
            // Patched once, the image is no longer the stock one: refused.
            assert!(prepare(&mut image, render_1080p).is_err());
        }
    }

    /// What `VICTORY_DISPLAY_WIDE` takes: a width from 2560 on, a multiple
    /// of 8, by 1440; anything else is named as an error, not passed over.
    #[test]
    fn wide_sizes() {
        assert_eq!(wide_of("5120x1440").unwrap(), (5120, 1440));
        assert_eq!(wide_of(" 3440 X 1440 ").unwrap(), (3440, 1440));
        assert_eq!(wide_of("2560x1440").unwrap(), (2560, 1440));
        for bad in ["", "5120", "5120x1080", "1920x1440", "5121x1440", "7688x1440", "widex1440", "5120x1440x2"] {
            assert!(wide_of(bad).is_err(), "{bad}");
        }
    }

    /// With the retail executable (as above): a 5120x1440 output has the
    /// mode at that size, the scene at the whole of it, and a scanout
    /// reservation that holds two such buffers.
    #[test]
    fn patches_the_retail_image_for_a_wide_output() {
        let Some(path) = std::env::var_os("VICTORY_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let mut image = victory_loader::prepare(&bytes).unwrap();
        assert_eq!(prepare_sized(&mut image, (5120, 1440), false).unwrap(), (5120, 1440));
        let mode = *field::<16>(&mut image, place(SDR_MODE).unwrap()).unwrap();
        assert_eq!(mode[..4], 5120u32.to_le_bytes());
        assert_eq!(mode[4..8], 1440u32.to_le_bytes());
        assert_eq!(f32::from_le_bytes(*field::<4>(&mut image, place(TEMPORAL_SCALE).unwrap()).unwrap()), 1.0);
        let reservation = *field::<5>(&mut image, place(SCANOUT_RESERVATION).unwrap()).unwrap();
        let pool = u32::from_le_bytes(reservation[1..].try_into().unwrap());
        assert!(pool >= 2 * 5120 * 1440 * 4 && pool % (2 << 20) == 0, "{pool}");
        // A 1080p scene belongs to the 16:9 output.
        let mut image = victory_loader::prepare(&bytes).unwrap();
        assert!(prepare_sized(&mut image, (5120, 1440), true).is_err());
    }

    /// With the retail executable (as above): the upscaler path at each
    /// scale, alone (4K output) and after the 1440p patch; the scaled
    /// branch then loads the mode's scale and the noted mode is its
    /// FidelityFX mode.
    #[test]
    fn patches_the_upscaler_path() {
        let Some(path) = std::env::var_os("VICTORY_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let (selection, sizing_at, scaled_load) = (place("upscale.pick").unwrap(), place("upscale.mode").unwrap(), place("upscale.scaled").unwrap());
        for native in [false, true] {
            for mode in [Mode::Dlaa, Mode::Quality, Mode::Balanced, Mode::Performance, Mode::UltraPerformance] {
                let mut image = victory_loader::prepare(&bytes).unwrap();
                if native {
                    prepare(&mut image, false).unwrap();
                }
                prepare_upscaler(&mut image, mode).unwrap();
                assert_eq!(*field::<8>(&mut image, selection).unwrap(), [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90]);
                let sizing = *field::<14>(&mut image, sizing_at).unwrap();
                assert_eq!(sizing[1], mode.ffx_mode());
                // The jump lands on the scaled load.
                assert_eq!(sizing_at + 14 + u32::from(sizing[13]), scaled_load);
                let disp = i32::from_le_bytes(*field::<4>(&mut image, scaled_load + 4).unwrap());
                let loaded = (scaled_load + 8).wrapping_add_signed(disp);
                assert_eq!(f32::from_le_bytes(*field::<4>(&mut image, loaded).unwrap()), mode.scale());
                assert_eq!(f32::from_le_bytes(*field::<4>(&mut image, place(TEMPORAL_SCALE).unwrap()).unwrap()), mode.scale());
                // The shared constant stays as it was.
                assert_eq!(*field::<4>(&mut image, place("upscale.scale").unwrap()).unwrap(), stock::<4>("upscale.scale").unwrap());
                // Patched once, refused.
                assert!(prepare_upscaler(&mut image, mode).is_err());
            }
        }
    }
}
