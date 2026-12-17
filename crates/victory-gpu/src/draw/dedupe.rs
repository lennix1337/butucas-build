//! What a host list was last given for its root arguments and its vertex and
//! index buffers, so that a draw does not record a call that sets what is
//! set (`VICTORY_ROOT_DEDUPE=1`, read in `crate::draw`). Idea from the
//! RAZDA4A-XEN fork (its `root_val_hit`, `root_consts_hit` and
//! `clear_host_roots`), written again for this tree.
//!
//! Where the bytes are: nothing here touches them. The values are the 64-bit
//! addresses, descriptor handles and dwords that go into the list's calls;
//! the cache only decides whether a call is recorded. The saving is the
//! driver's work per call on the title's recording thread, not a copy.
//!
//! A root argument is only defined after the root signature it belongs to:
//! setting a root signature leaves every argument of that side (graphics or
//! compute) undefined, so the owner clears its side's cache whenever it
//! records one (`RootArgs::clear`), and everything that records behind the
//! owner's back makes the owner forget its root signatures first
//! (`State::replay`, the indirect and ambient passes), which makes the next
//! bind record its own and clear.

/// Kinds of a cached root argument; 0 is "not set since the signature".
pub(crate) const CBV: u8 = 1;
pub(crate) const SRV: u8 = 2;
pub(crate) const UAV: u8 = 3;
pub(crate) const TABLE: u8 = 4;

/// Root parameters cached per side. A signature has 64 dwords, so more
/// parameters than this are possible (one dword tables); the ones past it
/// are always recorded.
const PARAMS: usize = 32;
/// Parameters whose root constants are cached, and the most dwords of one.
const CONSTS: usize = 8;
const CONST_DWORDS: usize = 32;

/// What one side (graphics or compute) of a host list holds.
pub(crate) struct RootArgs {
    values: [(u8, u64); PARAMS],
    /// Per parameter: how many dwords (0: not set), and which.
    consts: [(u8, [u32; CONST_DWORDS]); CONSTS],
}

impl Default for RootArgs {
    fn default() -> Self {
        Self { values: [(0, 0); PARAMS], consts: [(0, [0; CONST_DWORDS]); CONSTS] }
    }
}

impl RootArgs {
    /// A root signature was set (or may have been, behind our back): no
    /// argument is defined any more.
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    /// True if the list already has `value` of `kind` at `param`, so the
    /// call is not recorded. Otherwise remembers it: the caller records it.
    pub(crate) fn value_hit(&mut self, param: u32, kind: u8, value: u64) -> bool {
        let Some(slot) = self.values.get_mut(param as usize) else { return false };
        if *slot == (kind, value) {
            return true;
        }
        *slot = (kind, value);
        false
    }

    /// As [`RootArgs::value_hit`], for the root constants of `param`
    /// (set from their first dword).
    pub(crate) fn consts_hit(&mut self, param: u32, values: &[u32]) -> bool {
        let n = values.len();
        let Some(slot) = self.consts.get_mut(param as usize) else { return false };
        if n == 0 || n > CONST_DWORDS {
            // Not kept: and what was kept for it is no longer what it has.
            slot.0 = 0;
            return false;
        }
        if usize::from(slot.0) == n && slot.1[..n] == *values {
            return true;
        }
        slot.0 = n as u8;
        slot.1[..n].copy_from_slice(values);
        false
    }

    /// A call that changes some dwords of `param` was recorded (a single
    /// constant at an offset): what was kept for it is no longer known.
    pub(crate) fn forget_consts(&mut self, param: u32) {
        if let Some(slot) = self.consts.get_mut(param as usize) {
            slot.0 = 0;
        }
    }
}

/// A vertex buffer view: address, size, stride.
pub(crate) type VertexKey = (u64, u32, u32);
/// An index buffer view: address, size, format.
pub(crate) type IndexKey = (u64, u32, i32);

/// The vertex and index buffers the host list has.
#[derive(Default)]
pub(crate) struct InputArgs {
    vertex: [VertexKey; 32],
    /// The slots of `vertex` the list was given since it was new.
    known: u32,
    index: Option<IndexKey>,
}

impl InputArgs {
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    /// True if slots `0..views.len()` already have `views`.
    pub(crate) fn vertex_hit(&mut self, views: &[VertexKey]) -> bool {
        let n = views.len().min(32);
        let mask = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
        if self.known & mask == mask && self.vertex[..n] == views[..n] {
            return true;
        }
        self.vertex[..n].copy_from_slice(&views[..n]);
        self.known |= mask;
        false
    }

    /// The exact view already bound on the list, if it is still known.
    pub(crate) fn vertex_view(&self, slot: u32) -> Option<VertexKey> {
        (slot < 32 && self.known & (1 << slot) != 0).then(|| self.vertex[slot as usize])
    }

    pub(crate) fn index_view(&self) -> Option<IndexKey> { self.index }

    /// Something else set the view of `slot`.
    pub(crate) fn forget_vertex(&mut self, slot: u32) {
        if slot < 32 {
            self.known &= !(1 << slot);
        }
    }

    pub(crate) fn index_hit(&mut self, key: IndexKey) -> bool {
        if self.index == Some(key) {
            return true;
        }
        self.index = Some(key);
        false
    }

    pub(crate) fn forget_index(&mut self) {
        self.index = None;
    }
}

/// Everything a state keeps for the switch, and what it saved since the
/// counts were last taken ([`Dedupe::take`]).
#[derive(Default)]
pub(crate) struct Dedupe {
    /// Graphics, compute.
    pub(crate) roots: [RootArgs; 2],
    pub(crate) input: InputArgs,
    /// Calls not recorded, calls recorded: root arguments, then buffers.
    pub(crate) skipped: [u32; 2],
    pub(crate) recorded: [u32; 2],
}

impl Dedupe {
    /// The root signature of `side` (1 compute) was set, or is no longer
    /// known to be the one set.
    pub(crate) fn roots_set(&mut self, side: usize) {
        self.roots[side].clear();
    }

    /// `hit` is the answer of a `*_hit` call for root arguments (`which` 0)
    /// or buffers (1); counted.
    pub(crate) fn count(&mut self, which: usize, hit: bool) -> bool {
        if hit {
            self.skipped[which] += 1;
        } else {
            self.recorded[which] += 1;
        }
        hit
    }

    /// The counts since the last call: skipped and recorded, each root
    /// arguments then buffers.
    pub(crate) fn take(&mut self) -> ([u32; 2], [u32; 2]) {
        (std::mem::take(&mut self.skipped), std::mem::take(&mut self.recorded))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_recorded_once_until_it_changes() {
        let mut a = RootArgs::default();
        assert!(!a.value_hit(3, CBV, 0x1000));
        assert!(a.value_hit(3, CBV, 0x1000));
        assert!(!a.value_hit(3, CBV, 0x2000));
        assert!(a.value_hit(3, CBV, 0x2000));
        // another parameter has its own
        assert!(!a.value_hit(4, CBV, 0x2000));
    }

    #[test]
    fn the_kind_is_part_of_the_value() {
        let mut a = RootArgs::default();
        assert!(!a.value_hit(0, CBV, 7));
        assert!(!a.value_hit(0, SRV, 7));
        assert!(!a.value_hit(0, TABLE, 7));
        assert!(a.value_hit(0, TABLE, 7));
    }

    #[test]
    fn an_address_of_zero_is_not_taken_for_unset() {
        let mut a = RootArgs::default();
        // nothing is set after a signature: a zero address must be recorded
        assert!(!a.value_hit(1, UAV, 0));
        assert!(a.value_hit(1, UAV, 0));
    }

    #[test]
    fn a_new_signature_forgets_everything() {
        let mut a = RootArgs::default();
        a.value_hit(2, SRV, 5);
        a.consts_hit(1, &[1, 2, 3]);
        a.clear();
        assert!(!a.value_hit(2, SRV, 5));
        assert!(!a.consts_hit(1, &[1, 2, 3]));
    }

    #[test]
    fn constants_compare_by_length_and_content() {
        let mut a = RootArgs::default();
        assert!(!a.consts_hit(0, &[1, 2, 3, 4]));
        assert!(a.consts_hit(0, &[1, 2, 3, 4]));
        assert!(!a.consts_hit(0, &[1, 2, 3, 5]));
        // a shorter set is not the longer one
        assert!(!a.consts_hit(0, &[1, 2, 3]));
        assert!(a.consts_hit(0, &[1, 2, 3]));
        // zeros are set values, not unset
        assert!(!a.consts_hit(1, &[0, 0]));
        assert!(a.consts_hit(1, &[0, 0]));
    }

    #[test]
    fn constants_set_in_part_are_forgotten() {
        let mut a = RootArgs::default();
        a.consts_hit(2, &[9, 9, 9]);
        a.forget_consts(2);
        assert!(!a.consts_hit(2, &[9, 9, 9]));
    }

    #[test]
    fn too_long_or_far_arguments_are_always_recorded() {
        let mut a = RootArgs::default();
        let long = [1u32; 33];
        assert!(!a.consts_hit(0, &long));
        assert!(!a.consts_hit(0, &long));
        assert!(!a.consts_hit(100, &[1]));
        assert!(!a.consts_hit(100, &[1]));
        assert!(!a.value_hit(100, CBV, 1));
        assert!(!a.value_hit(100, CBV, 1));
        // a long set also drops what the parameter held before
        a.consts_hit(0, &[1, 2]);
        a.consts_hit(0, &long);
        assert!(!a.consts_hit(0, &[1, 2]));
    }

    #[test]
    fn vertex_buffers_hit_only_when_every_slot_is_known_and_equal() {
        let mut i = InputArgs::default();
        let v = [(0x100, 64, 16), (0, 0, 0), (0x300, 32, 8)];
        assert!(!i.vertex_hit(&v));
        assert!(i.vertex_hit(&v));
        // fewer slots, all known and equal
        assert!(i.vertex_hit(&v[..2]));
        // more slots than were set: slot 3 was never given
        let more = [v[0], v[1], v[2], (0x400, 16, 4)];
        assert!(!i.vertex_hit(&more));
        assert!(i.vertex_hit(&more));
        // a change in one slot
        let mut changed = more;
        changed[2].0 = 0x340;
        assert!(!i.vertex_hit(&changed));
        assert!(i.vertex_hit(&changed));
    }

    #[test]
    fn an_empty_slot_is_set_before_it_is_taken_for_empty() {
        let mut i = InputArgs::default();
        // the list's slot 0 is unset, not a zero view
        assert!(!i.vertex_hit(&[(0, 0, 0)]));
        assert!(i.vertex_hit(&[(0, 0, 0)]));
    }

    #[test]
    fn a_slot_set_elsewhere_is_recorded_again() {
        let mut i = InputArgs::default();
        let v = [(0x100, 64, 16), (0x200, 64, 16)];
        i.vertex_hit(&v);
        i.forget_vertex(1);
        assert_eq!(i.vertex_view(0), Some(v[0]));
        assert_eq!(i.vertex_view(1), None);
        assert_eq!(i.vertex_view(32), None);
        assert!(!i.vertex_hit(&v));
        i.forget_vertex(0);
        assert!(!i.vertex_hit(&v[..1]));
        // slot 1 was set again above; slot 0 is again
        assert!(i.vertex_hit(&v));
    }

    #[test]
    fn all_thirty_two_slots_are_kept() {
        let mut i = InputArgs::default();
        let v: Vec<VertexKey> = (0..32).map(|s| (0x1000 + s as u64, 4, 4)).collect();
        assert!(!i.vertex_hit(&v));
        assert!(i.vertex_hit(&v));
    }

    #[test]
    fn the_index_buffer_hits_when_equal() {
        let mut i = InputArgs::default();
        assert!(!i.index_hit((0x500, 128, 57)));
        assert!(i.index_hit((0x500, 128, 57)));
        assert!(!i.index_hit((0x500, 128, 42)));
        assert_eq!(i.index_view(), Some((0x500, 128, 42)));
        i.forget_index();
        assert_eq!(i.index_view(), None);
        assert!(!i.index_hit((0x500, 128, 42)));
    }

    #[test]
    fn counts_are_taken_once() {
        let mut d = Dedupe::default();
        assert!(d.count(0, true));
        assert!(!d.count(0, false));
        assert!(d.count(1, true));
        assert_eq!(d.take(), ([1, 1], [1, 0]));
        assert_eq!(d.take(), ([0, 0], [0, 0]));
    }

    #[test]
    fn a_signature_clears_its_side_only() {
        let mut d = Dedupe::default();
        d.roots[0].value_hit(0, CBV, 1);
        d.roots[1].value_hit(0, CBV, 1);
        d.input.index_hit((1, 2, 3));
        d.roots_set(1);
        assert!(d.roots[0].value_hit(0, CBV, 1));
        assert!(!d.roots[1].value_hit(0, CBV, 1));
        // the buffers are not root arguments
        assert!(d.input.index_hit((1, 2, 3)));
        d.input.clear();
        assert!(!d.input.index_hit((1, 2, 3)));
    }
}
