//! What the title's enhanced barrier groups ask the card to wait for.
//!
//! The groups `(type, count, barriers)` are 16 bytes each, as D3D12's
//! `D3D12_BARRIER_GROUP` (the layout the title builds: type 0 global, 1
//! texture, 2 buffer; the barriers' pointer at +8). Every barrier starts with
//! the four words `SyncBefore, SyncAfter, AccessBefore, AccessAfter`; the
//! buffer barrier is 40 bytes (seen in the title's bytes), the global one 16.
//! The texture barrier is 64 bytes, as in D3D12's header: the title's routine
//! that appends one (the group builder whose barriers the flush hands to
//! method 0x490) steps 64 bytes a barrier. Without the shape switch a texture
//! group is still read only when it holds one barrier, and waits otherwise.
//!
//! What the host needs from them is one thing: whether the card waits for
//! every earlier shader write (a global unordered access barrier). Textures
//! are brought to the states the host needs by the host itself, at each use
//! (`HostList::transition`), so layouts and texture states are not told by
//! these. Anything this reading does not understand waits, as every group did
//! before: a missed wait is a race, a spare one a stall.
//!
//! shortcut: the flag values are D3D12's (`D3D12_BARRIER_SYNC`,
//! `D3D12_BARRIER_ACCESS`, Windows SDK 10.0.22621); the console's header is
//! not here to compare. A bit outside the ones D3D12 defines waits.

/// Barrier group types.
const GLOBAL: u32 = 0;
const TEXTURE: u32 = 1;
const BUFFER: u32 = 2;

/// D3D12's `D3D12_BARRIER_SYNC` bits: NONE is 0; ALL to
/// EMIT_..._POSTBUILD_INFO (0x1 to 0x4000), video (0x100000 to 0x400000),
/// BUILD/COPY_RAYTRACING_ACCELERATION_STRUCTURE (0x800000, 0x1000000), SPLIT.
const SYNC_KNOWN: u32 = 0x7fff | 0x0070_0000 | 0x0080_0000 | 0x0100_0000;
const SYNC_SPLIT: u32 = 0x8000_0000;

/// D3D12's `D3D12_BARRIER_ACCESS` bits: COMMON is 0; the others 0x1 to
/// 0x400000, NO_ACCESS.
const ACCESS_KNOWN: u32 = 0x007f_ffff;
const NO_ACCESS: u32 = 0x8000_0000;
const UNORDERED_ACCESS: u32 = 0x10;
/// What changes memory: render target (0x8), unordered access (0x10), depth
/// write (0x20), stream output (0x100), copy and resolve destinations (0x400,
/// 0x1000), acceleration structure write (0x8000), video writes.
const WRITES: u32 =
    0x8 | 0x10 | 0x20 | 0x100 | 0x400 | 0x1000 | 0x8000 | 0x4_0000 | 0x10_0000 | 0x40_0000;

/// Whether a barrier with these words needs the card to wait for every
/// earlier shader write.
pub(crate) fn needs_wait(
    sync_before: u32,
    sync_after: u32,
    access_before: u32,
    access_after: u32,
) -> bool {
    if (sync_before | sync_after) & SYNC_SPLIT != 0
        || (sync_before | sync_after) & !SYNC_KNOWN & !SYNC_SPLIT != 0
    {
        return true;
    }
    // Nothing before it to wait for.
    if sync_before == 0 {
        return false;
    }
    let before = access_before;
    if before == 0 || before & !ACCESS_KNOWN != 0 || before & UNORDERED_ACCESS != 0 {
        return true;
    }
    // Reads of what an earlier shader wrote are told by `before`; a write
    // after reads (a shader writes a buffer an earlier one read) is ordered
    // after them by the same wait.
    let after = access_after;
    after == 0 || after & !ACCESS_KNOWN & !NO_ACCESS != 0 || after & WRITES != 0
}

/// The two texture-group shapes the global wait adds nothing to
/// (`VICTORY_GROUP_WAIT_SHAPES=1`, off by default, read once; with
/// `VICTORY_AB` live in `ab` and diagnostics builds). Both name only render
/// target writes before them (sync 0x40, access 0x8):
///
/// - render target to render target (after: sync 0x40, access 0x8): writes of
///   the output merger are ordered by the card, whatever the title says.
/// - render target to unordered access (after: sync 0x1000, access 0x10): the
///   host moves a texture to the unordered-access state itself where a
///   dispatch or draw binds it (`draw.rs`, `ensure_state` with
///   `UNORDERED_ACCESS`), and that transition waits for the render target
///   writes.
///
/// The global unordered-access barrier we record orders unordered-access
/// accesses only, never render target writes, so for these shapes it orders
/// nothing the title asked for. Read for texture groups of one barrier, and of
/// several when every barrier is a shape. A shape that has an unordered-access write
/// before it is not one of these: its access_before would have bit 0x10.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Shape {
    RenderTargetToRenderTarget,
    RenderTargetToUnorderedAccess,
}

fn shape_of(words: [u32; 4]) -> Option<Shape> {
    match words {
        [0x40, 0x40, 0x8, 0x8] => Some(Shape::RenderTargetToRenderTarget),
        [0x40, 0x1000, 0x8, 0x10] => Some(Shape::RenderTargetToUnorderedAccess),
        _ => None,
    }
}

/// Whether the shapes are left out of the wait (`VICTORY_GROUP_WAIT_SHAPES`).
fn shapes_skipped() -> bool {
    #[cfg(windows)]
    {
        crate::toggled_off!("VICTORY_GROUP_WAIT_SHAPES")
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether texture barrier groups of any count are walked at 64 bytes and
/// elided when no barrier in the group involves `UNORDERED_ACCESS`
/// (`VICTORY_ENHANCED_TEX_CLEAN=1`, off by default, live with `VICTORY_AB`).
///
/// The title's texture barriers are 64 bytes apart (`all_shapes`). A legacy
/// global UAV barrier (`pResource = NULL`) only orders `UNORDERED_ACCESS`
/// (`0x10`); non-UAV texture transitions (`SRV -> RT`, `SRV -> DEPTH`,
/// `RT -> SRV`, `DEPTH -> SRV`, `COPY -> SRV`, `sync_before == 0`) are
/// ordered by `HostList::transition` and do not need a global GPU drain.
fn tex_clean() -> bool {
    #[cfg(windows)]
    {
        crate::toggled_off!("VICTORY_ENHANCED_TEX_CLEAN")
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether one texture barrier needs a global UAV barrier under [`tex_clean`].
fn texture_barrier_needs_uav_wait(words: [u32; 4]) -> bool {
    let [sync_before, sync_after, access_before, access_after] = words;
    if !needs_wait(sync_before, sync_after, access_before, access_after) {
        return false;
    }
    if shape_of(words).is_some() {
        return false;
    }
    if (sync_before | sync_after) & SYNC_SPLIT != 0
        || (sync_before | sync_after) & !SYNC_KNOWN & !SYNC_SPLIT != 0
    {
        return true;
    }
    if access_before == 0
        || access_after == 0
        || access_before & !ACCESS_KNOWN != 0
        || access_after & !ACCESS_KNOWN & !NO_ACCESS != 0
    {
        return true;
    }
    // `VICTORY_ENHANCED_TEX_SRV_UAV=1` (off by default, live with `VICTORY_AB`):
    // when a texture's prior access is a known non-UAV state (e.g. SRV, COPY, DEPTH),
    // `HostList::transition` (`ensure_state`) already records the explicit
    // `... -> UNORDERED_ACCESS` transition barrier on bind; a legacy global UAV
    // barrier does not order non-UAV reads before UAV writes and only stalls SMs.
    if access_before & UNORDERED_ACCESS == 0 && crate::toggled_off!("VICTORY_ENHANCED_TEX_SRV_UAV") {
        return false;
    }
    (access_before & UNORDERED_ACCESS != 0) || (access_after & UNORDERED_ACCESS != 0)
}

/// [`needs_wait`] for a barrier of a group of type `kind` with `n` barriers,
/// less the shapes of [`Shape`].
///
/// Texture barriers are 64 bytes apart (the title's own writer, the routine
/// that appends one to the open group, steps 64 bytes a barrier and fills
/// the six words, the resource and the subresource range as D3D12's header
/// lays them out), so a group of several is read like a group of one.
fn barrier_needs_wait(kind: u32, n: u32, words: [u32; 4]) -> bool {
    if kind == TEXTURE && tex_clean() {
        return texture_barrier_needs_uav_wait(words);
    }
    needs_wait(words[0], words[1], words[2], words[3])
        && !(kind == TEXTURE && n == 1 && shape_of(words).is_some() && shapes_skipped())
}

/// Diagnostics: if the call `(count, groups)` waits only because of shapes
/// the switch leaves out, which of them (0 render target pair, 1 render
/// target to unordered access), and, 2, a texture group of several barriers
/// each one of them (left out too, as one barrier groups are).
///
/// # Safety
/// As [`wait_needed`].
#[cfg(feature = "diagnostics")]
pub(crate) unsafe fn shape_waiting(count: u32, groups: *const u8) -> Option<usize> {
    if groups.is_null() || count == 0 || count > MOST {
        return None;
    }
    let mut found = None;
    for i in 0..count as usize {
        // SAFETY: the caller's groups; unaligned reads of plain words.
        let (kind, n, barriers) = unsafe {
            let group = groups.add(i * 16);
            (
                group.cast::<u32>().read_unaligned(),
                group.add(4).cast::<u32>().read_unaligned(),
                group.add(8).cast::<usize>().read_unaligned() as *const u8,
            )
        };
        if barriers.is_null() || n > MOST {
            return None;
        }
        if kind == TEXTURE && n > 1 {
            // SAFETY: the caller's barriers, 64 bytes apart.
            if unsafe { all_shapes(barriers, n) } {
                found = found.or(Some(2));
                continue;
            }
            return None;
        }
        let stride = match kind {
            GLOBAL => 16,
            BUFFER => 40,
            TEXTURE => 64,
            _ => return None,
        };
        for j in 0..n as usize {
            // SAFETY: the caller's barriers; unaligned reads of their words.
            let words = unsafe { barriers.add(j * stride).cast::<[u32; 4]>().read_unaligned() };
            if !needs_wait(words[0], words[1], words[2], words[3]) {
                continue;
            }
            match (kind == TEXTURE, shape_of(words)) {
                (true, Some(Shape::RenderTargetToRenderTarget)) => found = found.or(Some(0)),
                (true, Some(Shape::RenderTargetToUnorderedAccess)) => found = found.or(Some(1)),
                _ => return None,
            }
        }
    }
    found
}

/// Whether the `n` texture barriers at `barriers` are every one a [`Shape`].
///
/// # Safety
/// `barriers` points to `n` texture barriers of 64 bytes.
unsafe fn all_shapes(barriers: *const u8, n: u32) -> bool {
    // SAFETY: the caller's barriers; unaligned reads of their first words.
    (0..n as usize).all(|j| shape_of(unsafe { barriers.add(j * 64).cast::<[u32; 4]>().read_unaligned() }).is_some())
}

/// The most barriers or groups looked into: more wait.
const MOST: u32 = 4096;

/// Whether every group of the call `(count, groups)` is a texture group:
/// nothing in it names a buffer, so it publishes no buffer writes to later
/// reads (the arguments of an indirect execution are buffers).
///
/// # Safety
/// As [`wait_needed`].
pub(crate) unsafe fn textures_only(count: u32, groups: *const u8) -> bool {
    if groups.is_null() || count == 0 || count > MOST {
        return false;
    }
    // SAFETY: the caller's groups; unaligned reads of plain words.
    (0..count as usize).all(|i| unsafe { groups.add(i * 16).cast::<u32>().read_unaligned() } == TEXTURE)
}

/// Whether the groups `(count, groups)` need the card to wait for every
/// earlier shader write.
///
/// # Safety
/// `groups` is null or points to `count` groups the title built, each with
/// the barriers it names.
pub(crate) unsafe fn wait_needed(count: u32, groups: *const u8) -> bool {
    if groups.is_null() || count == 0 || count > MOST {
        return true;
    }
    (0..count as usize).any(|i| {
        // SAFETY: the caller's groups; unaligned reads of plain words.
        unsafe {
            let group = groups.add(i * 16);
            let kind = group.cast::<u32>().read_unaligned();
            let n = group.add(4).cast::<u32>().read_unaligned();
            let barriers = group.add(8).cast::<usize>().read_unaligned() as *const u8;
            group_needs_wait(kind, n, barriers)
        }
    })
}

/// # Safety
/// `barriers` points to `n` barriers of the type `kind`, if it is a type
/// known.
unsafe fn group_needs_wait(kind: u32, n: u32, barriers: *const u8) -> bool {
    if barriers.is_null() || n > MOST {
        return true;
    }
    // Several texture barriers wait unless each one is a shape left out
    // (`VICTORY_GROUP_WAIT_SHAPES`), or `VICTORY_ENHANCED_TEX_CLEAN` walks all
    // `n` barriers at 64-byte stride.
    if kind == TEXTURE && n > 1 && !tex_clean() {
        // SAFETY: the caller's barriers, 64 bytes apart.
        return !(shapes_skipped() && unsafe { all_shapes(barriers, n) });
    }
    let stride = match kind {
        GLOBAL => 16,
        BUFFER => 40,
        TEXTURE if n == 1 || tex_clean() => 64,
        _ => return true,
    };
    (0..n as usize).any(|i| {
        // SAFETY: the caller's barriers; unaligned reads of the first words.
        let words = unsafe { barriers.add(i * stride).cast::<[u32; 4]>().read_unaligned() };
        barrier_needs_wait(kind, n, words)
    })
}

/// Whether barrier groups that wait are made precise (`VICTORY_BARRIER_PRECISE=1`,
/// off by default, read once). Today a group that needs the wait for every
/// earlier shader write records a global unordered access barrier, so the
/// card drains all work before it (a frame of the title has some 690 such
/// groups). With the switch, a group whose barriers all name title buffers
/// with a host copy of their own (and whose sync scopes and accesses are
/// ones a buffer can have) records a buffer barrier on each copy with the
/// title's own scopes instead ([`plan`], `list::barrier_groups_scoped`);
/// anything else (global and texture groups, memory that more than one host
/// buffer lies over, flags not understood) keeps the global barrier.
/// Unset, nothing changes.
///
/// Read live with `VICTORY_AB` (`ab` builds), so it can be measured in a
/// run against itself: each recording decides for itself (the thin
/// recorder keeps the plan in the words it replays, `list::groups_words`),
/// so a flip leaves lists already recorded valid.
pub(crate) fn precise() -> bool {
    crate::toggled_off!("VICTORY_BARRIER_PRECISE")
}

/// What the groups of one call ask for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// No wait for earlier shader writes.
    Quiet,
    /// The wait for every earlier shader write (a global group, a texture,
    /// or what is not understood).
    Global,
    /// A barrier on each of these buffers, and no global one.
    Buffers(Vec<Scoped>),
}

/// A title buffer barrier that waits, as the title built it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scoped {
    /// The title's resource pointer.
    pub(crate) resource: u64,
    pub(crate) sync_before: u32,
    pub(crate) sync_after: u32,
    pub(crate) access_before: u32,
    pub(crate) access_after: u32,
}

/// The accesses a buffer can have in a barrier: vertex, constant, index
/// buffer, unordered access, shader resource, stream output, indirect
/// argument, copy destination and source, acceleration structure read and
/// write. Others (render target, depth, resolve, video, shading rate) name
/// no buffer.
const BUFFER_ACCESS: u32 = 0x1 | 0x2 | 0x4 | 0x10 | 0x80 | 0x100 | 0x200 | 0x400 | 0x800 | 0x4000 | 0x8000;

/// The most buffers one call makes precise: more is a global barrier, which
/// is cheaper than as many.
const MOST_PRECISE: usize = 16;

impl Scoped {
    /// Whether the barrier publishes the writes before it to the command processor's read of arguments: the
    /// shading stages that produce are before it, and the execute-indirect stage and the indirect-argument access
    /// after (the title's state for an indirect read, 0x800 and 0x200; `VICTORY_CLAMP_PROVED`).
    pub(crate) fn publishes(&self) -> bool {
        const EXECUTE_INDIRECT: u32 = 0x800;
        // All, all shading, compute shading: the stages the title's producers run in.
        const PRODUCERS: u32 = 0x1 | 0x1000 | 0x80;
        self.sync_before & PRODUCERS != 0
            && self.sync_after & (EXECUTE_INDIRECT | 0x1) != 0
            && self.access_after & crate::indirect::straight::INDIRECT_ARGUMENT != 0
    }

    /// Whether the state the barrier leaves the buffer in lets a shader or a copy write it (unordered access,
    /// stream output, copy destination, acceleration structure write).
    pub(crate) fn writable(&self) -> bool {
        self.access_after & (UNORDERED_ACCESS | 0x100 | 0x400 | 0x8000) != 0
    }

    /// Whether the barrier makes the buffer's earlier writes visible to
    /// reads as indirect arguments (`VICTORY_CLAMP_GONE`).
    pub(crate) fn names_indirect(&self) -> bool {
        self.access_after & crate::indirect::straight::INDIRECT_ARGUMENT != 0
    }

    /// Words for the thin recorder: resource, then the syncs, then the
    /// accesses, packed.
    pub(crate) fn to_words(self) -> [u64; 3] {
        [
            self.resource,
            u64::from(self.sync_before) << 32 | u64::from(self.sync_after),
            u64::from(self.access_before) << 32 | u64::from(self.access_after),
        ]
    }

    pub(crate) fn from_words(w: &[u64]) -> Option<Self> {
        let &[resource, syncs, accesses] = w else { return None };
        Some(Self {
            resource,
            sync_before: (syncs >> 32) as u32,
            sync_after: syncs as u32,
            access_before: (accesses >> 32) as u32,
            access_after: accesses as u32,
        })
    }

    /// The barrier as a buffer barrier can carry it: the title's scopes
    /// and accesses, known bits only, accesses a buffer can have, something
    /// before and after.
    fn of_buffer(words: [u32; 4], resource: u64) -> Option<Self> {
        let [sync_before, sync_after, access_before, access_after] = words;
        let sync_ok = |s: u32| s != 0 && s & !SYNC_KNOWN == 0;
        let access_ok = |a: u32| a != 0 && a & !BUFFER_ACCESS == 0;
        // ALL already includes every stage and must stand alone in a
        // native enhanced barrier. Keep the existing fallback for zero,
        // split and unknown scopes rather than treating them as precise.
        let normalize = |s: u32| if s & 1 != 0 { 1 } else { s };
        (resource != 0
            && sync_ok(sync_before)
            && sync_ok(sync_after)
            && access_ok(access_before)
            && access_ok(access_after))
        .then_some(Self { resource, sync_before: normalize(sync_before), sync_after: normalize(sync_after), access_before, access_after })
    }
}

/// What the groups `(count, groups)` ask for, as [`wait_needed`] reads them,
/// and for the barriers that wait in groups of buffers, which of them.
///
/// # Safety
/// As [`wait_needed`].
pub(crate) unsafe fn plan(count: u32, groups: *const u8) -> Plan {
    if groups.is_null() || count == 0 || count > MOST {
        return Plan::Global;
    }
    let mut scoped = Vec::new();
    for i in 0..count as usize {
        // SAFETY: the caller's groups; unaligned reads of plain words.
        let (kind, n, barriers) = unsafe {
            let group = groups.add(i * 16);
            (
                group.cast::<u32>().read_unaligned(),
                group.add(4).cast::<u32>().read_unaligned(),
                group.add(8).cast::<usize>().read_unaligned() as *const u8,
            )
        };
        let stride = match kind {
            GLOBAL => 16,
            BUFFER => 40,
            TEXTURE if n == 1 || tex_clean() => 64,
            _ => return Plan::Global,
        };
        if barriers.is_null() || n > MOST {
            return Plan::Global;
        }
        for j in 0..n as usize {
            // SAFETY: the caller's barriers; unaligned reads of their words.
            let (words, resource) = unsafe {
                let at = barriers.add(j * stride);
                let words = at.cast::<[u32; 4]>().read_unaligned();
                // (A buffer barrier names its resource right after the words.)
                let resource = if kind == BUFFER { at.add(16).cast::<u64>().read_unaligned() } else { 0 };
                (words, resource)
            };
            if !barrier_needs_wait(kind, n, words) {
                continue;
            }
            match (kind, Scoped::of_buffer(words, resource)) {
                (BUFFER, Some(s)) if scoped.len() < MOST_PRECISE => scoped.push(s),
                _ => return Plan::Global,
            }
        }
    }
    if scoped.is_empty() { Plan::Quiet } else { Plan::Buffers(scoped) }
}

/// The buffer barriers of the call `(count, groups)` that wait and make their
/// buffer visible to indirect reads ([`Scoped::names_indirect`]), at most
/// [`MOST_PRECISE`] of them (`VICTORY_CLAMP_GONE`).
///
/// # Safety
/// As [`wait_needed`].
pub(crate) unsafe fn naming(count: u32, groups: *const u8) -> Vec<Scoped> {
    let mut named = Vec::new();
    if groups.is_null() || count == 0 || count > MOST {
        return named;
    }
    for i in 0..count as usize {
        // SAFETY: the caller's groups; unaligned reads of plain words.
        let (kind, n, barriers) = unsafe {
            let group = groups.add(i * 16);
            (
                group.cast::<u32>().read_unaligned(),
                group.add(4).cast::<u32>().read_unaligned(),
                group.add(8).cast::<usize>().read_unaligned() as *const u8,
            )
        };
        if kind != BUFFER || barriers.is_null() || n > MOST {
            continue;
        }
        for j in 0..n as usize {
            // SAFETY: the caller's barriers; unaligned reads of their words (a
            // buffer barrier names its resource right after them).
            let (words, resource) = unsafe {
                let at = barriers.add(j * 40);
                (at.cast::<[u32; 4]>().read_unaligned(), at.add(16).cast::<u64>().read_unaligned())
            };
            if let Some(s) = Scoped::of_buffer(words, resource)
                && s.names_indirect()
                && needs_wait(words[0], words[1], words[2], words[3])
                && named.len() < MOST_PRECISE
            {
                named.push(s);
            }
        }
    }
    named
}

/// Every buffer barrier of the call `(count, groups)`, whatever it asks for (`VICTORY_CLAMP_PROVED`: a barrier that
/// leaves a state is what ends a note). `None` if any of it cannot be read as a buffer barrier (an unknown group,
/// an unknown bit, no resource, more than 256 barriers): the caller forgets every note. Global and texture groups
/// name no buffer and are left out.
///
/// # Safety
/// As [`wait_needed`].
pub(crate) unsafe fn all_buffers(count: u32, groups: *const u8) -> Option<Vec<Scoped>> {
    if count == 0 || groups.is_null() {
        return Some(Vec::new());
    }
    if count > MOST {
        return None;
    }
    let mut all = Vec::new();
    for i in 0..count as usize {
        // SAFETY: the caller's groups; unaligned reads of plain words.
        let (kind, n, barriers) = unsafe {
            let group = groups.add(i * 16);
            (
                group.cast::<u32>().read_unaligned(),
                group.add(4).cast::<u32>().read_unaligned(),
                group.add(8).cast::<usize>().read_unaligned() as *const u8,
            )
        };
        match kind {
            GLOBAL | TEXTURE => continue,
            BUFFER => {}
            _ => return None,
        }
        if barriers.is_null() || n > 256 || all.len() + n as usize > 256 {
            return None;
        }
        for j in 0..n as usize {
            // SAFETY: the caller's barriers; unaligned reads of their words (a buffer barrier names its resource
            // right after them).
            let (words, resource) = unsafe {
                let at = barriers.add(j * 40);
                (at.cast::<[u32; 4]>().read_unaligned(), at.add(16).cast::<u64>().read_unaligned())
            };
            all.push(Scoped::of_buffer(words, resource)?);
        }
    }
    Some(all)
}

/// Whether a global group of the call `(count, groups)` has a barrier that
/// waits and makes earlier writes visible to indirect reads: no buffer is
/// named, so only a global barrier can carry it (`VICTORY_CLAMP_GONE`).
///
/// # Safety
/// As [`wait_needed`].
pub(crate) unsafe fn naming_global(count: u32, groups: *const u8) -> bool {
    if groups.is_null() || count == 0 || count > MOST {
        return false;
    }
    (0..count as usize).any(|i| {
        // SAFETY: the caller's groups; unaligned reads of plain words.
        let (kind, n, barriers) = unsafe {
            let group = groups.add(i * 16);
            (
                group.cast::<u32>().read_unaligned(),
                group.add(4).cast::<u32>().read_unaligned(),
                group.add(8).cast::<usize>().read_unaligned() as *const u8,
            )
        };
        kind == GLOBAL
            && !barriers.is_null()
            && n <= MOST
            && (0..n as usize).any(|j| {
                // SAFETY: the caller's barriers; unaligned reads of their words.
                let w = unsafe { barriers.add(j * 16).cast::<[u32; 4]>().read_unaligned() };
                w[3] & crate::indirect::straight::INDIRECT_ARGUMENT != 0 && needs_wait(w[0], w[1], w[2], w[3])
            })
    })
}

/// Diagnostics: the shapes of the groups the title makes, each once (type,
/// count, the first barrier's four words), to check the layout above against
/// the title's own bytes.
///
/// # Safety
/// As [`wait_needed`].
#[cfg(feature = "diagnostics")]
pub(crate) unsafe fn note_shapes(count: u32, groups: *const u8) {
    static SEEN: std::sync::Mutex<Vec<(u32, u32, [u32; 4])>> = std::sync::Mutex::new(Vec::new());
    if groups.is_null() || count == 0 || count > MOST {
        return;
    }
    for i in 0..count as usize {
        // SAFETY: the caller's groups; unaligned reads of plain words.
        let shape = unsafe {
            let group = groups.add(i * 16);
            let kind = group.cast::<u32>().read_unaligned();
            let n = group.add(4).cast::<u32>().read_unaligned();
            let barriers = group.add(8).cast::<usize>().read_unaligned() as *const u8;
            let words = if barriers.is_null() {
                [0; 4]
            } else {
                barriers.cast::<[u32; 4]>().read_unaligned()
            };
            (kind, n, words)
        };
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() < 96 && !seen.contains(&shape) {
            seen.push(shape);
            tracing::info!(
                kind = shape.0,
                barriers = shape.1,
                sync_before = format_args!("{:#x}", shape.2[0]),
                sync_after = format_args!("{:#x}", shape.2[1]),
                access_before = format_args!("{:#x}", shape.2[2]),
                access_after = format_args!("{:#x}", shape.2[3]),
                waits = needs_wait(shape.2[0], shape.2[1], shape.2[2], shape.2[3]),
                "an enhanced barrier group's shape"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPUTE: u32 = 0x80;
    const ALL: u32 = 0x1;
    const SRV: u32 = 0x80;
    const COPY_DEST: u32 = 0x400;
    const COPY_SOURCE: u32 = 0x800;

    /// A group's bytes: the type, the count and the pointer to `barriers`.
    fn group(kind: u32, n: u32, barriers: *const u8) -> Vec<u8> {
        let mut g = Vec::new();
        g.extend(kind.to_le_bytes());
        g.extend(n.to_le_bytes());
        g.extend((barriers as usize).to_le_bytes());
        g
    }

    fn words(w: [u32; 4]) -> Vec<u8> {
        w.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn what_an_unordered_write_leaves_is_waited_for() {
        assert!(needs_wait(
            COMPUTE,
            COMPUTE,
            UNORDERED_ACCESS,
            UNORDERED_ACCESS
        ));
        assert!(needs_wait(COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV));
        assert!(needs_wait(
            ALL,
            ALL,
            UNORDERED_ACCESS | COPY_SOURCE,
            NO_ACCESS
        ));
    }

    #[test]
    fn reads_before_a_write_are_waited_for() {
        // A shader writes a buffer an earlier one reads: the old unordered
        // access barrier was the only thing between them.
        assert!(needs_wait(COMPUTE, COMPUTE, SRV, UNORDERED_ACCESS));
        assert!(needs_wait(COMPUTE, COMPUTE, COPY_SOURCE, COPY_DEST));
    }

    #[test]
    fn reads_after_reads_wait_for_nothing() {
        assert!(!needs_wait(COMPUTE, COMPUTE, SRV, SRV));
        assert!(!needs_wait(0x200, COMPUTE, COPY_DEST, SRV));
        assert!(!needs_wait(COMPUTE, COMPUTE, SRV, NO_ACCESS));
    }

    #[test]
    fn nothing_before_waits_for_nothing() {
        assert!(!needs_wait(0, COMPUTE, NO_ACCESS, UNORDERED_ACCESS));
        assert!(!needs_wait(0, ALL, 0, 0));
    }

    #[test]
    fn what_is_not_understood_waits() {
        // Common access with work before it, no access after, a bit D3D12
        // does not define, split barriers.
        assert!(needs_wait(COMPUTE, COMPUTE, 0, SRV));
        assert!(needs_wait(COMPUTE, COMPUTE, SRV, 0));
        assert!(needs_wait(COMPUTE, COMPUTE, SRV | 0x0100_0000, SRV));
        assert!(needs_wait(COMPUTE, COMPUTE, SRV, SRV | 0x0100_0000));
        assert!(needs_wait(COMPUTE | 0x0400_0000, COMPUTE, SRV, SRV));
        assert!(needs_wait(COMPUTE, SYNC_SPLIT, SRV, NO_ACCESS));
        assert!(needs_wait(SYNC_SPLIT, COMPUTE, NO_ACCESS, SRV));
    }

    #[test]
    fn a_group_waits_if_any_barrier_in_it_does() {
        let quiet = words([COMPUTE, COMPUTE, SRV, SRV]);
        let loud = words([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV]);
        let one = |kind, bytes: &[u8], n| group(kind, n, bytes.as_ptr());
        // SAFETY: groups built here, with the barriers they point to.
        unsafe {
            assert!(!wait_needed(1, one(GLOBAL, &quiet, 1).as_ptr()));
            assert!(wait_needed(1, one(GLOBAL, &loud, 1).as_ptr()));
            let both = [quiet.clone(), loud.clone()].concat();
            assert!(wait_needed(1, one(GLOBAL, &both, 2).as_ptr()));
            let neither = [quiet.clone(), quiet.clone()].concat();
            assert!(!wait_needed(1, one(GLOBAL, &neither, 2).as_ptr()));
        }
    }

    #[test]
    fn buffer_barriers_are_forty_bytes_apart() {
        // The second barrier's words only line up at +40: a read at another
        // stride sees the first one's resource pointer and offset.
        let mut bytes = Vec::new();
        for w in [
            [COMPUTE, COMPUTE, SRV, SRV],
            [COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV],
        ] {
            bytes.extend(words(w));
            bytes.extend([0xffu8; 24]);
        }
        let g = group(BUFFER, 2, bytes.as_ptr());
        // SAFETY: a group built here, with the barriers it points to.
        assert!(unsafe { wait_needed(1, g.as_ptr()) });
        let g = group(BUFFER, 1, bytes.as_ptr());
        // SAFETY: as above, the first barrier alone.
        assert!(!unsafe { wait_needed(1, g.as_ptr()) });
    }

    #[test]
    fn texture_groups_of_many_wait() {
        let quiet = words([COMPUTE, COMPUTE, SRV, SRV]);
        let mut bytes = quiet.clone();
        bytes.resize(128, 0);
        // SAFETY: groups built here, with the barriers they point to.
        unsafe {
            assert!(!wait_needed(1, group(TEXTURE, 1, bytes.as_ptr()).as_ptr()));
            assert!(wait_needed(1, group(TEXTURE, 2, bytes.as_ptr()).as_ptr()));
        }
    }

    #[test]
    fn texture_barriers_are_sixty_four_bytes_apart() {
        // The second barrier's words only line up at +64.
        let mut bytes = words([0x40, 0x40, 0x8, 0x8]);
        bytes.resize(64, 0);
        bytes.extend(words([0x40, 0x1000, 0x8, 0x10]));
        bytes.resize(128, 0);
        // SAFETY: two barriers of 64 bytes built here.
        assert!(unsafe { all_shapes(bytes.as_ptr(), 2) });
        bytes[64] = 0;
        // SAFETY: as above.
        assert!(!unsafe { all_shapes(bytes.as_ptr(), 2) });
    }

    #[test]
    fn texture_clean_elides_non_uav_and_keeps_uav() {
        // Non-UAV texture barriers need no global UAV drain.
        assert!(!texture_barrier_needs_uav_wait([0x40, 0x1000, 0x8, 0x80])); // RT -> SRV
        assert!(!texture_barrier_needs_uav_wait([0x1000, 0x40, 0x80, 0x8])); // SRV -> RT
        assert!(!texture_barrier_needs_uav_wait([0x20, 0x1000, 0x20, 0x80])); // DEPTH -> SRV
        assert!(!texture_barrier_needs_uav_wait([0x0, 0x40, NO_ACCESS, 0x8])); // NONE -> RT
        assert!(!texture_barrier_needs_uav_wait([0x40, 0x40, 0x8, 0x8])); // RT -> RT
        assert!(!texture_barrier_needs_uav_wait([0x40, 0x1000, 0x8, 0x10])); // RT -> UAV (transition)
        // UAV barriers and unknown/COMMON states must still wait.
        assert!(texture_barrier_needs_uav_wait([0x1000, 0x1000, 0x10, 0x10])); // UAV -> UAV
        assert!(texture_barrier_needs_uav_wait([0x1000, 0x1000, 0x10, 0x80])); // UAV -> SRV
        assert!(texture_barrier_needs_uav_wait([0x1000, 0x1000, 0x80, 0x10])); // SRV -> UAV
        assert!(texture_barrier_needs_uav_wait([0x1000, 0x1000, 0, 0x80])); // COMMON -> SRV
    }

    #[test]
    fn what_cannot_be_read_waits() {
        let quiet = words([COMPUTE, COMPUTE, SRV, SRV]);
        // SAFETY: groups built here; a null group and big counts are not
        // read.
        unsafe {
            assert!(wait_needed(1, std::ptr::null()));
            assert!(wait_needed(0, quiet.as_ptr()));
            assert!(wait_needed(MOST + 1, quiet.as_ptr()));
            assert!(wait_needed(1, group(7, 1, quiet.as_ptr()).as_ptr()));
            assert!(wait_needed(1, group(GLOBAL, 1, std::ptr::null()).as_ptr()));
            assert!(wait_needed(
                1,
                group(GLOBAL, MOST + 1, quiet.as_ptr()).as_ptr()
            ));
        }
    }

    /// A buffer barrier's 40 bytes: the words, the resource, offset, size.
    fn buffer(w: [u32; 4], resource: u64) -> Vec<u8> {
        let mut b = words(w);
        b.extend(resource.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(u64::MAX.to_le_bytes());
        b
    }

    fn planned(kind: u32, n: u32, bytes: &[u8]) -> Plan {
        let g = group(kind, n, bytes.as_ptr());
        // SAFETY: a group built here, with the barriers it points to.
        unsafe { plan(1, g.as_ptr()) }
    }

    /// The buffer barrier shapes the title's logs show (4/12, many runs), as the title's state table makes them:
    /// what publishes to the front end and what leaves a buffer writable.
    #[test]
    fn the_title_publishes_only_with_execute_indirect_after_the_producers() {
        let s = |w: [u32; 4]| Scoped { resource: 1, sync_before: w[0], sync_after: w[1], access_before: w[2], access_after: w[3] };
        // Unordered access to indirect: publishes, readable only.
        let a = s([0x1000, 0x800, 0x10, 0x200]);
        assert!(a.publishes() && !a.writable());
        // To indirect and shader resource: the same.
        let b = s([0x1000, 0x1800, 0x10, 0x280]);
        assert!(b.publishes() && !b.writable());
        // To indirect, shader resource and unordered access: publishes, and a shader may write after it.
        let c = s([0x1000, 0x1880, 0x10, 0x290]);
        assert!(c.publishes() && c.writable());
        // Unordered access to unordered access, and leaving indirect: publish nothing.
        assert!(!s([0x1000, 0x1000, 0x10, 0x10]).publishes());
        assert!(!s([0x800, 0x1000, 0x200, 0x10]).publishes());
        assert!(!s([0x1800, 0x1000, 0x210, 0x10]).publishes());
        // Indirect access without the stage, or without the stage that produces before it: nothing.
        assert!(!s([0x1000, 0x1000, 0x10, 0x200]).publishes());
        assert!(!s([0x200, 0x800, 0x400, 0x200]).publishes());
    }

    #[test]
    fn every_buffer_barrier_of_a_call_is_listed_and_an_unreadable_one_voids_the_list() {
        let mut bytes = buffer([0x1000, 0x800, 0x10, 0x200], 7);
        bytes.extend(buffer([0x800, 0x1000, 0x200, 0x10], 9));
        let g = group(BUFFER, 2, bytes.as_ptr());
        // SAFETY: a group built here, with the barriers it points to.
        let all = unsafe { all_buffers(1, g.as_ptr()) }.expect("readable");
        assert_eq!(all.iter().map(|s| s.resource).collect::<Vec<_>>(), [7, 9]);
        assert!(all[0].publishes() && !all[1].publishes());
        // A bit the buffer cannot have (render target), or no resource: not readable.
        let odd = buffer([0x1000, 0x800, 0x10, 0x8], 7);
        // SAFETY: as above.
        assert!(unsafe { all_buffers(1, group(BUFFER, 1, odd.as_ptr()).as_ptr()) }.is_none());
        let none = buffer([0x1000, 0x800, 0x10, 0x200], 0);
        // SAFETY: as above.
        assert!(unsafe { all_buffers(1, group(BUFFER, 1, none.as_ptr()).as_ptr()) }.is_none());
        // Nothing to read is an empty list, not an unreadable one.
        // SAFETY: a null group is not read.
        assert_eq!(unsafe { all_buffers(0, std::ptr::null()) }.map(|v| v.len()), Some(0));
    }

    #[test]
    fn only_a_waiting_barrier_that_names_indirect_reads_is_named() {
        let named = |b: &[u8]| {
            let g = group(BUFFER, 1, b.as_ptr());
            // SAFETY: a group built here, with the barrier it points to.
            unsafe { naming(1, g.as_ptr()) }
        };
        const INDIRECT: u32 = 0x200;
        assert_eq!(named(&buffer([COMPUTE, 0x800, UNORDERED_ACCESS, INDIRECT], 0x1000)).len(), 1);
        assert!(named(&buffer([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV], 0x1000)).is_empty());
        // Reads before it: no wait, nothing to make visible.
        assert!(named(&buffer([COMPUTE, 0x800, SRV, INDIRECT], 0x1000)).is_empty());
    }

    #[test]
    fn a_loud_buffer_barrier_becomes_a_scoped_one() {
        let b = buffer([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV], 0x1000);
        assert_eq!(
            planned(BUFFER, 1, &b),
            Plan::Buffers(vec![Scoped {
                resource: 0x1000,
                sync_before: COMPUTE,
                sync_after: COMPUTE,
                access_before: UNORDERED_ACCESS,
                access_after: SRV,
            }])
        );
    }

    #[test]
    fn scoped_barriers_send_all_without_other_sync_bits() {
        let b = buffer([ALL | COMPUTE, ALL | 0x800, UNORDERED_ACCESS, 0x200], 0x1000);
        let Plan::Buffers(scoped) = planned(BUFFER, 1, &b) else { panic!("not scoped") };
        assert_eq!(scoped[0].sync_before, ALL);
        assert_eq!(scoped[0].sync_after, ALL);
        assert!(scoped[0].publishes());
        // Unknown and split bits cannot be made precise by dropping them.
        let invalid = buffer([ALL | SYNC_SPLIT, ALL, UNORDERED_ACCESS, SRV], 0x1000);
        assert_eq!(planned(BUFFER, 1, &invalid), Plan::Global);
    }

    #[test]
    fn quiet_buffer_barriers_stay_quiet_and_loud_ones_are_kept_apart() {
        let quiet = buffer([COMPUTE, COMPUTE, SRV, SRV], 0x1000);
        assert_eq!(planned(BUFFER, 1, &quiet), Plan::Quiet);
        // Only the one that waits is scoped.
        let loud = buffer([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV], 0x2000);
        let both = [quiet, loud].concat();
        let Plan::Buffers(scoped) = planned(BUFFER, 2, &both) else { panic!("not scoped") };
        assert_eq!(scoped.iter().map(|s| s.resource).collect::<Vec<_>>(), [0x2000]);
    }

    #[test]
    fn global_and_texture_groups_that_wait_stay_global() {
        let loud = words([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV]);
        assert_eq!(planned(GLOBAL, 1, &loud), Plan::Global);
        let mut texture = loud.clone();
        texture.resize(128, 0);
        assert_eq!(planned(TEXTURE, 1, &texture), Plan::Global);
    }

    #[test]
    fn what_a_buffer_cannot_say_keeps_the_global_barrier() {
        let one = |w: [u32; 4], resource| planned(BUFFER, 1, &buffer(w, resource));
        // No resource named, split barriers, bits D3D12 does not define,
        // accesses no buffer has (render target), common access, no access
        // after: all of them the global barrier.
        assert_eq!(one([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV], 0), Plan::Global);
        assert_eq!(one([COMPUTE, SYNC_SPLIT, UNORDERED_ACCESS, NO_ACCESS], 1), Plan::Global);
        assert_eq!(one([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV | 0x0100_0000], 1), Plan::Global);
        assert_eq!(one([COMPUTE, COMPUTE, UNORDERED_ACCESS | 0x8, SRV], 1), Plan::Global);
        assert_eq!(one([COMPUTE, COMPUTE, 0, SRV], 1), Plan::Global);
        assert_eq!(one([ALL, ALL, UNORDERED_ACCESS | COPY_SOURCE, NO_ACCESS], 1), Plan::Global);
        // One such barrier among scoped ones: the whole call.
        let both = [
            buffer([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV], 1),
            buffer([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV], 0),
        ]
        .concat();
        assert_eq!(planned(BUFFER, 2, &both), Plan::Global);
    }

    #[test]
    fn a_global_group_among_buffer_groups_makes_the_call_global() {
        let b = buffer([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV], 7);
        let loud = words([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV]);
        let groups = [group(BUFFER, 1, b.as_ptr()), group(GLOBAL, 1, loud.as_ptr())].concat();
        // SAFETY: groups built here, with the barriers they point to.
        assert_eq!(unsafe { plan(2, groups.as_ptr()) }, Plan::Global);
        // (A quiet global group is no obstacle.)
        let quiet = words([COMPUTE, COMPUTE, SRV, SRV]);
        let groups = [group(BUFFER, 1, b.as_ptr()), group(GLOBAL, 1, quiet.as_ptr())].concat();
        // SAFETY: as above.
        assert!(matches!(unsafe { plan(2, groups.as_ptr()) }, Plan::Buffers(s) if s.len() == 1));
    }

    #[test]
    fn many_buffers_are_one_global_barrier() {
        let one = buffer([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV], 5);
        let many = one.repeat(MOST_PRECISE + 1);
        assert_eq!(planned(BUFFER, (MOST_PRECISE + 1) as u32, &many), Plan::Global);
        let fits = one.repeat(MOST_PRECISE);
        assert!(matches!(planned(BUFFER, MOST_PRECISE as u32, &fits), Plan::Buffers(_)));
    }

    #[test]
    fn plans_agree_with_what_waits() {
        // Quiet exactly where `wait_needed` says no wait; unreadable calls global.
        let quiet = words([COMPUTE, COMPUTE, SRV, SRV]);
        assert_eq!(planned(GLOBAL, 1, &quiet), Plan::Quiet);
        // SAFETY: a null group and big counts are not read.
        unsafe {
            assert_eq!(plan(1, std::ptr::null()), Plan::Global);
            assert_eq!(plan(MOST + 1, quiet.as_ptr()), Plan::Global);
        }
    }

    #[test]
    fn scoped_barriers_survive_the_thin_recorder_words() {
        let s = Scoped {
            resource: 0xdead_beef_0000,
            sync_before: COMPUTE,
            sync_after: ALL,
            access_before: UNORDERED_ACCESS,
            access_after: SRV | COPY_SOURCE,
        };
        assert_eq!(Scoped::from_words(&s.to_words()), Some(s));
        assert_eq!(Scoped::from_words(&[1, 2]), None);
    }

    #[test]
    fn a_group_of_none_waits_for_nothing_it_names() {
        // Several groups: one loud one is enough.
        let quiet = words([COMPUTE, COMPUTE, SRV, SRV]);
        let loud = words([COMPUTE, COMPUTE, UNORDERED_ACCESS, SRV]);
        let groups = [
            group(GLOBAL, 1, quiet.as_ptr()),
            group(BUFFER, 1, loud.as_ptr()),
        ]
        .concat();
        // SAFETY: groups built here, with the barriers they point to.
        assert!(unsafe { wait_needed(2, groups.as_ptr()) });
        // SAFETY: as above, the first group alone.
        assert!(!unsafe { wait_needed(1, groups.as_ptr()) });
    }
}
