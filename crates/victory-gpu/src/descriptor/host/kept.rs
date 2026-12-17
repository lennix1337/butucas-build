//! Lazy backing for descriptor ownership slots. Pages never move or disappear
//! until the heap is dropped, so slot locks and pinned atomic words keep their
//! original lifetimes. No new resource retirement or fence rules are needed.

use std::sync::OnceLock;

const PAGE_SLOTS: usize = 64;

pub(super) enum KeptSlots<T> {
    Dense(Box<[T]>),
    Sparse { len: usize, pages: Box<[OnceLock<Box<[T]>>]> },
}

impl<T: Default> KeptSlots<T> {
    pub(super) fn new(len: usize, sparse: bool) -> Self {
        if sparse && len != 0 {
            Self::Sparse { len, pages: (0..len.div_ceil(PAGE_SLOTS)).map(|_| OnceLock::new()).collect() }
        } else {
            Self::Dense((0..len).map(|_| T::default()).collect())
        }
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Dense(slots) => slots.len(),
            Self::Sparse { len, .. } => *len,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A missing page contains only default slots; reads never allocate it.
    pub(super) fn get(&self, index: usize) -> Option<&T> {
        match self {
            Self::Dense(slots) => slots.get(index),
            Self::Sparse { len, pages } if index < *len => pages[index / PAGE_SLOTS].get()?.get(index % PAGE_SLOTS),
            _ => None,
        }
    }

    /// First nonempty write or explicit guard allocates the page. OnceLock
    /// publishes all default slots before any writer can use them.
    pub(super) fn get_or_init(&self, index: usize) -> Option<&T> {
        self.get_or_init_with(index, |_| {})
    }

    /// The callback runs only for the actual allocating initializer of a
    /// sparse page, after allocation and before OnceLock publishes it.
    pub(super) fn get_or_init_with(&self, index: usize, on_page: impl FnOnce(usize)) -> Option<&T> {
        match self {
            Self::Dense(slots) => slots.get(index),
            Self::Sparse { len, pages } if index < *len => {
                let page = index / PAGE_SLOTS;
                let count = (*len - page * PAGE_SLOTS).min(PAGE_SLOTS);
                pages[page].get_or_init(|| {
                    let slots: Box<[T]> = (0..count).map(|_| T::default()).collect();
                    on_page(slots.len());
                    slots
                }).get(index % PAGE_SLOTS)
            }
            _ => None,
        }
    }

    pub(super) fn for_write(&self, index: usize, present: bool) -> Option<&T> {
        if present { self.get_or_init(index) } else { self.get(index) }
    }

    /// Prefetch only the resident parts of a run, without allocating pages.
    pub(super) fn warm(&self, first: usize, n: usize, mut lines: impl FnMut(&[T])) {
        let end = first.saturating_add(n).min(self.len());
        if first >= end {
            return;
        }
        match self {
            Self::Dense(slots) => lines(&slots[first..end]),
            Self::Sparse { pages, .. } => {
                let mut at = first;
                while at < end {
                    let offset = at % PAGE_SLOTS;
                    let count = (PAGE_SLOTS - offset).min(end - at);
                    if let Some(page) = pages[at / PAGE_SLOTS].get() {
                        lines(&page[offset..offset + count]);
                    }
                    at += count;
                }
            }
        }
    }

    pub(super) fn directory_bytes_for(len: usize) -> usize {
        len.div_ceil(PAGE_SLOTS) * std::mem::size_of::<OnceLock<Box<[T]>>>()
    }

    pub(super) fn directory_bytes(&self) -> usize {
        match self {
            Self::Dense(_) => 0,
            Self::Sparse { pages, .. } => std::mem::size_of_val(pages.as_ref()),
        }
    }

    #[cfg(test)]
    pub(super) fn backing_bytes(&self) -> usize {
        match self {
            Self::Dense(slots) => std::mem::size_of_val(slots.as_ref()),
            Self::Sparse { pages, .. } => std::mem::size_of_val(pages.as_ref())
                + pages.iter().filter_map(OnceLock::get).map(|page| std::mem::size_of_val(page.as_ref())).sum::<usize>(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn full_backing_and_concurrent_first_touch_match_dense() {
        type Slot = Mutex<Option<usize>>;
        for len in [0, 1, PAGE_SLOTS, PAGE_SLOTS + 1, 2 * PAGE_SLOTS + 3] {
            let dense = KeptSlots::<Slot>::new(len, false);
            let sparse = KeptSlots::<Slot>::new(len, true);
            assert_eq!(dense.len(), sparse.len());
            assert_eq!(dense.is_empty(), sparse.is_empty());
            let directory = sparse.backing_bytes();
            assert!(sparse.get(len).is_none());
            assert!(sparse.get_or_init(len).is_none());
            assert!(sparse.for_write(usize::MAX, true).is_none());
            sparse.warm(usize::MAX, usize::MAX, |_| panic!("past end"));
            // Threads race to initialize the same pages, but each owns
            // its own slots; a page must be published exactly once.
            let barrier = std::sync::Barrier::new(4);
            std::thread::scope(|scope| {
                let barrier = &barrier;
                for worker in 0..4 {
                    let sparse = &sparse;
                    let dense = &dense;
                    scope.spawn(move || {
                        barrier.wait();
                        for i in (worker..len).step_by(4) {
                            for slots in [dense, sparse] {
                                *slots.for_write(i, true).unwrap().lock().unwrap() = Some(i);
                            }
                        }
                    });
                }
            });
            assert_eq!(sparse.backing_bytes(), directory + dense.backing_bytes());
            for i in 0..len {
                assert_eq!(*dense.get(i).unwrap().lock().unwrap(), Some(i));
                assert_eq!(*sparse.get(i).unwrap().lock().unwrap(), Some(i));
                assert_eq!(sparse.for_write(i, false).unwrap().lock().unwrap().take(), Some(i));
            }
            let mut warmed = 0;
            sparse.warm(0, usize::MAX, |part| warmed += part.len());
            assert_eq!(warmed, len);
            // Empty slots in a touched page stay backed, so outstanding
            // slot guards can never reference freed or moved memory.
            assert_eq!(sparse.backing_bytes(), directory + dense.backing_bytes());
        }
    }

    #[test]
    fn lazy_pages_are_stable_and_account_for_only_touched_slots() {
        type Slot = Mutex<Option<u64>>;
        let len = 1_000_003;
        let dense = len * std::mem::size_of::<Slot>();
        let slots = KeptSlots::<Slot>::new(len, true);
        let empty = slots.backing_bytes();
        assert!(empty < dense / 10);
        assert!(slots.for_write(127, false).is_none());
        slots.warm(0, 256, |_| panic!("uninitialized page"));
        assert_eq!(slots.backing_bytes(), empty);
        let slot = slots.for_write(127, true).unwrap();
        *slot.lock().unwrap() = Some(7);
        assert_eq!(slots.backing_bytes(), empty + PAGE_SLOTS * std::mem::size_of::<Slot>());
        std::thread::scope(|s| {
            let slots = &slots;
            s.spawn(move || {
                assert_eq!(*slots.get(127).unwrap().lock().unwrap(), Some(7));
                *slots.get_or_init(len - 1).unwrap().lock().unwrap() = Some(9);
            }).join().unwrap();
        });
        assert!(std::ptr::eq(slot, slots.get(127).unwrap()));
        assert_eq!(slots.backing_bytes(), empty + (PAGE_SLOTS + len % PAGE_SLOTS) * std::mem::size_of::<Slot>());
        assert_eq!(slot.lock().unwrap().take(), Some(7));
        assert!(slots.get_or_init(len).is_none());
        let mut warmed = 0;
        slots.warm(63, 130, |part| warmed += part.len());
        assert_eq!(warmed, PAGE_SLOTS);
    }
}
