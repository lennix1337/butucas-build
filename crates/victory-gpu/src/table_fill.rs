//! The census of `VICTORY_TABLE_FILL=1` (off by default): each table a draw makes afresh,
//! as the title's filler described it (`victory_core::table_fill`) against what the layer's own
//! path reads of it. It changes no table and no picture; it says whether a table can be made
//! from the title's description, and how much of the table pass such a path could skip.
//!
//! The layout record, as the title's two fillers read it (decompiler): the counts of three
//! runs of entries at bytes 11 (shader resource views), 13 (unordered views) and 15 (constant
//! buffer views), the entries from byte 24 on, one `u32` each in that order, with the slot of
//! the table in bits 16..26.
//!
//! Counted on the list threads; the counters are shared atomics, a cost taken only with the
//! switch on.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use victory_shader::ResourceType;

/// Slots a layout can name.
const SLOTS: usize = 1024;

const LOOKED: usize = 0;
const NOTED: usize = 1;
const SEEN_BEFORE: usize = 2;
const CONSTANT_FREE: usize = 3;
const SRVS: usize = 4;
const UAVS: usize = 5;
const CBVS: usize = 6;
const READS: usize = 7;
const UNDESCRIBED: usize = 8;
const OTHER_KIND: usize = 9;
const COUNTS: usize = 10;

static TOTAL: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

fn add(n: usize, by: u64) {
    TOTAL[n].fetch_add(by, Relaxed);
}

/// What a layout says of each slot: the run that names it.
struct Described {
    named: [[u64; SLOTS / 64]; 3],
    counts: [u32; 3],
}

impl Described {
    /// # Safety
    /// `layout` is a layout record one of the title's fillers was just given.
    unsafe fn read(layout: u64) -> Self {
        let mut d = Described { named: [[0; SLOTS / 64]; 3], counts: [0; 3] };
        let mut word = layout + 24;
        for (run, at) in [11, 13, 15].into_iter().enumerate() {
            // SAFETY: the record's counts, title data the filler read.
            d.counts[run] = u32::from(unsafe { ((layout + at) as *const u8).read() });
            for _ in 0..d.counts[run] {
                // SAFETY: as above, the record's entries.
                let slot = (unsafe { (word as *const u32).read_unaligned() } >> 16) as usize % SLOTS;
                d.named[run][slot / 64] |= 1 << (slot % 64);
                word += 4;
            }
        }
        d
    }

    fn has(&self, run: usize, slot: u32) -> bool {
        self.named[run].get(slot as usize / 64).is_some_and(|w| w >> (slot % 64) & 1 != 0)
    }
}

/// One table about to be made: `reads` are the slots the layer's path reads for this draw,
/// with the kind the program declares where it names one; `again` says the list already made
/// a table of these words.
pub(crate) fn census(table: u64, reads: impl Iterator<Item = (u32, Option<ResourceType>)>, again: bool) {
    add(LOOKED, 1);
    add(SEEN_BEFORE, u64::from(again));
    let Some(layout) = victory_core::table_fill::layout(table) else { return };
    add(NOTED, 1);
    // SAFETY: the record of a fill of this table; layouts are the title's lasting data.
    let d = unsafe { Described::read(layout) };
    add(CONSTANT_FREE, u64::from(d.counts[2] == 0));
    add(SRVS, u64::from(d.counts[0]));
    add(UAVS, u64::from(d.counts[1]));
    add(CBVS, u64::from(d.counts[2]));
    let (mut all, mut undescribed, mut other) = (0, 0, 0);
    for (slot, kind) in reads {
        all += 1;
        if !(0..3).any(|run| d.has(run, slot)) {
            undescribed += 1;
            continue;
        }
        let run = kind.and_then(|k| match k {
            ResourceType::Srv => Some(0),
            ResourceType::Uav => Some(1),
            ResourceType::Cbv => Some(2),
            _ => None,
        });
        other += u64::from(run.is_some_and(|run| !d.has(run, slot)));
    }
    add(READS, all);
    add(UNDESCRIBED, undescribed);
    add(OTHER_KIND, other);
}

/// The stats line, only with the switch on.
pub(crate) fn log(frames: f64) {
    if !victory_core::table_fill::on() {
        return;
    }
    let v: [f64; COUNTS] = std::array::from_fn(|i| TOTAL[i].swap(0, Relaxed) as f64 / frames.max(1.0));
    tracing::info!(
        target: "victory_gpu::frames",
        "table fill census per frame: {:.0} tables made or found afresh, {:.0} of them described by the title's fill, \
         {:.0} already made in their list; described: {:.0} without a constant buffer; entries {:.0} SRV, {:.0} UAV, \
         {:.0} CBV; {:.0} entries read by the layer, {:.1} the layout does not name, {:.1} it names as another kind",
        v[LOOKED], v[NOTED], v[SEEN_BEFORE], v[CONSTANT_FREE], v[SRVS], v[UAVS], v[CBVS], v[READS], v[UNDESCRIBED], v[OTHER_KIND]
    );
}
