//! What does not need the library: the switches, which DLSS mode a title's
//! render and output sizes call for, the FidelityFX states and flags as the
//! host and Streamline read them, and the camera constants built from what an
//! upscaling names.

use super::abi;

/// `VICTORY_DLSS_MODE`: the render scale asked for (the title's renderer is
/// patched to it, see the app's `native_1440p::prepare_upscaler`), named as
/// DLSS names its modes. `ultra` is the short name the NGX path's own parser
/// (`apps/victory/src/upscale.rs`) takes: both parsers read the one variable,
/// so each takes the other's names. `title` is the NGX path's name for the
/// title's own pick, which with the launcher's settings is FSR at quality, so
/// here it is quality: refused, it stopped the run the other parser had told
/// to use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Dlaa,
    Quality,
    Balanced,
    Performance,
    UltraPerformance,
}

impl Mode {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "dlaa" | "native" => Mode::Dlaa,
            "quality" | "title" => Mode::Quality,
            "balanced" => Mode::Balanced,
            "performance" => Mode::Performance,
            "ultraperformance" | "ultra-performance" | "ultra_performance" | "ultra" => Mode::UltraPerformance,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Dlaa => "dlaa",
            Mode::Quality => "quality",
            Mode::Balanced => "balanced",
            Mode::Performance => "performance",
            Mode::UltraPerformance => "ultraperformance",
        }
    }

    /// The render size over the output size (DLSS's ratios).
    pub fn scale(self) -> f32 {
        match self {
            Mode::Dlaa => 1.0,
            Mode::Quality => 2.0 / 3.0,
            Mode::Balanced => 0.58,
            Mode::Performance => 0.5,
            Mode::UltraPerformance => 1.0 / 3.0,
        }
    }

    /// The FidelityFX quality mode of the same ratio (native AA, quality,
    /// balanced, performance, ultra performance), which the title notes.
    pub fn ffx_mode(self) -> u8 {
        match self {
            Mode::Dlaa => 0,
            Mode::Quality => 1,
            Mode::Balanced => 2,
            Mode::Performance => 3,
            Mode::UltraPerformance => 4,
        }
    }

    /// The `sl::DLSSMode` of the same ratio.
    pub fn sl_mode(self) -> u32 {
        match self {
            Mode::Dlaa => abi::DLSS_DLAA,
            Mode::Quality => abi::DLSS_MAX_QUALITY,
            Mode::Balanced => abi::DLSS_BALANCED,
            Mode::Performance => abi::DLSS_MAX_PERFORMANCE,
            Mode::UltraPerformance => abi::DLSS_ULTRA_PERFORMANCE,
        }
    }

    /// The render size the title makes of `output` at this scale (it
    /// truncates, as the title's own sizing code does).
    pub fn render_size(self, output: [u32; 2]) -> [u32; 2] {
        if self == Self::Dlaa { output } else { output.map(|v| (v as f32 * self.scale()) as u32) }
    }
}

/// `VICTORY_DLSS_PRESET`: the DLSS model for every mode (`sl::DLSSPreset`).
pub fn preset(name: &str) -> Option<u32> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "" | "default" => 0,
        "e" => 5,
        "f" => 6,
        "j" => 10,
        "k" => 11,
        "l" => 12,
        "m" => 13,
        _ => return None,
    })
}

/// The name of a `sl::DLSSMode`.
pub fn sl_mode_name(mode: u32) -> &'static str {
    match mode {
        abi::DLSS_OFF => "off",
        abi::DLSS_MAX_PERFORMANCE => "performance",
        abi::DLSS_BALANCED => "balanced",
        abi::DLSS_MAX_QUALITY => "quality",
        abi::DLSS_ULTRA_PERFORMANCE => "ultra performance",
        abi::DLSS_ULTRA_QUALITY => "ultra quality",
        abi::DLSS_DLAA => "DLAA",
        _ => "?",
    }
}

/// The DLSS modes tried for a render size, smallest render size first: the library is asked for a
/// mode's optimal size only until one holds the title's render (a mode it does not support answers
/// 0 x 0 and logs a warning each time it is asked).
pub const MODES: [u32; 6] = [
    abi::DLSS_ULTRA_PERFORMANCE,
    abi::DLSS_MAX_PERFORMANCE,
    abi::DLSS_BALANCED,
    abi::DLSS_MAX_QUALITY,
    abi::DLSS_ULTRA_QUALITY,
    abi::DLSS_DLAA,
];

/// The DLSS mode for a title that renders `render` for an output of
/// `output`: of the modes whose optimal render size (`optimal`, from the
/// library) holds `render` (DLSS makes its feature for that size and takes
/// smaller ones as a sub-rectangle), the one with the smallest.
pub fn pick_mode(render: [u32; 2], output: [u32; 2], optimal: impl Fn(u32) -> Option<[u32; 2]>) -> Option<u32> {
    if render[0] == 0 || render[1] == 0 || render[0] > output[0] || render[1] > output[1] {
        return None;
    }
    MODES
        .iter()
        .filter_map(|&mode| optimal(mode).map(|size| (mode, size)))
        .filter(|&(_, size)| size[0] >= render[0] && size[1] >= render[1] && size[0] <= output[0] && size[1] <= output[1])
        .min_by_key(|&(_, size)| u64::from(size[0]) * u64::from(size[1]))
        .map(|(mode, _)| mode)
}

// FidelityFX API upscale flags (`FFX_UPSCALE_ENABLE_*`).
pub const FFX_HIGH_DYNAMIC_RANGE: u32 = 1 << 0;
pub const FFX_DISPLAY_RESOLUTION_MOTION_VECTORS: u32 = 1 << 1;
pub const FFX_MOTION_VECTORS_JITTER_CANCELLATION: u32 = 1 << 2;
pub const FFX_DEPTH_INVERTED: u32 = 1 << 3;
pub const FFX_DEPTH_INFINITE: u32 = 1 << 4;
pub const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

/// A FidelityFX resource state as the host resource state it means (as the
/// PC backend reads it); `None` for generic read and indirect arguments,
/// which a texture DLSS reads cannot be in. (From DexNom's `fidelityfx.rs`.)
pub fn host_state(state: u32) -> Option<u32> {
    Some(match state {
        0x1 | 0x80 => 0,  // common, present
        0x2 => 0x8,       // unordered access
        0x4 => 0x40,      // compute read
        0x8 => 0x80,      // pixel read
        0xc => 0xc0,      // both
        0x10 => 0x800,    // copy source
        0x20 => 0x400,    // copy destination
        0x100 => 0x4,     // render target
        0x200 => 0x10,    // depth write
        _ => return None, // generic read, indirect arguments
    })
}

/// The host state DLSS is told an input is in: the one the title gave, or,
/// where that cannot be a texture's, shader resource.
pub fn input_state(ffx_state: u32) -> u32 {
    host_state(ffx_state).filter(|&s| s != 0x800 && s != 0x400 && s != 0).unwrap_or(0xc0)
}

/// The host state DLSS is told the output is in: the one the title gave if
/// that is unordered access, else unordered access.
pub fn output_state(ffx_state: u32) -> u32 {
    host_state(ffx_state).filter(|&s| s == 0x8).unwrap_or(0x8)
}

/// What an upscaling says of the camera, and of how to read its inputs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DispatchView {
    /// The independently certified view of the exact upscaling dispatch.
    pub current: crate::fg_cam::Mat,
    /// Monotonically increasing dispatch number within the created context.
    pub dispatch: u64,
    /// Unique context lifetime identity (not a reused address).
    pub stream: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub jitter: [f32; 2],
    /// Multiplies the motion vectors into render pixels (FidelityFX).
    pub motion_scale: [f32; 2],
    pub render: [u32; 2],
    pub output: [u32; 2],
    pub near: f32,
    pub far: f32,
    pub fov_y: f32,
    pub reset: bool,
    /// The context's creation flags (`FFX_*` above).
    pub flags: u32,
    /// Views sampled on the dispatching thread, before its title memory can change.
    pub view: Option<crate::fg_cam::Views>,
    /// Exact current view from a certified dispatch record; no inferred previous view.
    pub dispatch_view: Option<DispatchView>,
}

impl Camera {
    pub fn depth_inverted(&self) -> bool {
        self.flags & FFX_DEPTH_INVERTED != 0
    }

    pub fn display_motion_vectors(&self) -> bool {
        self.flags & FFX_DISPLAY_RESOLUTION_MOTION_VECTORS != 0
    }

    /// The camera with its nearer plane as the near one. FidelityFX takes
    /// the two distances in either order (its upscaler reads the smaller as
    /// the near plane and lets the inverted-depth flag say which end of the
    /// depth range it is), and the title, whose depth is inverted, names the
    /// far plane first (near 10000, far 0.15 in the first dispatch of
    /// 2026-11-26). Streamline's constants name them as they are.
    pub fn planes_in_order(&self) -> Camera {
        let mut camera = *self;
        if self.near > self.far && self.far > 0.0 {
            (camera.near, camera.far) = (self.far, self.near);
        }
        camera
    }

    /// The size the motion vectors cover.
    pub fn motion_size(&self) -> [u32; 2] {
        if self.display_motion_vectors() { self.output } else { self.render }
    }

    /// Streamline's motion vector scale: it multiplies by the render size
    /// itself before handing the scale to DLSS, which then gets FidelityFX's
    /// scale back.
    pub fn mvec_scale(&self, multiplier: [f32; 2]) -> [f32; 2] {
        let size = self.motion_size();
        [0, 1].map(|i| self.motion_scale[i] * multiplier[i] / size[i].max(1) as f32)
    }

    /// The common constants of a frame. The title names no camera matrices:
    /// the projection is made of the field of view, the aspect and the depth
    /// range it gives; camera motion is in the motion vectors, so the
    /// clip-to-previous-clip matrices stay the identity and the camera stands
    /// at the origin looking down +z.
    pub fn constants(&self, jitter_multiplier: [f32; 2], mvec_multiplier: [f32; 2]) -> abi::Constants {
        let aspect = self.render[0].max(1) as f32 / self.render[1].max(1) as f32;
        let view_to_clip = projection(self.near, self.far, self.fov_y, aspect, self.depth_inverted());
        let clip_to_view = invert(&view_to_clip).unwrap_or(IDENTITY);
        abi::Constants {
            base: abi::BaseStructure::new(abi::CONSTANTS, 2),
            camera_view_to_clip: view_to_clip,
            clip_to_camera_view: clip_to_view,
            clip_to_lens_clip: IDENTITY,
            clip_to_prev_clip: IDENTITY,
            prev_clip_to_clip: IDENTITY,
            jitter_offset: [self.jitter[0] * jitter_multiplier[0], self.jitter[1] * jitter_multiplier[1]],
            mvec_scale: self.mvec_scale(mvec_multiplier),
            camera_pinhole_offset: [0.0, 0.0],
            camera_pos: [0.0, 0.0, 0.0],
            camera_up: [0.0, 1.0, 0.0],
            camera_right: [1.0, 0.0, 0.0],
            camera_fwd: [0.0, 0.0, 1.0],
            camera_near: self.near,
            camera_far: self.far,
            camera_fov: self.fov_y,
            camera_aspect_ratio: aspect,
            motion_vectors_invalid_value: 0.0,
            depth_inverted: abi::boolean(self.depth_inverted()),
            camera_motion_included: abi::TRUE,
            motion_vectors_3d: abi::FALSE,
            reset: abi::boolean(self.reset),
            orthographic_projection: abi::FALSE,
            motion_vectors_dilated: abi::FALSE,
            motion_vectors_jittered: abi::boolean(self.flags & FFX_MOTION_VECTORS_JITTER_CANCELLATION != 0),
            min_relative_linear_depth_object_separation: 40.0,
        }
    }

    /// FG requires a usable projection and finite frame inputs. Keep SR's
    /// existing constants path unchanged; an invalid FG frame is untagged.
    pub fn fg_constants(&self, jitter: [f32; 2], mvec: [f32; 2]) -> Option<abi::Constants> {
        if self.near.is_nan() || self.far.is_nan() || self.render.contains(&0) || self.output.contains(&0) {
            return None;
        }
        let camera = self.planes_in_order();
        if !(camera.near.is_finite() && camera.near > 0.0 && camera.near < camera.far.min(1e30)
            && camera.fov_y > 0.0 && camera.fov_y < std::f32::consts::PI) {
            return None;
        }
        let mut constants = camera.constants(jitter, mvec);
        constants.camera_far = camera.far.min(1e30);
        // The ordinary finite projection is already correct. Reject a
        // singular/overflowed projection instead of supplying its identity fallback.
        constants.clip_to_camera_view = invert(&constants.camera_view_to_clip)?;
        if !constants.camera_view_to_clip.iter().chain(&constants.clip_to_camera_view).flatten()
            .chain(&constants.jitter_offset).chain(&constants.mvec_scale).all(|v| v.is_finite()) {
            return None;
        }
        Some(constants)
    }
}

/// The last successfully tagged and enabled frame's extents, including the
/// actual back buffer. A gap (None) or size change starts fresh history.
pub type FgSizes = [[u32; 2]; 4];

pub fn fg_reset(previous: Option<FgSizes>, current: FgSizes, title_reset: bool) -> bool {
    title_reset || previous != Some(current)
}

/// Camera and projection of the last frame accepted by FG, not merely dispatched.
#[derive(Clone, Copy)]
pub(crate) struct FgView {
    view: crate::fg_cam::Mat,
    projection: abi::Float4x4,
    inverse_projection: abi::Float4x4,
    dispatch: Option<(u64, u64)>,
    present: u64,
}

pub(crate) fn fg_camera(constants: &mut abi::Constants, view: Option<crate::fg_cam::Views>, dispatch: Option<DispatchView>, previous: Option<FgView>, reset: bool, present: u64, require_certified: bool) -> Option<FgView> {
    use crate::fg_cam::{invert, mul, pose, same};
    let certified = dispatch.map(|d| (d.stream, d.dispatch));
    // An updater pair can have the same projection as another selected
    // postfx record. On a certified read refusal, its identity is unknown.
    let legacy = if require_certified { None } else { view.filter(|v| v.told_apart).map(|v| v.current) };
    let current = dispatch.map(|d| d.current).or(legacy).and_then(|matrix| {
        let (pos, right, up, fwd) = pose(&matrix)?;
        if ![pos, right, up, fwd].iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        constants.camera_pos = pos;
        constants.camera_right = right;
        constants.camera_up = up;
        constants.camera_fwd = fwd;
        Some(FgView { view: matrix, projection: constants.camera_view_to_clip, inverse_projection: constants.clip_to_camera_view, dispatch: certified, present })
    });
    let mut cut = reset || current.is_some() != previous.is_some() || (require_certified && current.is_none());
    if let (Some(now), Some(prev)) = (current, previous) {
        // Certified dispatch history is tied to consecutive accepted presents
        // and the same context incarnation. Never mix it with updater history.
        cut |= prev.present.checked_add(1) != Some(present);
        cut |= match (now.dispatch, prev.dispatch) {
            (Some((stream, dispatch)), Some((old_stream, old_dispatch))) =>
                stream != old_stream || old_dispatch.checked_add(1) != Some(dispatch),
            (None, None) => !view.is_some_and(|v| same(&v.previous, &prev.view)),
            _ => true,
        };
        if !cut {
            let transforms = invert(&now.view).zip(invert(&prev.view)).map(|(now_inv, prev_inv)| {
                (mul(&mul(&now.inverse_projection, &mul(&now_inv, &prev.view)), &prev.projection),
                 mul(&mul(&prev.inverse_projection, &mul(&prev_inv, &now.view)), &now.projection))
            });
            if let Some((to, from)) = transforms.filter(|(a, b)| a.iter().chain(b).flatten().all(|v| v.is_finite())) {
                constants.clip_to_prev_clip = to;
                constants.prev_clip_to_clip = from;
            } else {
                cut = true;
            }
        }
    }
    constants.reset = abi::boolean(cut);
    current
}

pub const IDENTITY: abi::Float4x4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// A left-handed perspective projection in Streamline's layout (row vectors,
/// rows as stored): depth 0 at `near` and 1 at `far`, or reversed; a far
/// plane past 1e30 (or not finite) is at infinity. Degenerate inputs give
/// the identity.
pub fn projection(near: f32, far: f32, fov_y: f32, aspect: f32, inverted: bool) -> abi::Float4x4 {
    if !(near > 0.0 && fov_y > 0.0 && fov_y < std::f32::consts::PI && aspect > 0.0) || near.is_nan() {
        return IDENTITY;
    }
    let y = 1.0 / (fov_y * 0.5).tan();
    let x = y / aspect;
    let infinite = !far.is_finite() || far > 1e30 || far <= near;
    let (a, b) = match (infinite, inverted) {
        (false, false) => (far / (far - near), -near * far / (far - near)),
        (false, true) => (near / (near - far), far * near / (far - near)),
        (true, false) => (1.0, -near),
        (true, true) => (0.0, near),
    };
    [[x, 0.0, 0.0, 0.0], [0.0, y, 0.0, 0.0], [0.0, 0.0, a, 1.0], [0.0, 0.0, b, 0.0]]
}

/// A 4x4 inverse by cofactors; `None` if singular.
pub fn invert(m: &abi::Float4x4) -> Option<abi::Float4x4> {
    let a: [f64; 16] = std::array::from_fn(|i| f64::from(m[i / 4][i % 4]));
    let mut inv = [0f64; 16];
    inv[0] = a[5] * a[10] * a[15] - a[5] * a[11] * a[14] - a[9] * a[6] * a[15] + a[9] * a[7] * a[14] + a[13] * a[6] * a[11]
        - a[13] * a[7] * a[10];
    inv[4] = -a[4] * a[10] * a[15] + a[4] * a[11] * a[14] + a[8] * a[6] * a[15] - a[8] * a[7] * a[14] - a[12] * a[6] * a[11]
        + a[12] * a[7] * a[10];
    inv[8] = a[4] * a[9] * a[15] - a[4] * a[11] * a[13] - a[8] * a[5] * a[15] + a[8] * a[7] * a[13] + a[12] * a[5] * a[11]
        - a[12] * a[7] * a[9];
    inv[12] = -a[4] * a[9] * a[14] + a[4] * a[10] * a[13] + a[8] * a[5] * a[14] - a[8] * a[6] * a[13] - a[12] * a[5] * a[10]
        + a[12] * a[6] * a[9];
    inv[1] = -a[1] * a[10] * a[15] + a[1] * a[11] * a[14] + a[9] * a[2] * a[15] - a[9] * a[3] * a[14] - a[13] * a[2] * a[11]
        + a[13] * a[3] * a[10];
    inv[5] = a[0] * a[10] * a[15] - a[0] * a[11] * a[14] - a[8] * a[2] * a[15] + a[8] * a[3] * a[14] + a[12] * a[2] * a[11]
        - a[12] * a[3] * a[10];
    inv[9] = -a[0] * a[9] * a[15] + a[0] * a[11] * a[13] + a[8] * a[1] * a[15] - a[8] * a[3] * a[13] - a[12] * a[1] * a[11]
        + a[12] * a[3] * a[9];
    inv[13] = a[0] * a[9] * a[14] - a[0] * a[10] * a[13] - a[8] * a[1] * a[14] + a[8] * a[2] * a[13] + a[12] * a[1] * a[10]
        - a[12] * a[2] * a[9];
    inv[2] = a[1] * a[6] * a[15] - a[1] * a[7] * a[14] - a[5] * a[2] * a[15] + a[5] * a[3] * a[14] + a[13] * a[2] * a[7]
        - a[13] * a[3] * a[6];
    inv[6] = -a[0] * a[6] * a[15] + a[0] * a[7] * a[14] + a[4] * a[2] * a[15] - a[4] * a[3] * a[14] - a[12] * a[2] * a[7]
        + a[12] * a[3] * a[6];
    inv[10] = a[0] * a[5] * a[15] - a[0] * a[7] * a[13] - a[4] * a[1] * a[15] + a[4] * a[3] * a[13] + a[12] * a[1] * a[7]
        - a[12] * a[3] * a[5];
    inv[14] = -a[0] * a[5] * a[14] + a[0] * a[6] * a[13] + a[4] * a[1] * a[14] - a[4] * a[2] * a[13] - a[12] * a[1] * a[6]
        + a[12] * a[2] * a[5];
    inv[3] = -a[1] * a[6] * a[11] + a[1] * a[7] * a[10] + a[5] * a[2] * a[11] - a[5] * a[3] * a[10] - a[9] * a[2] * a[7]
        + a[9] * a[3] * a[6];
    inv[7] = a[0] * a[6] * a[11] - a[0] * a[7] * a[10] - a[4] * a[2] * a[11] + a[4] * a[3] * a[10] + a[8] * a[2] * a[7]
        - a[8] * a[3] * a[6];
    inv[11] = -a[0] * a[5] * a[11] + a[0] * a[7] * a[9] + a[4] * a[1] * a[11] - a[4] * a[3] * a[9] - a[8] * a[1] * a[7]
        + a[8] * a[3] * a[5];
    inv[15] = a[0] * a[5] * a[10] - a[0] * a[6] * a[9] - a[4] * a[1] * a[10] + a[4] * a[2] * a[9] + a[8] * a[1] * a[6]
        - a[8] * a[2] * a[5];
    let det = a[0] * inv[0] + a[1] * inv[4] + a[2] * inv[8] + a[3] * inv[12];
    if det.abs() < 1e-30 || !det.is_finite() {
        return None;
    }
    Some(std::array::from_fn(|r| std::array::from_fn(|c| (inv[r * 4 + c] / det) as f32)))
}

/// `"x,y"` as two multipliers (`VICTORY_DLSS_JITTER`, `VICTORY_DLSS_MV`):
/// what a run may have to flip; unset or malformed is `[1, 1]`.
pub fn pair(value: Option<&str>) -> [f32; 2] {
    let Some(value) = value else { return [1.0, 1.0] };
    let mut parts = value.split(',').map(|p| p.trim().parse::<f32>());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Ok(x)), Some(Ok(y)), None) if x.is_finite() && y.is_finite() => [x, y],
        _ => [1.0, 1.0],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_short_name_of_ultra_performance_is_taken() {
        for name in ["ultra", "ultraperformance", "Ultra-Performance", " ultra_performance "] {
            assert_eq!(Mode::from_name(name), Some(Mode::UltraPerformance), "{name}");
        }
        assert_eq!(Mode::from_name("ultra-quality"), None);
    }

    /// DLSS's optimal render sizes for a 2560x1440 output, as the 310 SDK
    /// reports them (ultra quality has none).
    fn optimal_1440p(mode: u32) -> Option<[u32; 2]> {
        Some(match mode {
            abi::DLSS_DLAA => [2560, 1440],
            abi::DLSS_MAX_QUALITY => [1707, 960],
            abi::DLSS_BALANCED => [1485, 835],
            abi::DLSS_MAX_PERFORMANCE => [1280, 720],
            abi::DLSS_ULTRA_PERFORMANCE => [853, 480],
            _ => return None,
        })
    }

    #[test]
    fn the_title_render_sizes_pick_their_mode() {
        let out = [2560, 1440];
        for (mode, sl) in [
            (Mode::Dlaa, abi::DLSS_DLAA),
            (Mode::Quality, abi::DLSS_MAX_QUALITY),
            (Mode::Balanced, abi::DLSS_BALANCED),
            (Mode::Performance, abi::DLSS_MAX_PERFORMANCE),
            (Mode::UltraPerformance, abi::DLSS_ULTRA_PERFORMANCE),
        ] {
            let render = mode.render_size(out);
            assert_eq!(pick_mode(render, out, optimal_1440p), Some(sl), "{mode:?} {render:?}");
            assert_eq!(mode.sl_mode(), sl);
            assert_eq!(Mode::from_name(mode.name()), Some(mode));
        }
        assert_eq!(Mode::Quality.render_size(out), [1706, 960]);
        assert_eq!(Mode::Balanced.render_size(out), [1484, 835]);
        assert_eq!(Mode::Dlaa.render_size([2559, 1439]), [2559, 1439]);
        assert_eq!(Mode::Dlaa.render_size([16_777_217, u32::MAX - 1]), [16_777_217, u32::MAX - 1]);
        // Series S: a 1280x720 scene for a 1920x1080 output is quality.
        let s = |mode: u32| optimal_1440p(mode).map(|[w, h]| [w * 3 / 4, h * 3 / 4]);
        assert_eq!(pick_mode([1280, 720], [1920, 1080], s), Some(abi::DLSS_MAX_QUALITY));
        // A size between modes takes the next larger one.
        assert_eq!(pick_mode([1600, 900], out, optimal_1440p), Some(abi::DLSS_MAX_QUALITY));
        // Nothing for a render larger than the output, or empty.
        assert_eq!(pick_mode([2561, 1440], out, optimal_1440p), None);
        assert_eq!(pick_mode([0, 1440], out, optimal_1440p), None);
        assert_eq!(pick_mode([1280, 720], out, |_| None), None);
    }

    #[test]
    fn names_and_presets() {
        assert_eq!(Mode::from_name(" Quality "), Some(Mode::Quality));
        assert_eq!(Mode::from_name("ultra-performance"), Some(Mode::UltraPerformance));
        assert_eq!(Mode::from_name("fast"), None);
        assert_eq!(Mode::Balanced.ffx_mode(), 2);
        assert_eq!(preset("K"), Some(11));
        assert_eq!(preset("default"), Some(0));
        assert_eq!(preset("a"), None);
        assert_eq!(sl_mode_name(abi::DLSS_DLAA), "DLAA");
    }

    #[test]
    fn states_read_as_the_pc_backend_reads_them() {
        assert_eq!(host_state(0xc), Some(0xc0));
        assert_eq!(host_state(0x2), Some(0x8));
        assert_eq!(host_state(0x200), Some(0x10));
        assert_eq!(host_state(0x14), None);
        // Inputs a texture cannot be read in are read as shader resources.
        assert_eq!(input_state(0x14), 0xc0);
        assert_eq!(input_state(0x10), 0xc0);
        assert_eq!(input_state(0x4), 0x40);
        assert_eq!(input_state(0x200), 0x10);
        assert_eq!(output_state(0x2), 0x8);
        assert_eq!(output_state(0x100), 0x8);
    }

    fn camera(flags: u32) -> Camera {
        Camera {
            jitter: [0.25, -0.5],
            motion_scale: [1706.0, 960.0],
            render: [1706, 960],
            output: [2560, 1440],
            near: 0.1,
            far: 10_000.0,
            fov_y: 1.0,
            reset: true,
            flags,
            view: None,
            dispatch_view: None,
        }
    }

    #[test]
    fn constants_follow_the_upscaling() {
        let c = camera(FFX_HIGH_DYNAMIC_RANGE | FFX_DEPTH_INVERTED | FFX_AUTO_EXPOSURE).constants([1.0, 1.0], [1.0, 1.0]);
        // Motion vectors in UV space scaled to pixels: Streamline gets them
        // back to [-1, 1].
        assert_eq!(c.mvec_scale, [1.0, 1.0]);
        assert_eq!(c.jitter_offset, [0.25, -0.5]);
        assert_eq!((c.depth_inverted, c.reset, c.camera_motion_included), (abi::TRUE, abi::TRUE, abi::TRUE));
        assert_eq!(c.motion_vectors_jittered, abi::FALSE);
        assert!((c.camera_aspect_ratio - 1706.0 / 960.0).abs() < 1e-6);
        let flipped = camera(0).constants([-1.0, 1.0], [1.0, -2.0]);
        assert_eq!(flipped.jitter_offset, [-0.25, -0.5]);
        assert_eq!(flipped.mvec_scale, [1.0, -2.0]);
        assert_eq!(flipped.depth_inverted, abi::FALSE);
        // Display-resolution motion vectors are scaled by the output size.
        let display = camera(FFX_DISPLAY_RESOLUTION_MOTION_VECTORS);
        assert_eq!(display.motion_size(), [2560, 1440]);
        assert_eq!(display.mvec_scale([1.0, 1.0]), [1706.0 / 2560.0, 960.0 / 1440.0]);
    }

    /// Points at the near and far planes land at the depth the convention
    /// says; the inverse maps clip space back.
    #[test]
    fn projections_place_near_and_far() {
        let depth = |m: &abi::Float4x4, z: f32| {
            let (zc, wc) = (z * m[2][2] + m[3][2], z * m[2][3] + m[3][3]);
            zc / wc
        };
        let standard = projection(0.5, 100.0, 1.2, 16.0 / 9.0, false);
        assert!((depth(&standard, 0.5) - 0.0).abs() < 1e-5);
        assert!((depth(&standard, 100.0) - 1.0).abs() < 1e-5);
        let reversed = projection(0.5, 100.0, 1.2, 16.0 / 9.0, true);
        assert!((depth(&reversed, 0.5) - 1.0).abs() < 1e-5);
        assert!((depth(&reversed, 100.0) - 0.0).abs() < 1e-5);
        let infinite = projection(0.5, f32::MAX, 1.2, 1.0, true);
        assert!((depth(&infinite, 0.5) - 1.0).abs() < 1e-5);
        assert!(depth(&infinite, 1e7) < 1e-6);
        assert_eq!(projection(0.0, 100.0, 1.2, 1.0, false), IDENTITY);
        let inverse = invert(&standard).unwrap();
        let product: abi::Float4x4 =
            std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| standard[r][k] * inverse[k][c]).sum()));
        for r in 0..4 {
            for c in 0..4 {
                let want = if r == c { 1.0 } else { 0.0 };
                assert!((product[r][c] - want).abs() < 1e-4, "{r} {c} {}", product[r][c]);
            }
        }
        assert_eq!(invert(&[[0.0; 4]; 4]), None);
    }

    /// The title names the far plane first (inverted depth): in order, the
    /// projection puts the nearer plane at depth 1 and the farther at 0; as
    /// named, it took the farther for the near plane of an endless range.
    #[test]
    fn planes_named_far_first_are_put_in_order() {
        let mut named = camera(FFX_DEPTH_INVERTED);
        (named.near, named.far) = (10_000.0, 0.15);
        let ordered = named.planes_in_order();
        assert_eq!((ordered.near, ordered.far), (0.15, 10_000.0));
        assert_eq!(ordered.planes_in_order(), ordered);
        let c = ordered.constants([1.0, 1.0], [1.0, 1.0]);
        assert_eq!((c.camera_near, c.camera_far), (0.15, 10_000.0));
        let depth = |z: f32| {
            let m = &c.camera_view_to_clip;
            (z * m[2][2] + m[3][2]) / (z * m[2][3] + m[3][3])
        };
        assert!((depth(0.15) - 1.0).abs() < 1e-5 && depth(10_000.0).abs() < 1e-5);
        // As named: an endless range from 10000 on.
        let wrong = named.constants([1.0, 1.0], [1.0, 1.0]);
        assert_eq!(wrong.camera_view_to_clip[3][2], 10_000.0);
        // An endless far plane, or a plane at 0, is left alone.
        let mut endless = camera(FFX_DEPTH_INVERTED);
        (endless.near, endless.far) = (0.15, f32::MAX);
        assert_eq!(endless.planes_in_order(), endless);
        (endless.near, endless.far) = (0.15, 0.0);
        assert_eq!(endless.planes_in_order(), endless);
    }

    #[test]
    fn fg_view_history_resets_on_missing_or_skipped_camera() {
        use crate::fg_cam::{Views, mul, same};
        let mut old = IDENTITY;
        old[3][0] = 2.0;
        let mut now = IDENTITY;
        now[3][0] = 3.0;
        let camera = camera(FFX_DEPTH_INVERTED);
        let make = || camera.fg_constants([1.0; 2], [1.0; 2]).unwrap();
        let mut first = make();
        let previous = fg_camera(&mut first, Some(Views { current: old, previous: old, told_apart: true }), None, None, false, 1, false);
        assert_eq!(first.reset, abi::TRUE);
        assert_eq!(first.clip_to_prev_clip, IDENTITY);
        let mut next = make();
        let views = Views { current: now, previous: old, told_apart: true };
        let current = fg_camera(&mut next, Some(views), None, previous, false, 2, false);
        assert_eq!(next.reset, abi::FALSE);
        assert_ne!(next.clip_to_prev_clip, IDENTITY);
        assert!(same(&mul(&next.clip_to_prev_clip, &next.prev_clip_to_clip), &IDENTITY));
        let mut skipped = make();
        fg_camera(&mut skipped, Some(Views { previous: IDENTITY, ..views }), None, previous, false, 2, false);
        assert_eq!(skipped.reset, abi::TRUE);
        assert_eq!(skipped.clip_to_prev_clip, IDENTITY);
        let mut missing = make();
        assert!(fg_camera(&mut missing, None, None, current, false, 3, false).is_none());
        assert_eq!(missing.reset, abi::TRUE);
    }

    #[test]
    fn certified_fg_history_requires_exact_consecutive_dispatch_and_present() {
        use crate::fg_cam::{mul, same, Views};
        let mut old = IDENTITY;
        old[3][0] = 2.0;
        let mut now = IDENTITY;
        now[3][0] = 3.0;
        let mut c = camera(FFX_DEPTH_INVERTED);
        let mut first = c.fg_constants([1.0; 2], [1.0; 2]).unwrap();
        let previous = fg_camera(&mut first, None, Some(DispatchView { current: old, stream: 7, dispatch: 10 }), None, false, 30, true);
        assert_eq!(first.reset, abi::TRUE);
        c.fov_y *= 0.9;
        let make = || c.fg_constants([1.0; 2], [1.0; 2]).unwrap();
        let d = DispatchView { current: now, stream: 7, dispatch: 11 };
        let mut next = make();
        assert!(fg_camera(&mut next, None, Some(d), previous, false, 31, true).is_some());
        assert_eq!(next.reset, abi::FALSE);
        assert_ne!(next.clip_to_prev_clip, IDENTITY);
        assert!(same(&mul(&next.clip_to_prev_clip, &next.prev_clip_to_clip), &IDENTITY));
        for (dispatch, present, reset) in [(d, 32, false), (DispatchView { dispatch: 12, ..d }, 31, false),
            (DispatchView { stream: 8, ..d }, 31, false), (d, 31, true)] {
            let mut k = make();
            fg_camera(&mut k, None, Some(dispatch), previous, reset, present, true);
            assert_eq!(k.reset, abi::TRUE);
            assert_eq!(k.clip_to_prev_clip, IDENTITY);
        }
        let mut mixed = make();
        fg_camera(&mut mixed, Some(Views { current: now, previous: old, told_apart: true }), None, previous, false, 31, false);
        assert_eq!(mixed.reset, abi::TRUE);

        // An equal-projection global pair is not proof of which record
        // postfx selected. Even consecutive misses must reset FG history.
        let pair = Some(Views { current: now, previous: old, told_apart: true });
        let mut refused = make();
        assert!(fg_camera(&mut refused, pair, None, previous, false, 31, true).is_none());
        assert_eq!(refused.reset, abi::TRUE);
        let mut again = make();
        assert!(fg_camera(&mut again, pair, None, None, false, 32, true).is_none());
        assert_eq!(again.reset, abi::TRUE);
        assert_eq!(again.clip_to_prev_clip, IDENTITY);
    }

    #[test]
    fn fg_constants_validate_projection_and_keep_neutral_reprojection() {
        let mut c = camera(FFX_DEPTH_INVERTED);
        for far in [10_000.0, f32::MAX, f32::INFINITY] {
            (c.near, c.far) = (far, 0.15);
            let constants = c.fg_constants([1.0; 2], [1.0; 2]).unwrap();
            let m = constants.camera_view_to_clip;
            assert!((m[2][2] + m[3][2] / 0.15 - 1.0).abs() < 1e-5);
            assert!((m[2][2] + m[3][2] / far).abs() < 1e-5);
            assert!(constants.camera_far.is_finite());
            assert_eq!(constants.clip_to_prev_clip, IDENTITY);
            assert_eq!(constants.prev_clip_to_clip, IDENTITY);
        }
        for (near, far) in [(f32::NAN, 10.0), (1.0, f32::NAN), (1.0, 1.0), (0.0, 10.0)] {
            (c.near, c.far) = (near, far);
            assert!(c.fg_constants([1.0; 2], [1.0; 2]).is_none());
        }
        (c.near, c.far) = (0.15, 10_000.0);
        c.jitter[0] = f32::NAN;
        assert!(c.fg_constants([1.0; 2], [1.0; 2]).is_none());
        c.jitter[0] = 0.0;
        c.render[0] = 0;
        assert!(c.fg_constants([1.0; 2], [1.0; 2]).is_none());
    }

    #[test]
    fn fg_history_restarts_after_gap_or_any_extent_change() {
        let sizes = [[1280, 720], [1280, 720], [2560, 1440], [2560, 1440]];
        assert!(fg_reset(None, sizes, false));
        assert!(!fg_reset(Some(sizes), sizes, false));
        assert!(fg_reset(Some(sizes), sizes, true));
        for i in 0..sizes.len() {
            let mut changed = sizes;
            changed[i][0] += 1;
            assert!(fg_reset(Some(sizes), changed, false));
        }
    }

    #[test]
    fn multiplier_pairs() {
        assert_eq!(pair(None), [1.0, 1.0]);
        assert_eq!(pair(Some("-1, 1")), [-1.0, 1.0]);
        assert_eq!(pair(Some("1")), [1.0, 1.0]);
        assert_eq!(pair(Some("1,2,3")), [1.0, 1.0]);
        assert_eq!(pair(Some("x,1")), [1.0, 1.0]);
    }
}
