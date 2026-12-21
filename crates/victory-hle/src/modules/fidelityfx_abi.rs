//! Shared FidelityFX C ABI definitions for `amd_fidelityfx_loader_xbox.dll`,
//! used by both the Streamline interposer ([`super::fidelityfx`]) and the
//! native NGX / XeSS SR path ([`super::fidelityfx_ngx`]).
//!
//! The description layouts are the FidelityFX SDK's API (MIT) as DexNom's fork
//! reads them (DexNom/VIctory, `crates/victory-hle/src/modules/fidelityfx.rs`,
//! GPL-3.0-or-later), from which they are ported.

use std::ffi::c_void;

/// The DLL the title imports the API from (it loads the upscaler itself).
pub const LOADER_DLL: &str = "amd_fidelityfx_loader_xbox.dll";

// Return codes.
pub(super) const OK: u32 = 0;
pub(super) const PARAMETER: u32 = 6;

// Description types.
pub(super) const CREATE_UPSCALE: u64 = 0x1_0000;
pub(super) const DISPATCH_UPSCALE: u64 = 0x1_0001;
pub(super) const QUERY_JITTER_PHASE_COUNT: u64 = 0x1_0004;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct Header {
    pub(super) kind: u64,
    pub(super) next: *mut Header,
}

/// An upscaler context: flags, largest render and output sizes, a message
/// callback.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct CreateUpscale {
    pub(super) header: Header,
    pub(super) flags: u32,
    pub(super) max_render: [u32; 2],
    pub(super) max_output: [u32; 2],
    pub(super) message: usize,
}

/// A resource, its description (type, format, sizes, mips, flags, usage)
/// and the state it is in.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct Resource {
    pub(super) resource: *mut c_void,
    pub(super) description: [u32; 8],
    pub(super) state: u32,
}

/// One upscaling: the command list, then colour, depth, motion vectors,
/// exposure, reactive mask, transparency mask and output; jitter,
/// motion-vector scale, sizes, sharpening, frame time (ms), pre-exposure,
/// reset, camera and flags. (The C `bool`s are read as bytes.)
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct DispatchUpscale {
    pub(super) header: Header,
    pub(super) list: *mut c_void,
    pub(super) resources: [Resource; 7],
    pub(super) jitter: [f32; 2],
    pub(super) motion_scale: [f32; 2],
    pub(super) render_size: [u32; 2],
    pub(super) upscale_size: [u32; 2],
    pub(super) enable_sharpening: u8,
    pub(super) sharpness: f32,
    pub(super) frame_time_delta: f32,
    pub(super) pre_exposure: f32,
    pub(super) reset: u8,
    pub(super) camera_near: f32,
    pub(super) camera_far: f32,
    pub(super) camera_fov_angle_vertical: f32,
    pub(super) view_space_to_meters_factor: f32,
    pub(super) flags: u32,
}

/// The jitter phase count query: render width, display width, and where
/// the answer goes. The title passes its upscaler's
/// render and output widths and keeps the answer as the length of its
/// jitter ring, which it later takes the frame's index modulo.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct QueryJitterPhaseCount {
    pub(super) header: Header,
    pub(super) render_width: u32,
    pub(super) display_width: u32,
    pub(super) phase_count: *mut i32,
}

const _: () = assert!(size_of::<QueryJitterPhaseCount>() == 0x20);
const _: () = assert!(size_of::<CreateUpscale>() == 0x30);
const _: () = assert!(size_of::<Resource>() == 0x30);
const _: () = assert!(size_of::<DispatchUpscale>() == 0x1b0);

/// FidelityFX's jitter phase count for an upscaling from `render_width` to
/// `display_width`: 8 times the square of the scale (the SDK's
/// `ffxFsr3GetJitterPhaseCount`), at least 1.
pub(super) fn phase_count(render_width: u32, display_width: u32) -> i32 {
    if render_width == 0 {
        return 8;
    }
    let scale = f64::from(display_width) / f64::from(render_width);
    ((8.0 * scale * scale) as i32).max(1)
}

/// Shared conversion from a FidelityFX upscale dispatch and creation flags to
/// [`victory_gpu::present_backend::UpscaleCamera`], used by both `fidelityfx` and `fidelityfx_ngx`.
#[allow(clippy::too_many_arguments)]
pub(super) fn upscale_camera(
    render: [u32; 2],
    output: [u32; 2],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    near: f32,
    far: f32,
    fov: f32,
    flags: u32,
    reset: bool,
) -> victory_gpu::present_backend::UpscaleCamera {
    victory_gpu::present_backend::UpscaleCamera {
        render,
        output,
        jitter,
        motion_scale,
        near,
        far,
        fov,
        flags,
        reset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn descriptions_lay_out_as_the_sdk() {
        assert_eq!(offset_of!(CreateUpscale, flags), 0x10);
        assert_eq!(offset_of!(CreateUpscale, max_output), 0x1c);
        assert_eq!(offset_of!(Resource, state), 0x28);
        assert_eq!(offset_of!(DispatchUpscale, list), 0x10);
        assert_eq!(offset_of!(DispatchUpscale, resources), 0x18);
        assert_eq!(offset_of!(DispatchUpscale, jitter), 0x168);
        assert_eq!(offset_of!(DispatchUpscale, render_size), 0x178);
        assert_eq!(offset_of!(DispatchUpscale, upscale_size), 0x180);
        assert_eq!(offset_of!(DispatchUpscale, enable_sharpening), 0x188);
        assert_eq!(offset_of!(DispatchUpscale, frame_time_delta), 0x190);
        assert_eq!(offset_of!(DispatchUpscale, reset), 0x198);
        assert_eq!(offset_of!(DispatchUpscale, camera_near), 0x19c);
        assert_eq!(offset_of!(DispatchUpscale, flags), 0x1ac);
    }

    #[test]
    fn phase_count_matches_the_sdk() {
        // the SDK's values: 8 at 1x, 18 at 1.5x, 32 at 2x
        assert_eq!(phase_count(2560, 2560), 8);
        assert_eq!(phase_count(1706, 2560), 18);
        assert_eq!(phase_count(1280, 2560), 32);
        assert_eq!(phase_count(2560, 3840), 18);
        assert_eq!(phase_count(1920, 3840), 32);
        assert_eq!(phase_count(0, 2560), 8);
        assert_eq!(phase_count(2560, 0), 1);
    }
}
