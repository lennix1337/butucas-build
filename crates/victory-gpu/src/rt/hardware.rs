//! Opt-in hardware capability diagnostics, adapted from clancy-larp 568d8d1f.
//! No capabilities here change the renderer's admission or pipeline flags.

use std::sync::OnceLock;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::HRESULT;

// Highest model known by windows 0.62.2 first, as in Microsoft's
// CD3DX12FeatureSupport::QueryHighestShaderModel.
const MODELS: [D3D_SHADER_MODEL; 11] = [
    D3D_SHADER_MODEL_6_9,
    D3D_SHADER_MODEL_6_8,
    D3D_SHADER_MODEL_6_7,
    D3D_SHADER_MODEL_6_6,
    D3D_SHADER_MODEL_6_5,
    D3D_SHADER_MODEL_6_4,
    D3D_SHADER_MODEL_6_3,
    D3D_SHADER_MODEL_6_2,
    D3D_SHADER_MODEL_6_1,
    D3D_SHADER_MODEL_6_0,
    D3D_SHADER_MODEL_5_1,
];

/// An old runtime rejects a model it does not recognise with E_INVALIDARG.
/// A successful call may report a lower model; a different error ends the
/// probe, leaving support unknown.
fn shader_model(
    mut query: impl FnMut(D3D_SHADER_MODEL) -> Result<D3D_SHADER_MODEL, HRESULT>,
) -> Option<D3D_SHADER_MODEL> {
    for model in MODELS {
        match query(model) {
            Ok(supported) => return Some(supported),
            Err(error) if error == E_INVALIDARG => continue,
            Err(_) => return None,
        }
    }
    None
}

/// SM 6.9 and ray tracing imply support for the SER shader methods, even
/// if the implementation does not actually reorder threads.
fn ser_api(tier: Option<i32>, model: Option<D3D_SHADER_MODEL>) -> Option<bool> {
    match (tier, model) {
        (Some(tier), _) if tier < D3D12_RAYTRACING_TIER_1_0.0 => Some(false),
        (_, Some(model)) if model.0 < D3D_SHADER_MODEL_6_9.0 => Some(false),
        (Some(_), Some(_)) => Some(true),
        _ => None,
    }
}

/// `VICTORY_RT_HW_PROBE=1` (off by default): report capabilities when host
/// ray tracing first initialises, using its existing OPTIONS5 query result.
/// This asks only the device for feature data; it makes no GPU resources.
pub(super) fn report(device: &ID3D12Device, tier: Option<i32>) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_RT_HW_PROBE").is_some_and(|v| v == "1")) {
        return;
    }
    let model = shader_model(|requested| {
        let mut data = D3D12_FEATURE_DATA_SHADER_MODEL {
            HighestShaderModel: requested,
        };
        // SAFETY: the feature expects this typed structure, of its exact size.
        unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_SHADER_MODEL,
                (&raw mut data).cast(),
                size_of_val(&data) as u32,
            )
        }
        .map(|()| data.HighestShaderModel)
        .map_err(|error| error.code())
    });
    // Microsoft's DXR functional spec defines RAYTRACING_TIER_1_2 as 12;
    // the installed bindings do not name this enum value yet.
    tracing::info!(
        raytracing_tier = ?tier,
        dxr_1_2_or_higher = ?tier.map(|t| t >= 12),
        shader_model = ?model.map(|m| (m.0 >> 4, m.0 & 0xf)),
        ser_api = ?ser_api(tier, model),
        ser_actually_reorders = "unknown (OPTIONS22 not exposed by windows 0.62.2)",
        "VICTORY_RT_HW_PROBE: hardware capability query (SER reordering requires raygen shaders)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::E_FAIL;

    #[test]
    fn old_runtime_retries_older_models_and_uses_the_returned_model() {
        let mut asked = Vec::new();
        let result = shader_model(|model| {
            asked.push(model.0);
            if model.0 > D3D_SHADER_MODEL_6_6.0 {
                Err(E_INVALIDARG)
            } else {
                Ok(D3D_SHADER_MODEL_6_5)
            }
        });
        assert_eq!(asked, [0x69, 0x68, 0x67, 0x66]);
        assert_eq!(result, Some(D3D_SHADER_MODEL_6_5));
    }

    #[test]
    fn unexpected_failure_is_not_a_negative_capability() {
        let mut calls = 0;
        assert_eq!(shader_model(|_| {
            calls += 1;
            Err(E_FAIL)
        }), None);
        assert_eq!(calls, 1);
    }

    #[test]
    fn all_models_refused_leave_support_unknown() {
        let mut calls = 0;
        assert_eq!(shader_model(|_| {
            calls += 1;
            Err(E_INVALIDARG)
        }), None);
        assert_eq!(calls, MODELS.len());
    }

    #[test]
    fn ser_api_requires_both_features_but_does_not_imply_reordering() {
        let latest = Some(D3D_SHADER_MODEL_6_9);
        assert_eq!(ser_api(Some(10), latest), Some(true));
        assert_eq!(ser_api(Some(12), latest), Some(true));
        assert_eq!(ser_api(Some(0), latest), Some(false));
        assert_eq!(ser_api(Some(12), Some(D3D_SHADER_MODEL_6_8)), Some(false));
        assert_eq!(ser_api(None, latest), None);
        assert_eq!(ser_api(Some(12), None), None);
    }
}
