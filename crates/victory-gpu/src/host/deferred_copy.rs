//! The title-memory copy's deferred bookkeeping, shared by the joined and
//! ordinary paths. Kept in a separate module to respect the source-size policy.

use super::*;

impl Deferred {
    /// Joining changes only the number of steps, never the write's
    /// invalidations or their order. The second range must invalidate
    /// refreshes and in-place readers just as if it were a separate copy.
    pub(super) fn record_copy(&mut self, dst: usize, src: usize, len: usize, join: bool) -> bool {
        if self.copies.len() > self.copies.merge_floor
            && let Some(Step::Copy(d, s, n)) = self.copies.last_mut()
            && continues((*d, *s, *n), (dst, src, len))
        {
            COPIES_JOINED[1].fetch_add(1, Ordering::Relaxed);
            if join {
                *n += len;
                self.unforward(dst, dst + len);
                self.title_written(dst, dst + len);
                return true;
            }
        }
        self.copies.push(Step::Copy(dst, src, len));
        self.unforward(dst, dst + len);
        self.title_written(dst, dst + len);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::{Deferred, Step};

    #[test]
    fn a_joined_copy_invalidates_everything_the_second_plain_copy_would() {
        // Exercise the production Deferred::record_copy path directly.
        let make = |join| {
            let mut deferred = Deferred::default();
            assert!(!deferred.record_copy(0x1000, 0x4000, 16, join));
            deferred.refreshed.insert((1, 0x1010, 16));
            deferred.gpu_written.insert((2, 0x1010, 16));
            deferred.filled.insert((0x1010, 16), 1);
            deferred.inplace.push((0x1010, 0x1020));
            assert_eq!(deferred.record_copy(0x1010, 0x4010, 16, join), join);
            deferred
        };
        let joined = make(true);
        let separate = make(false);
        assert_eq!(joined.copies.len(), 1);
        assert!(matches!(&joined.copies[0], Step::Copy(0x1000, 0x4000, 32)));
        assert_eq!(separate.copies.len(), 2);
        assert_eq!(joined.written, separate.written);
        assert_eq!(joined.written, [(0x1000, 0x1010), (0x1010, 0x1020)]);
        for deferred in [&joined, &separate] {
            assert!(deferred.inplace_hazard, "a joined copy must flag an in-place reader");
            assert!(deferred.refreshed.is_empty(), "the next read must refresh again");
            assert!(deferred.gpu_written.is_empty(), "shader writes must be declared again");
            assert!(deferred.filled.is_empty(), "an upload scratch fill must not be reused");
        }
    }
}
