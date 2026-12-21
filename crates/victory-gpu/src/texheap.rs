//! Host textures for the card-only mip levels (`crate::mips`), cut from the
//! layer's blocks of textures. Ported from the fork CNF-Larp by recklessfish
//! (its `texheap`), over this layer's pool (`crate::pool::texture`) where
//! the fork has D3D12 Memory Allocator: the blocks, their best fit and the
//! rest a piece takes before it is cut again are the pool's.
//!
//! A committed texture is an allocation of the graphics kernel's, and the
//! title places textures by the thousand a second while it streams (the
//! fork's capture of a drive: 171,774 in 150 s at 0.31 ms each on the
//! title's render thread). A texture cut from a block that is there already
//! asks the kernel for nothing.
//!
//! Whether a block may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more block is
//! at or under the target, it may; from there a texture takes the free
//! ranges of the blocks there are (`crate::pool::only_holes`), which
//! `crate::mips` keeps free by dropping kept textures. A texture that finds
//! no free range there has a block made all the same, counted: it is one the
//! title shows. A texture larger than the pool cuts has memory of its own,
//! counted.
//!
//! The layer lets a texture go only once the submissions that name it have
//! finished, and its piece rests before it is cut again (`crate::pool`).
//! A piece holds what the texture before it held: the levels a texture
//! shows are uploaded before they are read (`crate::texevents`).

use windows::Win32::Graphics::Direct3D12::*;

/// The bytes of a block of the pool's.
pub(crate) const BLOCK: u64 = crate::pool::BLOCK;

/// Pool::take_ripe can make a block for the requested texture and a second
/// empty block when its ahead count is nonzero and WAIT_RESIDENT=2 is off.
/// Budget both potential new blocks, not just the one the texture uses.
fn potential_growth_for(block: u64, ripe_ahead: bool, ahead_apart: bool) -> u64 {
    block * if ripe_ahead && !ahead_apart { 2 } else { 1 }
}

fn potential_growth() -> u64 {
    static RIPE_AHEAD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ripe_ahead = *RIPE_AHEAD
        .get_or_init(|| crate::switch::parsed::<usize>("VICTORY_RIPE_BLOCKS").unwrap_or(12) > 0);
    potential_growth_for(crate::pool::texture_block_bytes(), ripe_ahead, crate::host::resident_for_slots_only())
}

/// A host texture of `desc` (the host's layout) in `state`, cut from a
/// block of the pool's, or with memory of its own when the pool does not
/// cut one so large (module comment: whether a block may be made for it).
/// `None`, said once, if the host refuses it.
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    // The provisional allowance stays alive until the pool finishes, so
    // another thread cannot spend the same budget before its blocks appear.
    // It does not serialize the D3D12 calls or hold the pool's mutex.
    let allowance = crate::cardmem::may_grow(potential_growth());
    let grow = allowance.is_some();
    let pooled = |only_holes: bool| {
        let _holes = crate::pool::OnlyHoles;
        crate::pool::only_holes(only_holes);
        // SAFETY: a whole description the caller holds.
        let made = unsafe { crate::pool::texture(&host.device, desc, state) };
        (made, crate::pool::no_hole())
    };
    let made = match pooled(!grow) {
        (Some(t), _) => Some(t),
        // No free range fits it and the budget would not have a block made:
        // one is made all the same, for a texture the title shows.
        (None, true) => {
            let t = pooled(false).0;
            if t.is_some() {
                crate::cardmem::add(crate::cardmem::PAST_TARGET, 1);
            }
            t
        }
        (None, false) => None,
    };
    drop(allowance);
    let texture = match made {
        Some(t) => t,
        None => {
            let t = own(host, desc, state)?;
            crate::cardmem::add(crate::cardmem::OWN_HEAP, 1);
            t
        }
    };
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    Some(texture)
}

/// A texture with memory of its own: one the pool does not cut (larger than
/// it cuts, or the pool off), or one it could not place.
fn own(
    host: &crate::host::Host,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut texture: Option<ID3D12Resource> = None;
    let _call = crate::freeze::call(
        "CreateCommittedResource (a mip texture of its own)",
        desc.Width,
    );
    // SAFETY: a whole description; the out pointer is ours.
    let made = unsafe {
        host.device.CreateCommittedResource(
            &heap,
            crate::host::not_resident(),
            desc,
            state,
            None,
            &mut texture,
        )
    }
    .and_then(|()| match &texture {
        Some(t) => {
            crate::host::resident(&host.device, t).and_then(|()| crate::host::mapped(&host.device))
        }
        None => Ok(()),
    });
    if let Err(e) = made {
        crate::residency::allocation_error(&e);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(error = %e, id = "E-GPU-TEXHEAP-TEXTURE", "mips: a host texture could not be made: none is (said once)");
        });
        return None;
    }
    if let Some(t) = &texture
        && let Some(priority) = crate::residency::for_texture_flags(desc.Flags.0 as u32)
    {
        crate::residency::set_committed(&host.device, t, priority);
    }
    texture
}

/// The bytes of the blocks of textures on the card and, of them, those
/// taken: held by a texture or resting before they are cut again
/// (`crate::pool::texture_bytes`). A piece given back is free space of its
/// block once it has rested; the block itself goes back to the system only
/// when it is empty, so letting textures go lowers the second figure and, as
/// a rule, not the card's memory in use.
pub(crate) fn bytes() -> [u64; 2] {
    crate::pool::texture_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eager_pool_growth_can_create_two_blocks_per_texture() {
        assert_eq!(BLOCK, 64 << 20);
        // Worst-case bound of pool::take_ripe: one requested, one ahead.
        assert_eq!(potential_growth_for(BLOCK, true, false), 128 << 20);
        assert_eq!(potential_growth_for(BLOCK, false, false), BLOCK);
        assert_eq!(potential_growth_for(BLOCK, true, true), BLOCK);
    }
}
