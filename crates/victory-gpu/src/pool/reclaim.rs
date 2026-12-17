//! Minimal COM `IUnknown` attachment that returns a pooled [`Piece`] when
//! the last D3D12 reference to its placed resource drops.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

use super::allocator::Piece;

/// Which host pool a placed resource returns its piece to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Texture,
    /// A buffer the CPU maps (`copy_buffer`).
    Mapped,
    /// A buffer in the card's own memory (`card_buffer`).
    Card,
    /// A buffer in card memory the CPU maps (`bar_buffer`).
    Bar,
}

#[repr(C)]
struct Reclaim {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    armed: AtomicBool,
    piece: Piece,
    /// The resource's raw interface address (its key in `PLACED` for textures).
    resource: usize,
    kind: Kind,
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static RECLAIM: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Reclaim>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Reclaim>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Reclaim>());
            if gone.armed.load(Ordering::Acquire) {
                super::release_piece(gone.piece, gone.resource, gone.kind);
            }
        }
        left
    }
}

/// Attaches a reclaim hook to `resource` so `piece` returns to the pool of
/// `kind` when the last reference to `resource` goes. Returns `false` if the
/// driver rejected the private data. The unpublished resource and piece
/// remain the caller's responsibility in that case.
pub(super) fn attach(resource: &ID3D12Resource, piece: Piece, kind: Kind) -> bool {
    const KEY: GUID = GUID::from_u128(0x6f0e2f0c_5a59_4b1e_9a3f_7f4d2c9be713);
    attach_with(resource.as_raw() as usize, piece, kind, |object| {
        // SAFETY: the caller owns the resource and the hook is a live IUnknown.
        match unsafe { resource.SetPrivateDataInterface(&KEY, object) } {
            Ok(()) => true,
            Err(error) => {
                tracing::debug!(%error, "a placed resource's return hook was refused");
                false
            }
        }
    })
}

fn attach_with(at: usize, piece: Piece, kind: Kind, publish: impl FnOnce(&IUnknown) -> bool) -> bool {
    let made = Box::into_raw(Box::new(Reclaim {
        methods: &RECLAIM.0,
        references: AtomicU32::new(1),
        armed: AtomicBool::new(false),
        piece,
        resource: at,
        kind,
    }));
    // SAFETY: our COM object with one reference, transferred to the wrapper.
    let object = unsafe { IUnknown::from_raw(made.cast()) };
    if !publish(&object) {
        return false;
    }
    // SAFETY: our own IUnknown reference keeps the hook alive until this
    // function returns. The caller still owns the resource; success adds
    // its own reference to the hook, whose final release returns the piece.
    unsafe { (*made).armed.store(true, Ordering::Release) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_hook_drops_its_own_reference_and_never_arms() {
        let mut retained = None;
        let piece = Piece { block: 0, start: 0, len: 4096 };
        assert!(!attach_with(0, piece, Kind::Mapped, |object| {
            // Even if the callee briefly retains an interface before
            // reporting failure, its eventual release must return no piece.
            retained = Some(object.clone());
            false
        }));
        let retained = retained.expect("the synthetic driver's reference");
        // SAFETY: the reference above owns the hook we created in attach_with.
        let hook = unsafe { &*retained.as_raw().cast::<Reclaim>() };
        assert_eq!(hook.references.load(Ordering::Acquire), 1);
        assert!(!hook.armed.load(Ordering::Acquire));
        drop(retained);
    }
}
