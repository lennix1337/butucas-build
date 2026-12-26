//! Exact CPU-side conflict resolution after the existing title/card snapshots.
//! No title reads, new transfers, or change to the snapshot/merge ordering.

/// The original per-dword operation, including the untouched byte tail.
pub(super) fn scalar(seen: &[u8], held: &[u8], patched: &mut [u8]) -> u64 {
    assert_eq!(seen.len(), patched.len());
    assert_eq!(held.len(), patched.len());
    let mut kept = 0;
    for i in (0..patched.len() / 4).map(|i| i * 4..i * 4 + 4) {
        if seen[i.clone()] != held[i.clone()]
            && patched[i.clone()] != held[i.clone()]
            && patched[i.clone()] != seen[i.clone()]
        {
            patched[i.clone()].copy_from_slice(&held[i]);
            kept += 1;
        }
    }
    kept
}

/// Eight dwords per iteration. A lane keeps the older held value iff all
/// three snapshots disagree in that lane. Byte tails are unchanged.
///
/// # Safety
/// The CPU supports AVX2.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn vector(seen: &[u8], held: &[u8], patched: &mut [u8]) -> u64 {
    use std::arch::x86_64::*;
    assert_eq!(seen.len(), patched.len());
    assert_eq!(held.len(), patched.len());
    let end = patched.len() / 32 * 32;
    let mut kept = 0;
    for i in (0..end).step_by(32) {
        // SAFETY: full unaligned 32-byte blocks in all three slices.
        let (s, h, c) = unsafe {
            (
                _mm256_loadu_si256(seen.as_ptr().add(i).cast()),
                _mm256_loadu_si256(held.as_ptr().add(i).cast()),
                _mm256_loadu_si256(patched.as_ptr().add(i).cast()),
            )
        };
        let equal = _mm256_or_si256(
            _mm256_or_si256(_mm256_cmpeq_epi32(s, h), _mm256_cmpeq_epi32(c, h)),
            _mm256_cmpeq_epi32(c, s),
        );
        let equal_bits = _mm256_movemask_ps(_mm256_castsi256_ps(equal)) as u32;
        if equal_bits != 0xff {
            let result = _mm256_blendv_epi8(h, c, equal);
            // SAFETY: exclusive patched slice, complete block.
            unsafe { _mm256_storeu_si256(patched.as_mut_ptr().add(i).cast(), result) };
            kept += 8 - equal_bits.count_ones() as u64;
        }
    }
    kept + scalar(&seen[end..], &held[end..], &mut patched[end..])
}

/// Fused copy and conflict resolution for an immutable completed fetch.
/// Unlike `vector`, the source must remain unchanged throughout the call;
/// it is not a live GPU mapping which may be overwritten by another flight.
///
/// # Safety
/// The CPU supports AVX2.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn vector_from(seen: &[u8], held: &[u8], card: &[u8], patched: &mut [u8]) -> u64 {
    use std::arch::x86_64::*;
    assert_eq!(seen.len(), card.len());
    assert_eq!(held.len(), card.len());
    assert_eq!(patched.len(), card.len());
    let end = card.len() / 32 * 32;
    let mut kept = 0;
    for i in (0..end).step_by(32) {
        // SAFETY: complete unaligned blocks of three stable snapshots.
        let (s, h, c) = unsafe {
            (
                _mm256_loadu_si256(seen.as_ptr().add(i).cast()),
                _mm256_loadu_si256(held.as_ptr().add(i).cast()),
                _mm256_loadu_si256(card.as_ptr().add(i).cast()),
            )
        };
        let equal = _mm256_or_si256(
            _mm256_or_si256(_mm256_cmpeq_epi32(s, h), _mm256_cmpeq_epi32(c, h)),
            _mm256_cmpeq_epi32(c, s),
        );
        let result = _mm256_blendv_epi8(h, c, equal);
        // SAFETY: a complete exclusive output block.
        unsafe { _mm256_storeu_si256(patched.as_mut_ptr().add(i).cast(), result) };
        kept += 8 - (_mm256_movemask_ps(_mm256_castsi256_ps(equal)) as u32).count_ones() as u64;
    }
    patched[end..].copy_from_slice(&card[end..]);
    kept + scalar(&seen[end..], &held[end..], &mut patched[end..])
}

/// For immutable readback only: leave the output untouched unless a
/// dword really needs the held value. On the first conflict materialize
/// the original card bytes once; subsequently store only conflict blocks.
/// A zero count lets the merge borrow the original card bytes directly.
///
/// # Safety
/// The CPU supports AVX2; the caller holds all three input snapshots.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn vector_sparse(seen: &[u8], held: &[u8], card: &[u8], patched: &mut [u8]) -> u64 {
    use std::arch::x86_64::*;
    assert_eq!(seen.len(), card.len());
    assert_eq!(held.len(), card.len());
    assert_eq!(patched.len(), card.len());
    let len = card.len();
    let end128 = len / 128 * 128;
    let end = len / 32 * 32;
    let mut kept = 0u64;
    let mut i = 0usize;
    while i < end128 {
        // SAFETY: four complete 32-byte blocks in all three stable input slices.
        let (s0, h0, c0, s1, h1, c1, s2, h2, c2, s3, h3, c3) = unsafe {
            (
                _mm256_loadu_si256(seen.as_ptr().add(i).cast()),
                _mm256_loadu_si256(held.as_ptr().add(i).cast()),
                _mm256_loadu_si256(card.as_ptr().add(i).cast()),
                _mm256_loadu_si256(seen.as_ptr().add(i + 32).cast()),
                _mm256_loadu_si256(held.as_ptr().add(i + 32).cast()),
                _mm256_loadu_si256(card.as_ptr().add(i + 32).cast()),
                _mm256_loadu_si256(seen.as_ptr().add(i + 64).cast()),
                _mm256_loadu_si256(held.as_ptr().add(i + 64).cast()),
                _mm256_loadu_si256(card.as_ptr().add(i + 64).cast()),
                _mm256_loadu_si256(seen.as_ptr().add(i + 96).cast()),
                _mm256_loadu_si256(held.as_ptr().add(i + 96).cast()),
                _mm256_loadu_si256(card.as_ptr().add(i + 96).cast()),
            )
        };
        let eq0 = _mm256_or_si256(
            _mm256_or_si256(_mm256_cmpeq_epi32(s0, h0), _mm256_cmpeq_epi32(c0, h0)),
            _mm256_cmpeq_epi32(c0, s0),
        );
        let eq1 = _mm256_or_si256(
            _mm256_or_si256(_mm256_cmpeq_epi32(s1, h1), _mm256_cmpeq_epi32(c1, h1)),
            _mm256_cmpeq_epi32(c1, s1),
        );
        let eq2 = _mm256_or_si256(
            _mm256_or_si256(_mm256_cmpeq_epi32(s2, h2), _mm256_cmpeq_epi32(c2, h2)),
            _mm256_cmpeq_epi32(c2, s2),
        );
        let eq3 = _mm256_or_si256(
            _mm256_or_si256(_mm256_cmpeq_epi32(s3, h3), _mm256_cmpeq_epi32(c3, h3)),
            _mm256_cmpeq_epi32(c3, s3),
        );
        let all_eq = _mm256_and_si256(_mm256_and_si256(eq0, eq1), _mm256_and_si256(eq2, eq3));
        if _mm256_movemask_ps(_mm256_castsi256_ps(all_eq)) != 0xff {
            let blocks = [(0, h0, c0, eq0), (32, h1, c1, eq1), (64, h2, c2, eq2), (96, h3, c3, eq3)];
            for (off, h, c, eq) in blocks {
                let bits = _mm256_movemask_ps(_mm256_castsi256_ps(eq)) as u32;
                if bits != 0xff {
                    if kept == 0 {
                        patched.copy_from_slice(card);
                    }
                    // SAFETY: complete block of the exclusive output.
                    unsafe {
                        _mm256_storeu_si256(patched.as_mut_ptr().add(i + off).cast(), _mm256_blendv_epi8(h, c, eq));
                    }
                    kept += 8 - bits.count_ones() as u64;
                }
            }
        }
        i += 128;
    }
    while i < end {
        // SAFETY: complete blocks of stable input slices.
        let (s, h, c) = unsafe {
            (
                _mm256_loadu_si256(seen.as_ptr().add(i).cast()),
                _mm256_loadu_si256(held.as_ptr().add(i).cast()),
                _mm256_loadu_si256(card.as_ptr().add(i).cast()),
            )
        };
        let equal = _mm256_or_si256(
            _mm256_or_si256(_mm256_cmpeq_epi32(s, h), _mm256_cmpeq_epi32(c, h)),
            _mm256_cmpeq_epi32(c, s),
        );
        let bits = _mm256_movemask_ps(_mm256_castsi256_ps(equal)) as u32;
        if bits != 0xff {
            if kept == 0 {
                patched.copy_from_slice(card);
            }
            // SAFETY: complete block of the exclusive output.
            unsafe { _mm256_storeu_si256(patched.as_mut_ptr().add(i).cast(), _mm256_blendv_epi8(h, c, equal)) };
            kept += 8 - bits.count_ones() as u64;
        }
        i += 32;
    }
    for i in (end..end + (len - end) / 4 * 4).step_by(4) {
        let r = i..i + 4;
        if seen[r.clone()] != held[r.clone()] && card[r.clone()] != held[r.clone()] && card[r.clone()] != seen[r.clone()] {
            if kept == 0 {
                patched.copy_from_slice(card);
            }
            patched[r.clone()].copy_from_slice(&held[r]);
            kept += 1;
        }
    }
    kept
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;

    #[test]
    fn vector_matches_scalar_for_all_lengths_and_lane_relations() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let mut rng = 0x12834497ca54321u64;
        for len in 0..=4096 {
            let offset = len % 32;
            let mut seen = vec![0; offset + len + 32];
            let mut held = seen.clone();
            let mut card = seen.clone();
            for i in (offset..offset + len).step_by(4) {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let relation = rng % 5;
                for j in i..(i + 4).min(offset + len) {
                    let a = (rng >> ((j - i) * 8)) as u8;
                    seen[j] = a;
                    held[j] = if relation == 0 || relation == 1 {
                        a
                    } else {
                        a ^ 0x40
                    };
                    card[j] = match relation {
                        0 | 2 => a,
                        3 => held[j],
                        _ => a ^ 0x80,
                    };
                }
            }
            let range = offset..offset + len;
            let mut expected = card.clone();
            let want = scalar(
                &seen[range.clone()],
                &held[range.clone()],
                &mut expected[range.clone()],
            );
            let mut fused = vec![0x7a; card.len()];
            // SAFETY: feature detected and the original card slice is immutable.
            let fused_count = unsafe { vector_from(&seen[range.clone()], &held[range.clone()], &card[range.clone()], &mut fused[range.clone()]) };
            assert_eq!(fused_count, want);
            assert_eq!(fused[range.clone()], expected[range.clone()]);
            let mut sparse = vec![0x7a; card.len()];
            let sparse_count = unsafe { vector_sparse(&seen[range.clone()], &held[range.clone()], &card[range.clone()], &mut sparse[range.clone()]) };
            assert_eq!(sparse_count, want);
            if want == 0 {
                assert!(sparse.iter().all(|&b| b == 0x7a));
                assert_eq!(card[range.clone()], expected[range.clone()]);
            } else {
                assert_eq!(sparse[range.clone()], expected[range.clone()]);
                assert!(sparse[..offset].iter().chain(&sparse[offset + len..]).all(|&b| b == 0x7a));
            }
            // A no-conflict full slice, even when the card differs from held:
            // seen == held means the original card is already the answer.
            sparse.fill(0x7a);
            let count = unsafe { vector_sparse(&held[range.clone()], &held[range.clone()], &card[range.clone()], &mut sparse[range.clone()]) };
            assert_eq!(count, 0);
            assert!(sparse.iter().all(|&b| b == 0x7a));
            assert!(fused[..offset].iter().chain(&fused[offset + len..]).all(|&b| b == 0x7a));
            // SAFETY: detected AVX2, all slices exact and disjoint.
            let got =
                unsafe { vector(&seen[range.clone()], &held[range.clone()], &mut card[range]) };
            assert_eq!(got, want, "length {len}, offset {offset}");
            assert_eq!(card, expected, "length {len}, offset {offset}");
        }
    }
}
