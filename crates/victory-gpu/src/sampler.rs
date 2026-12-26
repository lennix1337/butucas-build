//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use windows::Win32::Graphics::Direct3D12::*;

/// Whether the device filters anisotropically with point mips (`D3D12_OPTIONS19`), asked once. A runtime that does
/// not know the query answers no. The translated shaders' own samplers and the title's heap samplers both ask.
pub(crate) fn aniso_point_mip(device: &ID3D12Device) -> bool {
    static HAS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS.get_or_init(|| {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
        // SAFETY: the feature query writes the structure of the given size.
        unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS19, (&raw mut options).cast(), size_of_val(&options) as u32) }.is_ok()
            && options.AnisoFilterWithPointMipSupported.as_bool()
    })
}

/// The quality switches of the samplers, read once.
///
/// `VICTORY_UPSCALE_MIP_BIAS=<lod>|auto` (off by default): adds this LOD bias
/// to the samplers of the scene's materials. The title draws at a fraction of
/// the output and DLSS rebuilds the rest, so textures read with a bias of
/// log2(render/output) keep the detail DLSS can then resolve. `auto` takes the
/// bias from `VICTORY_DLSS_MODE` (quality -0.585, balanced -0.786, performance
/// -1, ultra -1.585). A sampler that already has a bias is left alone.
///
/// `VICTORY_FORCE_ANISO=<2..16>` (off by default): the material samplers
/// become anisotropic with at least this many samples.
///
/// A material sampler is told from the others by its description: a
/// non-comparison filter with linear mips and a linear minification (or
/// anisotropic), more than one mip, and wrap or mirror addressing (an
/// anisotropic one in any addressing). Point, comparison (shadow) and
/// clamped trilinear samplers (UI, post, pyramids, look-up tables) stay as the
/// title made them. Both leave every sampler untouched when unset.
struct Quality {
    bias: f32,
    aniso: u32,
}

fn quality() -> &'static Quality {
    static Q: std::sync::OnceLock<Quality> = std::sync::OnceLock::new();
    Q.get_or_init(|| {
        let bias = match std::env::var("VICTORY_UPSCALE_MIP_BIAS").ok().as_deref() {
            None | Some("") => 0.0,
            Some("auto") => match std::env::var("VICTORY_DLSS_MODE").ok().as_deref() {
                Some("performance") => -1.0,
                Some("balanced") => -0.786,
                Some("ultraperformance" | "ultra") => -1.585,
                Some("dlaa") => 0.0,
                _ => -0.585,
            },
            Some(v) => v.parse::<f32>().unwrap_or(0.0).clamp(-4.0, 0.0),
        };
        let aniso = std::env::var("VICTORY_FORCE_ANISO")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .map_or(0, |n| n.clamp(0, 16));
        if bias != 0.0 || aniso > 1 {
            tracing::info!(bias, aniso, "samplers: material samplers get a mip bias and a forced anisotropy");
        }
        Quality { bias, aniso }
    })
}

/// The filter, LOD bias and anisotropy a sampler gets under the quality
/// switches (see [`Quality`]); the arguments come back unchanged for a
/// sampler that is not a material's or with the switches unset. Same for
/// every route that makes a host sampler: the title's heap samplers, the
/// stages' static samplers and the replay's.
pub(crate) fn tuned(
    filter: i32,
    address: [i32; 2],
    max_lod: f32,
    bias: f32,
    aniso: u32,
) -> (i32, f32, u32) {
    let q = quality();
    if q.bias == 0.0 && q.aniso <= 1 {
        return (filter, bias, aniso);
    }
    let anisotropic = filter & 0x55 == 0x55;
    let linear_min = filter & 0x10 != 0;
    let linear_mip = filter & 0x1 != 0;
    let plain = (filter >> 7) & 3 == 0;
    let wraps = address.iter().all(|a| matches!(a, 1 | 2));
    let material = plain && max_lod > 0.0 && linear_mip && (anisotropic || (linear_min && wraps));
    if !material {
        return (filter, bias, aniso);
    }
    let bias = if bias == 0.0 { q.bias } else { bias };
    if q.aniso > 1 {
        (0x55, bias, aniso.max(q.aniso))
    } else {
        (filter, bias, aniso)
    }
}

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3. The title's own converter writes 1 for a
    /// linear filter, 3 for an anisotropic one and 2 for a point one, with an anisotropy of 1 (read in its code).
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    border: [f32; 4],
}

impl Fields {
    /// `aniso_point_mip`: the host has the anisotropic filter with point mips ([`aniso_point_mip`]).
    fn host(&self, aniso_point_mip: bool) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        // The hardware takes more than one sample only up to the sampler's anisotropy: at 1 the anisotropic point
        // filter is a point filter and the anisotropic bilinear one a bilinear filter. The host's anisotropic filter
        // is linear whatever its maximum, so it is only for a sampler that asks for more than 1. The title's point
        // samplers come as anisotropic point at 1: taken for anisotropic, all of them were drawn bilinear.
        let aniso = (self.mag >= 2 || self.min >= 2) && self.anisotropy > 1;
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            0x55
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        let min_lod = finite_lod(self.min_lod, 0.0);
        // Without a mip filter the console clamps sampling to `min_lod`.
        let max_lod = if self.mip == 0 {
            min_lod
        } else {
            finite_lod(self.max_lod, min_lod).max(min_lod)
        };
        let bias = if self.bias.is_nan() {
            0.0
        } else {
            self.bias
                .clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
        };
        let anisotropy = if aniso { self.anisotropy.clamp(1, 16) } else { 1 };
        let (filter, bias, anisotropy) = tuned(
            (reduction << 7 | filter) as i32,
            [address_mode(self.address[0]).0, address_mode(self.address[1]).0],
            max_lod,
            bias,
            anisotropy,
        );
        // An anisotropic sampler keeps the console's point (or no) mip filter where the host has that filter
        // (0x54), as the translated shaders' own samplers do; elsewhere the mips stay linear. Applied after
        // `tuned`, so which samplers the quality switches take for materials does not change, and a forced
        // anisotropy keeps the linear mips it asks for. From the fork Clancy-Larp (d6e5fa8b4, GPL-3.0-or-later).
        let point_mips = aniso && self.mip != 2 && aniso_point_mip && quality().aniso <= 1;
        let filter = if point_mips { filter & !1 } else { filter };
        if point_mips {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::info!("samplers: the title has an anisotropic sampler with point mips; it keeps them"));
        }
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER(filter),
            AddressU: address_mode(self.address[0]),
            AddressV: address_mode(self.address[1]),
            AddressW: address_mode(self.address[2]),
            MipLODBias: bias,
            MaxAnisotropy: anisotropy,
            ComparisonFunc: if reduction == 1 {
                D3D12_COMPARISON_FUNC(self.compare as i32)
            } else {
                D3D12_COMPARISON_FUNC_NEVER
            },
            BorderColor: self.border,
            MinLOD: min_lod,
            MaxLOD: max_lod,
        }
    }
}

/// Maps a console address mode to host D3D12. Modes 1 to 5 are D3D12's own
/// values; the console numbers its extra ones 6 (half border),
/// 7 (mirror once border) and 8 (mirror once half border). With
/// `VICTORY_SAMPLER_MODES_FULL` set (off by default, read once) 7 and 8
/// become MIRROR_ONCE, as the compiled-sampler decoder in victory-shader
/// does (its table is indexed by the hardware's 0-based field, so the
/// numbers differ, the classes agree). Half border has no host form and the
/// decoder gives it CLAMP, so 6 stays CLAMP, as does any other value.
fn address_mode(mode: u32) -> D3D12_TEXTURE_ADDRESS_MODE {
    address_mode_with(mode, crate::asked_for!("VICTORY_SAMPLER_MODES_FULL"))
}

/// `address_mode` with the switch given, so the mapping can be tested.
fn address_mode_with(mode: u32, full: bool) -> D3D12_TEXTURE_ADDRESS_MODE {
    match mode {
        1..=5 => D3D12_TEXTURE_ADDRESS_MODE(mode as i32),
        7 | 8 if full => D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE,
        _ => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
    }
}

/// Sanitizes an LOD bound for D3D12, substituting `fallback` for `NaN` and clamping infinities.
fn finite_lod(value: f32, fallback: f32) -> f32 {
    if value.is_nan() {
        fallback
    } else {
        value.clamp(-D3D12_FLOAT32_MAX, D3D12_FLOAT32_MAX)
    }
}

/// The console's sampler flags (word 0), each with a name for the log. The
/// host sampler has no form for any of them: unnormalized coordinates,
/// truncated instead of rounded coordinates, a degamma override, the
/// pre-clamp of the bias, no cubemap wrap, the min-mip filter and the
/// anisotropy override all change how the hardware samples in ways a D3D12
/// sampler cannot ask for. So they are ignored, and a flag the title
/// actually sets is said once (release builds too), to show whether any
/// picture can depend on it.
const FLAGS: [(u32, &str); 8] = [
    (0x1, "unnormalized coordinates"),
    (0x2, "truncate coordinates"),
    (0x4, "truncate coordinates (mc)"),
    (0x8, "degamma override"),
    (0x10, "disable pre-clamp bias"),
    (0x20, "disable cubemap wrap"),
    (0x100, "min-mip filter"),
    (0x200, "anisotropy override"),
];

/// Flags already said, as a bit set. Any thread that makes a sampler.
static FLAGS_SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Says each flag of [`FLAGS`] the first time a description sets it. One
/// relaxed load for a description with no flag or none new.
fn note_flags(flags: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    if flags == 0 || flags & !FLAGS_SAID.load(Relaxed) == 0 {
        return;
    }
    let new = flags & !FLAGS_SAID.fetch_or(flags, Relaxed);
    for (bit, name) in FLAGS {
        if new & bit != 0 {
            tracing::warn!(
                flag = bit,
                name,
                flags,
                id = "E-GPU-SAMPLER-FLAGS-IGNORED",
                "a sampler description sets a console flag the host sampler cannot express: ignored"
            );
        }
    }
}

/// `VICTORY_SECONDARY_MIP_BIAS=0` leaves word 12 (the secondary bias) out of
/// the LOD bias, as before; on by default. The console adds that signed 1.4
/// field to the primary bias in the sampler, and the host sampler has one
/// bias, so a description that sets only the secondary one (distant signs
/// came out blurred) got none. Read once.
fn secondary_bias_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_SECONDARY_MIP_BIAS").map_or(true, |v| v.trim() != "0"))
}

/// The primary and secondary bias as one, from VODKA f5377c8
/// (GPL-3.0-or-later). The secondary is signed 1.4 (-2 to 31/16). Combined
/// before [`tuned`] runs, so a sampler that now has a bias is left alone by
/// the upscale switch like any other one that has a bias; a lone primary
/// stays as it was (including -0).
fn level_bias(primary: f32, secondary: f32, use_secondary: bool) -> f32 {
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    let secondary = if use_secondary { finite(secondary).clamp(-2.0, 31.0 / 16.0) } else { 0.0 };
    // the host clamp (and its NaN rule) in `Fields::host` still applies
    if secondary == 0.0 { primary } else { finite(primary) + secondary }
}

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
pub(crate) fn console(words: &[u32; 27], aniso_point_mip: bool) -> D3D12_SAMPLER_DESC {
    note_flags(words[0]);
    let f = |i: usize| f32::from_bits(words[i]);
    Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: level_bias(f(11), f(12), secondary_bias_enabled()),
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
    .host(aniso_point_mip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_descriptions_decode() {
        let mut w = [0u32; 27];
        w[1] = 1; // bilinear magnification
        w[2] = 0; // point minification
        w[3] = 2; // linear mips
        w[6..9].copy_from_slice(&[3, 3, 3]);
        w[10] = 1000.0f32.to_bits();
        let d = console(&w, false);
        assert_eq!(d.Filter.0, 0x5, "min point, mag and mip linear");
        assert_eq!(d.AddressW, D3D12_TEXTURE_ADDRESS_MODE_CLAMP);
        assert_eq!(d.MaxLOD, 1000.0);
        // A less-or-equal test makes a comparison sampler; never does not.
        w[16] = 4;
        assert_eq!(console(&w, false).Filter.0, 0x85);
        assert_eq!(console(&w, false).ComparisonFunc, D3D12_COMPARISON_FUNC_LESS_EQUAL);
        w[16] = 1;
        assert_eq!(console(&w, false).Filter.0, 0x5);
    }

    #[test]
    fn mip_none_clamps_to_min_lod_and_inverted_lod_range_clamps() {
        let mut w = [0u32; 27];
        w[3] = 0; // mip none
        w[9] = 3.0f32.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w, false);
        assert_eq!((d.MinLOD, d.MaxLOD), (3.0, 3.0));

        w[9] = f32::NAN.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w, false);
        assert_eq!((d.MinLOD, d.MaxLOD), (0.0, 0.0));

        w[9] = f32::INFINITY.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w, false);
        assert_eq!((d.MinLOD, d.MaxLOD), (D3D12_FLOAT32_MAX, D3D12_FLOAT32_MAX));

        w[3] = 2; // linear mips
        w[9] = 4.0f32.to_bits();
        w[10] = 1.0f32.to_bits();
        let d = console(&w, false);
        assert_eq!((d.MinLOD, d.MaxLOD), (4.0, 4.0));

        w[9] = f32::NAN.to_bits();
        w[10] = f32::INFINITY.to_bits();
        let d = console(&w, false);
        assert_eq!((d.MinLOD, d.MaxLOD), (0.0, D3D12_FLOAT32_MAX));

        w[9] = 2.5f32.to_bits();
        w[10] = f32::NAN.to_bits();
        let d = console(&w, false);
        assert_eq!((d.MinLOD, d.MaxLOD), (2.5, 2.5));

        w[9] = f32::NEG_INFINITY.to_bits();
        w[10] = f32::NEG_INFINITY.to_bits();
        let d = console(&w, false);
        assert_eq!(
            (d.MinLOD, d.MaxLOD),
            (-D3D12_FLOAT32_MAX, -D3D12_FLOAT32_MAX)
        );
    }

    #[test]
    fn anisotropic_point_mips_where_the_host_has_them() {
        let mut w = [0u32; 27];
        (w[1], w[2], w[13]) = (3, 3, 8);
        w[10] = 12.0f32.to_bits();
        for (mip, with, without) in [(0, 0x54, 0x55), (1, 0x54, 0x55), (2, 0x55, 0x55)] {
            w[3] = mip;
            assert_eq!(console(&w, true).Filter.0, with, "mip {mip}");
            assert_eq!(console(&w, false).Filter.0, without, "mip {mip}");
        }
        // comparison and reduction bits stay
        (w[3], w[16]) = (1, 4);
        assert_eq!(console(&w, true).Filter.0, 0xd4);
        // a sampler that is not anisotropic is as before
        (w[1], w[2], w[3], w[16]) = (1, 1, 2, 0);
        assert_eq!(console(&w, true).Filter, console(&w, false).Filter);
    }

    #[test]
    fn anisotropy_of_one_leaves_the_filter_point_or_bilinear() {
        let mut w = [0u32; 27];
        w[10] = 12.0f32.to_bits();
        // the words the title's converter writes: point, bilinear and anisotropic, each with point and linear mips
        for (xy, anisotropy, filters) in [(2, 1, [0x00, 0x01]), (1, 1, [0x14, 0x15]), (3, 1, [0x14, 0x15]), (3, 8, [0x54, 0x55])] {
            (w[1], w[2], w[13]) = (xy, xy, anisotropy);
            for (mip, filter) in [1, 2].into_iter().zip(filters) {
                w[3] = mip;
                let d = console(&w, true);
                assert_eq!((d.Filter.0, d.MaxAnisotropy), (filter, anisotropy), "xy {xy} mip {mip}");
            }
        }
        // linear magnification, point minification
        (w[1], w[2], w[3], w[13]) = (1, 2, 1, 1);
        assert_eq!(console(&w, true).Filter.0, 0x04);
    }

    #[test]
    fn extra_address_modes_map_only_with_the_switch() {
        for mode in [6, 7, 8, 9] {
            assert_eq!(address_mode_with(mode, false), D3D12_TEXTURE_ADDRESS_MODE_CLAMP);
        }
        assert_eq!(address_mode_with(6, true), D3D12_TEXTURE_ADDRESS_MODE_CLAMP);
        assert_eq!(address_mode_with(7, true), D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE);
        assert_eq!(address_mode_with(8, true), D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE);
        assert_eq!(address_mode_with(4, true), D3D12_TEXTURE_ADDRESS_MODE_BORDER);
    }

    #[test]
    fn bias_address_and_comparison_stay_in_host_bounds() {
        let mut w = [0u32; 27];
        w[6..9].copy_from_slice(&[0, 6, 3]);
        w[11] = 24.0f32.to_bits();
        w[16] = 99;
        let d = console(&w, false);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MAX);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [D3D12_TEXTURE_ADDRESS_MODE_CLAMP; 3]
        );
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);

        w[11] = (-24.0f32).to_bits();
        w[5] = 1; // minimum reduction
        w[16] = 4; // less-or-equal, ignored when reduction != 1
        let d = console(&w, false);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MIN);
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);

        w[11] = f32::NAN.to_bits();
        w[5] = 0; // plain mode, reduction == 1 from compare == 4
        w[6..9].copy_from_slice(&[1, 4, 5]);
        w[16] = 4;
        let d = console(&w, false);
        assert_eq!(d.MipLODBias, 0.0);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [
                D3D12_TEXTURE_ADDRESS_MODE_WRAP,
                D3D12_TEXTURE_ADDRESS_MODE_BORDER,
                D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE,
            ]
        );
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_LESS_EQUAL);
    }
}
