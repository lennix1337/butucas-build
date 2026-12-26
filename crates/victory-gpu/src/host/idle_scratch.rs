//! Cold device-local scratch, not title resources. Only the existing owners
//! of already reset lists or returned common-state chunks can detach these.

use super::*;

pub(crate) const NORMAL_IDLE_MS: u64 = 30_000;
pub(crate) const PRESSURE_IDLE_MS: u64 = 10_000;

/// No title textures are evicted by this policy. A missing or zero DXGI
/// budget is not evidence of local pressure.
pub(super) fn pressure(memory: Option<[u64; 4]>, host_pressure: bool) -> bool {
    host_pressure || memory.is_some_and(|[budget, used, ..]| budget != 0 && used >= budget / 10 * 8)
}

pub(crate) fn old_enough(since: u64, now: u64, pressure: bool) -> bool {
    now.saturating_sub(since) >= if pressure { PRESSURE_IDLE_MS } else { NORMAL_IDLE_MS }
}

/// `VICTORY_INDIRECT_IDLE_TRIM=0` disables cold trimming of the private
/// clamping arguments of reset, idle lists. Never trims a recording list.
pub(crate) fn indirect_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INDIRECT_IDLE_TRIM").is_none_or(|v| v != "0"))
}

/// `VICTORY_CARD_FILL_IDLE_TRIM=1`: opt-in until in-game validation. Unlike
/// the indirect arguments, title shaders can read a card-fill chunk.
pub(super) fn card_fill_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_FILL_IDLE_TRIM").is_some_and(|v| v == "1"))
}

/// Returned chunks keep their existing LIFO reuse; a take removes the old
/// age. The timestamp is assigned under the owner's pool lock on return.
pub(super) struct ColdSpare<T> {
    kept: Vec<(T, u64)>,
}

impl<T> ColdSpare<T> {
    pub(super) const fn new() -> Self { Self { kept: Vec::new() } }

    pub(super) fn len(&self) -> usize { self.kept.len() }

    pub(super) fn give(&mut self, item: T, now: u64) { self.kept.push((item, now)); }

    pub(super) fn take(&mut self) -> Option<T> { self.kept.pop().map(|(item, _)| item) }

    pub(super) fn cold(&mut self, now: u64, pressure: bool, keep: usize) -> Vec<T> {
        // Never take the newest reserve, even when all entries are cold.
        let n = self.kept.len().saturating_sub(keep);
        let count = self.kept[..n].iter().take_while(|(_, since)| old_enough(*since, now, pressure)).count();
        self.kept.drain(..count).map(|(item, _)| item).collect()
    }

    /// Some returned objects can still be named by a separate owner. Keep
    /// those reusable, without letting one prevent trimming other cold ones.
    pub(super) fn cold_where(&mut self, now: u64, pressure: bool, keep: usize, eligible: impl Fn(&T) -> bool) -> Vec<T> {
        let n = self.kept.len().saturating_sub(keep);
        let cold = self.kept[..n].iter().take_while(|(_, since)| old_enough(*since, now, pressure)).count();
        self.kept.extract_if(..cold, |(item, _)| eligible(item)).map(|(item, _)| item).collect()
    }
}

impl HostList {
    /// Only called while the idle-list pool owns this reset list exclusively.
    /// Indirect arguments are generated anew before every execution. Their
    /// capacity is not part of the upload scratch counter; their contents
    /// are not required by a later recording. Keep the list and allocator.
    pub(crate) fn take_idle_indirect_scratch(&mut self, out: &mut Vec<ID3D12Resource>) -> u64 {
        let args = self.batch_args.get_mut().unwrap_or_else(|e| e.into_inner());
        // A non-reset list cannot enter this path. Fail closed if its batch
        // cursor says otherwise, rather than discarding any arguments.
        if args.1 != 0 { return 0; }
        let slot = self.indirect_args.get_mut().unwrap_or_else(|e| e.into_inner());
        let mut bytes = 0;
        if let Some((buffer, capacity)) = slot.take() {
            out.push(buffer);
            bytes += capacity;
        }
        bytes += args.0.len() as u64 * u64::from(BATCHES * crate::indirect::batch::JOBS * crate::indirect::batch::SLOT);
        out.append(&mut args.0);
        bytes
    }
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;

    #[test]
    fn returned_chunks_keep_order_age_and_warm_reserve() {
        let mut pool = ColdSpare::new();
        pool.give(1, 0);
        pool.give(2, 5_000);
        pool.give(3, 8_000);
        assert_eq!(pool.take(), Some(3));
        pool.give(3, 19_000);
        assert!(pool.cold(20_000, false, 1).is_empty());
        assert_eq!(pool.cold(20_000, true, 1), vec![1, 2]);
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.take(), Some(3));
        assert_eq!(pool.take(), None);
        assert!(!old_enough(11, 10, true));
        assert!(!pressure(Some([0, u64::MAX, 0, 0]), false));
        assert!(pressure(Some([100, 80, 0, 0]), false));
        assert!(!pressure(Some([100, 79, 0, 0]), false));
        assert!(pressure(None, true));
    }

    #[test]
    fn cold_spares_with_other_owners_stay_reusable_without_blocking_trim() {
        let mut pool = ColdSpare::new();
        for (item, since) in [(1, 0), (2, 1), (3, 2), (4, 19_000), (5, 19_001)] {
            pool.give(item, since);
        }
        assert_eq!(pool.cold_where(20_000, true, 2, |item| *item != 1), vec![2, 3]);
        assert_eq!(pool.take(), Some(5));
        assert_eq!(pool.take(), Some(4));
        assert_eq!(pool.take(), Some(1));
        assert_eq!(pool.take(), None);
    }

    #[test]
    fn reset_list_releases_indirect_backing_and_can_record_again() {
        let Some(host) = host() else { return };
        let mut list = host.new_list().unwrap();
        let before = host.video_memory().map(|m| m[1]);
        let large = list.indirect_scratch(16 << 20).unwrap();
        // SAFETY: live resource; GetDesc is a plain query.
        assert_eq!(unsafe { large.GetDesc() }.Width, 16 << 20);
        drop(large);
        for _ in 0..BATCHES + 1 { drop(list.batch_place().unwrap()); }
        // No batch commands were recorded. Return the synthetic batch cursor to
        // zero without recording barriers for the unwritten buffers.
        list.batch_args.get_mut().unwrap().1 = 0;
        list.close();
        host.execute(&[&list]);
        list.reset();
        let allocated = host.video_memory().map(|m| m[1]);
        let mut gone = Vec::new();
        let buffers = if crate::indirect::batch::reuse_scratch() { 1 } else { 2 };
        assert_eq!(list.take_idle_indirect_scratch(&mut gone), (16 << 20) + buffers as u64 * u64::from(BATCHES * crate::indirect::batch::JOBS * crate::indirect::batch::SLOT));
        assert_eq!(gone.len(), 1 + buffers);
        assert_eq!(list.take_idle_indirect_scratch(&mut gone), 0);
        drop(gone);
        let released = host.video_memory().map(|m| m[1]);
        println!("private indirect scratch DXGI local bytes: before={before:?} allocated={allocated:?} released={released:?}");
        let again = list.indirect_scratch(64 << 10).unwrap();
        // SAFETY: live resource and device, plain queries.
        assert_eq!(unsafe { again.GetDesc() }.Width, 64 << 10);
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }
}
