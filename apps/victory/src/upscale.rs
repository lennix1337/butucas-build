//! Which upscaler the title runs, and from what render size
//! (`VICTORY_DLSS_MODE`, with `VICTORY_DLSS=ngx`).
//!
//! The title has two temporal upscalers: its own (renderer 6) and AMD
//! FidelityFX Super Resolution (renderer 7). One function picks one each time
//! it is asked: FSR only if a capability call says yes and a bit of a setting
//! is set, else its own. With `VICTORY_DLSS=ngx` FSR's calls are served by
//! NVIDIA DLSS (`victory_hle::modules::fidelityfx_ngx`), so here the pick is
//! made FSR always, and FSR's render size is the mode's: the code that records
//! the FSR quality mode (from a setting; 0, native size, takes the native
//! branch) and loads the render scale is made to record the mode asked for and
//! to take the scaled branch with that mode's scale, put in the 4 bytes of the
//! native branch's operand that the jump makes unreachable.
//!
//! Where those places are and the bytes expected there are facts of the one
//! retail build they are known in; they lie in the user's `title` folder
//! ([`victory_core::title`], keys `upscale.*`, `image.build`) and are checked
//! first; any other build, or none known, stops the run with the reason.
//! The places are DexNom's (DexNom/VIctory ab34a8b, `native_1440p.rs`).

use anyhow::{Context, Result, ensure};
use victory_core::title;
use victory_loader::PreparedImage;

/// A place in the title's image (`<key>.rva` of the title's facts).
pub(crate) fn place(key: &str) -> Result<u32> {
    title::number(&format!("{key}.rva"))
        .and_then(|n| u32::try_from(n).ok())
        .with_context(|| format!("{key}: the title's places are not known (no such fact in the title facts)"))
}

/// The bytes expected at a place (`<key>.stock` of the title's facts).
pub(crate) fn stock<const N: usize>(key: &str) -> Result<[u8; N]> {
    title::array::<N>(&format!("{key}.stock")).with_context(|| format!("{key}: the bytes expected there are not known (no such fact in the title facts)"))
}

/// FSR's quality modes, as the title and the FidelityFX API number them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Native,
    Quality,
    Balanced,
    Performance,
    UltraPerformance,
}

impl Mode {
    /// `VICTORY_DLSS_MODE`: `native`, `quality`, `balanced`, `performance`,
    /// `ultra`; unset or `title` leaves the title's own pick, unchanged (with
    /// the launcher's settings the title already picks FSR, quality: 1280x720
    /// up to 1920x1080).
    pub(super) fn from_env() -> Result<Option<Mode>> {
        Self::parse(&std::env::var("VICTORY_DLSS_MODE").unwrap_or_else(|_| "title".into()))
    }

    /// The names of `VICTORY_DLSS_MODE`. `victory_gpu::streamline` reads the
    /// same variable with the long spelling (`ultraperformance`), so both
    /// spellings of the last mode are taken here, as it takes `ultra`: with
    /// one only, the other parser refused the value and the run did not start
    /// (or, here, ultra performance could not be chosen at all).
    fn parse(set: &str) -> Result<Option<Mode>> {
        Ok(Some(match set.trim().to_ascii_lowercase().as_str() {
            "title" => return Ok(None),
            "native" | "dlaa" => Mode::Native,
            "quality" => Mode::Quality,
            "balanced" => Mode::Balanced,
            "performance" => Mode::Performance,
            "ultra" | "ultraperformance" | "ultra-performance" | "ultra_performance" => Mode::UltraPerformance,
            other => anyhow::bail!("VICTORY_DLSS_MODE={other}: not a mode (native, quality, balanced, performance, ultra, title)"),
        }))
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Mode::Native => "native",
            Mode::Quality => "quality",
            Mode::Balanced => "balanced",
            Mode::Performance => "performance",
            Mode::UltraPerformance => "ultra",
        }
    }

    fn number(self) -> u8 {
        self as u8
    }

    /// The render size over the output size, per dimension.
    fn scale(self) -> f32 {
        match self {
            Mode::Native => 1.0,
            Mode::Quality => 2.0 / 3.0,
            Mode::Balanced => 1.0 / 1.7,
            Mode::Performance => 0.5,
            Mode::UltraPerformance => 1.0 / 3.0,
        }
    }
}

/// Makes the title pick FSR, at `mode`'s render size.
pub(super) fn prepare(image: &mut PreparedImage, mode: Mode) -> Result<()> {
    ensure!(
        image.is_known_build(),
        "VICTORY_DLSS_MODE: the places to change are known only for the build the title facts name (`image.build`), and this is not it; VICTORY_DLSS_MODE=title leaves the title's own pick"
    );
    let (pick, mode_at, native_load, scaled_load) = (place("upscale.pick")?, place("upscale.mode")?, place("upscale.native")?, place("upscale.scaled")?);
    ensure!(*field::<8>(image, pick)? == stock::<8>("upscale.pick")?, "unexpected bytes in the renderer pick");
    ensure!(*field::<14>(image, mode_at)? == stock::<14>("upscale.mode")?, "unexpected bytes in the FSR mode");
    ensure!(*field::<10>(image, native_load)? == stock::<10>("upscale.native")?, "unexpected bytes in the native scale");
    ensure!(*field::<8>(image, scaled_load)? == stock::<8>("upscale.scaled")?, "unexpected bytes in the FSR scale");
    // `mov eax, 7` and three `nop`s.
    *field::<8>(image, pick)? = [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90];
    // `mov eax, mode`, then the store of it and the jump to the scaled load, as the title's facts have them.
    let mut recorded = [0xb8, mode.number(), 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    recorded[5..].copy_from_slice(&stock::<9>("upscale.mode_tail")?);
    *field::<14>(image, mode_at)? = recorded;
    // The scale in the native load's operand, which the jump skips, and the
    // scaled load pointed at it (relative to the end of its 8 bytes).
    let literal = native_load + 4;
    *field::<4>(image, literal)? = mode.scale().to_le_bytes();
    let displacement = literal as i32 - (scaled_load as i32 + 8);
    *field::<4>(image, scaled_load + 4)? = displacement.to_le_bytes();
    println!("upscaler       FSR served by DLSS, {} (render scale {:.3})", mode.name(), mode.scale());
    Ok(())
}

fn field<const N: usize>(image: &mut PreparedImage, rva: u32) -> Result<&mut [u8; N]> {
    let offset = image.info.rva_to_file_offset(rva).context("a place outside the image")? as usize;
    image
        .bytes
        .get_mut(offset..offset + N)
        .context("a place past the end of the image")?
        .try_into()
        .context("a place of another length")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_spellings_of_ultra_performance_are_taken() {
        for name in ["ultra", "ultraperformance", "Ultra-Performance", " ultra_performance "] {
            assert_eq!(Mode::parse(name).unwrap(), Some(Mode::UltraPerformance), "{name}");
        }
        assert_eq!(Mode::parse("title").unwrap(), None);
        assert_eq!(Mode::parse("dlaa").unwrap(), Some(Mode::Native));
        assert!(Mode::parse("ultra-quality").is_err());
    }

    /// With the title's executable (`VICTORY_UPSCALE_TEST_IMAGE`) and its facts: the scaled
    /// load reads the mode's scale, and the jump lands on it.
    #[test]
    fn the_scaled_load_reads_the_modes_scale() {
        let Some(path) = std::env::var_os("VICTORY_UPSCALE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let (mode_at, scaled_load) = (place("upscale.mode").unwrap(), place("upscale.scaled").unwrap());
        for mode in [Mode::Native, Mode::Quality, Mode::Balanced, Mode::Performance, Mode::UltraPerformance] {
            let mut image = victory_loader::prepare(&bytes).unwrap();
            prepare(&mut image, mode).unwrap();
            let disp = i32::from_le_bytes(*field::<4>(&mut image, scaled_load + 4).unwrap());
            let at = (scaled_load + 8).wrapping_add_signed(disp);
            assert_eq!(f32::from_le_bytes(*field::<4>(&mut image, at).unwrap()), mode.scale());
            let recorded = *field::<14>(&mut image, mode_at).unwrap();
            assert_eq!(mode_at + 14 + u32::from(recorded[13]), scaled_load);
        }
    }
}
