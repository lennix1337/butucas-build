//! The independently exercised 128-byte NGX matrix upload route. It is
//! updated before submission, never while the GPU may read it. No fence
//! wait or prediction is involved.
use super::*;
use crate::fg_cam::{IDENTITY, mul};

pub(super) struct MatrixBuffer {
    pub(super) resource: ID3D12Resource,
}

pub(super) fn pair(cameras: &Cameras, target_view: Mat) -> Option<[Mat; 2]> {
    // The qualified late-latch route changes only the actual view; a change
    // in projection/depth convention requires independent qualification.
    if cameras.rendered_projection != cameras.target_projection {
        return None;
    }
    let cameras = Cameras {
        target_view,
        ..*cameras
    };
    if !valid_cameras(&cameras) {
        return None;
    }
    let target = mul(&cameras.target_view, &cameras.target_projection);
    let rendered = mul(&cameras.rendered_view, &cameras.rendered_projection);
    let forward = mul(&invert(&target)?, &rendered);
    let backward = invert(&forward)?;
    let pair = [forward, backward];
    pair.iter()
        .flatten()
        .flatten()
        .all(|x| x.is_finite())
        .then_some(pair)
}

impl MatrixBuffer {
    pub(super) fn new(device: &ID3D12Device) -> Result<Self, String> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 128,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut resource = None;
        // SAFETY: a private, CPU-writable 128-byte upload allocation.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut resource,
            )
        }
        .map_err(|e| e.to_string())?;
        Ok(Self {
            resource: resource.ok_or("latewarp matrix buffer allocation returned no resource")?,
        })
    }

    /// Initialize exactly as the verified native probe did. This is not an
    /// admitted target pose: a separate real latch must succeed before submit.
    pub(super) fn reset(&mut self) -> Result<(), String> {
        self.write([IDENTITY; 2])
    }

    pub(super) fn write(&mut self, pair: [Mat; 2]) -> Result<(), String> {
        const _: () = assert!(size_of::<[Mat; 2]>() == 128);
        let mut mapped = std::ptr::null_mut();
        // SAFETY: only called while this feature is idle or its recording
        // has not been submitted. The exact buffer is private to this feature.
        unsafe {
            self.resource
                .Map(
                    0,
                    Some(&D3D12_RANGE { Begin: 0, End: 0 }),
                    Some(&mut mapped),
                )
                .map_err(|e| e.to_string())?;
            if mapped.is_null() {
                self.resource
                    .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
                return Err("latewarp matrix upload returned a null mapping".into());
            }
            std::ptr::copy_nonoverlapping(pair.as_ptr().cast::<u8>(), mapped.cast::<u8>(), 128);
            self.resource
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 128 }));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pair_is_the_inverse_target_to_rendered_transform() {
        let (projection, _) = crate::fg::projection(0.8, 16.0 / 9.0, 0.1, 100.0, true, false);
        let cameras = Cameras {
            rendered_view: IDENTITY,
            rendered_projection: projection,
            target_view: IDENTITY,
            target_projection: projection,
        };
        let identity = pair(&cameras, IDENTITY).unwrap();
        let close = |a: &Mat, b: &Mat| {
            a.iter()
                .flatten()
                .zip(b.iter().flatten())
                .all(|(a, b)| (a - b).abs() < 1e-4)
        };
        assert!(close(&identity[0], &IDENTITY));
        let (s, c) = 0.01f32.sin_cos();
        let yaw = [
            [c, 0.0, -s, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [s, 0.0, c, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let p = pair(&cameras, yaw).unwrap();
        assert!(!close(&p[0], &IDENTITY));
        assert!(close(&mul(&p[0], &p[1]), &IDENTITY));
        assert!(close(&mul(&mul(&yaw, &projection), &p[0]), &projection));
        assert!(pair(&cameras, [[0.0; 4]; 4]).is_none());
        assert!(
            pair(
                &Cameras {
                    target_projection: IDENTITY,
                    ..cameras
                },
                yaw
            )
            .is_none()
        );
    }
}
