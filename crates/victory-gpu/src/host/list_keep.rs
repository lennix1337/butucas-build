//! What a list keeps alive until it has run (objects, snapshots, tickets),
//! and the per-list first-use and mark bookkeeping.
//! List threads write it; the submit thread reads it at preparation.
//! Guards rule 2: the objects live until the title is told the list ran.
//! Neighbours: `lists`, `retire_queue`, `deferred_work`.

use super::*;

/// A weak identity keeps the Arc allocation's address reserved even after
/// its data is dropped. Equal contents or a later snapshot do not qualify.
fn same_upload_snapshot<T>(old: &std::sync::Weak<T>, current: &std::sync::Arc<T>) -> bool {
    std::ptr::eq(old.as_ptr(), std::sync::Arc::as_ptr(current))
}

#[cfg(test)]
#[test]
fn rt_upload_snapshot_is_exact_without_retaining_the_old_data() {
    use std::sync::Arc;
    let a = Arc::new([1, 2]);
    let old = Arc::downgrade(&a);
    let b = Arc::new([1, 2]);
    assert!(same_upload_snapshot(&old, &a));
    assert!(!same_upload_snapshot(&old, &b));
    assert_eq!(Arc::strong_count(&a), 1);
    drop(a);
    assert!(old.upgrade().is_none());
    assert!(!same_upload_snapshot(&old, &b));
}

impl Deferred {
    fn hold_arc_once<T: Send + Sync + 'static>(&mut self, owner: &std::sync::Arc<T>) -> bool {
        let key = std::sync::Arc::as_ptr(owner) as usize;
        let ids = self.rt_position_ids.get_or_insert_with(|| Box::new([0; 16]));
        if ids.contains(&key) {
            return false;
        }
        // Publish an identity only after retaining its owner. A full memo
        // simply takes the original path, never evicts a live identity.
        self.held.push(Box::new(owner.clone()));
        if let Some(slot) = ids.iter_mut().find(|id| **id == 0) {
            *slot = key;
        }
        true
    }
}

#[cfg(test)]
#[test]
fn exact_position_owners_are_pinned_once_and_never_across_reset() {
    use std::sync::Arc;
    let mut d = Deferred::default();
    let a = Arc::new(vec![1u64, 2]);
    let b = Arc::new(vec![1u64, 2]); // Equal data does not establish identity.
    // First-sight IDs are unrelated; even an exact numeric collision must
    // not suppress ownership (or be added by this memo).
    assert!(d.kept_ids.insert(Arc::as_ptr(&a) as usize));
    assert!(d.hold_arc_once(&a));
    assert!(!d.hold_arc_once(&a));
    assert!(d.hold_arc_once(&b));
    assert!(!d.kept_ids.contains(&(Arc::as_ptr(&b) as usize)));
    assert_eq!(d.held.len(), 2);
    assert_eq!(Arc::strong_count(&a), 2);
    let old = Arc::downgrade(&a);
    drop(a);
    assert!(old.upgrade().is_some());
    d.reset_with_storage(true);
    assert!(old.upgrade().is_none());
    assert_eq!(Arc::strong_count(&b), 1);
    assert!(d.hold_arc_once(&b));
    d.reset_with_storage(false);
    assert!(d.hold_arc_once(&b));
}

#[cfg(test)]
#[test]
fn full_position_owner_memo_falls_back_to_retention() {
    use std::sync::Arc;
    let mut d = Deferred::default();
    let owners: Vec<_> = (0..17).map(Arc::new).collect();
    for owner in &owners {
        assert!(d.hold_arc_once(owner));
    }
    assert!(!d.hold_arc_once(&owners[0]));
    assert!(d.hold_arc_once(&owners[16]));
    assert_eq!(d.held.len(), 18);
    assert_eq!(Arc::strong_count(&owners[16]), 3);
    d.reset_with_storage(true);
    assert!(d.rt_position_ids.is_none());
    assert_eq!(Arc::strong_count(&owners[16]), 1);
    assert!(d.hold_arc_once(&owners[16]));
}

impl HostList {
    /// Both addresses refer to immutable, list-owned scratch, not guest
    /// buffers. Reset clears the memo before it rewinds scratch.
    pub(crate) fn rt_live_upload(&self, snapshot: &std::sync::Arc<crate::rt::Live>) -> Option<(u64, u64)> {
        self.deferred().rt_live_upload.as_ref()
            .filter(|(old, _)| same_upload_snapshot(old, snapshot))
            .map(|(_, pair)| *pair)
    }

    /// Called only after both allocations and CPU writes succeeded.
    /// Never hold the Deferred lock across scratch allocation.
    pub(crate) fn remember_rt_live_upload(&self, snapshot: &std::sync::Arc<crate::rt::Live>, pair: (u64, u64)) {
        self.deferred().rt_live_upload = Some((std::sync::Arc::downgrade(snapshot), pair));
    }

    /// Keeps `object` alive until the list is reset.
    pub(crate) fn keep(&self, object: &impl Interface) {
        if let Ok(object) = object.cast::<windows::core::IUnknown>() {
            self.deferred().kept.push(object);
        }
    }

    /// The photo's copy of the upscaler's output, recorded in this list: given
    /// to the photo when the list has run ([`super::read_backs`]), dropped at
    /// the reset if it never does.
    pub(crate) fn keep_photo(&self, scene: crate::photo::Scene) {
        self.deferred().photo = Some(scene);
    }

    /// Keeps `thing` until the list is reset (after it has run, or without running).
    pub(crate) fn hold(&self, thing: Box<dyn std::any::Any + Send>) {
        self.deferred().held.push(thing);
    }

    /// Retain an Arc once per exact list recording. Insert the identity and
    /// its owning reference under the same Deferred lock.
    pub(crate) fn hold_arc_once<T: Send + Sync + 'static>(&self, owner: &std::sync::Arc<T>) -> bool {
        self.deferred().hold_arc_once(owner)
    }

    pub(crate) fn keep_rt_post(&self, post: std::sync::Arc<crate::rt::PostBuild>) {
        self.deferred().rt_posts.push(post);
    }

    pub(crate) fn keep_rt_top(&self, top: std::sync::Arc<crate::rt::TopBuild>) {
        self.deferred().rt_tops.push(top);
    }

    pub(crate) fn note_rt_read(&self) {
        self.deferred().rt_read = true;
    }

    pub(crate) fn note_rt_write(&self) {
        self.deferred().rt_write = true;
    }

    pub(crate) fn hold_xess_snapshot(&self, lease: crate::streamline::XessListLease) {
        self.deferred().xess_snapshots.push(lease);
    }

    pub(super) fn take_xess_snapshots(&self) -> Vec<crate::streamline::XessListLease> {
        std::mem::take(&mut self.deferred().xess_snapshots)
    }

    /// Only for a completed detached flight (whose recorded list is never
    /// executed again) or the synchronous presenter after its GPU wait.
    /// This drops no title resources or generic list holds. The note ledger
    /// and deferred SDK session retain their own independent snapshot leases.
    pub(crate) fn release_xess_snapshots(&self) {
        drop(self.take_xess_snapshots());
    }

    pub(crate) fn mark_xess_sr(&self, ticket: crate::xess::sr::Submission) {
        self.deferred().xess_sr.push(ticket);
    }

    /// Whether this is the list's first sight of `id` since its reset.
    pub(crate) fn first(&self, id: usize) -> bool {
        self.deferred().kept_ids.insert(id)
    }

    /// Whether this is the first time since the reset that the list asks
    /// about `key` (a texture to bring up to date).
    ///
    /// `VICTORY_LT_FIRST_USE_MEMO=1` (off by default; live with `VICTORY_AB`):
    /// a key found taken is remembered in `use_seen` (4 places by the key's
    /// low bits) and answered without the list's lock the next time. The set
    /// only grows between resets (`reset` replaces it whole and clears the
    /// places after), and a place is written only once its key is in the set,
    /// so a hit says what the set would. Key 0 is never remembered.
    pub(crate) fn first_use(&self, key: usize) -> bool {
        if key == 0 || !crate::asked_for!("VICTORY_LT_FIRST_USE_MEMO") {
            return self.deferred().textures.insert(key);
        }
        let place = &self.use_seen[(key >> 4 ^ key) & 3];
        if place.load(Ordering::Relaxed) == key {
            return false;
        }
        let first = self.deferred().textures.insert(key);
        place.store(key, Ordering::Relaxed);
        first
    }

    /// [`HostList::first_use`] for the key one list asks about at every draw
    /// (the heap's table of strides): with `VICTORY_HEAP_BUFFERS_MEMO` (off,
    /// live) the last key found taken is remembered without the lock. The
    /// word is written only after the key is in the set and cleared with it.
    pub(crate) fn first_use_heap(&self, key: usize) -> bool {
        if !crate::toggled_off!("VICTORY_HEAP_BUFFERS_MEMO") {
            return self.first_use(key);
        }
        if self.heap_seen.load(Ordering::Relaxed) == key {
            return false;
        }
        let first = self.first_use(key);
        self.heap_seen.store(key, Ordering::Relaxed);
        first
    }

    /// Whether `key` was asked about ([`HostList::first_use`]) since the
    /// reset.
    pub(crate) fn used(&self, key: usize) -> bool {
        self.deferred().textures.contains(&key)
    }

    /// [`HostList::used`] for the keys `ask` asks about, under one lock.
    pub(crate) fn used_among<R>(&self, ask: impl FnOnce(&dyn Fn(usize) -> bool) -> R) -> R {
        let held = self.deferred();
        ask(&|key| held.textures.contains(&key))
    }

    /// The list recorded upscaling `id` (`crate::streamline`).
    pub(crate) fn mark_upscale(&self, id: u64) {
        self.upscale.store(id, Ordering::Relaxed);
    }

    /// The upscaling the list recorded, taken (0 for none).
    pub(crate) fn take_upscale(&self) -> u64 {
        self.upscale.swap(0, Ordering::Relaxed)
    }

    /// DLSS-G retains the recording identity until reset so an execution
    /// of the same recording cannot silently reuse the previous note.
    pub(crate) fn upscale_id(&self) -> u64 {
        self.upscale.load(Ordering::Relaxed)
    }

    /// Exact state at this point in the recording, not the globally
    /// submitted state or the requested state of a superset read.
    pub(crate) fn recorded_texture_state(&self, copy: &std::sync::Arc<crate::resource::HostTexture>) -> Option<u32> {
        self.states.lock().unwrap_or_else(|e| e.into_inner())
            .get(&(std::sync::Arc::as_ptr(copy) as usize)).map(|(_, state, _)| *state)
    }

    /// The list recorded copy `id` of the colour without the interface
    /// (`crate::streamline`, frame generation).
    pub(crate) fn mark_hudless(&self, id: u64) {
        self.hudless.store(id, Ordering::Relaxed);
    }

    /// The copy the list recorded (0 for none).
    pub(crate) fn hudless(&self) -> u64 {
        self.hudless.load(Ordering::Relaxed)
    }

    /// As [`HostList::hudless`], taken.
    pub(crate) fn take_hudless(&self) -> u64 {
        self.hudless.swap(0, Ordering::Relaxed)
    }
}
