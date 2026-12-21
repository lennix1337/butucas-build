//! Owned, testable core for guarded title-memory tracking (`WatchEngine`).
//!
//! Encapsulates the guard tables, lock-free mirror bitsets (`views`,
//! `published`, `protected`, `beside`), and lock ordering (`mapping` ->
//! `guards` -> `published`) behind a narrow [`MemoryOps`] seam so fault,
//! alias-unpublish, remap, and beside-write scenarios can run in parallel
//! without process globals, `*_IN_TEST` thread-locals, or `ask_once_test_lock`.

#![cfg_attr(not(test), allow(dead_code))]

use super::PAGE;
use super::bits::Bits;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::RwLock;

/// OS/book memory operations required by [`WatchEngine`].
pub(crate) trait MemoryOps: Send + Sync {
    /// Marks the 64 KiB block read-only. Returns `true` if protection succeeded.
    fn protect_read_only(&self, block: usize) -> bool;
    /// Restores the 64 KiB block to read-write. Returns `true` if protection succeeded.
    fn protect_read_write(&self, block: usize) -> bool;
    /// Reports whether the 64 KiB block is currently backed by a mapped view.
    fn is_view_page(&self, block: usize) -> bool;
}

/// Configuration knobs injected into [`WatchEngine`] instead of global/TLS test overrides.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WatchOptions {
    pub hot_rest_ms: u64,
    pub port_guard: bool,
    pub port_journal: bool,
    pub rest: bool,
    pub union_ask: bool,
}

/// Production adapter backed by Win32 virtual-memory calls.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Win32MemoryOps;

impl MemoryOps for Win32MemoryOps {
    fn protect_read_only(&self, block: usize) -> bool {
        use windows_sys::Win32::System::Memory::{PAGE_READONLY, VirtualProtect};
        let mut old = 0u32;
        // SAFETY: queries/protects a single 64 KiB block address; failure returns 0 cleanly.
        unsafe { VirtualProtect((block * PAGE) as *const _, PAGE, PAGE_READONLY, &mut old) != 0 }
    }

    fn protect_read_write(&self, block: usize) -> bool {
        use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
        let mut old = 0u32;
        // SAFETY: restores read-write protection on a single 64 KiB block address.
        unsafe { VirtualProtect((block * PAGE) as *const _, PAGE, PAGE_READWRITE, &mut old) != 0 }
    }

    fn is_view_page(&self, block: usize) -> bool {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};
        // SAFETY: MEMORY_BASIC_INFORMATION is plain data.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: queries process virtual memory metadata without dereferencing the address.
        let queried = unsafe {
            VirtualQuery((block * PAGE) as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>())
        };
        queried != 0 && info.Type == MEM_MAPPED && info.State == MEM_COMMIT
    }
}

#[derive(Default)]
struct EngineGuards {
    protected: BTreeSet<usize>,
    clean: BTreeSet<usize>,
    /// Block -> all alias blocks (including itself) sharing the physical page.
    aliased: BTreeMap<usize, Vec<usize>>,
    /// Fault-open count per block (hotness tracking).
    opened: BTreeMap<usize, u8>,
}

/// Self-contained watch state machine enforcing `mapping -> guards -> published`.
pub(crate) struct WatchEngine<M: MemoryOps> {
    mapping: RwLock<()>,
    guards: RwLock<EngineGuards>,
    views: Box<Bits>,
    published: Box<Bits>,
    protected: Box<Bits>,
    beside: Box<Bits>,
    options: WatchOptions,
    ops: M,
}

impl<M: MemoryOps> WatchEngine<M> {
    pub(crate) fn new(ops: M, options: WatchOptions) -> Self {
        Self {
            mapping: RwLock::new(()),
            guards: RwLock::new(EngineGuards::default()),
            views: Box::new(Bits::new()),
            published: Box::new(Bits::new()),
            protected: Box::new(Bits::new()),
            beside: Box::new(Bits::new()),
            options,
            ops,
        }
    }

    pub(crate) fn options(&self) -> WatchOptions {
        self.options
    }

    pub(crate) fn is_published(&self, block: usize) -> bool {
        self.published.any(block, block + 1)
    }

    pub(crate) fn is_protected(&self, block: usize) -> bool {
        self.protected.any(block, block + 1)
    }

    pub(crate) fn is_known_view(&self, block: usize) -> bool {
        self.views.any(block, block + 1)
    }

    /// Protects `block` (and any provided alias blocks) and publishes them as clean.
    /// Lock order: `mapping (shared) -> guards (exclusive) -> published`.
    pub(crate) fn protect_block(&self, block: usize, aliases: &[usize]) -> bool {
        let _map = self.mapping.read().unwrap_or_else(|e| e.into_inner());
        let mut guards = self.guards.write().unwrap_or_else(|e| e.into_inner());
        if !self.ops.is_view_page(block) {
            return false;
        }
        self.views.set(block);
        let mut group = Vec::with_capacity(1 + aliases.len());
        group.push(block);
        for &alias in aliases {
            if alias != block && self.ops.is_view_page(alias) {
                self.views.set(alias);
                group.push(alias);
            }
        }
        let mut protected_ok = Vec::with_capacity(group.len());
        for &member in &group {
            self.protected.set(member);
            if !self.ops.protect_read_only(member) {
                // Restore OS protection on members that succeeded before clearing metadata.
                for done in protected_ok {
                    self.ops.protect_read_write(done);
                }
                for &done in &group {
                    self.published.clear(done);
                    self.protected.clear(done);
                    guards.protected.remove(&done);
                    guards.clean.remove(&done);
                    guards.aliased.remove(&done);
                }
                return false;
            }
            protected_ok.push(member);
        }
        let shared = group.len() > 1;
        for &member in &group {
            guards.protected.insert(member);
            guards.clean.insert(member);
            if shared {
                guards.aliased.insert(member, group.clone());
            } else {
                guards.aliased.remove(&member);
            }
            self.published.set(member);
        }
        true
    }

    /// Opens `block` and every alias sharing its page, unpublishing BEFORE making writable.
    /// Returns the list of blocks that were opened.
    pub(crate) fn open_block(&self, block: usize) -> Vec<usize> {
        let _map = self.mapping.read().unwrap_or_else(|e| e.into_inner());
        let mut guards = self.guards.write().unwrap_or_else(|e| e.into_inner());
        Self::open_locked(&self.ops, &mut guards, &self.published, &self.protected, block)
    }

    /// Handles a write fault on `block`. Returns `true` if the block was guarded and opened.
    pub(crate) fn on_write_fault(&self, block: usize) -> bool {
        if !self.is_protected(block) {
            return false;
        }
        !self.open_block(block).is_empty()
    }

    /// Marks `block` as having received bytes beside its guard and clears `published`.
    pub(crate) fn mark_beside(&self, block: usize) {
        self.beside.set(block);
        self.published.clear(block);
    }

    /// Consumes the beside-write marker for `block`.
    pub(crate) fn take_beside(&self, block: usize) -> bool {
        self.beside.take(block)
    }

    /// Serializes a remap of `[first, last)` under exclusive `mapping`, clearing stale
    /// guard and mirror state before the runtime swaps underlying views.
    pub(crate) fn remap_range(&self, first: usize, last: usize) {
        let _map = self.mapping.write().unwrap_or_else(|e| e.into_inner());
        let mut guards = self.guards.write().unwrap_or_else(|e| e.into_inner());
        self.clear_range_locked(&mut guards, first, last);
    }

    /// Serializes an unmap of `[first, last)`, clearing guard and view knowledge.
    pub(crate) fn unmap_range(&self, first: usize, last: usize) {
        let _map = self.mapping.write().unwrap_or_else(|e| e.into_inner());
        let mut guards = self.guards.write().unwrap_or_else(|e| e.into_inner());
        self.clear_range_locked(&mut guards, first, last);
    }

    fn open_locked(
        ops: &M,
        guards: &mut EngineGuards,
        published: &Bits,
        protected: &Bits,
        block: usize,
    ) -> Vec<usize> {
        if !guards.protected.contains(&block) {
            return Vec::new();
        }
        let members = guards.aliased.remove(&block).unwrap_or_else(|| vec![block]);
        for &member in &members {
            // Unpublish BEFORE making writable so no reader trusts a stale clean bit.
            published.clear(member);
            guards.aliased.remove(&member);
            guards.clean.remove(&member);
            guards.protected.remove(&member);
            let _ = ops.protect_read_write(member);
            protected.clear(member);
            let entry = guards.opened.entry(member).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        members
    }

    fn clear_range_locked(&self, guards: &mut EngineGuards, first: usize, last: usize) {
        for block in first..last {
            self.published.clear(block);
            self.beside.clear(block);
            self.views.clear(block);
            self.protected.clear(block);
            guards.protected.remove(&block);
            guards.clean.remove(&block);
            guards.aliased.remove(&block);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeMemoryOps {
        view_pages: BTreeSet<usize>,
        fail_protect: BTreeSet<usize>,
        events: Mutex<Vec<(usize, bool)>>,
    }

    impl FakeMemoryOps {
        fn with_views(pages: impl IntoIterator<Item = usize>) -> Self {
            Self { view_pages: pages.into_iter().collect(), ..Self::default() }
        }

        fn events(&self) -> Vec<(usize, bool)> {
            self.events.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    impl MemoryOps for FakeMemoryOps {
        fn protect_read_only(&self, block: usize) -> bool {
            if self.fail_protect.contains(&block) {
                return false;
            }
            self.events.lock().unwrap_or_else(|e| e.into_inner()).push((block, true));
            true
        }

        fn protect_read_write(&self, block: usize) -> bool {
            self.events.lock().unwrap_or_else(|e| e.into_inner()).push((block, false));
            true
        }

        fn is_view_page(&self, block: usize) -> bool {
            self.view_pages.contains(&block)
        }
    }

    #[test]
    fn alias_fault_unpublishes_and_opens_every_member() {
        let engine = WatchEngine::new(
            FakeMemoryOps::with_views([10, 20]),
            WatchOptions { port_guard: true, union_ask: true, ..WatchOptions::default() },
        );
        assert!(engine.protect_block(10, &[20]));
        assert!(engine.is_published(10) && engine.is_published(20));
        assert!(engine.is_protected(10) && engine.is_protected(20));
        assert!(engine.is_known_view(10) && engine.is_known_view(20));

        assert!(engine.on_write_fault(10));
        assert!(!engine.is_published(10) && !engine.is_published(20));
        assert!(!engine.is_protected(10) && !engine.is_protected(20));
        assert!(!engine.on_write_fault(10));
        assert_eq!(engine.ops.events(), vec![(10, true), (20, true), (10, false), (20, false)]);
    }

    #[test]
    fn beside_write_and_remap_clear_published_and_view_state() {
        let engine = WatchEngine::new(
            FakeMemoryOps::with_views([30, 31]),
            WatchOptions { hot_rest_ms: 5, ..WatchOptions::default() },
        );
        assert!(engine.protect_block(30, &[]));
        assert!(engine.is_published(30));

        engine.mark_beside(30);
        assert!(!engine.is_published(30));
        assert!(engine.take_beside(30));
        assert!(!engine.take_beside(30));

        engine.remap_range(30, 32);
        assert!(!engine.is_protected(30));
        assert!(!engine.is_known_view(30));
        assert!(!engine.is_published(30));
        assert_eq!(engine.options().hot_rest_ms, 5);

        assert!(engine.protect_block(31, &[]));
        engine.unmap_range(31, 32);
        assert!(!engine.is_protected(31));
        assert!(!engine.is_known_view(31));
        assert!(!engine.is_published(31));
    }

    #[test]
    fn failed_protect_rolls_back_all_alias_members() {
        let mut ops = FakeMemoryOps::with_views([40, 41]);
        ops.fail_protect.insert(41);
        let engine = WatchEngine::new(ops, WatchOptions::default());
        assert!(!engine.protect_block(40, &[41]));
        assert!(!engine.is_protected(40));
        assert!(!engine.is_protected(41));
        assert!(!engine.is_published(40));
        assert!(!engine.is_published(41));
        assert_eq!(engine.ops.events(), vec![(40, true), (40, false)]);
    }

    #[test]
    fn non_view_page_is_refused() {
        let engine = WatchEngine::new(FakeMemoryOps::default(), WatchOptions::default());
        assert!(!engine.protect_block(99, &[]));
        assert!(!engine.is_known_view(99));
        assert!(!engine.is_protected(99));
    }
}
