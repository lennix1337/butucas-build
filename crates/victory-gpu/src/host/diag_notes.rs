//! Debug names for D3D12 objects and the notes a list keeps of what it did
//! (`note_op`, `note_read`, pipelines used), read when a list is blamed for
//! a fault. Written on the list threads; read by `removal_log`.
//! Moves no bytes. Neighbours: `lists`, `removal_log`, `marker_text`.

use super::*;
use std::sync::Arc;

/// Content, not allocation identity, determines a diagnostic name.
/// Acquire its owner only on the first occurrence of the text in this list.
fn remember_pipeline_name(names: &mut std::collections::BTreeSet<Arc<str>>, name: &str, own: impl FnOnce() -> Arc<str>) {
    if !names.contains(name) {
        names.insert(own());
    }
}

/// Names a host object for the device-removed report, which names the
/// allocations a page fault hit (only with device-removed data on), or for
/// the frame recorder (`VICTORY_RECORD`).
pub(crate) fn name(object: &impl Interface, text: impl FnOnce() -> String) {
    #[cfg(feature = "diagnostics")]
    if crate::book::on()
        && let Ok(resource) = object.cast::<ID3D12Resource>()
    {
        let text = text();
        crate::book::made(&resource, || text.clone());
        return name_it(object, || text);
    }
    name_it(object, text);
}

pub(super) fn name_it(object: &impl Interface, text: impl FnOnce() -> String) {
    #[cfg(feature = "ab")]
    let text = {
        let mut text = Some(text);
        let kept = crate::replay::passes::on().then(|| {
            let kept = (text.take().expect("taken once"))();
            crate::replay::passes::named(object.as_raw(), &kept);
            kept
        });
        move || kept.unwrap_or_else(|| (text.expect("not taken"))())
    };
    #[cfg(feature = "diagnostics")]
    if crate::replay::record::on() {
        let text = text();
        crate::replay::record::name(object, &text);
        if (dred_any() || dred_page_faults())
            && let Ok(object) = object.cast::<ID3D12Object>()
        {
            // SAFETY: a plain call on a live object.
            let _ = unsafe { object.SetName(&windows::core::HSTRING::from(text)) };
        }
        return;
    }
    // Page-fault data (on by default) lists allocations by these names.
    if (dred_any() || dred_page_faults())
        && let Ok(object) = object.cast::<ID3D12Object>()
    {
        // SAFETY: a plain call on a live object.
        let _ = unsafe { object.SetName(&windows::core::HSTRING::from(text())) };
    }
}

impl HostList {
    /// Notes what the command about to be recorded does, as a marker
    /// command whose text the list keeps (diagnostics, with device-removed
    /// data on): the report pairs the breadcrumbs' marker commands with the
    /// texts in order and names the commands a fault stopped among.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_op(&self, what: impl FnOnce() -> String) {
        self.note(what, None);
    }

    /// As [`HostList::note_op`], for a copy that reads the host GPU range
    /// `(address, bytes)`: the report places the faulting address in it.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_read(&self, what: impl FnOnce() -> String, range: (u64, u64)) {
        self.note(what, Some(range));
    }

    #[cfg(feature = "diagnostics")]
    pub(super) fn note(&self, what: impl FnOnce() -> String, range: Option<(u64, u64)>) {
        if marks() {
            // SAFETY: an open list; the text is copied when recorded, and the event ends at the
            // next command's or where the list closes ([`HostList::stamp_end`]).
            unsafe {
                if self.marked.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    self.list.EndEvent();
                }
                marker_text::with_utf16(&what(), 120, |text| {
                    self.list.BeginEvent(0, Some(text.as_ptr().cast()), 2 * text.len() as u32);
                });
            }
            return;
        }
        // Timing names the commands it times, without the device-removed
        // data's cost from the start.
        if !dred_on() && !timing() {
            crate::capture::op(std::ptr::from_ref(self) as usize, what);
            return;
        }
        {
            let started = std::time::Instant::now();
            let at = self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32;
            if let Some((heap, _)) = self.stamps() && at < STAMPS - 1 {
                // SAFETY: an open list and our query heap.
                unsafe { self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
            }
            let what = what();
            crate::capture::op(std::ptr::from_ref(self) as usize, || what.clone());
            // SAFETY: an open list; the marker is copied when recorded.
            marker_text::with_utf16(&what, usize::MAX, |text| unsafe {
                self.list.SetMarker(0, Some(text.as_ptr().cast()), 2 * text.len() as u32)
            });
            self.notes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((what, range));
            crate::copystat::add(crate::copystat::C::NoteNs, started.elapsed().as_nanos() as u64);
        }
    }

    /// Whether nothing recorded since the list was opened does any work:
    /// no draw or dispatch (the first keeps its pipeline), no copy, clear,
    /// upload or resolve (they defer a step or move a texture's state), no
    /// bottom-of-pipe write. State set on the list does not count.
    pub(crate) fn untouched(&self) -> bool {
        {
            let deferred = self.deferred();
            if !(deferred.copies.is_empty()
                && deferred.uploads.is_empty()
                && deferred.kept.is_empty()
                && deferred.textures.is_empty()
                && deferred.writes.is_empty()
                && deferred.backs.is_empty()
                && deferred.texture_backs.is_empty())
            {
                return false;
            }
        }
        self.states.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
            && self.twins.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Notes an indirect execution, while device-removed data is kept
    /// ([`indirects`]).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn ran_indirect(&self, pipeline: usize, name: &str, kind: u32, count: u32, user: &[u32]) {
        if dred_on() || dred_light() {
            self.indirects.lock().unwrap_or_else(|e| e.into_inner()).note(pipeline, name, kind, count, user);
        }
    }

    /// Unique pipeline names recorded on this list (total count and up to `limit`).
    pub(crate) fn pipelines_summary(&self, limit: usize) -> (usize, Vec<String>) {
        let pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        (pipelines.len(), pipelines.iter().take(limit).map(|name| name.to_string()).collect())
    }

    /// Notes a pipeline the list binds.
    pub(crate) fn used_pipeline(&self, name: &str) {
        let mut pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        remember_pipeline_name(&mut pipelines, name, || Arc::from(name));
    }

    /// The list binds a pipeline: it and its root signature are kept until
    /// the list is reset, and its name noted, the first time only (a kept
    /// pipeline's address names no other).
    pub(crate) fn bind_pipeline(&self, name: &Arc<str>, pso: &ID3D12PipelineState, root: &ID3D12RootSignature) {
        // `VICTORY_BIND_PIPELINE_MEMO` (off, live): a pipeline this list
        // bound before is found in a table of eight words, without the
        // deferred lock (1.0 % of the recording threads, f-prof-1129-1107).
        let key = pso.as_raw() as usize;
        let memo = crate::toggled_off!("VICTORY_BIND_PIPELINE_MEMO");
        let seen = &self.bound_seen[(key >> 4) & 7];
        if memo && seen.load(Ordering::Relaxed) == key {
            return;
        }
        {
            let mut deferred = self.deferred();
            if !deferred.bound.insert(key) {
                // (In the set, so the table may say so.)
                seen.store(key, Ordering::Relaxed);
                return;
            }
            seen.store(key, Ordering::Relaxed);
            deferred.kept.push(pso.clone().into());
            deferred.kept.push(root.clone().into());
        }
        let mut pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        remember_pipeline_name(&mut pipelines, name, || Arc::clone(name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_names_share_text_by_content_and_outlive_pipeline() {
        let a: Arc<str> = Arc::from("vertex A pixel B");
        let equal: Arc<str> = Arc::from("vertex A pixel B");
        let other: Arc<str> = Arc::from("compute C");
        let mut first = std::collections::BTreeSet::new();
        let mut second = std::collections::BTreeSet::new();
        remember_pipeline_name(&mut first, &a, || Arc::clone(&a));
        remember_pipeline_name(&mut second, &a, || Arc::clone(&a));
        remember_pipeline_name(&mut first, &equal, || panic!("same text must not acquire another owner"));
        remember_pipeline_name(&mut first, &other, || Arc::clone(&other));
        assert!(Arc::ptr_eq(first.get(a.as_ref()).unwrap(), &a));
        assert!(Arc::ptr_eq(second.get(a.as_ref()).unwrap(), &a));
        assert_eq!(Arc::strong_count(&a), 3);
        assert_eq!(Arc::strong_count(&equal), 1);
        drop(a);
        drop(equal);
        drop(other);
        assert_eq!(first.iter().map(|s| s.as_ref()).collect::<Vec<_>>(), ["compute C", "vertex A pixel B"]);
        first.clear();
        assert_eq!(second.iter().map(|s| s.as_ref()).collect::<Vec<_>>(), ["vertex A pixel B"]);
    }
}
