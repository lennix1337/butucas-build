//! Test that a read in place and a change of mapping wait for each other.

use super::{title_memory_reading, title_memory_remapping};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

/// A change of mapping waits for a read in place that is under way, and
/// a read in place waits for a change of mapping.
#[test]
fn reads_in_place_and_remappings_wait_for_each_other() {
    // A reader holds; the change does not begin until it lets go.
    let changed = Arc::new(AtomicBool::new(false));
    let reading = title_memory_reading();
    let (began, wait) = mpsc::channel();
    let change = {
        let changed = changed.clone();
        std::thread::spawn(move || {
            began.send(()).unwrap();
            let _changing = title_memory_remapping();
            changed.store(true, Ordering::SeqCst);
        })
    };
    wait.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!changed.load(Ordering::SeqCst), "the mapping changed under a read in place");
    drop(reading);
    change.join().unwrap();
    assert!(changed.load(Ordering::SeqCst));
    // A change holds; the read does not begin until it is done.
    let read = Arc::new(AtomicBool::new(false));
    let changing = title_memory_remapping();
    let (began, wait) = mpsc::channel();
    let reader = {
        let read = read.clone();
        std::thread::spawn(move || {
            began.send(()).unwrap();
            let _reading = title_memory_reading();
            read.store(true, Ordering::SeqCst);
        })
    };
    wait.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!read.load(Ordering::SeqCst), "a read in place began during a change of mapping");
    drop(changing);
    reader.join().unwrap();
    assert!(read.load(Ordering::SeqCst));
}

/// Batch unmap, remap, and view notifications produce the same `VIEWS`,
/// `GUARDS`, and `REMAPPED` state as per-page notifications for both
/// contiguous and scattered 64 KiB page batches, and running
/// `title_memory_remapped_batch` before `title_memory_views` preserves all
/// newly registered views.
#[test]
fn batch_notifications_match_per_page_for_contiguous_and_scattered_batches() {
    use super::{
        BLOCK, guards, title_memory_remapped, title_memory_remapped_batch, title_memory_unmapping,
        title_memory_unmapping_batch,
    };
    use crate::descriptor::host::{test_set_spanned, test_take_remapped};
    use crate::inplace::{shown_bytes, title_memory_view, title_memory_views, views_of_section};

    // High synthetic addresses well above normal allocations, distinct per case.
    let contiguous: Vec<usize> = (0..8).map(|i| 0x4000_0000_0000usize + i * BLOCK).collect();
    let scattered: Vec<usize> = (0..8).map(|i| 0x4001_0000_0000usize + i * 3 * BLOCK).collect();
    let section = 0xDEAD_BEEFusize;

    #[derive(Debug, PartialEq, Eq)]
    struct Snapshot {
        views_after_register: Vec<(usize, usize)>,
        shown_after_register: Vec<Option<u64>>,
        changing_during_unmap: Vec<(usize, usize)>,
        remapped_after_unmap: Vec<(u64, u64)>,
        shown_after_unmap: Vec<Option<u64>>,
        guards_cleared_after_unmap: bool,
        remapped_after_remap: Vec<(u64, u64)>,
        views_after_remap: Vec<(usize, usize)>,
        shown_after_remap: Vec<Option<u64>>,
        guards_cleared_after_remap: bool,
    }

    let run = |addrs: &[usize], batched: bool| -> Snapshot {
        let min_addr = *addrs.iter().min().unwrap() as u64;
        let max_addr = (*addrs.iter().max().unwrap() + BLOCK) as u64;
        let prev_spanned = test_set_spanned(min_addr, max_addr);
        let _ = test_take_remapped();

        let ranges: Vec<(usize, usize)> = addrs.iter().map(|&at| (at, BLOCK)).collect();
        let views: Vec<(usize, usize, usize, u64)> = addrs
            .iter()
            .enumerate()
            .map(|(i, &at)| (at, BLOCK, section, (i * BLOCK) as u64))
            .collect();

        // 1. Register views.
        if batched {
            title_memory_views(&views);
        } else {
            for &(at, len, sec, off) in &views {
                title_memory_view(at, len, sec, off);
            }
        }
        let views_after_register = views_of_section(section, 0, addrs.len() * BLOCK);
        let shown_after_register: Vec<Option<u64>> = addrs.iter().map(|&at| shown_bytes(at, BLOCK)).collect();

        // Seed GUARDS state for every page in the batch.
        {
            let mut g = guards();
            for &at in addrs {
                let block = at / BLOCK;
                g.absent.insert(block);
                g.foreign.insert(block);
                g.aliased.insert(block);
                g.protected.insert(block);
                g.clean.insert(block);
            }
        }

        // 2. Unmapping under Remapping lock.
        let changing_during_unmap;
        {
            let _remapping = title_memory_remapping();
            if batched {
                title_memory_unmapping_batch(&ranges);
            } else {
                for &(at, len) in &ranges {
                    title_memory_unmapping(at, len);
                }
            }
            changing_during_unmap = guards().changing.clone();
        }
        let remapped_after_unmap = test_take_remapped();
        let shown_after_unmap: Vec<Option<u64>> = addrs.iter().map(|&at| shown_bytes(at, BLOCK)).collect();
        let guards_cleared_after_unmap = {
            let g = guards();
            addrs.iter().all(|&at| {
                let b = at / BLOCK;
                !g.absent.contains(b)
                    && !g.foreign.contains(&b)
                    && !g.aliased.contains(b)
                    && !g.protected.contains(b)
                    && !g.clean.contains(b)
            })
        };

        // Seed GUARDS absent/foreign/aliased again before remap notification.
        {
            let mut g = guards();
            for &at in addrs {
                let block = at / BLOCK;
                g.absent.insert(block);
                g.foreign.insert(block);
                g.aliased.insert(block);
            }
        }

        // 3. Remapped invalidation followed by view registration.
        if batched {
            title_memory_remapped_batch(&ranges);
            title_memory_views(&views);
        } else {
            for &(at, len) in &ranges {
                title_memory_remapped(at, len);
            }
            for &(at, len, sec, off) in &views {
                title_memory_view(at, len, sec, off);
            }
        }
        let remapped_after_remap = test_take_remapped();
        let views_after_remap = views_of_section(section, 0, addrs.len() * BLOCK);
        let shown_after_remap: Vec<Option<u64>> = addrs.iter().map(|&at| shown_bytes(at, BLOCK)).collect();
        let guards_cleared_after_remap = {
            let g = guards();
            addrs.iter().all(|&at| {
                let b = at / BLOCK;
                !g.absent.contains(b) && !g.foreign.contains(&b) && !g.aliased.contains(b)
            })
        };

        // Clean up views and restore SPANNED.
        title_memory_unmapping_batch(&ranges);
        let _ = test_take_remapped();
        let _ = test_set_spanned(prev_spanned.0, prev_spanned.1);

        Snapshot {
            views_after_register,
            shown_after_register,
            changing_during_unmap,
            remapped_after_unmap,
            shown_after_unmap,
            guards_cleared_after_unmap,
            remapped_after_remap,
            views_after_remap,
            shown_after_remap,
            guards_cleared_after_remap,
        }
    };

    for addrs in [&contiguous, &scattered] {
        let per_page = run(addrs, false);
        let batched = run(addrs, true);
        assert_eq!(batched, per_page);
        assert!(batched.guards_cleared_after_unmap);
        assert!(batched.guards_cleared_after_remap);
        assert!(batched.shown_after_unmap.iter().all(|s| s.is_none()));
        assert!(batched.shown_after_remap.iter().all(|&s| s == Some(BLOCK as u64)));
    }
}
