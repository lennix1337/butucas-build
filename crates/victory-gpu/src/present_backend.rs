//! Unified seam over presentation, frame-generation, and latency ownership
//! (`Streamline`, `LegacyFg`, `XeSS`, and `Native`).
//!
//! Callers in `host/present.rs`, `queue.rs`, `host/menu.rs`, `host/meter_window.rs`,
//! `host/screen.rs`, `native_reflex.rs`, and `dlss/sdk/latewarp` query this seam
//! instead of repeating three-way `fg::wanted() / streamline::framegen_live() / xess::asked()`
//! checks.

pub use crate::fg_cam::UpscaleCamera;

/// Active presentation / frame-generation backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivePresentBackend {
    Streamline,
    LegacyFg,
    Xess,
    Native,
}

/// Narrow presentation seam implemented by each concrete backend adapter.
pub trait PresentBackend: Sync {
    fn kind(&self) -> ActivePresentBackend;
    fn owns_cadence(&self) -> bool;
    fn present_interval(&self, vsync_asked: bool) -> u32 {
        u32::from(vsync_asked && !self.owns_cadence())
    }
    fn allows_resize(&self) -> bool;
    fn shown_multiplier(&self) -> u32;
    fn wants_present_ui(&self) -> bool;
    fn marks_reflex(&self) -> bool;
    fn allows_present_behind(&self) -> bool {
        !self.owns_cadence()
    }
}

pub struct StreamlineAdapter;
pub struct LegacyFgAdapter;
pub struct XessAdapter;
pub struct NativeAdapter;

pub static STREAMLINE: StreamlineAdapter = StreamlineAdapter;
pub static LEGACY_FG: LegacyFgAdapter = LegacyFgAdapter;
pub static XESS: XessAdapter = XessAdapter;
pub static NATIVE: NativeAdapter = NativeAdapter;

impl PresentBackend for StreamlineAdapter {
    fn kind(&self) -> ActivePresentBackend {
        ActivePresentBackend::Streamline
    }
    fn owns_cadence(&self) -> bool {
        true
    }
    fn allows_resize(&self) -> bool {
        false
    }
    fn shown_multiplier(&self) -> u32 {
        crate::streamline::shown_per_frame()
    }
    fn wants_present_ui(&self) -> bool {
        crate::streamline::wants_present_ui()
    }
    fn marks_reflex(&self) -> bool {
        crate::streamline::reflex_marking()
    }
}

impl PresentBackend for LegacyFgAdapter {
    fn kind(&self) -> ActivePresentBackend {
        ActivePresentBackend::LegacyFg
    }
    fn owns_cadence(&self) -> bool {
        true
    }
    fn allows_resize(&self) -> bool {
        false
    }
    fn shown_multiplier(&self) -> u32 {
        if crate::streamline::framegen_live() {
            crate::streamline::shown_per_frame()
        } else {
            1
        }
    }
    fn wants_present_ui(&self) -> bool {
        false
    }
    fn marks_reflex(&self) -> bool {
        crate::streamline::reflex_marking()
    }
}

impl PresentBackend for XessAdapter {
    fn kind(&self) -> ActivePresentBackend {
        ActivePresentBackend::Xess
    }
    fn owns_cadence(&self) -> bool {
        true
    }
    fn allows_resize(&self) -> bool {
        false
    }
    fn shown_multiplier(&self) -> u32 {
        1
    }
    fn wants_present_ui(&self) -> bool {
        false
    }
    fn marks_reflex(&self) -> bool {
        true
    }
}

impl PresentBackend for NativeAdapter {
    fn kind(&self) -> ActivePresentBackend {
        ActivePresentBackend::Native
    }
    fn owns_cadence(&self) -> bool {
        false
    }
    fn allows_resize(&self) -> bool {
        true
    }
    fn shown_multiplier(&self) -> u32 {
        1
    }
    fn wants_present_ui(&self) -> bool {
        false
    }
    fn marks_reflex(&self) -> bool {
        crate::streamline::reflex_marking()
    }
}

/// Resolves the active backend from explicit flags (pure, testable without globals).
pub const fn select(xess_asked: bool, fg_wanted: bool, streamline_fg_live: bool) -> ActivePresentBackend {
    if xess_asked {
        ActivePresentBackend::Xess
    } else if fg_wanted {
        ActivePresentBackend::LegacyFg
    } else if streamline_fg_live {
        ActivePresentBackend::Streamline
    } else {
        ActivePresentBackend::Native
    }
}

/// Returns the active presentation backend for the current process configuration.
pub fn active() -> ActivePresentBackend {
    select(
        crate::xess::asked(),
        crate::fg::wanted(),
        crate::streamline::framegen_live(),
    )
}

/// Returns the adapter object for the active presentation backend.
pub fn active_backend() -> &'static dyn PresentBackend {
    match active() {
        ActivePresentBackend::Streamline => &STREAMLINE,
        ActivePresentBackend::LegacyFg => &LEGACY_FG,
        ActivePresentBackend::Xess => &XESS,
        ActivePresentBackend::Native => &NATIVE,
    }
}

/// Whether any SDK frame-generation or proxy backend owns presentation cadence/latency.
pub fn has_sdk_owner() -> bool {
    active_backend().owns_cadence()
}

/// Whether `screen_swap` may resize the swap chain directly (neither legacy FG nor XeSS active).
pub fn allows_screen_swap() -> bool {
    !matches!(active(), ActivePresentBackend::LegacyFg | ActivePresentBackend::Xess)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_selection_and_cadence_rules() {
        assert_eq!(select(false, false, false), ActivePresentBackend::Native);
        assert_eq!(select(false, false, true), ActivePresentBackend::Streamline);
        assert_eq!(select(false, true, false), ActivePresentBackend::LegacyFg);
        assert_eq!(select(true, true, true), ActivePresentBackend::Xess);

        assert!(!NATIVE.owns_cadence());
        assert_eq!(NATIVE.present_interval(true), 1);
        assert_eq!(NATIVE.present_interval(false), 0);
        assert!(NATIVE.allows_resize());
        assert!(NATIVE.allows_present_behind());

        for sdk in [&STREAMLINE as &dyn PresentBackend, &LEGACY_FG, &XESS] {
            assert!(sdk.owns_cadence());
            assert_eq!(sdk.present_interval(true), 0);
            assert!(!sdk.allows_resize());
            assert!(!sdk.allows_present_behind());
        }
    }
}
