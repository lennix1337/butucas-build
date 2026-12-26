//! Read-back landing for completed host lists; preserve publication order.

use super::{HostList, walls_trace};
#[cfg(feature = "diagnostics")]
use super::host;

/// After `list` has run: the texels its read-backs copied into host
/// buffers of ours go to the title's memory (`HostList::defer_read_back`).
///
/// A submission that is waited for did this itself. One sent ahead
/// (`late`) did not, at any stage: the flights' lists were settled
/// without it, so the title read a buffer nobody wrote, as before read-backs
/// were made (the exposure metering's two small float targets, every frame).
pub(super) fn read_backs(list: &HostList) {
    #[cfg(feature = "diagnostics")]
    if (crate::indirect::trace::enabled() || crate::draw::decal_capture::enabled()) && let Some(host) = host() {
        list.deferred().indirect_trace.land(&host.fence);
    }
    // The photo's copy of the upscaler's output: the card has finished it.
    if let Some(scene) = list.deferred().photo.take() {
        crate::photo::landed(scene);
    }
    // Textures shaders wrote that the title reads on the CPU
    // ([`crate::texback`]).
    for back in &list.deferred().texture_backs {
        crate::texback::land(back);
    }
    for (buffer, at, rows) in &list.deferred().backs {
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer of ours, written by the list that has
        // run; the title's destination holds the whole footprint the rows lie
        // in (checked when the copy was recorded).
        unsafe {
            if buffer.Map(0, None, Some(&mut data)).is_ok() && !data.is_null() {
                let from = data.cast::<u8>().cast_const();
                for (ours, title) in rows.offsets() {
                    std::ptr::copy_nonoverlapping(from.add(ours), (*at as *mut u8).add(title), rows.row);
                }
                // The walls trace: what the title is handed (one row of at
                // most 24 values: its 5x1 and 1x1 float targets).
                let row = rows.row;
                if walls_trace() && rows.rows == 1 && rows.slices == 1 && row <= 96 {
                    let mut values = [0f32; 24];
                    std::ptr::copy_nonoverlapping(from, values.as_mut_ptr().cast::<u8>(), row & !3);
                    tracing::info!(
                        frame = crate::frame::current(),
                        to = format_args!("{:#x}", rows.range(*at).0),
                        bytes = row,
                        values = ?&values[..row / 4],
                        "walls trace: a read-back lands in title memory"
                    );
                }
                buffer.Unmap(0, None);
            }
        }
    }
    if crate::bvh::on() {
        for post in &list.deferred().rt_posts {
            post.land();
        }
    }
}
