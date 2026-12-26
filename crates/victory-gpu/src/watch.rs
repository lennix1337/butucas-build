//! Which title memory the title wrote since a host copy took it (decision
//! 0007, "Copies of title memory"). The runtime reserves title GPU memory
//! with write watching (`victory-hle` xmem), so the kernel keeps a dirty bit
//! per 4 KiB page; asking for a range's written pages also clears them. Host
//! copies of the same memory can overlap (nested buffers, textures in
//! buffers), so what one asks is kept here for the others: a journal of
//! each page's last write, numbered by the asking.
//!
//! Physical-page views (xmem's sections) cannot be write-watched. There a
//! copy leaves each 64 KiB block it took read-only, and our vectored handler
//! takes the first write to it: it notes the block as written and gives the
//! write access back. The runtime tells us when it maps or unmaps views
//! ([`title_memory_remapped`]), which resets their protection. Blocks found
//! wholly uncommitted are skipped while they remain so; one query can
//! confirm a whole region, including ordinary reservations between views.
//!
//! The title shows one physical page at several addresses, and writes it
//! through one while the card reads it at another. So a block is clean, and
//! known by its bit, only while every view of its page is read-only
//! ([`cover`]): a write through any of them faults, opens them all and takes
//! clean and bit from all of them ([`open`]). A view mapped anew of a page
//! that is guarded elsewhere has the others looked at again
//! ([`views_mapped`]). What we write ourselves is told at one address and
//! counts at all ([`writing`], [`landed_beside`], [`wrote`]). Not so for a
//! page shown in more than [`MANY_VIEWS`] places (what the title shows where
//! it has nothing). `VICTORY_VIEW_GUARD=0`: each address for itself, as
//! before.

mod bits;
mod notes;
mod writers;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Bound, RangeBounds};
use std::sync::{Condvar, Mutex, RwLock};

pub(crate) use bits::port_guard_line;
use bits::{Bits, Claims, PORT6, in_word};
pub(crate) use notes::{asked_now, noted_since, port_journal_counts};
pub(crate) use writers::{last_told, tell_line};
#[cfg(test)]
use notes::{SHARD_SHIFT, SHARDS, Shard, pieces};
use notes::{ASKED, Ahead, Notes, PORT7, PageHash, next_asking, shards_of, shards_of_pages};
mod journal;
pub(crate) mod names;
mod asking;
mod standing;
mod noted_writes;
mod block_state;
mod ring_soft;
mod holes;
mod guard_book;
mod landed;
mod protecting;
mod writing;
mod mapping;
mod install_hook;
pub(crate) use self::journal::*;
pub(crate) use self::asking::*;
pub(crate) use self::standing::*;
pub(crate) use self::noted_writes::*;
pub(crate) use self::block_state::*;
pub(crate) use self::ring_soft::*;
pub(crate) use self::holes::*;
pub use self::holes::title_memory_allocated;
pub(crate) use self::guard_book::*;
pub(crate) use self::landed::*;
pub(crate) use self::protecting::*;
pub(crate) use self::writing::*;
pub use self::writing::{kernel_writing, title_memory_splitting, title_memory_written, writing};
pub(crate) use self::mapping::*;
pub use self::mapping::{SoftViews, forget_readable, free_span, map_stats, soft_view_guards, title_memory_freed, title_memory_made_real, title_memory_reading, title_memory_reading_now, title_memory_remapped, title_memory_remapped_batch, title_memory_remapping, title_memory_unmapping, title_memory_unmapping_batch, use_lazy_views, use_soft_views};
pub(crate) use self::install_hook::*;

/// The unit tracked and copied: 64 KiB, the console's page (the kernel's
/// 4 KiB pages fold into it). Finer units made the checks of the world's
/// big buffers cost more than the copies they saved.
pub(crate) const PAGE: usize = 64 << 10;
/// The kernel's page, the unit of its answers.
const KERNEL_PAGE: usize = 4096;

/// The parts of a page.
const PARTS: usize = PAGE / KERNEL_PAGE;
/// All of them.
const WHOLE: u16 = u16::MAX;

/// A runtime that keeps views in its books alone, for tests
/// ([`use_soft_views`]; one set of hooks for the whole test process).
#[cfg(test)]
pub(crate) mod test_books;

#[cfg(test)]
mod parts_tests;

/// What a write into a guarded block costs, a measurement.
#[cfg(test)]
mod fault_bench;

/// The title's ring of descriptor tables written by several threads while its lists are submitted: nothing missed,
/// and what the writing costs.
#[cfg(test)]
mod table_ring_tests;

/// Serializes tests across modules that drive the process-wide
/// `ask_once`/`ask_ahead` submission state.
#[cfg(test)]
pub(crate) fn ask_once_test_lock() -> std::sync::MutexGuard<'static, ()> {
    tests::ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod mapping_tests;

#[cfg(test)]
mod many_askers_tests;

/// Renderer port #7 ([`port_journal`]): the journal's notes in parts.
#[cfg(test)]
mod port7_tests;

/// The write-behind pump's events and verdicts ([`crate::dirty`]) against real
/// faults: a store that comes between the guard's protection and the copy, a
/// block that rests, a mapping that changes, the other sources of an event.
#[cfg(test)]
mod dirty_tests;

/// [`union_on`]: the one pass over the union of a submission's ranges.
#[cfg(test)]
mod union_tests;
