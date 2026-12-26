//! Tests of the host heap: slot words, kept swaps, queues, flips, spans and the dynamic slots.
//! Built from bytes the tests construct; nothing of the title is used.

use super::*;

#[test]
fn typed_views_reach_past_their_last_element_within_their_copy() {
    // The fog's two-class ray-tile list: 7200 R32 entries, 80 written past them.
    assert!(with_slack(0, 7200, 4, 1 << 16) >= 7280);
    // Bounded by the host copy, and a view that is past it already is not made shorter.
    assert_eq!(with_slack(0, 7200, 4, 28800), 7200);
    assert_eq!(with_slack(0, 7200, 4, 28800 + 40), 7210);
    assert_eq!(with_slack(0, 9000, 4, 28800), 9000);
    // An empty view stays empty, and a view from the middle counts from its own first element.
    assert_eq!(with_slack(0, 0, 4, 1 << 16), 0);
    assert_eq!(with_slack(100, 7200, 4, 1 << 16), 7200 + 1024);
    assert_eq!(with_slack(100, 7200, 4, (7300 + 8) * 4), 7208);
}

#[test]
fn direct_table_record_survives_aba_without_rereading_the_slot() {
    let a = [VIEW_TAG, 7, 3];
    let b = [VIEW_TAG, 7, 4];
    let mut slot = a;
    let handle = slot.as_mut_ptr() as u64;
    let first = DrawRecord::capture(handle);
    slot.copy_from_slice(&b);
    assert_eq!(RecordSource::Current(handle).words(), b);
    assert_eq!(RecordSource::Draw(first).words(), a);
    let second = DrawRecord::capture(handle);
    slot.copy_from_slice(&a);
    assert_eq!(RecordSource::Current(handle).words(), a);
    assert_eq!(RecordSource::Draw(first).words(), a);
    assert_eq!(RecordSource::Draw(second).words(), b);
    assert_eq!(RecordSource::Draw(second).handle(), handle);
    // Even a non-view record must be the one that was observed.
    slot.copy_from_slice(&[0, 9, 8]);
    let null = DrawRecord::capture(handle);
    slot.copy_from_slice(&a);
    assert_eq!(RecordSource::Draw(null).words(), [0, 9, 8]);
    assert_eq!(slot, a);
}

#[test]
fn direct_table_mirror_fallback_preserves_failed_record_and_null() {
    let Some(heap) = HostHeap::new(false, 4) else { return };
    let words = |address| {
        let [i, generation] = super::super::constant_words(address, 256).unwrap();
        [VIEW_TAG, i, generation]
    };
    let key = |[_, i, generation]: [u32; 3]| u64::from(generation) << 32 | u64::from(i);
    // Inline constants below LOWEST_MAPPED are deliberately unbacked;
    // the staging builder refuses them, and ordinary mirror publishes
    // its established null-descriptor result (Some(view), no resource).
    let (a, b) = (words(16), words(32));
    for (index, listed) in [(1, true), (2, false)] {
        let mut slot = a;
        let handle = slot.as_mut_ptr() as u64;
        let record = DrawRecord::capture(handle);
        slot.copy_from_slice(&b);
        assert!(matches!(heap.mirror_draw(1, index, record, listed), Some(View::Constant(16, 256))));
        assert_eq!(heap.made.get(index), Some(key(a)));
        assert!(!heap.kept_present(index));
        assert!(matches!(heap.mirror(index, handle, true), Some(View::Constant(32, 256))));
        assert_eq!(heap.made.get(index), Some(key(b)));
        assert!(!heap.kept_present(index));
        slot.copy_from_slice(&[0, 0, 0]);
        let null = DrawRecord::capture(handle);
        slot.copy_from_slice(&a);
        assert!(heap.mirror_draw(1, index, null, listed).is_none());
        assert_eq!(heap.made.get(index), Some(0));
        assert!(!heap.kept_present(index));
        assert_eq!(slot, a);
    }
}

#[test]
fn owned_kept_swap_transfers_one_reference_in_each_storage_mode() {
    use windows::core::Interface;
    let Some(host) = host() else { return };
    let texture = neutral().cloned().expect("test texture");
    let (replacement, _) = host.upload_buffer(64 << 10).expect("test resource");
    for (free, sparse) in [(false, false), (true, false), (false, true), (true, true)] {
        let heap = HostHeap::new_with_kept_mode(false, 128, free, sparse).expect("test descriptor heap");
        let index = heap.dynamic(1).unwrap();
        assert!(heap.keep_swap_owned(index, Some(texture.clone())).is_none());
        assert!(heap.dynamic_owns(index));
        // The identity hit must not ask for another reference.
        assert!(heap.keep_swap_with(index, texture.as_raw(), || panic!("same resource acquired again")).is_none());
        assert!(heap.keep_swap_owned(index, Some(texture.clone())).is_none());
        let old = heap.keep_swap_owned(index, Some(replacement.clone())).unwrap();
        assert_eq!(old.as_raw(), texture.as_raw());
        assert_eq!(heap.kept_guard(index).unwrap().as_ref().unwrap().as_raw(), replacement.as_raw());
        assert_eq!(heap.keep_swap_owned(index, None).unwrap().as_raw(), replacement.as_raw());
        assert!(!heap.dynamic_owns(index));
        assert!(heap.keep_swap_with(index, std::ptr::null_mut(), || panic!("empty slot acquired again")).is_none());
        // A stale conservative hint must be repaired even when the
        // slot is already empty (the ordinary list-holds clear path).
        if !free {
            heap.owns[(index - heap.count) as usize].store(true, Ordering::Relaxed);
            assert!(heap.dynamic_owns(index));
            assert!(heap.keep_swap_owned(index, None).is_none());
            assert!(!heap.dynamic_owns(index));
        }
        if free {
            assert!(heap.keep_swap_owned(index, Some(texture.clone())).is_none());
            let mut guard = heap.kept_guard(index).unwrap();
            std::thread::scope(|scope| {
                let heap = &heap;
                let new = replacement.clone();
                scope.spawn(move || {
                    assert!(heap.keep_swap_owned(index, Some(new)).is_none());
                }).join().unwrap();
            });
            assert_eq!(guard.take().unwrap().as_raw(), texture.as_raw());
            drop(guard);
            assert_eq!(heap.keep_swap_owned(index, None).unwrap().as_raw(), replacement.as_raw());
            // A diagnostic pin that returns without take must not
            // put its old reference back over a concurrent writer.
            assert!(heap.keep_swap_owned(index, Some(texture.clone())).is_none());
            let guard = heap.kept_guard(index).unwrap();
            std::thread::scope(|scope| {
                let heap = &heap;
                let new = replacement.clone();
                scope.spawn(move || {
                    assert!(heap.keep_swap_owned(index, Some(new)).is_none());
                }).join().unwrap();
            });
            drop(guard);
            assert_eq!(heap.keep_swap_owned(index, None).unwrap().as_raw(), replacement.as_raw());
        }
        heap.release(heap.id(), index, 1);
        eprintln!("D3D12 owned kept reference exercised: free={free}, sparse={sparse}");
    }
}

#[test]
fn sparse_kept_slots_preserve_guards_sweep_and_dynamic_reuse() {
    use windows::core::Interface;
    let Some(host) = host() else { return };
    let texture = neutral().cloned().expect("test texture");
    let (replacement, _) = host.upload_buffer(64 << 10).expect("test resource");
    for (free, sparse) in [(false, false), (true, false), (false, true), (true, true)] {
        let heap = HostHeap::new_with_kept_mode(false, 128, free, sparse).expect("test descriptor heap");
        let memory = || heap.kept.backing_bytes() + heap.kept_free.backing_bytes();
        let empty = memory();
        let index = 1;
        let key = (3u64 << 32) | 7;
        heap.made.set(index, key);
        assert!(!heap.kept_present(index));
        assert!(!heap.bake_slot_published(index, key));
        assert!(heap.keep_swap(index, None).is_none());
        heap.warm_run(0, 256);
        assert_eq!(memory(), empty);
        assert!(heap.keep_swap(index, Some(&texture)).is_none());
        assert!(heap.keep_swap(index, Some(&texture)).is_none());
        assert!(heap.kept_present(index));
        assert!(heap.bake_slot_published(index, key));
        assert_eq!(memory() > empty, sparse);
        let mut guard = heap.kept_guard(index).unwrap();
        assert_eq!(guard.as_ref().unwrap().as_raw(), texture.as_raw());
        std::thread::scope(|scope| {
            let heap = &heap;
            let replacement = &replacement;
            scope.spawn(move || {
                if free {
                    // The pinner still owns the original reference;
                    // a writer may publish a new one without waiting.
                    assert!(heap.keep_swap(index, Some(replacement)).is_none());
                } else {
                    assert!(matches!(heap.kept.get(index as usize).unwrap().try_lock(), Err(std::sync::TryLockError::WouldBlock)));
                }
                // A different slot in the very same page has its own
                // lock/word, not a coarse page lock.
                assert!(heap.keep_swap(index + 1, Some(replacement)).is_none());
            }).join().unwrap();
        });
        assert_eq!(guard.take().unwrap().as_raw(), texture.as_raw());
        drop(guard);
        if free {
            assert!(heap.kept_present(index));
            assert_eq!(heap.keep_swap(index, None).unwrap().as_raw(), replacement.as_raw());
        } else {
            assert!(!heap.kept_present(index));
            assert!(heap.keep_swap(index, Some(&texture)).is_none());
            assert_eq!(heap.keep_swap(index, Some(&replacement)).unwrap().as_raw(), texture.as_raw());
            assert_eq!(heap.keep_swap(index, None).unwrap().as_raw(), replacement.as_raw());
        }
        assert!(!heap.kept_present(index));
        assert!(!heap.bake_slot_published(index, key));
        assert_eq!(heap.keep_swap(index + 1, None).unwrap().as_raw(), replacement.as_raw());

        let dynamic = heap.dynamic(1).unwrap();
        assert!(!heap.dynamic_owns(dynamic));
        assert!(heap.keep_swap(dynamic, Some(&texture)).is_none());
        assert!(heap.dynamic_owns(dynamic));
        let touched = memory();
        let mut look = FreeLook { heap: heap.id, cursor: 0, seen: Default::default() };
        let rounds = heap.dynamic.div_ceil(FREE_SLOTS_A_LOOK) * 2;
        // An owned dynamic slot cannot be swept, even after two rounds.
        std::thread::scope(|scope| {
            let heap = &heap;
            let look = &mut look;
            scope.spawn(move || {
                for _ in 0..rounds {
                    assert_eq!(heap.let_go_free_slots_in(look, std::time::Instant::now()), 0);
                }
            }).join().unwrap();
        });
        assert!(heap.kept_present(dynamic));
        assert_eq!(memory(), touched);
        heap.release(heap.id(), dynamic, 1);
        assert!(heap.kept_present(dynamic)); // release alone is not retirement
        let mut gone = 0;
        for _ in 0..rounds / 2 {
            assert_eq!(heap.let_go_free_slots_in(&mut look, std::time::Instant::now()), 0);
        }
        assert!(heap.kept_present(dynamic)); // first observation is not enough
        for _ in 0..rounds / 2 {
            gone += heap.let_go_free_slots_in(&mut look, std::time::Instant::now());
        }
        assert_eq!(gone, 1);
        assert!(!heap.kept_present(dynamic));
        assert!(!heap.dynamic_owns(dynamic)); // sweep cleared the hint under its guard
        assert_eq!(memory(), touched); // the sweep never allocates a page
        // The old dynamic slot is free. Return its stripe's search
        // cursor to it, then take it through the ordinary allocator.
        let (stripe, base) = heap.stripe_of(dynamic - heap.count);
        heap.next[stripe].lock().unwrap().0 = dynamic - heap.count - base;
        let reused = heap.dynamic(1).unwrap();
        assert_eq!(reused, dynamic);
        assert!(heap.keep_swap(reused, Some(&replacement)).is_none());
        assert_eq!(heap.keep_swap(reused, None).unwrap().as_raw(), replacement.as_raw());
        heap.release(heap.id(), reused, 1);
        eprintln!("D3D12 kept-store regression exercised: free={free}, sparse={sparse}, initial backing bytes={empty}, touched backing bytes={touched}");
    }
}

#[test]
fn a_new_host_texture_rearms_only_its_missing_view() {
    let Some(heap) = HostHeap::new(false, 4) else {
        return; // no host GPU
    };
    let index = 1;
    let key = (3u64 << 32) | 7;
    heap.made.set(index, key);
    heap.quick_is(index, key);

    // This is the state left by mirror_inner when make_twinned failed:
    // the key was published, but there is no retained texture.
    assert!(!heap.kept_present(index));
    let title_words = [VIEW_TAG, key as u32, (key >> 32) as u32, 0];
    let handle = title_words.as_ptr() as u64;
    // A made texture must clear the negative cache before the real
    // mirror, otherwise the quick key prevents any new host view.
    heap.rearm_missing_for_created_texture(index, handle);
    assert_eq!(heap.made.get(index), Some(0));
    assert_eq!(heap.made.quick(index), Some(0));

    // A live view is not replaced, nor is a different generation.
    let Some(keep) = neutral().cloned() else { return };
    heap.keep(index, Some(keep));
    heap.made.set(index, key);
    heap.quick_is(index, key);
    heap.rearm_missing_for_created_texture(index, handle);
    assert_eq!(heap.made.get(index), Some(key));
    heap.keep(index, None);
    let old_words = [VIEW_TAG, 9u32, 3u32, 0];
    heap.rearm_missing_for_created_texture(index, old_words.as_ptr() as u64);
    assert_eq!(heap.made.get(index), Some(key));
}

#[test]
fn a_bake_publishes_again_when_the_same_record_has_no_host_resource() {
    let key = (3u64 << 32) | 11;
    // A failed make may leave a generation key with a null descriptor:
    // publication must not be skipped when the upload later succeeds.
    assert!(!bake_slot_published_state(Some(key), key, || false));
    assert!(bake_slot_published_state(Some(key), key, || true));
    assert!(!bake_slot_published_state(None, key, || panic!("no resource query without a key")));
    assert!(!bake_slot_published_state(Some(key + 1), key, || panic!("no resource query for a new generation")));
}

#[test]
fn view_heap_limit_never_probes_above_the_reported_cap() {
    assert_eq!(view_heap_layout(PORTABLE_VIEWS, true, |_| panic!("no larger size is supported")), (PORTABLE_VIEWS, false));
    let mut asked = Vec::new();
    let layout = view_heap_layout(1_500_000, true, |count| {
        assert!(count <= 1_500_000);
        asked.push(count);
        true
    });
    assert_eq!(layout, (1_500_000, false));
    assert_eq!(asked, [1_500_000]);
}

#[test]
fn view_heap_limit_uses_only_portable_size_without_a_cap() {
    assert_eq!(view_heap_layout(0, true, |_| panic!("an unsupported query cannot authorize a larger heap")), (PORTABLE_VIEWS, false));
}

#[test]
fn view_heap_limit_keeps_supported_raw_twins_and_fallbacks() {
    let mut asked = Vec::new();
    assert_eq!(view_heap_layout(2 * RAW_TWINS, true, |count| { asked.push(count); true }), (RAW_TWINS, true));
    assert_eq!(asked, [2 * RAW_TWINS]);
    asked.clear();
    assert_eq!(view_heap_layout(2 * RAW_TWINS, true, |count| {
        asked.push(count);
        count == UNCAPPED_VIEWS
    }), (UNCAPPED_VIEWS, false));
    assert_eq!(asked, [2 * RAW_TWINS, UNCAPPED_VIEWS]);
    asked.clear();
    assert_eq!(view_heap_layout(2 * RAW_TWINS, false, |count| { asked.push(count); true }), (UNCAPPED_VIEWS, false));
    assert_eq!(asked, [UNCAPPED_VIEWS]);
    assert_eq!(view_heap_layout(1_500_000, true, |_| false), (PORTABLE_VIEWS, false));
}

#[test]
fn non_texture_slot_needs_clear_only_when_tracked() {
    let made = Made::new(4, false);
    let buffers = Slots::new(4);
    let spanned = Slots::new(4);
    assert!(!slot_needs_clear(made.get(0), buffers.has(0), spanned.has(0)));
    made.set(1, 0x100000001);
    assert!(slot_needs_clear(made.get(1), buffers.has(1), spanned.has(1)));
    buffers.put(2);
    assert!(slot_needs_clear(made.get(2), buffers.has(2), spanned.has(2)));
    spanned.put(3);
    assert!(slot_needs_clear(made.get(3), buffers.has(3), spanned.has(3)));
}

#[test]
fn bake_publish_retries_a_null_slot_even_if_its_record_key_matches() {
    let Some(heap) = HostHeap::new(false, 4) else {
        return; // no host GPU
    };
    let index = 1;
    let key = (1u64 << 32) | 7;
    assert!(!heap.bake_slot_published(index, key));

    // mirror_inner may record this key even when make_twinned failed.
    heap.made.set(index, key);
    assert!(!heap.bake_slot_published(index, key));

    let Some(texture) = neutral().cloned() else {
        return; // no host texture
    };
    heap.keep(index, Some(texture));
    assert!(heap.bake_slot_published(index, key));
    assert!(!heap.bake_slot_published(index, key + 1));

    heap.keep(index, None);
    assert!(!heap.bake_slot_published(index, key));
}

#[test]
fn requeue_asks_a_bounded_number_of_times() {
    let mut map = std::collections::HashMap::new();
    let key = (1usize, 7u32, 99u64);
    for ask in 0..REQUEUE_MAX {
        assert_eq!(requeue_decide(&mut map, key, 100 + u64::from(ask), REQUEUE_MAX), Requeue::Again);
    }
    assert_eq!(map[&key], (REQUEUE_MAX, 100 + u64::from(REQUEUE_MAX) - 1));
    assert_eq!(requeue_decide(&mut map, key, 200, REQUEUE_MAX), Requeue::GiveUp);
    assert!(map.is_empty());
    // forgotten: a new ask starts again
    assert_eq!(requeue_decide(&mut map, key, 201, REQUEUE_MAX), Requeue::Again);
    assert_eq!(map[&key], (1, 201));
}

fn rr(size: u64, offset: u64, len: u64) -> (Option<(u64, u32)>, Option<Cut>) {
    let (range, cut) = raw_range(size, offset, len);
    (range.map(|v| (v.first, v.elements)), cut)
}

fn range(size: u64, offset: u64, len: u64) -> Option<(u64, u32)> {
    rr(size, offset, len).0
}

/// The table of the first review, plus the counterexample it found: 100
/// bytes of buffer, an offset of 112 — the clamp this replaced viewed bytes
/// 96 to 99, which the request had asked nothing about.
#[test]
fn the_range_stays_inside_the_buffer() {
    assert_eq!(range(1024, 0, 256), Some((0, 64)));
    assert_eq!(range(1024, 768, 512), Some((192, 64)));
    assert_eq!(range(1024, 1024, 16), None, "a start at the end");
    assert_eq!(range(1024, 1040, 16), None, "a start past the end");
    assert_eq!(range(100, 112, 16), None, "no intersection: never the tail");
    assert_eq!(range(100, 96, 16), Some((24, 1)), "the last dword");
    assert_eq!(range(100, 96, 4), Some((24, 1)));
    assert_eq!(range(0, 0, 16), None, "an empty buffer");
    assert_eq!(range(3, 0, 16), None, "no whole dword");
    assert_eq!(range(1024, 0, 0), Some((0, 1)), "the floor of one element stands");
    assert_eq!(range(1024, 0, 1), Some((0, 1)), "as does a length under a dword");
    assert_eq!(range(1024, 3, 16), None, "not on 16 bytes");
    assert_eq!(range(1024, u64::MAX, 16), None, "no wrap, no clamp back");
    assert_eq!(range(1024, 0, u64::MAX), Some((0, 256)), "the length is cut");
}

/// Why a request was refused or cut, which is what the counters report.
#[test]
fn the_cause_is_the_one_the_counters_would_report() {
    assert_eq!(rr(100, 112, 16), (None, Some(Cut::Past)));
    assert_eq!(rr(1024, 3, 16), (None, Some(Cut::Unaligned)));
    assert_eq!(rr(1024, 0, 0), (Some((0, 1)), Some(Cut::Short)));
    assert_eq!(rr(1024, 768, 512), (Some((192, 64)), Some(Cut::Length)));
    // Nothing cut, nothing refused: no counter is touched at all.
    assert_eq!(rr(1024, 0, 256), (Some((0, 64)), None));
    assert_eq!(rr(1024, 0, 1020), (Some((0, 255)), None), "255 of 256 dwords");
}

/// `FirstElement` is 64-bit: a start past the 32-bit element index is kept
/// as it is, not narrowed to `u32::MAX`.
#[test]
fn a_start_past_32_bits_is_kept() {
    let size = 1u64 << 40;
    let offset = (u64::from(u32::MAX) + 10) * 16;
    let range = range(size, offset, 64).expect("inside the buffer");
    assert_eq!(range.0, offset / 4);
    assert!(range.0 > u64::from(u32::MAX));
    assert_eq!(range.1, 16);
}

/// `NumElements` is 32-bit: the length alone is cut at `u32::MAX`.
#[test]
fn the_length_is_cut_at_32_bits() {
    let size = 1u64 << 40;
    assert_eq!(range(size, 0, u64::MAX), Some((0, u32::MAX)));
}

/// An aligned start far past a buffer is still refused: alignment is not a
/// reason to accept a request, and the check is not reached by the
/// unaligned case first.
#[test]
fn an_aligned_start_past_the_buffer_is_refused() {
    let size = 1u64 << 40;
    assert_eq!(rr(size, 1u64 << 60, 64), (None, Some(Cut::Past)));
    assert_eq!(rr(size, size, 64), (None, Some(Cut::Past)));
    assert_eq!(rr(size, size - 16, 64), (Some((size / 4 - 4, 4)), Some(Cut::Length)));
}

/// Every accepted range holds the four things the patch promises, and no
/// request that the input rules allow is turned away for no reason.
#[test]
fn accepted_ranges_hold_their_invariant() {
    let sizes = [0u64, 1, 3, 4, 100, 1024, 4096, 1 << 30];
    let offsets = [0u64, 4, 16, 48, 96, 112, 1024, 1040, 4096, u64::MAX];
    let lens = [0u64, 1, 3, 4, 16, 512, 1 << 20, u64::MAX];
    for size in sizes {
        for offset in offsets {
            for len in lens {
                let (range, _) = raw_range(size, offset, len);
                let aligned = offset.is_multiple_of(16);
                let inside = offset / 4 < size / 4;
                match range {
                    Some(range) => {
                        assert!(range.elements > 0, "{size} {offset} {len}");
                        assert_eq!(
                            range.first,
                            offset / 4,
                            "{size} {offset} {len}: the start moved"
                        );
                        assert_eq!(range.first % 4, 0, "a raw view starts on 16 bytes");
                        assert!(
                            range.first + u64::from(range.elements) <= size / 4,
                            "{size} {offset} {len}: {} + {} past the buffer",
                            range.first,
                            range.elements
                        );
                    }
                    None => assert!(
                        !(aligned && inside),
                        "{size} {offset} {len}: refused though the rules allow it"
                    ),
                }
            }
        }
    }
}

/// A view of a host copy that begins at a later level shows the same
/// levels of it.
#[test]
fn views_count_from_the_first_level_of_the_host_copy() {
    let view = |first, levels, clamp| {
        let mut desc = srv_desc(&[98, 4, 5768, 0, first, levels, 0, 0, 0, 0]);
        desc.Anonymous.Texture2D.ResourceMinLODClamp = clamp;
        from_base(&mut desc, 3, 0);
        // SAFETY: the member its dimension says.
        let t = unsafe { desc.Anonymous.Texture2D };
        (t.MostDetailedMip, t.MipLevels, t.ResourceMinLODClamp)
    };
    assert_eq!(view(3, 4, 0.0), (0, 4, 0.0));
    assert_eq!(view(5, u32::MAX, 5.5), (2, u32::MAX, 2.5));
    // (Two levels the copy has not.)
    assert_eq!(view(1, 4, 0.0), (0, 2, 0.0));
}

/// A view of an array is counted from the host copy's first level too,
/// and shows no level past the copy's own.
#[test]
fn views_of_arrays_count_from_the_first_level_of_the_host_copy() {
    let view = |first, levels, own| {
        let mut desc = srv_desc(&[98, 5, 5768, 0, first, levels, 0, 6, 0, 0]);
        from_base(&mut desc, 3, own);
        // SAFETY: the member its dimension says.
        let t = unsafe { desc.Anonymous.Texture2DArray };
        (t.MostDetailedMip, t.MipLevels, t.ArraySize)
    };
    assert_eq!(view(3, 4, 0), (0, 4, 6));
    assert_eq!(view(1, 4, 0), (0, 2, 6));
    // (The copy has 2 levels.)
    assert_eq!(view(3, 4, 2), (0, 2, 6));
    assert_eq!(view(7, 1, 2), (1, 1, 6));
}

/// 2D textures and arrays have a neutral stand-in, others a null view.
#[test]
fn a_texture_not_there_yet_has_a_neutral_stand_in() {
    let Some(host) = host() else { return };
    // SAFETY: plain heap creation and queries.
    unsafe {
        let heap: ID3D12DescriptorHeap = host
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                ..Default::default()
            })
            .unwrap();
        let at = heap.GetCPUDescriptorHandleForHeapStart();
        let view = |dimension| View::Shader(0, Some([98, dimension, 5768, 0, 0, 1, 0, 1, 0, 0]));
        assert!(neutral_for(&view(4), at).is_some());
        assert!(neutral_for(&view(5), at).is_some());
        assert!(neutral_for(&view(9), at).is_none());
        assert!(neutral_for(&view(8), at).is_none());
        assert!(host.device.GetDeviceRemovedReason().is_ok());
    }
}

/// Memory past the levels a slot's view shows is not its texture's.
#[test]
fn a_view_of_smaller_levels_is_not_told_of_memory_past_them() {
    let mut spans = Spans::default();
    spans.note(1, 0x10000, 0x50000, true);
    spans.shows(1, 3, 0x12000);
    spans.note(2, 0x10000, 0x50000, true);
    spans.shows(2, 0, 0x50000);
    assert_eq!(spans.slots_holding(0x11000, 0x11800), vec![1, 2]);
    assert_eq!(spans.slots_holding(0x20000, 0x21000), vec![2]);
    assert_eq!(spans.slots_in(0x20000, 0x21000), vec![2]);
    spans.forget(2);
    assert!(spans.slots_in(0x20000, 0x21000).is_empty());
    assert_eq!(spans.slots_in(0x0, 0x10001), vec![1]);
}

/// A texture filled with less than was mapped is looked at again, but
/// not for ever: memory that is shown and cannot be read ends it, and a
/// filling that got everything starts the count anew.
#[test]
fn a_short_filling_is_looked_at_again_a_few_times() {
    // An address no other test names.
    let start = 0x7fee_1234_0000u64;
    let pending = || super::SHORT.lock().unwrap().0.remove(&start);
    for _ in 0..super::SHORT_IN_A_ROW {
        super::read_short(start);
        assert!(pending());
    }
    super::read_short(start);
    assert!(!pending());
    super::read_all(start);
    super::read_short(start);
    assert!(pending());
    super::read_all(start);
}

/// A null texture UAV keeps the title's dimension (3D for the world's
/// wind field), and is 2D when the title names none.
#[test]
fn null_uavs_keep_the_titles_dimension() {
    let d = null_uav_desc(Some(8));
    assert_eq!(d.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE3D);
    // SAFETY: the member the dimension names.
    assert_eq!(unsafe { d.Anonymous.Texture3D.WSize }, u32::MAX);
    let d = null_uav_desc(Some(5));
    assert_eq!(d.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE2DARRAY);
    // SAFETY: the member the dimension names.
    assert_eq!(unsafe { d.Anonymous.Texture2DArray.ArraySize }, 1);
    let dimension = |d| null_uav_desc(d).ViewDimension;
    assert_eq!(dimension(Some(2)), D3D12_UAV_DIMENSION_TEXTURE1D);
    assert_eq!(dimension(Some(4)), D3D12_UAV_DIMENSION_TEXTURE2D);
    assert_eq!(dimension(None), D3D12_UAV_DIMENSION_TEXTURE2D);
    // Multisampled UAVs need a cap; they stay 2D.
    assert_eq!(dimension(Some(6)), D3D12_UAV_DIMENSION_TEXTURE2D);
}

#[test]
fn null_buffer_uavs_match_raw_and_structured_handles() {
    let uav = |format, stride, flags| View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
    let placed = |format, stride, flags| {
        let mut resource = [0; 14];
        resource[0] = 1;
        let mut desc = [0; 16];
        desc[..10].copy_from_slice(&[format, 1, 0, 0, 64, stride, 0, 0, flags, 0]);
        View::Placed(true, resource, desc)
    };
    for view in [uav(39, 0, 1), uav(0, 16, 0), placed(39, 0, 1), placed(0, 8, 0), View::Unordered(0, 0, None)] {
        let desc = null_buffer_uav_desc(&view);
        assert_eq!(desc.Format, DXGI_FORMAT_R32_TYPELESS);
        assert_eq!(desc.ViewDimension, D3D12_UAV_DIMENSION_BUFFER);
        // SAFETY: the member named by the buffer dimension.
        let buffer = unsafe { desc.Anonymous.Buffer };
        assert_eq!(buffer.Flags, D3D12_BUFFER_UAV_FLAG_RAW);
        assert_eq!(buffer.NumElements, 1);
        assert_eq!(buffer.StructureByteStride, 0);
    }
    for view in [uav(42, 0, 0), placed(42, 0, 0)] {
        let desc = null_buffer_uav_desc(&view);
        assert_eq!(desc.Format, DXGI_FORMAT_R32_UINT);
        assert_eq!(desc.ViewDimension, D3D12_UAV_DIMENSION_BUFFER);
        // SAFETY: the member named by the buffer dimension.
        assert_eq!(unsafe { desc.Anonymous.Buffer.Flags }, D3D12_BUFFER_UAV_FLAG_NONE);
    }
}

/// What the texture code asks of the spans (levels on demand): where
/// the next texture starts inside a span, the lowest level a view of a
/// texture shows, and a texture's slots.
#[test]
fn spans_say_the_next_start_and_the_lowest_level_viewed() {
    let mut spans = Spans::default();
    // A 512x512 texture of 0x56000 bytes viewed from levels 3 and 1,
    // and the next one 0x6000 after it (run 188).
    spans.note(1, 0x1_0000, 0x1_0000 + 0x5_6000, true);
    spans.shows(1, 3, u64::MAX);
    spans.note(2, 0x1_0000, 0x1_0000 + 0x5_6000, true);
    spans.shows(2, 1, u64::MAX);
    spans.note(3, 0x1_6000, 0x1_6000 + 0x5_6000, true);
    assert_eq!(spans.next_start(0x1_0000, 0x1_0000 + 0x5_6000), Some(0x1_6000));
    assert_eq!(spans.next_start(0x1_6000, 0x1_6000 + 0x5_6000), None);
    assert_eq!(spans.first_viewed(0x1_0000), Some(1));
    assert_eq!(spans.first_viewed(0x1_6000), None);
    assert_eq!(spans.slots_at(0x1_0000), vec![1, 2]);
    // The view from level 1 goes: the texture is viewed from level 3.
    spans.forget(2);
    assert_eq!(spans.first_viewed(0x1_0000), Some(3));
}

#[test]
fn placed_span_registry_reclaims_dead_heaps_without_changing_live_queries() {
    let mut heaps = PlacedSpans::new();
    let make = |level, next| {
        let mut spans = Spans::default();
        spans.note(1, 0x1_0000, 0x6_6000, true);
        spans.shows(1, level, u64::MAX);
        spans.note(2, next, next + 0x5_6000, true);
        std::sync::Arc::new(Mutex::new(spans))
    };
    let first = make(3, 0x1_6000);
    let second = make(1, 0x1_8000);
    register_spans(&mut heaps, &first);
    register_spans(&mut heaps, &second);
    for _ in 0..1024 {
        let dead = make(0, 0x1_4000);
        register_spans(&mut heaps, &dead);
        assert_eq!(heaps.len(), 3);
        assert_eq!(std::sync::Arc::weak_count(&dead), 1);
        drop(dead);
    }
    assert_eq!(query_spans(&mut heaps, |s| s.next_start(0x1_0000, 0x6_6000)), Some(0x1_6000));
    assert_eq!(heaps.len(), 2);
    assert_eq!(query_spans(&mut heaps, |s| s.first_viewed(0x1_0000)), Some(1));
    assert_eq!(std::sync::Arc::weak_count(&first), 1);
    drop(first);
    assert_eq!(query_spans(&mut heaps, |s| s.next_start(0x1_0000, 0x6_6000)), Some(0x1_8000));
    drop(second);
    assert_eq!(query_spans(&mut heaps, |s| s.first_viewed(0x1_0000)), None);
    assert!(heaps.is_empty());
}

/// Views of one placed texture are told from views of others by the
/// address and the resource description, not by what they show.
#[test]
fn views_of_one_placed_texture_are_told_by_address_and_description() {
    let texture = [3, 0, 0, 0, 512, 0, 512, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
    let view = |resource: [u32; 14], first_mip: u32, address: u32| {
        let mut desc = [0u32; 16];
        (desc[0], desc[1], desc[4], desc[5], desc[10], desc[11]) = (98, 4, first_mip, 8 - first_mip, address, 0xb);
        View::Placed(false, resource, desc)
    };
    let low = view(texture, 3, 0x1000_0000);
    // more mips of the same texture
    assert!(same_placed_texture(&low, &view(texture, 0, 0x1000_0000)));
    // another address, another description, a buffer, an unordered view
    assert!(!same_placed_texture(&low, &view(texture, 3, 0x2000_0000)));
    let mut wider = texture;
    wider[4] = 1024;
    assert!(!same_placed_texture(&low, &view(wider, 3, 0x1000_0000)));
    let mut buffer = texture;
    buffer[0] = 1;
    assert!(!same_placed_texture(&view(buffer, 3, 0x1000_0000), &view(buffer, 3, 0x1000_0000)));
    let View::Placed(_, resource, desc) = low.clone() else { unreachable!() };
    assert!(!same_placed_texture(&low, &View::Placed(true, resource, desc)));
    assert!(!same_placed_texture(&low, &View::Shader(0, None)));
}

#[test]
fn ranges_that_touch_are_one() {
    let mut ranges = vec![(40, 50), (30, 40), (35, 40), (10, 20), (45, 60), (60, 61), (1, 1)];
    join(&mut ranges);
    assert_eq!(ranges, [(1, 1), (10, 20), (30, 61)]);
    join(&mut ranges);
    assert_eq!(ranges.len(), 3);
}

/// Typed buffer views of integer formats are marked in the table of
/// strides; float, normalized, raw and structured ones are not.
#[test]
fn integer_typed_buffer_views_are_marked_in_the_table_of_strides() {
    use victory_shader::emit::{VIEW_INTEGER, VIEW_SIGNED};
    // Format, dimension (buffer), first element, count, stride, counter, flags.
    let uav = |format, stride, flags| View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
    assert_eq!(view_kind(&uav(12, 0, 0)), VIEW_INTEGER, "R16G16B16A16_UINT");
    assert_eq!(view_kind(&uav(59, 0, 0)), VIEW_INTEGER | VIEW_SIGNED, "R16_SINT");
    assert_eq!(view_kind(&uav(10, 0, 0)), 0, "R16G16B16A16_FLOAT");
    assert_eq!(view_kind(&uav(58, 0, 0)), 0, "R16_SNORM");
    assert_eq!(view_kind(&uav(39, 0, 1)), 0, "raw");
    assert_eq!(view_kind(&uav(0, 16, 0)), 0, "structured");
    assert_eq!(view_stride(&uav(12, 0, 0)), Some(8));
}

/// What may stand for a texture that is not there yet: one of its kind in
/// another place or size; another one only if asked; nothing a shader
/// cannot read in its place.
#[test]
fn a_slot_shows_on_what_can_stand_for_its_new_texture() {
    let texture = [3, 0, 0, 0, 512, 0, 256, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
    let view = |resource: [u32; 14], format: u32, dimension: u32, address: u32| {
        let mut desc = [0u32; 16];
        (desc[0], desc[1], desc[10], desc[11]) = (format, dimension, address, 0xb);
        View::Placed(false, resource, desc)
    };
    let old = view(texture, 98, 4, 0x1000_0000);
    let mut twice = texture;
    (twice[4], twice[6], twice[7]) = (1024, 512, 0x9_0001);
    let mut square = texture;
    square[6] = 512;
    let mut buffer = texture;
    buffer[0] = 1;
    assert_eq!(kin(&old, &view(texture, 98, 4, 0x1000_0000)), Kin::Same);
    assert_eq!(kin(&old, &view(texture, 98, 4, 0x2000_0000)), Kin::Moved);
    assert_eq!(kin(&old, &view(twice, 98, 4, 0x2000_0000)), Kin::Sized);
    assert_eq!(kin(&old, &view(square, 98, 4, 0x2000_0000)), Kin::Other);
    assert_eq!(kin(&old, &view(twice, 83, 4, 0x2000_0000)), Kin::Other);
    assert_eq!(kin(&old, &view(texture, 98, 9, 0x2000_0000)), Kin::None);
    assert_eq!(kin(&old, &view(buffer, 98, 1, 0x2000_0000)), Kin::None);
    // Level 3: the same view dimension and class of component, in any
    // size or format of the class; not an integer for a float.
    let kin3 = |new: &View| kin(&old, new).kept_for(3, &old, new);
    assert!(kin3(&view(twice, 98, 4, 0x2000_0000)));
    assert!(kin3(&view(square, 83, 4, 0x2000_0000)));
    assert!(!kin3(&view(texture, 98, 9, 0x2000_0000)));
    assert!(!kin3(&view(square, 30, 4, 0x2000_0000)));
    assert!(!kin3(&view(square, 27, 4, 0x2000_0000)));
    assert!(!kin3(&view(buffer, 98, 1, 0x2000_0000)));
    assert!(readable_in_place_of(&view(texture, 0, 4, 1), &view(texture, 98, 4, 2)));
    for (kin, kept) in [(Kin::Same, [true; 3]), (Kin::Moved, [false, true, true]), (Kin::Sized, [false, true, true]), (Kin::Other, [false, false, true]), (Kin::None, [false; 3])] {
        assert_eq!([0, 1, 2].map(|keep| kin.kept(keep)), kept, "{kin:?}");
    }
}

/// Invalid sampler records are rejected before making a descriptor in
/// the view staging heap.
#[test]
fn sampler_records_are_refused_in_view_heap_staging() {
    let Some(host) = host() else { return };
    let Some(heap) = HostHeap::new(false, 4) else { return };
    for view in [View::Sampler([0; 13]), View::ConsoleSampler([0; 27])] {
        assert!(make_twinned(&view, heap.cpu(0), None, true, false).is_none());
        assert!(view_heap_matches(&view, true));
    }
    assert!(!view_heap_matches(&View::Shader(0, None), true));
    // SAFETY: a plain query of the live host device.
    assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
}

/// A constant buffer view larger than the host takes is cut to what it
/// takes: the device, which such a view removes, stays.
#[test]
fn an_oversized_constant_buffer_view_leaves_the_device_alive() {
    let Some(host) = host() else {
        return; // no host GPU
    };
    let Some(heap) = HostHeap::new(false, 4) else {
        return;
    };
    // SAFETY: a plain device query.
    let alive = || unsafe { host.device.GetDeviceRemovedReason() }.is_ok();
    // Made first: an allocation that fails on a removed device must not
    // end the test early.
    let (buffer, _) = host.upload_buffer(1 << 20).expect("an upload buffer");
    let memory = vec![0u8; 2 << 20];
    let at = (memory.as_ptr() as u64).next_multiple_of(64 << 10);
    for size in [969_472u32, 896_256] {
        assert!(make(&View::Constant(at, size), heap.cpu(0)).is_some());
        assert!(alive(), "a view of {size} bytes");
    }
    // SAFETY: a live upload buffer.
    heap.constant_at(1, &buffer, unsafe { buffer.GetGPUVirtualAddress() }, 969_472);
    assert!(alive(), "a view of the list's own memory");
    assert_eq!(constant_bytes(480), 512);
    assert_eq!(constant_bytes(64 << 10), 64 << 10);
    assert_eq!(constant_bytes(u32::MAX), 64 << 10);
}

/// A null 3D UAV made on the real device leaves it alive.
#[test]
fn null_3d_uav_is_accepted_by_the_device() {
    let Some(host) = host() else {
        return; // no host GPU
    };
    let Some(heap) = HostHeap::new(false, 4) else {
        return;
    };
    let view = View::Unordered(0, 0, Some([28, 8, 0, 0, 0, 0, 0, 0, 0, 0]));
    null_for(&view, heap.cpu(0));
    // SAFETY: a plain device query.
    assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
}

#[test]
fn null_raw_and_structured_uavs_are_accepted_by_the_device() {
    let Some(host) = host() else { return };
    let Some(heap) = HostHeap::new(false, 4) else { return };
    let raw = View::Unordered(0, 0, Some([39, 1, 0, 0, 64, 0, 0, 0, 1, 0]));
    let structured = View::Unordered(0, 0, Some([0, 1, 0, 0, 64, 16, 0, 0, 0, 0]));
    null_for(&raw, heap.cpu(0));
    null_for(&structured, heap.cpu(1));
    // SAFETY: a plain device query.
    assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
}

/// Dynamic slots stay taken until given back, and runs do not wrap.
#[test]
fn a_structured_view_made_raw_passes_the_host_check() {
    // 100 elements of 20 bytes from element 8, in a copy that starts 32
    // bytes before the view's memory: bytes 192..2192.
    let (first, count) = raw_window(32, 8, 100, 20).unwrap();
    assert_eq!((first, count), (48, 500));
    assert!(buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, first, count, 0, true, 4096));
    // the format a raw view must name; the structured one's is refused
    assert!(!buffer_view_ok(DXGI_FORMAT_UNKNOWN, first, count, 0, true, 4096));
    // past the buffer, not on 16 bytes, no elements
    assert!(!buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, first, count, 0, true, 2000));
    assert!(raw_window(4, 0, 100, 20).is_none());
    assert!(!buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, 0, 0, 0, true, 4096));
    // a structured view the host takes as it is
    assert!(buffer_view_ok(DXGI_FORMAT_UNKNOWN, 1, 10, 12, false, 4096));
}

#[test]
fn typed_buffer_capabilities_distinguish_srv_and_uav() {
    let buffer = D3D12_FORMAT_SUPPORT1_BUFFER;
    let uav = D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW;
    assert!(!typed_buffer_support(D3D12_FORMAT_SUPPORT1_NONE, false));
    assert!(!typed_buffer_support(uav, true));
    assert!(typed_buffer_support(buffer, false));
    assert!(!typed_buffer_support(buffer, true));
    assert!(typed_buffer_support(buffer | uav, true));
    assert!(buffer_format_ok(DXGI_FORMAT_R32_TYPELESS, 0, true, true));
    assert!(buffer_format_ok(DXGI_FORMAT_UNKNOWN, 16, false, true));
    if host().is_some() {
        assert!(buffer_format_ok(DXGI_FORMAT_R32_UINT, 0, false, false));
        assert!(!buffer_format_ok(DXGI_FORMAT_D32_FLOAT, 0, false, false));
    }
}

/// The raw twin of a view shows the same bytes: typed and structured ones
/// that begin on 16 bytes, whole dwords, none past the buffer.
#[test]
fn raw_twins_show_the_views_bytes() {
    let (u16s, u32s, none) = (DXGI_FORMAT(57), DXGI_FORMAT(42), DXGI_FORMAT_UNKNOWN);
    assert_eq!(twin_window(u32s, 4, 10, 0, false, 4096), Some((4, 10, 0)));
    assert_eq!(twin_window(u16s, 8, 7, 0, false, 4096), Some((4, 4, 0)));
    // the last dword would reach past the buffer
    assert_eq!(twin_window(u16s, 8, 7, 0, false, 30), Some((4, 3, 0)));
    assert_eq!(twin_window(none, 2, 3, 24, false, 4096), Some((12, 18, 0)));
    assert_eq!(twin_window(DXGI_FORMAT_R32_TYPELESS, 8, 5, 0, true, 4096), Some((8, 5, 0)));
    // where no raw view begins: from the 16 bytes below
    assert_eq!(twin_window(none, 1, 3, 24, false, 4096), Some((4, 20, 8)));
    assert_eq!(twin_window(u32s, 1, 10, 0, false, 4096), Some((0, 11, 4)));
    assert_eq!(twin_window(u32s, 1, 10, 0, false, 4), None);
}

/// What a slot is made as is made beside the heap and copied in whole: the
/// slot's descriptor is the one the view has, and each thread makes its
/// own.
#[test]
fn views_are_made_beside_the_heap_and_copied_in() {
    let Some(host) = host() else {
        return; // no host GPU here
    };
    let Some(heap) = HostHeap::new(false, 4) else {
        return;
    };
    let (Some(a), Some(b)) = (staged(false, 0), staged(false, 1)) else {
        return;
    };
    assert_ne!(a.ptr, b.ptr);
    assert_ne!(Some(a.ptr), std::thread::spawn(|| staged(false, 0).map(|h| h.ptr)).join().unwrap());
    let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
    let index = heap.dynamic(1).unwrap();
    let bytes = |at: D3D12_CPU_DESCRIPTOR_HANDLE| {
        let mut bytes = [0u8; 32];
        crate::host::read_into(at.ptr as *const u8, &mut bytes).then_some(bytes)
    };
    heap.raw_at(index, &buffer, 64, 1024);
    let (slot, beside) = (bytes(heap.cpu(index)), bytes(staged(false, 0).unwrap()));
    assert_eq!(slot, beside, "copied as it was made");
    heap.null_raw_at(index);
    assert_ne!(bytes(heap.cpu(index)), slot, "another view since");
    // SAFETY: a plain query.
    assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
}

/// A raw view moved on by some dwords says so in its descriptor, on a
/// card whose descriptors are what we take them for; on another nothing
/// is changed.
#[test]
fn a_raw_view_is_moved_only_where_its_descriptor_says_where_it_is() {
    let (Some(host), Some(at)) = (host(), staged(false, 1)) else {
        return; // no host GPU here
    };
    let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: 8,
                NumElements: 100,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    };
    // SAFETY: this thread's slot, a live buffer.
    let start = unsafe {
        host.device.CreateShaderResourceView(&buffer, Some(&desc), at);
        buffer.GetGPUVirtualAddress() + 32
    };
    let words = || {
        let mut bytes = [0u8; 32];
        assert!(crate::host::read_into(at.ptr as *const u8, &mut bytes));
        bytes
    };
    let before = words();
    assert!(!move_raw(at, start + 16, 400, 8), "another address");
    assert!(!move_raw(at, start, 404, 8), "another size");
    assert!(!move_raw(at, start, 400, 400), "nothing left");
    assert_eq!(words(), before);
    if move_raw(at, start, 400, 8) {
        let moved = words();
        assert_eq!(moved[..8], (start + 8).to_le_bytes());
        assert_eq!(moved[8..12], 392u32.to_le_bytes());
        assert_eq!(moved[12..], before[12..]);
    } else {
        assert_eq!(words(), before);
    }
}

/// Views that begin where no host view can: raw ones off 16 bytes,
/// structured ones off their elements (and off 16 bytes, where they are
/// made raw), typed ones off theirs.
#[test]
fn views_off_their_elements_are_told() {
    // the colour table bakes' parameter block: raw, 8 bytes into its window
    assert!(off_elements(8, 0, true, 4));
    assert!(!off_elements(0, 0, true, 4));
    assert!(!off_elements(48, 0, true, 4));
    // 456-byte elements: at one of them, on 16 bytes, at neither
    assert!(!off_elements(456, 456, false, 0));
    assert!(!off_elements(32, 456, false, 0));
    assert!(off_elements(100, 456, false, 0));
    // A typed view of 12-byte elements on 16 bytes and not on an element.
    assert!(off_elements(23_702_896, 0, false, 12));
    assert!(!off_elements(48, 0, false, 12));
    assert!(!off_elements(12, 0, false, 4));
    assert!(off_elements(12, 0, false, 8));
}

/// Such a view is made on a copy of its own bytes, and that copy is the one
/// brought up to date for it; another's is its buffer's.
#[test]
fn views_off_their_elements_get_a_copy_of_their_bytes() {
    let Some(host) = host() else {
        return; // no host GPU here
    };
    let memory = vec![0u64; 1 << 13];
    let start = (memory.as_ptr() as u64).next_multiple_of(4096);
    // SAFETY: a plain CPU-side heap of one view.
    let cpu: ID3D12DescriptorHeap = unsafe {
        host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 1,
            ..Default::default()
        })
    }
    .unwrap();
    // SAFETY: a live heap.
    let at = unsafe { cpu.GetCPUDescriptorHandleForHeapStart() };
    // Memory placed at `address`, seen as the title passes it: raw, 32
    // dwords, or four 456-byte elements.
    let view = |address: u64, raw: bool| {
        let resource: [u32; 14] = [1, 0, 0, 0, 4 * 456, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
        let mut desc = [0u32; 16];
        let words = if raw {
            [39, 1, 5768, 0, 0, 0, 32, 0, 1, 0]
        } else {
            [0, 1, 5768, 0, 0, 0, 4, 456, 0, 0]
        };
        desc[..10].copy_from_slice(&words);
        (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
        View::Placed(false, resource, desc)
    };
    let width = |v: &View| {
        let made = make(v, at).expect("a view").expect("a buffer");
        // SAFETY: a live buffer.
        unsafe { made.GetDesc() }.Width
    };
    // a page plus 8 can land on a 456-byte element of the larger host
    // window (4096 + 8 = 9 * 456); plus 12 stays off both 16 and 456.
    for (off, raw, len) in [(8, true, 128u64), (12, false, 4 * 456)] {
        let v = view(start + off, raw);
        // The copy of a view's own bytes has 256 bytes of room, from which
        // its start is put on 256 (`crate::shadow::exact`).
        assert_eq!(width(&v), len.next_multiple_of(256) + 256);
        let (copy, address, bytes) = buffer_copy(&v).unwrap();
        assert_eq!((copy.span(), address, bytes), ((start + off, len), start + off, len));
    }
    for (off, raw) in [(16, true), (32, false)] {
        let v = view(start + off, raw);
        let (copy, ..) = buffer_copy(&v).unwrap();
        assert_ne!(copy.span().0, start + off, "its buffer's copy");
        // SAFETY: a live buffer.
        assert_eq!(width(&v), unsafe { copy.buffer.GetDesc() }.Width);
    }
}

/// A round of the pass over the buffer views takes every sixteenth slot
/// of the heap: by index they lie on 32 locks, hashed on all of them.
#[test]
fn a_round_of_the_pass_falls_on_all_the_slot_locks() {
    // Every sixteenth slot of a 147,000-slot heap, as a round of the pass
    // over the buffer views takes them: by index they lie on 32 locks.
    let round = || (0..147_000u32).filter(|s| s % 16 == 5);
    let by_index: std::collections::HashSet<usize> = round().map(|s| s as usize % Made::LOCKS).collect();
    let spread: std::collections::HashSet<usize> = round().map(Made::spread).collect();
    assert_eq!(by_index.len(), 32);
    assert!(spread.len() >= 500, "{} of 512 locks", spread.len());
    // And none has many more than its share (9,188 slots over 512 locks).
    let mut load = [0u32; Made::LOCKS];
    round().for_each(|s| load[Made::spread(s)] += 1);
    assert!(*load.iter().max().unwrap() <= 40, "{:?}", load.iter().max());
}

#[test]
fn slots_not_in_a_set_may_be_in_it_only_past_its_end() {
    let set = Slots::new(100);
    assert!(!set.has(7));
    set.put(7);
    assert!(set.has(7) && !set.has(8));
    assert!(set.remove(7) && !set.has(7));
    assert!(Slots::default().has(7), "a set that is empty by default knows nothing: may be there");
}

#[test]
fn the_texture_queue_keeps_its_bits_with_its_slots() {
    let bits = std::sync::Arc::new(Slots::new(100));
    let mut q = TextureQueue { bits: bits.clone(), ..Default::default() };
    q.written(3, 10, 0, false);
    assert!(bits.has(3) && !bits.has(4));
    q.changed(4, 11, 0);
    assert!(bits.has(4));
    q.remove(3);
    assert!(!bits.has(3) && bits.has(4));
    let write = q.slots.get(&4).unwrap().write;
    q.done(4, write);
    assert!(!bits.has(4));
}

/// The terminal receipt may remove only its exact write. The single-entry
/// path leaves the same queue, bits, marks and held-room records as before.
#[test]
fn terminal_texture_receipts_keep_exact_write_and_publication() {
    fn queue() -> TextureQueue {
        TextureQueue {
            bits: std::sync::Arc::new(Slots::new(16)),
            marks: std::sync::Arc::new(QueueMarks::new(16)),
            ..Default::default()
        }
    }
    let (mut old, mut new) = (queue(), queue());
    for q in [&mut old, &mut new] {
        for i in 0..8 {
            q.written(i, u64::from(i), 10, false);
        }
        // First look, another look after absent memory, partial, whole,
        // and held for room exercise all served-accounting cases.
        q.later(1, 2, 10, 4);
        q.partly(2, 3, 10, 4096);
        q.recheck(3, 4, 10, (0x2000, 4096), 9, 0, 10);
        q.hold(4, 5, 20);
        q.written(5, 11, 12, false);
    }
    let check = |a: &TextureQueue, b: &TextureQueue| {
        assert_eq!(a.slots, b.slots);
        assert_eq!(a.held, b.held);
        assert_eq!(a.writes, b.writes);
        for i in 0..16 {
            assert_eq!(a.bits.has(i), b.bits.has(i));
            assert_eq!(a.marks.get(i), b.marks.get(i));
            assert_eq!(b.bits.has(i), b.slots.contains_key(&i));
            assert_eq!(b.marks.get(i), Some(b.slots.get(&i).map_or(0, |w| w.write)));
        }
    };
    // A stale receipt cannot remove the replacement; missing slots and
    // duplicate receipts cannot change the queue either.
    for (index, write) in [(5, 6), (15, 1), (0, 1), (0, 1), (1, 2), (2, 3),
                           (3, 4), (4, 5), (5, 9)] {
        old.served_done(index, write, 21, false);
        new.served_done(index, write, 21, true);
        check(&old, &new);
        if (index, write) == (5, 6) {
            assert_eq!(new.marks.get(5), Some(9));
        }
    }
    assert!(!new.slots.contains_key(&5));
    // A receipt leaves room bookkeeping alone, just as take_out did.
    assert_eq!(old.room(22), new.room(22));
    check(&old, &new);
}

/// Writes and removes of slots that find the queue's lock taken wait in
/// the list and are applied in the order they were asked, before
/// anything the next holder does: threads take turns on one slot (each
/// op after the previous returned, as a title's ordered calls are), and
/// each also works its own slot alone, while a thread holds the lock
/// now and then to force the list. The last op of each slot decides it.
#[test]
fn deferred_texture_queue_ops_keep_their_order_per_slot() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    const THREADS: u64 = 4;
    const ROUNDS: u64 = 400;
    const SHARED: u32 = 999;
    let queue = Mutex::new(TextureQueue::default());
    let deferred = Deferred::default();
    let turn = AtomicU64::new(0);
    let before = DEFERRED[0].load(SeqCst);
    let apply = |op| {
        // The queue's lock is not the only one a reader takes: a reader
        // takes the list first, as `HostHeap::queue` does.
        drop(lock_or_defer(&queue, &deferred, op));
    };
    std::thread::scope(|scope| {
        // Holds the lock in bursts, so that writers find it taken.
        scope.spawn(|| {
            while turn.load(SeqCst) < THREADS * ROUNDS {
                let mut q = queue.lock().unwrap();
                deferred.drain_into(&mut q);
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        });
        for t in 0..THREADS {
            let (apply, turn) = (&apply, &turn);
            scope.spawn(move || {
                let own = t as u32;
                for r in 0..ROUNDS {
                    // Own slot: write, remove, write, ... the frame says which op.
                    let frame = r + 1;
                    if r % 2 == 0 {
                        apply(QueueOp::Written { index: own, frame, due: 0, seen: false });
                    } else {
                        apply(QueueOp::Remove { index: own });
                    }
                    // The shared slot: ops one after another over all threads.
                    let n = r * THREADS + t;
                    while turn.load(SeqCst) != n {
                        std::hint::spin_loop();
                    }
                    if n % 3 == 2 {
                        apply(QueueOp::Remove { index: SHARED });
                    } else {
                        apply(QueueOp::Written { index: SHARED, frame: n + 1, due: 0, seen: false });
                    }
                    turn.store(n + 1, SeqCst);
                }
            });
        }
    });
    let mut q = queue.lock().unwrap();
    deferred.drain_into(&mut q);
    for t in 0..THREADS as u32 {
        // ROUNDS is even: the last op of an own slot is a remove.
        assert!(!q.slots.contains_key(&t), "slot {t} removed last");
    }
    let last = THREADS * ROUNDS - 1;
    if last % 3 == 2 {
        assert!(!q.slots.contains_key(&SHARED));
    } else {
        assert_eq!(q.slots[&SHARED].written, last + 1, "the last write of the shared slot stands");
    }
    assert!(DEFERRED[0].load(SeqCst) > before, "some ops did wait in the list");
    assert!(!deferred.pending());
    // Marks and bits agree with the slots after the list is applied.
    assert_eq!(q.bits.has(SHARED), q.slots.contains_key(&SHARED));
}

/// The queue of textures picked by index serves the slots looked at
/// before first, then the newest write and the oldest in turns; a
/// slot whose memory is not there is looked at again after
/// 1, 2, 4 frames up to the limit; and what the pass reports about a
/// slot written again meanwhile is dropped.
#[test]
fn the_texture_queue_serves_the_newest_writes_first() {
    let mut q = TextureQueue::default();
    // Slots 10..18 written in frames 1..9, slot 5 last.
    for i in 0..8u32 {
        q.written(10 + i, u64::from(i) + 1, 0, false);
    }
    q.written(5, 9, 0, false);
    let order: Vec<u32> = q.due(9, 100).into_iter().map(|d| d.0).collect();
    // newest, oldest, newest, oldest, and so on
    assert_eq!(order, [5, 10, 17, 11, 16, 12, 15, 13, 14]);
    assert_eq!(q.due(9, 2).len(), 2);
    assert_eq!(q.census(9), [9, 9, 0, 0, 8, 0]);
    // Slot 17's memory is not mapped: again next frame, then in 2, 4, 4.
    let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
    let w17 = write(&q, 17);
    let mut frame = 9;
    for wait in [1, 2, 4, 4] {
        q.later(17, w17, frame, 4);
        assert!(!q.due(frame + wait - 1, 100).iter().any(|d| d.0 == 17));
        frame += wait;
        // Due again, and ahead of every slot never looked at.
        assert_eq!(q.due(frame, 100)[0].0, 17);
    }
    assert_eq!(q.census(9)[2], 1);
    // The census made with the slots due is the census.
    for at in [0, 9, frame, u64::MAX] {
        assert_eq!(q.due_and_census(at).1, q.census(at));
    }
    q.done(17, w17);
    assert!(!q.due(u64::MAX, 100).iter().any(|d| d.0 == 17));
    // Uploaded with part of its memory there: kept, with what was there.
    let w16 = write(&q, 16);
    q.partly(16, w16, 12, 4096);
    assert_eq!(q.mapped(16), 4096);
    assert_eq!(q.due(12, 100)[0].0, 16);
    // The title writes slot 16 again while the pass works on it: what
    // the pass then says about the old write changes nothing.
    q.written(16, 13, 0, false);
    q.done(16, w16);
    q.later(16, w16, 13, 4);
    assert_eq!(q.mapped(16), 0);
    assert_eq!(q.due(13, 100)[0].0, 16);
    // A draw that makes the host slot (`seen`) keeps what the queue knows,
    let w15 = write(&q, 15);
    q.partly(15, w15, 20, 8192);
    q.written(15, 14, 0, true);
    assert_eq!(q.mapped(15), 8192);
    // and queues a slot the queue did not hold.
    q.written(99, 14, 0, true);
    assert!(q.due(14, 100).iter().any(|d| d.0 == 99));
    // A write due later (a table's slot) is not handed out before.
    q.written(98, 14, 16, false);
    assert!(!q.due(15, 100).iter().any(|d| d.0 == 98));
    assert!(q.due(16, 100).iter().any(|d| d.0 == 98));
}

/// A slot uploaded whole that waits for a look again is counted apart:
/// not as waiting for its memory, and not as the oldest due slot.
#[test]
fn slots_waiting_for_a_look_again_are_not_waiting_for_their_memory() {
    let mut q = TextureQueue::default();
    q.written(1, 1, 0, false);
    q.written(2, 5, 0, false);
    let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
    let (w1, w2) = (write(&q, 1), write(&q, 2));
    // Slot 1 uploaded whole at frame 10, looked at again from frame 14;
    // slot 2's memory not there at frame 10.
    q.recheck(1, w1, 14, (0x1_0000, 4096), 7, 0, 10);
    q.later(2, w2, 10, 4);
    let c = q.census(20);
    assert_eq!((c[2], c[5]), (1, 1));
    assert_eq!(c[4], 15, "the oldest is slot 2's write, not slot 1's");
    for at in [0, 12, 20] {
        assert_eq!(q.due_and_census(at).1, q.census(at));
    }
}

/// Slots held back for lack of room on the card are not handed out
/// until their frame, keep their place, are not counted as waiting
/// for their memory, and all come back at once when the card has room;
/// a slot written again meanwhile is the title's new write.
#[test]
fn slots_held_for_lack_of_room_come_back_when_there_is_room() {
    let mut q = TextureQueue::default();
    for i in 0..4u32 {
        q.written(20 + i, 1, 0, false);
    }
    let due = q.due(1, 100);
    assert_eq!(due.len(), 4);
    // The card is full: slots 20 and 21 are held back until frame 101.
    for &(index, write) in due.iter().filter(|d| d.0 < 22) {
        q.hold(index, write, 101);
    }
    let now: Vec<u32> = q.due(2, 100).into_iter().map(|d| d.0).collect();
    assert!(!now.contains(&20) && !now.contains(&21));
    assert!(now.contains(&22) && now.contains(&23));
    assert_eq!(q.census(2)[2], 0, "held slots do not wait for their memory");
    // Due again at their frame, in the order they had.
    assert_eq!(q.due(101, 100), due);
    // Slot 21 is written again while held: due as written.
    q.written(21, 3, 0, false);
    assert!(q.due(3, 100).iter().any(|d| d.0 == 21));
    // Room again at frame 5: slot 20 is due at once, and only it was
    // still held as it was.
    assert_eq!(q.room(5), 1);
    assert!(q.due(5, 100).iter().any(|d| d.0 == 20));
    assert_eq!(q.room(6), 0);
}

/// Textures of which only the smallest levels are held, packed into
/// one another's address range (the three of run 188: 0x2c000 bytes
/// each at full size, their starts 0x2000 and 0x4000 apart): writing
/// any of them, in any order and again, leaves the others.
#[test]
fn packed_neighbours_stay() {
    let mut spans = Spans::default();
    assert_eq!(spans.rule, Rule::Start);
    let at = 0xb_86bf_8000u64;
    let (a, b, c) = (at, at + 0x2000, at + 0x6000);
    assert!(spans.note(105_998, a, a + 0x2c000, true).is_empty());
    assert!(spans.note(106_004, b, b + 0x2c000, true).is_empty());
    assert!(spans.note(108_521, c, c + 0x2c000, true).is_empty());
    // The first written again (as a title does when levels arrive),
    // from another slot too: its span reaches over the other two.
    assert!(spans.note(7, a, a + 0x2c000, true).is_empty());
    assert!(spans.note(106_004, b, b + 0x2c000, true).is_empty());
    let mut all = spans.slots_in(0, u64::MAX);
    all.sort_unstable();
    assert_eq!(all, [7, 105_998, 106_004, 108_521]);
    // A draw makes a slot of the second texture: it is one of them.
    assert!(spans.note(9, b, b + 0x2c000, false).is_empty());
    assert_eq!(spans.by_slot.get(&9), Some(&b));
}

/// A texture written where another starts replaces it: at the same
/// address with another length, or inside the block of its smallest
/// levels. The packed neighbours of the one replaced stay.
#[test]
fn a_texture_written_at_the_start_of_another_replaces_it() {
    let mut spans = Spans::default();
    let at = 0x7_0000_0000u64;
    assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
    assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
    // Another length from the same start: slot 1 is stale, slot 2 not.
    assert_eq!(spans.note(3, at, at + 0xb000, true), [1]);
    // A start inside the first 4 KiB of slot 3's texture: stale too.
    assert_eq!(spans.note(4, at + 0x800, at + 0x1800, true), [3]);
    // And the other way: a texture that starts just before one.
    assert_eq!(spans.note(5, at + 0x1800, at + 0x4800, true), [2]);
    let mut left = spans.slots_in(0, u64::MAX);
    left.sort_unstable();
    assert_eq!(left, [4, 5]);
    // Exactly 4 KiB apart: both there.
    assert!(spans.note(6, at + 0x2800, at + 0x3800, true).is_empty());
    // A draw's view that clashes is left out, and nothing is stale.
    assert!(spans.note(8, at + 0x900, at + 0x2900, false).is_empty());
    assert_eq!(spans.by_slot.get(&8), None);
    assert_eq!(spans.by_slot.len(), 3);
}

/// A slot written with another texture leaves its old span; the same
/// view written again changes nothing.
#[test]
fn a_slot_rewritten_moves_to_its_new_span() {
    let mut spans = Spans::default();
    assert!(spans.note(1, 0x10000, 0x3c000, true).is_empty());
    assert!(spans.note(2, 0x12000, 0x3e000, true).is_empty());
    assert!(spans.note(1, 0x10000, 0x3c000, true).is_empty());
    assert_eq!(spans.slots_in(0x10000, 0x10001), [1]);
    // Slot 1 now views a texture far away.
    assert!(spans.note(1, 0x90000, 0x91000, true).is_empty());
    assert_eq!(spans.slots_in(0x10000, 0x10001), [] as [u32; 0]);
    assert_eq!(spans.slots_in(0x12000, 0x12001), [2]);
    assert_eq!(spans.slots_in(0x90000, 0x90001), [1]);
    spans.forget(1);
    spans.forget(2);
    assert!(spans.by_start.is_empty() && spans.by_slot.is_empty());
}

/// Memory the runtime maps, unmaps or writes names the textures that
/// are there: among packed neighbours the one whose held levels the
/// range lies in (it ends where the next one starts), and the ones
/// that start inside the range.
#[test]
fn memory_changed_under_packed_neighbours_names_the_ones_there() {
    let mut spans = Spans::default();
    let at = 0x7_0000_0000u64;
    assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
    assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
    assert!(spans.note(3, at + 0x6000, at + 0x32000, true).is_empty());
    // Inside the first one's held levels.
    assert_eq!(spans.slots_in(at + 0x1000, at + 0x2000), [1]);
    // Inside the second's: not the first, which ends where it starts.
    assert_eq!(spans.slots_in(at + 0x3000, at + 0x4000), [2]);
    // Past the last start: the last one.
    assert_eq!(spans.slots_in(at + 0x20000, at + 0x21000), [3]);
    // A range over all of them.
    assert_eq!(spans.slots_in(at, at + 0x8000), [1, 2, 3]);
    // Past the end of all: none.
    assert_eq!(spans.slots_in(at + 0x32000, at + 0x33000), [] as [u32; 0]);
}

/// A write names the textures that hold its bytes: the one that
/// starts where the write starts, not the neighbour before it, whose
/// held levels end there.
#[test]
fn a_write_at_the_start_of_a_packed_texture_names_it_alone() {
    let mut spans = Spans::default();
    let at = 0x7_0000_0000u64;
    assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
    assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
    assert!(spans.note(3, at + 0x6000, at + 0x32000, true).is_empty());
    // A request that fills the second texture's held levels.
    assert_eq!(spans.slots_in(at + 0x2000, at + 0x6000), [1, 2]);
    assert_eq!(spans.slots_holding(at + 0x2000, at + 0x6000), [2]);
    // From inside the first one's held levels on: both.
    assert_eq!(spans.slots_holding(at + 0x1000, at + 0x3000), [1, 2]);
    // A whole 64 KiB page: every texture that starts in it.
    assert_eq!(spans.slots_holding(at, at + 0x10000), [1, 2, 3]);
    // Past the last start, the last one; past all, or no bytes, none.
    assert_eq!(spans.slots_holding(at + 0x20000, at + 0x21000), [3]);
    assert_eq!(spans.slots_holding(at + 0x32000, at + 0x33000), [] as [u32; 0]);
    assert_eq!(spans.slots_holding(at + 0x2000, at + 0x2000), [] as [u32; 0]);
}

/// A write behind the guards' back under a placed texture: a slot
/// waiting for its first upload is left alone, one uploaded before is
/// counted, and made due two frames on when that is asked for. (The
/// ranges are handed over here, not through the list all heaps share.)
#[test]
fn a_page_write_makes_an_uploaded_texture_slot_due_when_asked() {
    let Some(heap) = HostHeap::new(false, 8) else {
        return; // no host GPU
    };
    let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
    // 64x64 BC7, one mip, at an address no test and no title uses.
    let at = 0x7fed_0000_0000u64;
    let mut desc = [0u32; 16];
    (desc[10], desc[11]) = (at as u32, (at >> 32) as u32);
    let view = View::Placed(false, [3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc);
    assert!(heap.note_buffer(1, Some(&view), false).is_empty());
    let written = [(at, at + 0x1000)];
    // Waiting for its first upload: held, not uploaded, nothing done.
    assert_eq!(heap.slots_written_under(&written, 50, true), [1, 0, 0]);
    let (queued, write) = heap.texture_slots_due(u64::MAX, 8).0[0];
    assert_eq!(queued, 1);
    heap.texture_slot_done(1, write, None);
    assert_eq!(slots(u64::MAX), []);
    // Uploaded and out of the queue. Memory elsewhere: nothing.
    assert_eq!(heap.slots_written_under(&[(at + 0x10_0000, at + 0x10_1000)], 60, true), [0, 0, 0]);
    // Under it, counted only: it stays out of the queue.
    assert_eq!(heap.slots_written_under(&written, 60, false), [1, 1, 0]);
    assert_eq!(slots(u64::MAX), []);
    // Under it, asked for: due two frames on, not before.
    assert_eq!(heap.slots_written_under(&written, 60, true), [1, 1, 1]);
    assert_eq!(slots(61), []);
    assert_eq!(slots(62), [1]);
}

/// `VICTORY_STALE_TEXTURES=0`: nothing is ever stale, and a view that
/// overlaps others is left out of the spans, as before.
#[test]
fn never_stale_leaves_overlapping_views_out() {
    let mut spans = Spans { rule: Rule::Never, ..Default::default() };
    assert!(spans.note(1, 0x1000, 0x3000, true).is_empty());
    assert!(spans.note(2, 0x2000, 0x4000, true).is_empty());
    assert!(spans.note(3, 0x1000, 0x2000, true).is_empty());
    assert_eq!(spans.slots_in(0, u64::MAX), [1]);
}

/// The rule until run 188 (`VICTORY_STALE_TEXTURES=overlap`): a view
/// written over memory that older views describe otherwise makes
/// those stale; views of the same span are one texture's.
#[test]
fn a_newer_view_of_other_memory_makes_the_older_stale() {
    let mut spans = Spans { rule: Rule::Overlap, ..Default::default() };
    // Three textures side by side, the first in two slots.
    assert!(spans.note(1, 0x1000, 0x3000, true).is_empty());
    assert!(spans.note(2, 0x1000, 0x3000, true).is_empty());
    assert!(spans.note(3, 0x3000, 0x4000, true).is_empty());
    assert!(spans.note(4, 0x8000, 0x9000, true).is_empty());
    // The same slot written with the same span again: nothing changes.
    assert!(spans.note(2, 0x1000, 0x3000, true).is_empty());
    assert_eq!(spans.slots_in(0x2000, 0x3800), [1, 2, 3]);
    assert_eq!(spans.slots_in(0x4000, 0x8000), [] as [u32; 0]);
    // A draw makes a slot whose view overlaps them: left out, nothing stale.
    assert!(spans.note(9, 0x2000, 0x3800, false).is_empty());
    assert_eq!(spans.slots_in(0x2000, 0x3800), [1, 2, 3]);
    // The title writes a texture over the end of the first and all of
    // the second: their three slots are stale.
    let mut stale = spans.note(5, 0x2000, 0x4000, true);
    stale.sort_unstable();
    assert_eq!(stale, [1, 2, 3]);
    assert_eq!(spans.slots_in(0, u64::MAX), [5, 4]);
    // Another start in the same memory: stale in turn. Another length
    // from the same start too.
    assert_eq!(spans.note(6, 0x2800, 0x3000, true), [5]);
    assert_eq!(spans.note(7, 0x2800, 0x2c00, true), [6]);
    // A slot that moves to another texture leaves its span behind.
    assert!(spans.note(7, 0x8000, 0x9000, true).is_empty());
    assert_eq!(spans.slots_in(0x2800, 0x2c00), [] as [u32; 0]);
    assert_eq!(spans.slots_in(0x8000, 0x8001), [4, 7]);
    spans.forget(4);
    spans.forget(7);
    assert!(spans.by_start.is_empty() && spans.by_slot.is_empty());
}

/// Memory the runtime maps under a slot's texture makes the slot due
/// again from the next frame; a stale slot leaves the queue.
#[test]
fn remapped_memory_makes_its_texture_slots_due() {
    let Some(heap) = HostHeap::new(false, 8) else {
        return; // no host GPU
    };
    let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
    // 64x64 BC7, one mip, at an address no test and no title uses.
    let at = 0x7fee_0000_0000u64;
    let view = |address: u64, width: u32| {
        let mut desc = [0u32; 16];
        (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
        View::Placed(false, [3, 0, 0, 0, width, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc)
    };
    let len = crate::resource::placed_bytes(&[3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0]).unwrap();
    assert!(heap.note_buffer(1, Some(&view(at, 64)), false).is_empty());
    let (queued, write) = heap.texture_slots_due(u64::MAX, 8).0[0];
    assert_eq!(queued, 1);
    heap.texture_slot_done(1, write, None);
    assert_eq!(slots(u64::MAX), []);
    // Memory elsewhere: nothing. Under the texture: due from the next frame.
    remapped((at + 2 * len) as usize, 0x1000);
    remapped(at as usize, 0x1000);
    assert_eq!(heap.texture_slots_remapped(50), 1);
    assert_eq!(slots(50), []);
    assert_eq!(slots(51), [1]);
    // A wider texture written at the same address: slot 1 is stale.
    assert_eq!(heap.note_buffer(2, Some(&view(at, 128)), false), [(1, 0)]);
    assert_eq!(slots(u64::MAX), [2]);
}

/// A write of no placed texture view forgets the slot in the spans
/// whether it goes by their lock or not (`VICTORY_NOTE_FAST`): slots that are
/// in them stay marked, also one another's view made stale.
#[test]
fn writes_of_other_views_leave_the_spans_as_under_their_lock() {
    let Some(heap) = HostHeap::new(false, 8) else {
        return; // no host GPU
    };
    let marked = |slot: u32| heap.spanned.all(|_| true).contains(&slot);
    let at = 0x7fed_0000_0000u64;
    let view = |address: u64, width: u32| {
        let mut desc = [0u32; 16];
        (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
        View::Placed(false, [3, 0, 0, 0, width, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc)
    };
    assert!(heap.note_buffer(1, Some(&view(at, 64)), false).is_empty());
    assert!(marked(1) && !marked(2));
    // Slot 1 made stale by slot 2: out of `by_slot`, still in `first`.
    assert_eq!(heap.note_buffer(2, Some(&view(at, 128)), false), [(1, 0)]);
    assert!(marked(1) && marked(2));
    assert!(heap.placed.lock().unwrap().first.contains_key(&1));
    // Written with no view: forgotten, under the lock, and unmarked.
    assert!(heap.note_buffer(1, None, false).is_empty());
    assert!(!marked(1) && !heap.placed.lock().unwrap().first.contains_key(&1));
    // A slot never in the spans: nothing there to change.
    assert!(heap.note_buffer(3, None, false).is_empty());
    assert!(heap.note_buffer(2, None, false).is_empty());
    let spans = heap.placed.lock().unwrap();
    assert!(spans.by_slot.is_empty() && spans.by_start.is_empty() && spans.first.is_empty());
    assert!(heap.spanned.all(|_| true).is_empty());
}

#[test]
fn a_set_of_slots_holds_what_was_put_in() {
    let set = Slots::new(200);
    for slot in [199, 0, 64, 63, 130, 64] {
        set.put(slot);
    }
    assert_eq!(set.all(|_| true), [0, 63, 64, 130, 199]);
    assert_eq!(set.all(|slot| slot % 2 == 0), [0, 64, 130]);
    assert!(set.remove(64) && !set.remove(64) && !set.remove(5));
    assert_eq!(set.take(), [0, 63, 130, 199]);
    assert!(set.take().is_empty());
}

/// A slot a draw read through a table leaves the queue; the title's
/// next write of it waits for its draw, and is due after the grace
/// frames if none reads it.
#[test]
fn slots_read_through_tables_leave_the_texture_queue() {
    let Some(heap) = HostHeap::new(false, 8) else {
        return; // no host GPU
    };
    let frame = 100;
    let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
    let texture = View::Placed(false, [3, 0, 0, 0, 4, 0, 4, 0x1_0001, 28, 1, 0, 0x105, 0, 0], [0; 16]);
    assert!(is_texture_view(&texture));
    heap.queue_texture(2, true, false, frame);
    heap.queue_texture(3, true, false, frame);
    assert_eq!(slots(frame), [3, 2]);
    heap.tabled_in(3, true, frame);
    assert_eq!(slots(frame), [2]);
    // Made in place by the draw that read it: still out.
    heap.queue_texture(3, true, true, frame);
    assert_eq!(slots(frame), [2]);
    // Written again in the next frame: due once the grace frames have
    // passed without a draw that reads it.
    heap.queue_texture(3, true, false, frame + 1);
    assert_eq!(slots(frame + TABLED_GRACE), [2]);
    assert_eq!(slots(frame + 1 + TABLED_GRACE), [3, 2]);
    // The draw comes after all: out again.
    heap.tabled_in(3, true, frame + 1);
    assert_eq!(slots(u64::MAX), [2]);
    // A slot of a table no draw read stays queued; its next write waits.
    heap.tabled_in(2, false, frame + 1);
    assert_eq!(slots(frame + 1), [2]);
    heap.queue_texture(2, true, false, frame + 2);
    assert_eq!(slots(frame + 2), []);
    // Long after the last table, a write is due at once.
    heap.queue_texture(2, true, false, frame + 3 + TABLED_FRAMES);
    assert_eq!(slots(frame + 3 + TABLED_FRAMES), [2]);
    // Notes that change nothing (taken out of a queue that does not
    // hold the slot, made as the queue holds it) leave it as it is,
    // and its marks say what it holds.
    let marks = |heap: &HostHeap| (0..8).map(|i| heap.queued(i)).collect::<Vec<_>>();
    let held = |queued: &[u32]| (0..8).map(|i| queue_marks().then_some(queued.contains(&i))).collect::<Vec<_>>();
    assert_eq!(marks(&heap), held(&[2]));
    heap.queue_texture(5, false, false, frame + 4 + TABLED_FRAMES);
    heap.queue_texture(2, true, true, frame + 4 + TABLED_FRAMES);
    heap.tabled_in(6, true, frame + 4 + TABLED_FRAMES);
    assert_eq!(slots(u64::MAX), [2]);
    assert_eq!(marks(&heap), held(&[2]));
    heap.queue_texture(2, false, false, frame + 5 + TABLED_FRAMES);
    assert_eq!(slots(u64::MAX), []);
    assert_eq!(marks(&heap), held(&[]));
}

/// A slot written after its first table read of a frame waits for its
/// grace frames; a later read in that frame takes it out only with
/// `VICTORY_TABLED_REREAD=1` (`tabled_in_as`'s `reread`).
#[test]
fn a_slot_written_after_its_read_leaves_at_the_next_read_when_asked() {
    let Some(heap) = HostHeap::new(false, 8) else {
        return; // no host GPU
    };
    if !tabled_out() || !queue_marks() {
        return;
    }
    let frame = 200;
    let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
    heap.tabled_in_as(4, true, frame, true);
    heap.queue_texture(4, true, false, frame);
    assert_eq!(slots(frame + TABLED_GRACE - 1), []);
    assert_eq!(slots(frame + TABLED_GRACE), [4]);
    // Read again in that frame, as before: it stays.
    heap.tabled_in_as(4, true, frame, false);
    assert_eq!(slots(frame + TABLED_GRACE), [4]);
    // With the re-read: out, and counted.
    let before = TABLED_WRITES[2].load(std::sync::atomic::Ordering::Relaxed);
    heap.tabled_in_as(4, true, frame, true);
    assert_eq!(slots(u64::MAX), []);
    assert!(TABLED_WRITES[2].load(std::sync::atomic::Ordering::Relaxed) > before);
    assert!(!heap.texture_slot_queued(4));
    // A slot not queued: nothing to take out.
    heap.tabled_in_as(5, true, frame, true);
    heap.tabled_in_as(5, true, frame, true);
    assert_eq!(slots(u64::MAX), []);
}

/// The slots due come in their order with what the queue knew of each
/// (a slot uploaded whole and waiting for a look again), as asked slot
/// by slot.
#[test]
fn the_slots_due_come_with_what_is_known_of_them() {
    let mut q = TextureQueue::default();
    for i in 0..4u32 {
        q.written(30 + i, 1, 0, false);
    }
    let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
    let w31 = write(&q, 31);
    q.recheck(31, w31, 5, (0x2000, 4096), 9, 0, 2);
    let w32 = write(&q, 32);
    q.later(32, w32, 2, 4);
    let (order, known) = q.due_and_census(u64::MAX).0.ordered(100);
    assert_eq!(order, q.due(u64::MAX, 100));
    assert_eq!(known.len(), order.len());
    for (&(index, _), knew) in order.iter().zip(&known) {
        assert_eq!(*knew, q.checked(index));
    }
    assert_eq!(known.iter().filter(|k| k.is_some()).count(), 1);
    let (order, known) = q.due_and_census(u64::MAX).0.ordered(1);
    assert_eq!((order.len(), known.len()), (1, 1));
}

/// With the first-upload bands, the slots never uploaded come before the
/// looks again, and a cut at `max` leaves the looks out.
#[test]
fn first_uploads_come_before_looks_again() {
    let mut q = TextureQueue::default();
    for i in 0..6u32 {
        q.written(40 + i, 1, 0, false);
    }
    let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
    // 40 and 41: uploaded whole, due for a look again; 42: looked at,
    // memory not there; 43-45: never looked at.
    for i in [40, 41] {
        let w = write(&q, i);
        q.recheck(i, w, 5, (0x2000, 4096), 9, 0, 2);
    }
    let w42 = write(&q, 42);
    q.later(42, w42, 0, 1);
    let (order, known) = q.due_and_census(u64::MAX).0.ordered_by(100, true);
    assert_eq!(order.len(), 6);
    let at = |i: u32| order.iter().position(|d| d.0 == i).unwrap();
    for fresh in [43, 44, 45] {
        assert!(at(fresh) < at(42) && at(42) < at(40) && at(42) < at(41));
    }
    assert_eq!(known.iter().filter(|k| k.is_some()).count(), 2);
    assert!(known[..4].iter().all(|k| k.is_none()));
    // Cut short, no look again is left in.
    let (order, known) = q.due_and_census(u64::MAX).0.ordered_by(4, true);
    assert_eq!((order.len(), known.len()), (4, 4));
    assert!(known.iter().all(|k| k.is_none()));
    // Off: as before.
    let (old, _) = q.due_and_census(u64::MAX).0.ordered_by(100, false);
    assert_eq!(old, q.due(u64::MAX, 100));
}

/// What the pass tells of several slots under one take of the lock ends
/// as told slot by slot.
#[test]
fn slots_told_together_end_as_told_one_at_a_time() {
    let (Some(a), Some(b)) = (HostHeap::new(false, 8), HostHeap::new(false, 8)) else {
        return; // no host GPU
    };
    for heap in [&a, &b] {
        for i in 0..6 {
            heap.queue_texture(i, true, false, 10);
        }
    }
    let due = |heap: &HostHeap, at: u64| heap.texture_slots_due(at, 8).0;
    let handed = due(&a, u64::MAX);
    assert_eq!(handed, due(&b, u64::MAX));
    let w = |i: u32| handed.iter().find(|d| d.0 == i).unwrap().1;
    let what = [
        (0, Told::Done(None)),
        (1, Told::Done(Some((12, 4096)))),
        (2, Told::Recheck(14, (0x1000, 64), 7, 0, 10)),
        (3, Told::Later(10, 4)),
        (4, Told::Held(30)),
        // A write the queue does not hold any more: dropped.
        (5, Told::Done(None)),
    ];
    let mut told: Vec<_> = what.iter().map(|&(i, t)| (i, if i == 5 { 0 } else { w(i) }, 10, t)).collect();
    a.texture_slots_told(&mut told);
    assert!(told.is_empty());
    b.texture_slot_done(0, w(0), None);
    b.texture_slot_done(1, w(1), Some((12, 4096)));
    b.texture_slot_recheck(2, w(2), 14, (0x1000, 64), 7, 0, 10);
    b.texture_slot_later(3, w(3), 10, 4);
    b.texture_slot_held(4, w(4), 30);
    b.texture_slot_done(5, 0, None);
    for at in [10, 11, 12, 14, 30, u64::MAX] {
        assert_eq!(due(&a, at), due(&b, at), "due at {at}");
    }
    for i in 0..6 {
        assert_eq!(a.texture_slot_checked(i), b.texture_slot_checked(i));
        assert_eq!(a.texture_slot_mapped(i), b.texture_slot_mapped(i));
        assert_eq!(a.texture_slot_write(i).map(|w| w != 0), b.texture_slot_write(i).map(|w| w != 0));
    }
}

/// The queue's marks say which slots it holds, by the write of each
/// entry: set by writes and memory made due, kept by looks, uploads in
/// part and makes of a slot it holds, cleared when the slot leaves.
#[test]
fn the_texture_queue_marks_what_it_holds() {
    let marks = std::sync::Arc::new(QueueMarks::new(32));
    let mut q = TextureQueue { marks: marks.clone(), ..TextureQueue::default() };
    let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
    q.written(1, 1, 0, false);
    q.written(2, 1, 0, false);
    let w1 = write(&q, 1);
    assert_eq!(marks.get(1), Some(w1));
    // Made as it is held: the entry and its mark stay.
    q.written(1, 2, 0, true);
    assert_eq!(marks.get(1), Some(w1));
    q.done(1, w1);
    assert_eq!(marks.get(1), Some(0));
    // Written again; a done of the old write changes nothing.
    q.written(1, 3, 0, false);
    let w1b = write(&q, 1);
    q.done(1, w1);
    assert_eq!(marks.get(1), Some(w1b));
    // Made due by memory: the new write is marked.
    q.changed(1, 4, 5);
    assert_eq!(marks.get(1), Some(write(&q, 1)));
    assert_ne!(marks.get(1), Some(w1b));
    // Looks, uploads in part and looks again keep entry and mark.
    let w2 = write(&q, 2);
    q.later(2, w2, 4, 4);
    q.partly(2, w2, 6, 4096);
    q.recheck(2, w2, 8, (0x1000, 4096), 7, 0, 6);
    q.hold(2, w2, 9);
    assert_eq!(marks.get(2), Some(w2));
    q.remove(2);
    assert_eq!(marks.get(2), Some(0));
    assert!(q.take_out(1));
    assert!(!q.take_out(1));
    assert_eq!(marks.get(1), Some(0));
    // Past the marks: not known.
    assert_eq!(marks.get(32), None);
    // A queue made without marks works as one with them.
    let mut plain = TextureQueue::default();
    plain.written(40, 1, 0, false);
    assert!(plain.take_out(40));
}

#[test]
fn the_free_slot_look_walks_the_ring_in_windows() {
    assert_eq!(ring_window(0, 10, 25), (0, 10, 10));
    assert_eq!(ring_window(10, 10, 25), (10, 20, 20));
    assert_eq!(ring_window(20, 10, 25), (20, 25, 0));
    // A cursor past a ring that shrank starts over.
    assert_eq!(ring_window(40, 10, 25), (0, 10, 10));
    assert_eq!(ring_window(0, u32::MAX, 25), (0, 25, 0));
}

#[test]
fn a_free_slot_is_let_go_only_at_its_second_sighting_of_the_same_texture() {
    let mut seen = std::collections::HashMap::new();
    assert!(!seen_twice(&mut seen, 7, 0xa0));
    // Another texture there since: first sighting again.
    assert!(!seen_twice(&mut seen, 7, 0xb0));
    assert!(seen_twice(&mut seen, 7, 0xb0));
    // Let go: the next sighting of the slot starts over.
    assert!(!seen_twice(&mut seen, 7, 0xb0));
    // Slots do not share sightings.
    assert!(!seen_twice(&mut seen, 8, 0xb0));
}

/// The same slots asked of both layouts of [`Taken`] give the same
/// answers, whatever the cursor, lengths and word boundaries.
#[test]
fn taken_bits_match_taken_bytes() {
    for len in [1usize, 63, 64, 65, 130, 200] {
        let (mut bytes, mut bits) = (Taken::new(len, false), Taken::new(len, true));
        // (A small generator: fixed, no randomness in tests.)
        let mut x = 0x2545_f491u32;
        let mut cursor = 0usize;
        let mut held: Vec<(usize, usize)> = Vec::new();
        for step in 0..400 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = 1 + (x >> 16) as usize % 70;
            if step % 3 != 2 {
                let (a, b) = (bytes.find_run(cursor, n), bits.find_run(cursor, n));
                assert_eq!(a, b, "len {len} cursor {cursor} n {n}");
                if let Some(first) = a {
                    assert!(first + n <= len);
                    bytes.set_range(first, n);
                    bits.set_range(first, n);
                    held.push((first, n));
                    cursor = (first + n) % len;
                }
            } else if !held.is_empty() {
                let (first, n) = held.remove((x >> 8) as usize % held.len());
                assert_eq!(bytes.clear_range(first, first + n), bits.clear_range(first, first + n));
            }
            assert_eq!(bytes.taken_count(), bits.taken_count());
        }
    }
}

#[test]
fn dynamic_bits_handle_word_boundaries() {
    let mut bits = Taken::new(200, true);
    bits.set_range(0, 63);
    // A run across the first word's end.
    assert_eq!(bits.find_run(0, 3), Some(63));
    bits.set_range(63, 3);
    // 66..198 taken: two free slots left at the end, and the start taken.
    bits.set_range(66, 132);
    assert_eq!(bits.find_run(66, 3), None);
    assert_eq!(bits.find_run(66, 2), Some(198));
    // Slots 60..68 given back across the boundary: eight were taken.
    assert_eq!(bits.clear_range(60, 68), 8);
    assert_eq!(bits.find_run(190, 8), Some(60));
    // Given back again: nothing was taken.
    assert_eq!(bits.clear_range(60, 68), 0);
    // A range that does not fit is refused, as a vector's slice would.
    assert_eq!(bits.clear_range(190, 201), 0);
    assert_eq!(bits.get(60), Some(false));
    assert_eq!(bits.get(70), Some(true));
    assert_eq!(bits.get(200), None);
}

#[test]
fn copy_runs_split_at_gaps() {
    let e = |slots: &[u32]| slots.iter().map(|&s| (s, ())).collect::<Vec<_>>();
    let entries = e(&[5, 6, 7, 9, 10, 20]);
    assert_eq!(run_end(&entries, 0), 3);
    assert_eq!(run_end(&entries, 3), 5);
    assert_eq!(run_end(&entries, 5), 6);
    // Out of order entries are runs of one each.
    let entries = e(&[7, 6]);
    assert_eq!(run_end(&entries, 0), 1);
}

#[test]
fn dynamic_slots_are_held_until_released() {
    let Some(heap) = HostHeap::new(false, 4) else {
        return; // no host GPU
    };
    let a = heap.dynamic(heap.dynamic - 100).unwrap();
    let b = heap.dynamic(60).unwrap();
    assert_eq!((a, b), (4, 4 + heap.dynamic - 100));
    // 40 left at the end: 50 do not fit until something is given back.
    assert_eq!(heap.dynamic(50), None);
    heap.release(heap.id(), a, 50);
    assert_eq!(heap.dynamic(50), Some(4));
    assert_eq!(heap.dynamic(40), Some(4 + heap.dynamic - 40));
}

#[test]
fn dynamic_slots_are_given_back_only_to_the_heap_that_took_them() {
    let (Some(a), Some(b)) = (HostHeap::new(false, 4), HostHeap::new(false, 4)) else {
        return; // no host GPU
    };
    assert_ne!(a.id(), b.id());
    let first = a.dynamic(2).unwrap();
    let after_alloc = a.free.load(std::sync::atomic::Ordering::Relaxed);
    a.release(b.id(), first, 2);
    assert_eq!(
        a.free.load(std::sync::atomic::Ordering::Relaxed),
        after_alloc,
        "releasing with another heap's identity must not free slots"
    );
    a.release(a.id(), first, 2);
    assert_eq!(a.free.load(std::sync::atomic::Ordering::Relaxed), after_alloc + 2);
}

#[test]
fn dynamic_search_can_find_a_run_across_the_cursor() {
    let Some(heap) = HostHeap::new(false, 4) else {
        eprintln!("no host descriptor heap; skipped");
        return;
    };
    let first = heap.dynamic(1).unwrap();
    let left = heap.dynamic(2).unwrap();
    let right = heap.dynamic(2).unwrap();
    let rest = heap.dynamic(heap.dynamic - 5).unwrap();
    assert_eq!((first, left, right, rest), (4, 5, 7, 9));

    // Reallocating the left half puts the cursor back in the middle.
    heap.release(heap.id(), left, 2);
    assert_eq!(heap.dynamic(2), Some(left));
    heap.release(heap.id(), left, 2);
    heap.release(heap.id(), right, 2);
    assert_eq!(heap.dynamic(4), Some(left));
    assert_eq!(heap.dynamic(1), None);

    // A free slot at each physical end does not form a two-slot range.
    heap.release(heap.id(), first, 1);
    let last = first + heap.dynamic - 1;
    heap.release(heap.id(), last, 1);
    assert_eq!(heap.dynamic(2), None);
}

#[test]
fn dynamic_slots_populate_and_clear_stride_table() {
    use victory_shader::emit::{VIEW_INTEGER, VIEW_NOT_CONSTANT, VIEW_SIGNED};
    let Some(heap) = HostHeap::new(false, 4) else {
        return; // no host GPU
    };
    let Some((_, _, data)) = heap.strides else {
        panic!("view heap should allocate strides table");
    };
    let read_stride = |slot: u32| -> u32 {
        // SAFETY: inside `SLOT_STRIDES_COUNT` mapping of `heap.strides`.
        unsafe { *(data as *const u32).add(slot as usize) }
    };
    let memory = vec![0u64; 1 << 11];
    let addr = (memory.as_ptr() as u64).next_multiple_of(4096);
    let placed_typed = |uav: bool, dxgi_fmt: u32, elems: u32| {
        let resource: [u32; 14] = [1, 0, 0, 0, 4096, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
        let mut desc = [0u32; 16];
        // [format, dim=1 (buffer), mapping/pad, ..., num_elements @6, stride @7, flags @8]
        let words = if uav {
            [dxgi_fmt, 1, 0, 0, elems, 0, 0, 0, 0, 0]
        } else {
            [dxgi_fmt, 1, 5768, 0, 0, 0, elems, 0, 0, 0]
        };
        desc[..10].copy_from_slice(&words);
        (desc[10], desc[11]) = (addr as u32, (addr >> 32) as u32);
        View::Placed(uav, resource, desc)
    };

    let s0 = heap.dynamic(4).unwrap();
    // R16G16B16A16_UINT (12): 8 bytes + VIEW_INTEGER
    let u16x4 = placed_typed(true, 12, 64);
    heap.make_at(s0, &u16x4);
    assert_eq!(read_stride(s0), 8 | VIEW_INTEGER);

    // R16_SINT (59): 2 bytes + VIEW_INTEGER | VIEW_SIGNED
    let s16 = placed_typed(false, 59, 64);
    heap.make_at(s0 + 1, &s16);
    assert_eq!(read_stride(s0 + 1), 2 | VIEW_INTEGER | VIEW_SIGNED);

    // R16G16B16A16_FLOAT (10): 8 bytes, no integer bits
    let f16x4 = placed_typed(true, 10, 64);
    heap.make_at(s0 + 2, &f16x4);
    assert_eq!(read_stride(s0 + 2), 8);

    // Clearing / nulling / raw views overwrite stale bits cleanly.
    heap.make_null(s0);
    assert_eq!(read_stride(s0), VIEW_NOT_CONSTANT);
    heap.null_raw_at(s0 + 1);
    assert_eq!(read_stride(s0 + 1), VIEW_NOT_CONSTANT);
    heap.null_raw_uav_at(s0 + 2);
    assert_eq!(read_stride(s0 + 2), VIEW_NOT_CONSTANT);
    // a constant buffer view alone leaves 0: shaders read it as constants
    heap.make_at(s0 + 2, &View::Constant(addr, 256));
    assert_eq!(read_stride(s0 + 2), 0);

    // `make_listed` (both cold creation and cached copy hit) must populate strides.
    let mut slot_mem = [0u32; 8];
    crate::descriptor::record(slot_mem.as_mut_ptr() as u64, u16x4);
    let rec = [slot_mem[0], slot_mem[1], slot_mem[2]];
    assert!(heap.make_listed(0x1234, rec, s0).is_some());
    assert_eq!(read_stride(s0), 8 | VIEW_INTEGER);
    heap.make_null(s0 + 3);
    assert_eq!(read_stride(s0 + 3), VIEW_NOT_CONSTANT);
    assert!(heap.make_listed(0x1234, rec, s0 + 3).is_some());
    assert_eq!(read_stride(s0 + 3), 8 | VIEW_INTEGER);
}
