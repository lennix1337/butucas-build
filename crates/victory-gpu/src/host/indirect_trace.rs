//! Diagnostic recording hooks kept outside the host's main source file.

use super::HostList;
use crate::indirect::{stats, trace};

impl HostList {
    pub(crate) fn indirect_trace_ordinal(&self) -> (u64, u64) {
        self.deferred().indirect_trace.ordinal()
    }

    pub(crate) fn hold_indirect_trace(&self, request: trace::Request) {
        self.deferred().indirect_trace.held.push(request);
    }

    pub(crate) fn keep_indirect_trace(&self, snapshot: trace::Snapshot) {
        self.deferred().indirect_trace.snapshots.push(snapshot);
    }

    pub(crate) fn keep_decal_capture(&self, snapshot: std::sync::Arc<crate::draw::decal_capture::Snapshot>) {
        self.deferred().indirect_trace.decal.push(snapshot);
    }

    pub(crate) fn keep_direct_trace(&self, direct: trace::Direct) {
        self.deferred().indirect_trace.direct.push(direct);
    }

    pub(crate) fn begin_mesh_stats(
        &self,
        pso: usize,
        identity: impl FnOnce() -> stats::Identity,
        operation: stats::Operation,
        frame: u64,
    ) -> Option<stats::Ticket> {
        // Feature checks, driver allocation and slot reclamation precede the
        // recording lock. Submit and Map subsequently use this same Deferred.
        let prepared = stats::prepare(self.engine);
        let mut deferred = self.deferred();
        let serial = deferred.indirect_trace.serial();
        deferred.indirect_trace.stats.begin(
            &self.list, serial, pso, identity, operation, frame, prepared,
        )
    }

    pub(crate) fn end_mesh_stats(&self, ticket: Option<stats::Ticket>) {
        if let Some(ticket) = ticket {
            self.deferred().indirect_trace.stats.end(&self.list, ticket);
        }
    }

    pub(super) fn close_mesh_stats(&self) {
        if stats::enabled() {
            self.deferred().indirect_trace.stats.close(&self.list);
        }
    }
}
#[cfg(test)]
impl HostList {
    pub(crate) fn mesh_stats_test_submitted(
        &self,
        value: u64,
        fence: &windows::Win32::Graphics::Direct3D12::ID3D12Fence,
    ) {
        self.deferred().indirect_trace.submitted(value, fence);
    }

    pub(crate) fn mesh_stats_test_land(
        &self,
        fence: &windows::Win32::Graphics::Direct3D12::ID3D12Fence,
    ) {
        self.deferred().indirect_trace.land(fence);
    }

    pub(crate) fn mesh_stats_test_snapshot(&self) -> stats::hardware::Snapshot {
        self.deferred().indirect_trace.stats.test_snapshot()
    }

    pub(crate) fn mesh_stats_test_discard(&self) {
        let mut deferred = self.deferred();
        let old = std::mem::take(&mut deferred.indirect_trace.stats);
        // Match reset's lock scope while retaining the native list and allocator.
        drop(old);
    }
}
