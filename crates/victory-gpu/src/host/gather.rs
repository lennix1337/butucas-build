//! One gather kernel instead of thousands of small buffer copies
//! (`VICTORY_CARD_GATHER=1`; off by default; A/B-able with
//! `VICTORY_AB=<s>,VICTORY_CARD_GATHER`).
//!
//! The list of ours that does a submission's steps on the card
//! ([`super::card_steps`]) copies each place read into a buffer of ours
//! (`between`) and each copy out of it, one `CopyBufferRegion` apiece: some
//! 5,400 fills a frame in a street, 3,950 of them reading one big host copy.
//! Each is a command the CPU records and the card's front end runs one at a
//! time. Here the commands of one level that share a buffer (the source of
//! the reads, the destination of the writes) are a table of `(source offset,
//! destination offset, bytes)` written by the CPU into upload memory, and one
//! dispatch copies all of its entries, a group of 32 threads for each.
//!
//! Where the bytes are: the table is 12 bytes an entry in upload memory
//! (read once by the dispatch); the bytes themselves go from the host copy's
//! buffer on the card into `between` on the card, and out of it into the
//! destination buffer on the card, as they did, with no hop added. The reader
//! is a shader on the card.
//!
//! The bytes and their order are those of the copies:
//!
//! - Entries whose offsets are not both whole words, that reach past what a
//!   word offset can say, or whose buffer a shader may not write, keep their
//!   copies (the whole buffer's group: one buffer is one state at a time),
//!   and so do groups of fewer than [`min_entries`] entries.
//! - A length that is not whole words copies the whole words, then the
//!   bytes that are left into the low bytes of the next word, keeping the
//!   other bytes that word holds. No two entries of one dispatch touch the
//!   same word ([`levels`]), so that needs no atomic.
//! - Entries whose destinations overlap (by the words they touch) are not in
//!   one dispatch: an entry goes one dispatch behind the last earlier entry it
//!   overlaps, with a barrier of the buffer between, so the last of them to
//!   write is the last of them as before.
//! - States are the copies': every buffer starts and ends a level in the
//!   common state, `between` ends it readable as constants. A gathered
//!   source is also readable by shaders while it is read, a gathered
//!   destination is a shader-written buffer while it is written.
//!
//! Not done: the send runs of `super::send` (a copy each of the memory a
//! submission sends up); their table would have to be laid out with the
//! memory, which the sends do before their states are known.

use super::*;

/// Entries a group needs to be gathered, when `VICTORY_CARD_GATHER_MIN` does
/// not say: below it the commands cost less than the table and a dispatch.
pub(super) const DEFAULT_MIN: usize = 8;

/// The most dispatches one group is cut into by overlaps; more is not worth
/// it, and the group keeps its copies.
const MOST_LEVELS: u32 = 16;

/// The most entries of one overlapping cluster the level search looks at
/// (it is quadratic in them).
const MOST_CLUSTER: usize = 1024;

/// Thread groups one dispatch may have.
pub(super) const MOST_GROUPS: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;

/// Bytes of one entry of the table.
pub(super) const ENTRY: u64 = 12;

/// Whether the steps' copies are gathered (`VICTORY_CARD_GATHER=1`).
pub(super) fn on() -> bool {
    crate::asked_for!("VICTORY_CARD_GATHER")
}

/// Entries a group needs to be gathered (`VICTORY_CARD_GATHER_MIN`, read once;
/// [`DEFAULT_MIN`]).
pub(super) fn min_entries() -> usize {
    static MIN: OnceLock<usize> = OnceLock::new();
    *MIN.get_or_init(|| crate::switch::parsed::<usize>("VICTORY_CARD_GATHER_MIN").filter(|&n| n > 0).unwrap_or(DEFAULT_MIN))
}

/// Since the last frame-rate line: dispatches, entries they copied, entries
/// of groups that kept their copies.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Copies the entries of a table: a group of 32 threads for an entry, words
/// strided over the threads, the bytes of a last part of a word by the first.
/// The reads past the end of a part word stay inside the word the last byte
/// lies in.
const KERNEL: &str = r#"
#define RS "RootConstants(num32BitConstants=1, b0), SRV(t0), SRV(t1), UAV(u0)"
cbuffer Part : register(b0) { uint at; };
ByteAddressBuffer card_from : register(t0);
ByteAddressBuffer table : register(t1);
RWByteAddressBuffer card_to : register(u0);
[RootSignature(RS)]
[numthreads(32, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    uint3 e = table.Load3(at + group.x * 12u);
    uint words = e.z >> 2;
    for (uint i = lane; i < words; i += 32u) {
        card_to.Store(e.y + i * 4u, card_from.Load(e.x + i * 4u));
    }
    uint rest = e.z & 3u;
    if (rest != 0u && lane == 0u) {
        uint mask = (1u << (rest * 8u)) - 1u;
        uint w = words * 4u;
        card_to.Store(e.y + w, (card_to.Load(e.y + w) & ~mask) | (card_from.Load(e.x + w) & mask));
    }
}
"#;

pub(super) fn pass(host: &Host) -> Option<&'static super::send::Pass> {
    static PASS: OnceLock<Option<super::send::Pass>> = OnceLock::new();
    PASS.get_or_init(|| super::send::build(host, KERNEL, "victory: copies of the card's steps gathered")).as_ref()
}

/// One copy: `len` bytes from `src` of one buffer to `dst` of another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) src: u64,
    pub(super) dst: u64,
    pub(super) len: u64,
}

impl Entry {
    /// Whether the kernel can do it: bytes to copy, both offsets whole words,
    /// and the word the last byte lies in (and the one after it, which a
    /// part word may read) in reach of a 32-bit offset.
    pub(super) fn fits(&self) -> bool {
        self.len > 0
            && self.src.is_multiple_of(4)
            && self.dst.is_multiple_of(4)
            && self
                .src
                .max(self.dst)
                .checked_add(self.len)
                .and_then(|end| end.checked_add(4))
                .is_some_and(|end| end <= u64::from(u32::MAX))
    }

    /// The end of the words the destination touches.
    fn words_end(&self) -> u64 {
        (self.dst + self.len).next_multiple_of(4)
    }

    fn overlaps(&self, other: &Entry) -> bool {
        self.dst < other.words_end() && other.dst < self.words_end()
    }
}

/// For each entry, in the order asked, the dispatch it goes in: 0 unless an
/// earlier entry writes a word it writes too, then one behind the last such.
/// `None` where a cluster of overlapping entries is too big to look through.
pub(super) fn levels(entries: &[Entry]) -> Option<Vec<u32>> {
    let n = entries.len();
    let mut out = vec![0u32; n];
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_unstable_by_key(|&i| (entries[i].dst, i));
    let mut a = 0;
    while a < n {
        // A cluster: entries that reach one another, by their words.
        let mut end = entries[order[a]].words_end();
        let mut b = a + 1;
        while b < n && entries[order[b]].dst < end {
            end = end.max(entries[order[b]].words_end());
            b += 1;
        }
        if b - a > 1 {
            if b - a > MOST_CLUSTER {
                return None;
            }
            let mut cluster = order[a..b].to_vec();
            cluster.sort_unstable();
            for (k, &i) in cluster.iter().enumerate() {
                let mut level = 0;
                for &j in &cluster[..k] {
                    if entries[i].overlaps(&entries[j]) {
                        level = level.max(out[j] + 1);
                    }
                }
                out[i] = level;
            }
        }
        a = b;
    }
    Some(out)
}

/// The dispatches of a group of `entries`: each the indices of its entries in
/// the order asked. `None` if the group keeps its copies (too few, an entry
/// the kernel cannot do, too many overlaps).
pub(super) fn schedule(entries: &[Entry], min: usize) -> Option<Vec<Vec<usize>>> {
    if entries.len() < min || !entries.iter().all(Entry::fits) {
        return None;
    }
    let levels = levels(entries)?;
    let top = levels.iter().copied().max().unwrap_or(0);
    if top >= MOST_LEVELS {
        return None;
    }
    let mut out = vec![Vec::new(); top as usize + 1];
    for (i, &level) in levels.iter().enumerate() {
        out[level as usize].push(i);
    }
    Some(out)
}

/// The tables of a submission's list: upload memory the CPU writes before the
/// list runs, kept with the list from one use to the next.
pub(super) struct Table {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
    cursor: u64,
}

impl Table {
    /// A table with room for `entries`, `kept` if it has it, emptied.
    pub(super) fn made(host: &Host, kept: Option<Table>, entries: usize) -> Option<Table> {
        let need = entries as u64 * ENTRY;
        if let Some(mut table) = kept
            && table.size >= need
        {
            table.cursor = 0;
            return Some(table);
        }
        let size = need.max(256 << 10).next_power_of_two();
        let (buffer, data) = host.upload_buffer(size)?;
        name(&buffer, || "gather table of the card's steps".into());
        Some(Table { buffer, data: data as usize, size, cursor: 0 })
    }

    /// Writes the `order` of `entries`; where they start in the table, or
    /// `None` if there is no room.
    fn put(&mut self, entries: &[Entry], order: &[usize]) -> Option<u64> {
        // SAFETY: `data` is the mapping of `size` bytes, ours alone, written
        // before the list runs.
        unsafe { write_entries(self.data, self.size, &mut self.cursor, entries, order) }
    }
}

/// Writes the `order` of `entries` at `cursor` of the `size` bytes at `data`;
/// where they start, or `None` (nothing written) if they do not fit.
///
/// # Safety
/// `data` is writable for `size` bytes, and nothing else uses them meanwhile.
pub(super) unsafe fn write_entries(data: usize, size: u64, cursor: &mut u64, entries: &[Entry], order: &[usize]) -> Option<u64> {
    let at = *cursor;
    let end = at + order.len() as u64 * ENTRY;
    if end > size {
        return None;
    }
    let mut to = (data + at as usize) as *mut u8;
    for &i in order {
        let e = entries[i];
        // SAFETY: inside the `size` bytes (`end` is within them); the words
        // are inside `fits`' range, which `schedule` checked.
        unsafe {
            to.cast::<[u32; 3]>().write_unaligned([e.src as u32, e.dst as u32, e.len as u32]);
            to = to.add(ENTRY as usize);
        }
    }
    *cursor = end;
    Some(at)
}

/// A buffer and the copies of one level to or from it.
struct Group<'a> {
    buffer: &'a ID3D12Resource,
    entries: Vec<Entry>,
    /// Where each dispatch's entries start in the table, and how many; none
    /// if the group keeps its copies.
    runs: Option<Vec<(u64, u32)>>,
}

/// `(buffer, offset in it, offset in between, bytes)`, as `card_steps::record`
/// takes them.
pub(super) type Spec<'a> = (&'a ID3D12Resource, u64, u64, u64);

/// What gathering needs, kept for a level.
pub(super) struct With<'a> {
    pub(super) pass: &'a super::send::Pass,
    pub(super) table: &'a mut Table,
    pub(super) min: usize,
}

fn same(a: &ID3D12Resource, b: &ID3D12Resource) -> bool {
    a.as_raw() == b.as_raw()
}

/// Whether a shader may write the buffer.
pub(super) fn writable(buffer: &ID3D12Resource) -> bool {
    // SAFETY: a live buffer.
    unsafe { buffer.GetDesc() }.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
}

/// The copies of `all` by buffer, each group's table written if it is gathered.
/// The reads are into `between` (`writes` false), the writes out of it.
fn groups<'a>(all: &[Spec<'a>], writes: bool, with: &mut With) -> Vec<Group<'a>> {
    let mut out: Vec<Group<'a>> = Vec::new();
    for &(buffer, offset, at, len) in all {
        let entry = if writes { Entry { src: at, dst: offset, len } } else { Entry { src: offset, dst: at, len } };
        match out.iter_mut().find(|g| same(g.buffer, buffer)) {
            Some(g) => g.entries.push(entry),
            None => out.push(Group { buffer, entries: vec![entry], runs: None }),
        }
    }
    for g in &mut out {
        let plan = if !writes || writable(g.buffer) { schedule(&g.entries, with.min) } else { None };
        let Some(plan) = plan else {
            STATS[2].fetch_add(g.entries.len() as u64, Ordering::Relaxed);
            continue;
        };
        let cursor = with.table.cursor;
        let mut runs = Vec::with_capacity(plan.len());
        for order in &plan {
            match with.table.put(&g.entries, order) {
                Some(at) => runs.push((at, order.len() as u32)),
                None => break,
            }
        }
        if runs.len() < plan.len() {
            // No room (the caller sizes the table for all): copies.
            with.table.cursor = cursor;
            STATS[2].fetch_add(g.entries.len() as u64, Ordering::Relaxed);
            continue;
        }
        STATS[1].fetch_add(g.entries.len() as u64, Ordering::Relaxed);
        g.runs = Some(runs);
    }
    out
}

pub(super) fn uav_barrier(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: std::mem::ManuallyDrop::new(unsafe { std::mem::transmute_copy(resource) }),
            }),
        },
    }
}

/// One dispatch's entries (`count` of them from `at` in the table) from the
/// buffer at `from` to the one at `to`, in as many dispatches as the groups
/// allow.
///
/// # Safety
/// An open list with the gather pass's root signature and pipeline set and
/// the table at its root slot 2; live buffers in the states the kernel needs.
unsafe fn run(list: &ID3D12GraphicsCommandList, from: u64, to: u64, at: u64, count: u32) {
    // SAFETY: the caller's.
    unsafe {
        list.SetComputeRootShaderResourceView(1, from);
        list.SetComputeRootUnorderedAccessView(3, to);
        let mut done = 0;
        while done < count {
            let n = (count - done).min(MOST_GROUPS);
            let part = (at + u64::from(done) * ENTRY) as u32;
            list.SetComputeRoot32BitConstants(0, 1, std::ptr::from_ref(&part).cast(), 0);
            list.Dispatch(n, 1, 1);
            STATS[0].fetch_add(1, Ordering::Relaxed);
            done += n;
        }
    }
}

/// [`super::card_steps::record`] with the groups of copies that
/// [`schedule`] takes done by the kernel; the others as copies, and the
/// states, `between` and the barriers as that leaves them.
pub(super) fn record(
    first: bool,
    list: &ID3D12GraphicsCommandList,
    between: &ID3D12Resource,
    reads: &[Spec],
    writes: &[Spec],
    with: &mut With,
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let (source, dest) = (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
    let (read, write) = (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    let constants = source | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    let rg = groups(reads, false, with);
    let wg = groups(writes, true, with);
    let gathered = |g: &&Group| g.runs.is_some();
    let plain = |g: &&Group| g.runs.is_none();
    let (gather_in, gather_out) = (rg.iter().any(|g| gathered(&g)), wg.iter().any(|g| gathered(&g)));
    // Between is written by copies, then by dispatches.
    let plain_in = !gather_in || rg.iter().any(|g| plain(&g));
    // What the writes read it as: shaders read it too if they are gathered.
    let out = if gather_out { constants | read } else { constants };
    // SAFETY: an open list; live buffers, and the callers' ranges lie in
    // them (the table's entries are those ranges). Every buffer starts the
    // level in the common state (see `card_steps::record`), and the states
    // below are those the copies and the kernel need, taken back at its end.
    unsafe {
        if gather_in || gather_out {
            list.SetComputeRootSignature(&with.pass.root);
            list.SetPipelineState(&with.pass.pso);
            list.SetComputeRootShaderResourceView(2, with.table.buffer.GetGPUVirtualAddress());
        }
        let mut start = Vec::new();
        if first {
            // What earlier lists' shaders wrote, first.
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(None),
                    }),
                },
            }]);
            // (With copies first, the first of them promotes it.)
            if !plain_in {
                start.push(transition(between, common, write));
            }
        } else {
            start.push(transition(between, constants, if plain_in { dest } else { write }));
        }
        start.extend(rg.iter().filter(gathered).map(|g| transition(g.buffer, common, source | read)));
        if !start.is_empty() {
            list.ResourceBarrier(&start);
        }
        for g in rg.iter().filter(plain) {
            for e in &g.entries {
                list.CopyBufferRegion(between, e.dst, g.buffer, e.src, e.len);
            }
        }
        if gather_in {
            if plain_in {
                list.ResourceBarrier(&[transition(between, dest, write)]);
            }
            let to = between.GetGPUVirtualAddress();
            let depth = rg.iter().filter_map(|g| g.runs.as_ref()).map(Vec::len).max().unwrap_or(0);
            for k in 0..depth {
                if k > 0 {
                    list.ResourceBarrier(&[uav_barrier(between)]);
                }
                for g in &rg {
                    if let Some(&(at, n)) = g.runs.as_ref().and_then(|r| r.get(k)) {
                        run(list, g.buffer.GetGPUVirtualAddress(), to, at, n);
                    }
                }
            }
        }
        let mut mid = vec![transition(between, if gather_in { write } else { dest }, out)];
        for g in &rg {
            let before = if g.runs.is_some() { source | read } else { source };
            let after = match wg.iter().find(|w| same(w.buffer, g.buffer)) {
                Some(w) if w.runs.is_some() => write,
                Some(_) => dest,
                None => common,
            };
            mid.push(transition(g.buffer, before, after));
        }
        for w in wg.iter().filter(gathered) {
            if !rg.iter().any(|g| same(g.buffer, w.buffer)) {
                mid.push(transition(w.buffer, common, write));
            }
        }
        list.ResourceBarrier(&mid);
        for w in wg.iter().filter(plain) {
            for e in &w.entries {
                list.CopyBufferRegion(w.buffer, e.dst, between, e.src, e.len);
            }
        }
        let from = between.GetGPUVirtualAddress();
        for w in wg.iter().filter(gathered) {
            for (k, &(at, n)) in w.runs.iter().flatten().enumerate() {
                if k > 0 {
                    list.ResourceBarrier(&[uav_barrier(w.buffer)]);
                }
                run(list, from, w.buffer.GetGPUVirtualAddress(), at, n);
            }
        }
        let mut done: Vec<D3D12_RESOURCE_BARRIER> =
            wg.iter().map(|w| transition(w.buffer, if w.runs.is_some() { write } else { dest }, common)).collect();
        if gather_out {
            done.push(transition(between, out, constants));
        }
        if !done.is_empty() {
            list.ResourceBarrier(&done);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(src: u64, dst: u64, len: u64) -> Entry {
        Entry { src, dst, len }
    }

    /// Entries that touch different words are one dispatch, in the order
    /// asked, whatever order their places lie in.
    #[test]
    fn entries_apart_are_one_dispatch() {
        let entries = [e(0, 512, 256), e(256, 0, 256), e(512, 256, 255), e(0, 1024, 4)];
        assert_eq!(levels(&entries).unwrap(), vec![0, 0, 0, 0]);
        assert_eq!(schedule(&entries, 4).unwrap(), vec![vec![0, 1, 2, 3]]);
    }

    /// An entry that overlaps an earlier one goes one dispatch behind it, and
    /// one behind the last of several; a later entry that does not overlap
    /// stays in the first.
    #[test]
    fn overlapping_entries_are_pushed_behind_the_earlier() {
        let entries = [
            e(0, 0, 64),    // 0: level 0
            e(0, 32, 64),   // 1: overlaps 0 -> 1
            e(0, 64, 32),   // 2: overlaps 1 only (0 ends at 64) -> 2
            e(0, 512, 16),  // 3: apart -> 0
            e(0, 0, 8),     // 4: overlaps 0 and 1 (1 starts at 32: no), so 0 only -> 1
            e(0, 600, 8),   // 5: apart -> 0
        ];
        assert_eq!(levels(&entries).unwrap(), vec![0, 1, 2, 0, 1, 0]);
        assert_eq!(schedule(&entries, 1).unwrap(), vec![vec![0, 3, 5], vec![1, 4], vec![2]]);
    }

    /// Where the order asked is not the order of the places, the earlier of
    /// two entries that overlap is still the one that goes first.
    #[test]
    fn the_order_asked_wins_over_the_order_of_places() {
        let entries = [e(0, 100, 40), e(0, 96, 8), e(0, 0, 4)];
        assert_eq!(levels(&entries).unwrap(), vec![0, 1, 0]);
        let entries = [e(0, 96, 8), e(0, 100, 40)];
        assert_eq!(levels(&entries).unwrap(), vec![0, 1]);
    }

    /// Entries touch the words their bytes lie in: two part words of the same
    /// word do not share a dispatch, two neighbouring words do.
    #[test]
    fn a_part_word_is_the_whole_word_for_overlaps() {
        let entries = [e(0, 0, 5), e(0, 8, 4)];
        // 0 touches words at 0 and 4 (to 8), 1 starts at 8.
        assert_eq!(levels(&entries).unwrap(), vec![0, 0]);
        let entries = [e(0, 0, 6), e(8, 4, 4)];
        // 0 touches [0, 8), 1 touches [4, 8).
        assert_eq!(levels(&entries).unwrap(), vec![0, 1]);
        // Equal destinations in the order asked: the later is the last.
        let entries = [e(0, 40, 12), e(4, 40, 12), e(8, 40, 12)];
        assert_eq!(levels(&entries).unwrap(), vec![0, 1, 2]);
    }

    /// A group the kernel cannot do keeps its copies, whole.
    #[test]
    fn a_group_keeps_its_copies_unless_all_fit() {
        let ok = [e(0, 0, 16), e(16, 16, 16)];
        assert!(schedule(&ok, 2).is_some());
        // Too few.
        assert!(schedule(&ok, 3).is_none());
        // An offset that is not a whole word.
        assert!(schedule(&[e(0, 0, 16), e(2, 16, 16)], 1).is_none());
        assert!(schedule(&[e(0, 0, 16), e(16, 18, 16)], 1).is_none());
        // Nothing to copy, and out of reach of a word offset.
        assert!(schedule(&[e(0, 0, 0)], 1).is_none());
        assert!(schedule(&[e(0, u64::from(u32::MAX) - 8, 16)], 1).is_none());
        // A wrapped 64-bit offset must not be accepted as a 32-bit address.
        assert!(e(0, u64::from(u32::MAX) - 11, 4).fits());
        assert!(!e(0, u64::from(u32::MAX) - 11, 8).fits());
        assert!(!e(u64::MAX - 3, 0, 4).fits());
        assert!(!e(0, u64::MAX - 3, 4).fits());
        assert!(schedule(&[e(u64::MAX - 3, 0, 4)], 1).is_none());
        // Too many dispatches: a chain of overlaps.
        let chain: Vec<Entry> = (0..40).map(|_| e(0, 0, 16)).collect();
        assert!(schedule(&chain, 1).is_none());
        let chain: Vec<Entry> = (0..MOST_LEVELS as usize).map(|_| e(0, 0, 16)).collect();
        assert_eq!(schedule(&chain, 1).unwrap().len(), MOST_LEVELS as usize);
    }

    /// Every entry of a schedule is in it once, and no two in one dispatch
    /// touch a word together (checked against the plain pairs).
    #[test]
    fn a_schedule_covers_each_entry_once_without_overlap_inside_a_dispatch() {
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..200 {
            let n = 1 + (next() % 40) as usize;
            let entries: Vec<Entry> = (0..n).map(|_| e(0, (next() % 64) * 4, 1 + next() % 40)).collect();
            let Some(plan) = schedule(&entries, 1) else { continue };
            let mut seen = vec![0; n];
            for (level, group) in plan.iter().enumerate() {
                assert!(group.windows(2).all(|w| w[0] < w[1]), "the order asked");
                for (a, &i) in group.iter().enumerate() {
                    seen[i] += 1;
                    for &j in &group[a + 1..] {
                        assert!(!entries[i].overlaps(&entries[j]), "level {level}: {i} and {j}");
                    }
                }
            }
            assert!(seen.iter().all(|&s| s == 1));
            // An earlier entry that overlaps a later one is in an earlier dispatch.
            let level_of = |i: usize| plan.iter().position(|g| g.contains(&i)).unwrap();
            for i in 0..n {
                for j in i + 1..n {
                    if entries[i].overlaps(&entries[j]) {
                        assert!(level_of(i) < level_of(j));
                    }
                }
            }
        }
    }

    /// A cluster of overlapping entries too big to look through is refused,
    /// not searched.
    #[test]
    fn a_huge_cluster_is_refused() {
        let entries: Vec<Entry> = (0..MOST_CLUSTER as u64 + 1).map(|_| e(0, 0, 4)).collect();
        assert!(levels(&entries).is_none());
    }

    #[test]
    fn the_table_is_written_in_the_order_of_a_dispatch() {
        let mut backing = vec![0u32; 12];
        let (data, size, mut cursor) = (backing.as_mut_ptr() as usize, 48, 0);
        let entries = [e(1 << 2, 2 << 2, 3), e(4 << 2, 5 << 2, 6), e(7 << 2, 8 << 2, 9)];
        // SAFETY: 48 bytes of `backing`, used by nothing else.
        unsafe {
            assert_eq!(write_entries(data, size, &mut cursor, &entries, &[2, 0]), Some(0));
            assert_eq!(write_entries(data, size, &mut cursor, &entries, &[1]), Some(24));
            assert_eq!(write_entries(data, size, &mut cursor, &entries, &[0, 1]), None, "no room");
        }
        assert_eq!(cursor, 36);
        assert_eq!(backing[..9], [28, 32, 9, 4, 8, 3, 16, 20, 6]);
    }
}
