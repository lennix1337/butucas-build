//! Which bottom levels the card has built. A top level's instance pass takes a bottom level's card
//! address from the table made when its list was translated ([`super::structures::Live`]); the lists
//! are translated side by side, so the table can name a structure whose own build stands in a list
//! the card has not run. Its bytes are then whatever the memory held, and a ray through them faults
//! or never ends. So each build and copy of a bottom level writes its stamp into a dword of a buffer
//! of ours once the card comes to it, and the pass takes a structure only with its stamp there.
//! Written on the list threads (`rt/record.rs`, `rt/calls.rs`); no lock is held across recording.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use crate::host::{HostList, transition};

/// Dwords of the buffer, one for each bottom level alive (some 1,400 in the world).
pub(super) const MARKS: u32 = 1 << 16;

/// The dword of one backing of a bottom level and the value that says it is built. Held by the
/// structure's record, the tables that name it and the lists that write it, so the dword is another
/// structure's only once no list can write the old stamp after the new one.
pub(super) struct Mark {
    pub(super) slot: u32,
    pub(super) stamp: u32,
}

/// Dwords given back, and the first never given.
static FREE: Mutex<(Vec<u32>, u32)> = Mutex::new((Vec::new(), 0));

impl Mark {
    /// `None` with every dword taken: the structure is then taken as built, as without marks.
    pub(super) fn take() -> Option<Arc<Self>> {
        static STAMP: AtomicU32 = AtomicU32::new(1);
        let slot = {
            let mut free = FREE.lock().unwrap_or_else(|e| e.into_inner());
            match free.0.pop() {
                Some(slot) => slot,
                None if free.1 < MARKS => {
                    free.1 += 1;
                    free.1 - 1
                }
                None => return None,
            }
        };
        // (0 says no mark)
        let stamp = STAMP.fetch_add(1, Ordering::Relaxed).max(1);
        Some(Arc::new(Self { slot, stamp }))
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        FREE.lock().unwrap_or_else(|e| e.into_inner()).0.push(self.slot);
    }
}

/// `l` writes the stamps of `marks` into `buffer` and holds them until it is reset. The buffer is in
/// the common state before and after (its readers leave it so too).
pub(super) fn write(l: &HostList, buffer: &ID3D12Resource, marks: &[Arc<Mark>]) {
    if marks.is_empty() {
        return;
    }
    let Ok(list) = l.list.cast::<ID3D12GraphicsCommandList2>() else { return };
    // SAFETY: a live buffer, held for the process's life.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let words: Vec<D3D12_WRITEBUFFERIMMEDIATE_PARAMETER> = marks
        .iter()
        .map(|m| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: gpu + u64::from(m.slot) * 4, Value: m.stamp })
        .collect();
    // SAFETY: an open list; every address is a dword of the buffer.
    unsafe {
        list.WriteBufferImmediate(words.len() as u32, words.as_ptr(), None);
        list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
    }
    l.hold(Box::new(marks.to_vec()));
}
