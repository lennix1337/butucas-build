//! Which memory a draw reads is ready: the marks a translated program asks for (`resolve_marks`),
//! and the checks that a view's bytes are on the card (`memory_ready`, `heap_of`).
//! Runs on the list threads while a draw is prepared.
//! Must not change what a mark means; marks are read again at the submission.
//! Neighbours: `ready.rs` (the cache of ready views), `bind.rs`, `crate::marks`.

use super::*;

impl State {
    /// The title address of the ray-tracing structure the view at dword `dword` of the
    /// descriptor table of root parameter `slot` names (`crate::bvh::structure_view`).
    pub(super) fn structure_view_address(&self, compute: bool, slot: u8, dword: u32) -> Option<u64> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        crate::descriptor::view(table + u64::from(dword) * 4).as_ref().and_then(crate::bvh::structure_view)
    }

    /// Whether the marks' view is in the bound view heap, for a marked program's draw.
    pub(super) fn marks_ready(&self) -> bool {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        };
        crate::marks::address() != 0 && heap.is_some_and(|h| crate::marks::slot(h).is_some())
    }

    /// The view heap slot a marked program writes its marks through: the marks' view in a marked
    /// draw, else a null view (its marks are dropped).
    pub(super) fn mark_slot(&self) -> u32 {
        let Some(heap) = (match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }) else {
            return u32::MAX;
        };
        match crate::marks::covered().then(|| crate::marks::slot(heap)).flatten() {
            Some(slot) => slot,
            None => crate::marks::null_slot(heap),
        }
    }

    /// Resolves, for the draw of stage program `t`, every view a marked program stores through
    /// (the places [`Self::view_address`] and `root_uav` find them at), each with the two words
    /// `crate::marks::words` gives it. `None` if one is not found, or has no place in the marks'
    /// space: the draw is then no covered one (its program's marks go nowhere, and what it
    /// declares is compared whole), which is the only way a store is never left unmarked.
    ///
    /// A binding through which nothing is declared (the title's view there is null, or names no copy:
    /// `descriptor::host::buffer_copy` and `shadow::find`, which `readable_now` asks too) is bound
    /// with the words that send a program's marks past the marks' buffer: a store through it reaches
    /// no compared copy, so no piece is left unmarked by it. A copy that has no place in the marks'
    /// space (not compared, or no room) is bound the same way: what is declared of it is compared
    /// whole or not at all (`marks_plan::declared`). Err: the binding, and why it is not resolved.
    pub(super) fn resolve_marks(&self, compute: bool, t: &crate::pipeline::Translated) -> Result<Vec<crate::marks::Bound>, (u8, u32, &'static str)> {
        use victory_shader::emit::{USER_MARK_ELEMENT, USER_MARK_ORIGIN};
        let mut out: Vec<crate::marks::Bound> = Vec::new();
        for u in &t.host.user_data {
            if u.root != RootType::Other(USER_MARK_ORIGIN) {
                continue;
            }
            if out.iter().any(|b| (b.slot, b.dword) == (u.slot, u.dword)) {
                continue;
            }
            let typed = t.host.user_data.iter().any(|e| e.root == RootType::Other(USER_MARK_ELEMENT) && (e.slot, e.dword) == (u.slot, u.dword));
            let Some((shadow, at, address, len, _)) = self.mark_view(compute, u.slot, u.dword) else {
                match self.mark_nothing(compute, u.slot, u.dword) {
                    None => return Err((u.slot, u.dword, "the view is found but its place in the copy is not")),
                    Some(_) => {
                        out.push(crate::marks::Bound {
                            slot: u.slot,
                            dword: u.dword,
                            shadow: 0,
                            address: 0,
                            len: 0,
                            words: crate::marks::AWAY,
                            element: u32::from(typed),
                        });
                        continue;
                    }
                }
            };
            let words = crate::marks::words(&shadow, at);
            if words == crate::marks::AWAY {
                if crate::marks::base_of(&shadow).is_some() {
                    return Err((u.slot, u.dword, "the view's place in the copy is outside the marks' space"));
                }
                // (No base: not compared, or no room; its ranges are whole or not read, see above.)
                out.push(crate::marks::Bound {
                    slot: u.slot,
                    dword: u.dword,
                    shadow: std::sync::Arc::as_ptr(&shadow) as usize,
                    address,
                    len,
                    words,
                    element: u32::from(typed),
                });
                continue;
            }
            // A typed store of the program is at element * the format's size of the view: asked
            // for only by a program that has one (`VICTORY_STORE_MARKS_TYPED=1`); a view with no
            // element size leaves the draw unmarked.
            let element = if typed {
                match self.mark_element(compute, u.slot, u.dword) {
                    0 => return Err((u.slot, u.dword, "the typed view has no element size")),
                    n => n,
                }
            } else {
                0
            };
            if crate::marks::check() {
                // The host view of a table entry begins at the title address (`view_own`, `raw_window`:
                // its first element is `shadow.offset(address)` bytes into the buffer, and a raw twin
                // only where that is on 16 bytes): `at` counts from there. A start off dwords would
                // shift every offset the program adds to it.
                let begins = draw_buffer_offset(&shadow, address);
                if !begins.is_multiple_of(4) {
                    once!(slot = u.slot, dword = u.dword, begins, id = "E-GPU-STORE-MARKS-VIEW-START", "a marked program's view does not begin on a dword of its copy's buffer");
                }
            }
            out.push(crate::marks::Bound {
                slot: u.slot,
                dword: u.dword,
                shadow: std::sync::Arc::as_ptr(&shadow) as usize,
                address,
                len,
                words,
                element,
            });
        }
        Ok(out)
    }

    /// Why a binding of a marked program names no copy, when it names none: `Some` if the table
    /// entry holds no buffer view or one `buffer_copy` finds no copy for, or the root view finds
    /// none (what a draw declares through it is nothing then); `None` if it does name one.
    fn mark_nothing(&self, compute: bool, slot: u8, dword: u32) -> Option<&'static str> {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => match crate::descriptor::view(table + u64::from(dword) * 4) {
                None => Some("no view in the table entry"),
                Some(view) => crate::descriptor::host::buffer_copy(&view).is_none().then_some("the view names no copy"),
            },
            Some(&Root::View(address)) => crate::shadow::find(address, 1).is_none().then_some("the root view names no copy"),
            _ => None,
        }
    }

    /// The bytes of one element of the typed view at dword `dword` of the table in root slot
    /// `slot`, 0 if there is none (a root view is never typed).
    fn mark_element(&self, compute: bool, slot: u8, dword: u32) -> u32 {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .map_or(0, |view| crate::descriptor::host::view_element_bytes(&view)),
            _ => 0,
        }
    }

    /// The copy, the byte of its title memory the host's raw view starts at (an offset in the copy,
    /// not in its buffer: a copy may begin inside its buffer), the title address and bytes of the
    /// view and how the program reaches it ("table" or "root"), for [`Self::resolve_marks`].
    #[allow(clippy::type_complexity)]
    fn mark_view(&self, compute: bool, slot: u8, dword: u32) -> Option<(std::sync::Arc<crate::shadow::Shadow>, i64, u64, u64, &'static str)> {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .and_then(|view| crate::descriptor::host::buffer_copy(&view))
                .and_then(|(shadow, address, len)| {
                    let at = address.checked_sub(shadow.span().0)? as i64;
                    Some((shadow, at, address, len, "table"))
                }),
            // (Raw views of a root view begin on 16 bytes of the copy's buffer: `root_uav`; the
            // shader's offsets count from there.)
            Some(&Root::View(address)) => crate::shadow::find(address, 1).and_then(|shadow| {
                let early = draw_buffer_offset(&shadow, address) & 15;
                let at = address.checked_sub(shadow.span().0)? as i64 - early as i64;
                let len = shadow.left(address);
                Some((shadow, at, address, len, "root"))
            }),
            _ => None,
        }
    }

    /// With the marks' check: says once how each marked binding of the stage's program was
    /// resolved, for the misses to be matched with them.
    pub(super) fn mark_trace(&self, compute: bool, t: &crate::pipeline::Translated, program: &str) {
        for u in &t.host.user_data {
            if u.root != RootType::Other(victory_shader::emit::USER_MARK_ORIGIN) {
                continue;
            }
            let found = self.mark_view(compute, u.slot, u.dword);
            let (copy, at, address, how) = found.as_ref().map_or((0, 0, 0, "none"), |(s, at, a, _, how)| (s.id(), *at, *a, *how));
            let root = match self.roots_ref(compute).get(usize::from(u.slot)) {
                Some(Root::Table(_)) => "table",
                Some(Root::View(_)) => "view",
                Some(Root::Constants(_)) => "constants",
                Some(Root::None) | None => "unset",
            };
            if crate::marks::trace_once(program, u.slot, u.dword, copy) {
                tracing::info!(
                    program,
                    slot = u.slot,
                    dword = u.dword,
                    root,
                    how,
                    copy,
                    at,
                    address = format_args!("{address:#x}"),
                    compute,
                    id = "E-GPU-STORE-MARKS-BINDING",
                    "a marked program's binding of a view"
                );
            }
        }
    }

    /// The title address the view at dword `dword` of the table in root
    /// slot `slot` starts at, 0 without one.
    pub(super) fn view_address(&self, compute: bool, slot: u8, dword: u32) -> u64 {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .and_then(|view| crate::descriptor::host::view_address(&view))
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages made ready of the root views the list has set and of
    /// the views whose addresses it takes (`t`: the ray-tracing structures
    /// it walks).
    pub(super) fn memory_ready(
        &self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        compute: bool,
        use_: crate::memory::Use,
    ) -> Option<crate::memory::Ready> {
        // What this declares (arena copies, written by programs that store by address, none of
        // them marked) is not a marked draw's, whatever draw it is made in.
        let _outside = crate::marks::Outside::new();
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        // (On the stack: a root signature holds 64 dwords, and this runs at every draw.)
        let mut addresses = Few::<u64, 8>::default();
        let mut constants = Few::<u32, 64>::default();
        // (What it may write: its root views of unordered access.)
        let mut written = Few::<u64, 8>::default();
        for u in t.used.iter().filter(|u| u.kind == ResourceType::Uav && u.root == RootType::Descriptor) {
            if let Some(&Root::View(address)) = self.roots_ref(compute).get(usize::from(u.slot)) {
                written.push(address);
            }
        }
        for root in self.roots_ref(compute) {
            match root {
                // (Of a program that only walks structures, the structures'
                // views below: its root views are constants and tables.)
                Root::View(address) if use_ != crate::memory::Use::Reads => addresses.push(*address),
                Root::Constants(values) => values.iter().for_each(|&v| constants.push(v)),
                _ => {}
            }
        }
        for u in &t.host.user_data {
            if u.root == RootType::Other(victory_shader::emit::USER_VIEW_ADDRESS) {
                addresses.push(self.view_address(compute, u.slot, u.dword));
            }
        }
        crate::memory::ready(list, heap, &addresses, &written, &constants, use_, t.threads)
    }

    /// The bound heap holding `handle`.
    pub(super) fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }
}
