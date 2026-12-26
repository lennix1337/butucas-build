//! Unified bridge for title-memory lifecycle and coherency notifications
//! crossing from `victory-hle` into `victory-gpu`.
//!
//! Collapses the scattered crate-root re-exports (`inplace`, `land::pool_commit`,
//! `memory`, `declare`, `shadow`, `lazy::aliased`, `watch`, `origin`) behind one
//! deep module and a [`TitleMemoryBridge`] seam with two adapters:
//! - [`GpuTitleMemory`]: production adapter forwarding in strict coherency order.
//! - [`RecordingTitleMemory`]: in-memory recording adapter for tests.

#[cfg(windows)]
pub use crate::declare::title_memory_protection;
#[cfg(windows)]
pub use crate::inplace::{
    title_memory_freeing, title_memory_pool_section, title_memory_section,
    title_memory_section_gone, title_memory_section_slot, title_memory_section_window,
    title_memory_view, title_memory_views,
};
#[cfg(windows)]
pub use crate::land::pool_commit::{
    CommitWriter, ExternalMutation, FaultPremark, MappingMutation, PoolCommit,
    begin_external_mutation as begin_pool_external_mutation,
    begin_mapping_mutation as begin_pool_mapping_mutation,
    invalidate_external_range as invalidate_pool_commit_range,
    premark_fault as premark_pool_commit_fault, publish_view as publish_pool_commit_view,
    revoke_unknown_writer as revoke_pool_commit_audit,
    unpublish_view as unpublish_pool_commit_view,
};
#[cfg(windows)]
pub use crate::lazy::aliased::{
    PagesWriting, is_reserved_at as lazy_is_reserved, land_range as lazy_pool_committed_range,
    pages_writing, wanted as pages_writing_wanted,
};
#[cfg(windows)]
pub use crate::memory::{structure_copied, structure_extent, structure_extent_from};
#[cfg(all(windows, feature = "diagnostics"))]
pub use crate::origin::{freed as origin_freed, image as origin_image, region as origin_region};
#[cfg(windows)]
pub use crate::shadow::title_memory_write_combined;
#[cfg(windows)]
pub use crate::watch::{
    SoftViews, forget_readable, free_span, kernel_writing, map_stats, soft_view_guards,
    title_memory_allocated, title_memory_freed, title_memory_made_real, title_memory_reading,
    title_memory_reading_now, title_memory_remapped, title_memory_remapped_batch,
    title_memory_remapping, title_memory_splitting, title_memory_unmapping,
    title_memory_unmapping_batch, title_memory_written, use_lazy_views, use_soft_views,
    writing as kernel_will_write,
};

/// Pages of the card-only pool are about to be committed by a writer of ours,
/// which faults nowhere (`crate::lazy::unread`).
#[cfg(windows)]
pub fn pool_pages_committed() {
    crate::lazy::unread::pool_committed();
}

/// Observational pool writer adapter, enabled before any title memory calls.
#[cfg(windows)]
pub fn pool_commit_audit_on() -> bool {
    crate::land::pool_commit::on()
}

#[cfg(windows)]
pub fn pool_commit_audit_active() -> bool {
    crate::land::pool_commit::on() && !crate::land::pool_commit::audit_revoked()
}

/// Coarse lifecycle seam between HLE memory calls and GPU coherency state.
/// Implementations own the ordering of sub-notifications (for example,
/// premark -> lazy check -> OS commit -> receipt finish -> lazy landing).
#[cfg(windows)]
pub trait TitleMemoryBridge {
    fn on_allocated(
        &self,
        at: usize,
        size: usize,
        placeholder: bool,
        write_combined: bool,
        protect: u32,
    );
    fn on_protection(&self, at: usize, size: usize, protect: u32);
    fn on_freed(&self, at: usize, size: usize);
    fn on_freeing(&self, at: usize, size: usize);
    fn on_title_written(&self, at: usize, size: usize, pages: bool);
    fn on_splitting(&self, at: usize, size: usize);
    fn on_made_real(&self, at: usize, size: usize);
    fn on_page_fault_commit(&self, page: usize, commit: impl FnOnce(bool) -> bool) -> bool;
    fn pool_commit_audit_on(&self) -> bool;
    fn pool_commit_audit_active(&self) -> bool;
    fn revoke_pool_commit_audit(&self);
}

/// Production adapter forwarding to `victory-gpu`'s coherency subsystems.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GpuTitleMemory;

/// Returns the production title-memory bridge adapter.
#[cfg(windows)]
pub const fn gpu() -> GpuTitleMemory {
    GpuTitleMemory
}

#[cfg(windows)]
impl TitleMemoryBridge for GpuTitleMemory {
    fn on_allocated(
        &self,
        at: usize,
        size: usize,
        placeholder: bool,
        write_combined: bool,
        protect: u32,
    ) {
        if !placeholder {
            title_memory_allocated(at, size);
        }
        if write_combined {
            title_memory_write_combined(at, size);
        }
        title_memory_protection(at, size, protect);
    }

    fn on_protection(&self, at: usize, size: usize, protect: u32) {
        title_memory_protection(at, size, protect);
    }

    fn on_freed(&self, at: usize, size: usize) {
        title_memory_freed(at, size);
    }

    fn on_freeing(&self, at: usize, size: usize) {
        title_memory_freeing(at, size);
    }

    fn on_title_written(&self, at: usize, size: usize, pages: bool) {
        title_memory_written(at, size, pages);
    }

    fn on_splitting(&self, at: usize, size: usize) {
        title_memory_splitting(at, size);
    }

    fn on_made_real(&self, at: usize, size: usize) {
        title_memory_made_real(at, size);
    }

    fn on_page_fault_commit(&self, page: usize, commit: impl FnOnce(bool) -> bool) -> bool {
        // Before anything lands: a flight that left its compare out looks at
        // this when it lands.
        crate::lazy::unread::pool_committed();
        let premark = premark_pool_commit_fault(page);
        let lazy_reserved = lazy_is_reserved(page);
        let ok = commit(lazy_reserved);
        premark.finish(ok);
        if ok && lazy_reserved {
            lazy_pool_committed_range(page, page + 0x1000);
        }
        ok
    }

    fn pool_commit_audit_on(&self) -> bool {
        pool_commit_audit_on()
    }

    fn pool_commit_audit_active(&self) -> bool {
        pool_commit_audit_active()
    }

    fn revoke_pool_commit_audit(&self) {
        revoke_pool_commit_audit();
    }
}

/// Lifecycle events captured by [`RecordingTitleMemory`].
#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeEvent {
    Allocated {
        at: usize,
        size: usize,
        placeholder: bool,
        write_combined: bool,
        protect: u32,
    },
    Protection {
        at: usize,
        size: usize,
        protect: u32,
    },
    Freed {
        at: usize,
        size: usize,
    },
    Freeing {
        at: usize,
        size: usize,
    },
    Written {
        at: usize,
        size: usize,
        pages: bool,
    },
    Splitting {
        at: usize,
        size: usize,
    },
    MadeReal {
        at: usize,
        size: usize,
    },
    PageFaultCommit {
        page: usize,
        lazy_reserved: bool,
        committed: bool,
    },
    AuditRevoked,
}

/// In-memory test adapter for verifying HLE title-memory call ordering without
/// touching process-global GPU tables or Win32 virtual memory.
#[cfg(windows)]
#[derive(Debug, Default)]
pub struct RecordingTitleMemory {
    pub lazy_reserved: bool,
    pub audit_on: bool,
    pub audit_revoked: std::sync::atomic::AtomicBool,
    events: std::sync::Mutex<Vec<BridgeEvent>>,
}

#[cfg(windows)]
impl RecordingTitleMemory {
    pub fn events(&self) -> Vec<BridgeEvent> {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn push(&self, event: BridgeEvent) {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).push(event);
    }
}

#[cfg(windows)]
impl TitleMemoryBridge for RecordingTitleMemory {
    fn on_allocated(
        &self,
        at: usize,
        size: usize,
        placeholder: bool,
        write_combined: bool,
        protect: u32,
    ) {
        self.push(BridgeEvent::Allocated { at, size, placeholder, write_combined, protect });
    }

    fn on_protection(&self, at: usize, size: usize, protect: u32) {
        self.push(BridgeEvent::Protection { at, size, protect });
    }

    fn on_freed(&self, at: usize, size: usize) {
        self.push(BridgeEvent::Freed { at, size });
    }

    fn on_freeing(&self, at: usize, size: usize) {
        self.push(BridgeEvent::Freeing { at, size });
    }

    fn on_title_written(&self, at: usize, size: usize, pages: bool) {
        self.push(BridgeEvent::Written { at, size, pages });
    }

    fn on_splitting(&self, at: usize, size: usize) {
        self.push(BridgeEvent::Splitting { at, size });
    }

    fn on_made_real(&self, at: usize, size: usize) {
        self.push(BridgeEvent::MadeReal { at, size });
    }

    fn on_page_fault_commit(&self, page: usize, commit: impl FnOnce(bool) -> bool) -> bool {
        let committed = commit(self.lazy_reserved);
        self.push(BridgeEvent::PageFaultCommit { page, lazy_reserved: self.lazy_reserved, committed });
        committed
    }

    fn pool_commit_audit_on(&self) -> bool {
        self.audit_on
    }

    fn pool_commit_audit_active(&self) -> bool {
        self.audit_on && !self.audit_revoked.load(std::sync::atomic::Ordering::Acquire)
    }

    fn revoke_pool_commit_audit(&self) {
        self.audit_revoked.store(true, std::sync::atomic::Ordering::Release);
        self.push(BridgeEvent::AuditRevoked);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn recording_bridge_preserves_lifecycle_and_audit_state() {
        let bridge = RecordingTitleMemory { lazy_reserved: true, audit_on: true, ..Default::default() };
        assert!(bridge.pool_commit_audit_on());
        assert!(bridge.pool_commit_audit_active());

        bridge.on_allocated(0x1000, 0x2000, false, true, 0x404);
        assert!(bridge.on_page_fault_commit(0x2000, |lazy| {
            assert!(lazy);
            true
        }));
        bridge.revoke_pool_commit_audit();
        assert!(!bridge.pool_commit_audit_active());

        assert_eq!(
            bridge.events(),
            vec![
                BridgeEvent::Allocated {
                    at: 0x1000,
                    size: 0x2000,
                    placeholder: false,
                    write_combined: true,
                    protect: 0x404,
                },
                BridgeEvent::PageFaultCommit { page: 0x2000, lazy_reserved: true, committed: true },
                BridgeEvent::AuditRevoked,
            ]
        );
    }
}
