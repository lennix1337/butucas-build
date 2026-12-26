//! The pass that uploads textures picked by index before a shader asks for them, and the extra pass
//! before a draw of the title's decoration bake (`early_textures`, `flush_for_bake`, `bring_bake_sources`).
//! Runs on the list threads during preparation of a draw; the budgets are per frame.
//! Must not wait for the card: the title's watchdog stands behind these threads.
//! Neighbours: `heap_textures.rs` (the per-slot texture pass), `descriptor/host/queue.rs` (due slots).

use super::*;

/// The milliseconds of every frame the pass that uploads textures picked
/// by index takes before a shader that picks by index has asked for it
/// (`VICTORY_EARLY_TEXTURES_MS`, 12; 0: never, as before), and the
/// milliseconds it may take just before a draw of the title's decoration
/// bake (`VICTORY_BAKE_TEXTURES_MS`, 1500; 0: nothing special).
///
/// The pass ran only from the first world frame on, where it met some
/// 24,000 slots at once and needed 60-80 frames for them. The title bakes
/// its characters' skin and decorations into textures of its own while it
/// loads, 159-1,165 frames before that (runs 156-174), with a pixel shader
/// that picks its sources by index: whatever was not on the card then was
/// baked as nothing, once, for the run. On the console a texture is there
/// when its bytes are.
fn early_budgets() -> (u64, u64) {
    static MS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        let ms = |name: &str, default: u64| {
            std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default)
        };
        (ms("VICTORY_EARLY_TEXTURES_MS", 12), ms("VICTORY_BAKE_TEXTURES_MS", 1500))
    })
}

/// Whether a draw of the title's bake finds the textures it picks by index
/// as title memory has them at that moment (`VICTORY_BAKE_EXACT=0`: as the
/// pass leaves them, as before). The pass looks at a slot whose memory was
/// written or mapped a frame or two later, by when the rest of it has
/// landed, and at one uploaded whole a few frames later again, for a title
/// that fills memory unnoticed: a bake in between took the bytes from before
/// (another texture's), and what it bakes stays: coloured specks all over
/// the waitress's face for the whole diner scene (run n01), none in other
/// runs. So the pass ahead of a bake takes those slots too, and its uploads
/// wait for title memory that is being remapped (`crate::texture` `BAKING`).
fn bake_exact() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_EXACT").is_none_or(|v| v != "0"))
}

/// Whether a texture found changed with nothing to tell of it is looked at
/// again in the next frame (`VICTORY_RECHECK_SOON=0`: after four, as
/// before).
pub(super) fn recheck_soon() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RECHECK_SOON").is_none_or(|v| v != "0"))
}

/// Frames ahead the pass before a bake takes slots from that are due only
/// then ([`bake_exact`]): those of notices (1 and 2), and the first looks
/// again ([`RECHECK_FRAMES`]), these at the frame's first bake alone (a
/// look reads 48 KiB, and a frame bakes up to sixteen times).
pub(super) const BAKE_AHEAD: [u64; 2] = [12, 2];

/// What [`crate::descriptor::host::HostHeap::texture_news`] said when the
/// pass before a bake last served all there was, plus one (0: it did not):
/// until something is new, the next bakes of the frame need no pass.
pub(super) static BAKE_SERVED: AtomicU64 = AtomicU64::new(0);

/// The counts [`State::bring_bake_sources`] keeps, since the start: bake
/// draws; sources found; of them, already what title memory holds; slots
/// that showed another view; textures without a host copy yet; host
/// written textures published; sources whose memory is not mapped; host
/// copies that held other bytes; uploads that could not be made.
const BAKE_SOURCE_COUNTS: usize = 9;
static BAKE_SOURCES: [AtomicU64; BAKE_SOURCE_COUNTS] = [const { AtomicU64::new(0) }; BAKE_SOURCE_COUNTS];

/// The records of its decorations a bake reads ([`State::bake_sources`]),
/// from the words of a constant buffer of its: the first and the end record
/// at byte 0x78, if they make a range of at most 256 records.
pub(super) fn bake_record_range(constants: &[u32]) -> Option<(u32, u32)> {
    const RANGE_AT: usize = 0x78 / 4;
    const MOST_RECORDS: u32 = 256;
    match constants.get(RANGE_AT..RANGE_AT + 2) {
        Some(&[first, end]) if end > first && end - first <= MOST_RECORDS => Some((first, end)),
        _ => None,
    }
}

/// The slot numbers among `words` (each once, in the order they come: the
/// constants' first, at most 1,024): those not 0 that `names_texture` says
/// hold a texture view.
pub(super) fn bake_candidates(words: Vec<u32>, names_texture: impl Fn(u32) -> bool) -> Vec<u32> {
    const MOST_SOURCES: usize = 1024;
    let mut seen = std::collections::HashSet::new();
    words
        .into_iter()
        .filter(|&w| w != 0 && seen.insert(w) && names_texture(w))
        .take(MOST_SOURCES)
        .collect()
}

/// Says why a bake's source could not be brought up to date (the first
/// 64 times): the bake reads it as it stands.
fn bake_source_failed(index: u32, view: &View, why: &str) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 64 {
        let text: String = format!("{view:?}").chars().take(200).collect();
        tracing::warn!(slot = index, frame = crate::frame::current(), id = "E-GPU-DRAW-DECORATION-BAKE-S-SOURCE", "a decoration bake's source was not brought up to date: {why}; {text}");
    }
}

/// Adds one bake's counts to [`BAKE_SOURCES`] and says them: every bake
/// that found a source not up to date (the first 256), and the totals at
/// bakes 1, 2, 4, 8 ...
fn note_bake_sources(frame: u64, n: [u64; BAKE_SOURCE_COUNTS]) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let all: Vec<u64> = BAKE_SOURCES
        .iter()
        .zip(n)
        .map(|(total, one)| total.fetch_add(one, Ordering::Relaxed) + one)
        .collect();
    let stale = n[3] + n[4] + n[7] + n[5];
    if stale > 0 && SAID.fetch_add(1, Ordering::Relaxed) < 256 {
        tracing::info!(
            frame,
            sources = n[1],
            current = n[2],
            showed_another_view = n[3],
            no_host_copy = n[4],
            other_bytes = n[7],
            host_written_published = n[5],
            not_mapped = n[6],
            failed = n[8],
            "a decoration bake's sources were not what title memory holds: brought up to date before the bake (VICTORY_BAKE_SOURCES=0: not)"
        );
    }
    if all[0].is_power_of_two() {
        tracing::info!(
            bakes = all[0],
            sources = all[1],
            current = all[2],
            showed_another_view = all[3],
            no_host_copy = all[4],
            other_bytes = all[7],
            host_written_published = all[5],
            not_mapped = all[6],
            failed = all[8],
            "decoration bakes' sources, since the start"
        );
    }
}

/// Free-threaded wrapper around a reusable upload-only [`HostList`] protected
/// by [`BAKE_UPLOAD`]. D3D12 command allocators, lists, and retained COM
/// resources are free-threaded when externally synchronized.
struct BakeList {
    list: HostList,
    /// The flight the list is in, or 0: it may be recorded into.
    flown: u64,
    /// Host copies the flight writes, held until it has run.
    keep: Vec<std::sync::Arc<crate::resource::HostTexture>>,
}
// SAFETY: accessed exclusively under `BAKE_UPLOAD`'s mutex.
unsafe impl Send for BakeList {}

/// Serializes one-shot ped/decoration bake uploads across concurrent
/// `VICTORY_THIN=1` recording threads and owns the reusable upload-only host
/// command lists: one, plus one for each upload still in the air.
static BAKE_UPLOAD: std::sync::Mutex<Vec<BakeList>> = std::sync::Mutex::new(Vec::new());

/// The upload lists kept with `VICTORY_BAKE_LISTS_GROW=0`: with all of them in the air they are
/// waited for. With it on (read once) more are made instead, one for each upload still in the air:
/// the wait was for everything in the line, not for one list (44 waits of 12.5 ms at p50 in 195 s
/// of records of 24/12, each a list thread standing with the line behind it). Not run in the game.
const BAKE_LISTS: usize = 8;

/// Lets go what the upload lists whose flights have run held.
fn recycle_bake_lists(lists: &mut [BakeList]) {
    let finished = crate::host::submissions().1;
    for b in lists.iter_mut().filter(|b| b.flown != 0 && b.flown <= finished) {
        b.list.reset();
        b.keep.clear();
        b.flown = 0;
    }
}

/// The place in `lists` of one that may be recorded into.
fn free_bake_list(lists: &mut Vec<BakeList>, gpu: &crate::host::Host) -> Option<usize> {
    recycle_bake_lists(lists);
    if let Some(free) = lists.iter().position(|b| b.flown == 0) {
        return Some(free);
    }
    if lists.len() < BAKE_LISTS || crate::toggled!("VICTORY_BAKE_LISTS_GROW") {
        match gpu.new_list() {
            Ok(list) => {
                if lists.len() >= BAKE_LISTS {
                    crate::tally!("bake.lists_past_the_kept", 1);
                }
                lists.push(BakeList { list, flown: 0, keep: Vec::new() });
                return Some(lists.len() - 1);
            }
            Err(e) => tracing::warn!(error = %e, id = "E-GPU-DRAW-HOST-LIST-SYNCHRONOUS-BAKE", "no host list for synchronous bake uploads"),
        }
    }
    if lists.is_empty() {
        return None;
    }
    // All of them in the air: the list thread stands for the whole line.
    crate::tally!("bake.lists_full", 1);
    crate::host::settle_for_fence();
    recycle_bake_lists(lists);
    lists.iter().position(|b| b.flown == 0)
}

/// Whether a bake draw waits only where a slot it picks from has to be
/// pointed elsewhere (`VICTORY_BAKE_WAIT_SOURCES=1`, off): the other slots the
/// flush and the pass publish with it are then shown when the upload has run,
/// as those of any list, and the flush settles nothing. It is off because it
/// relies wholly on [`State::bake_sources`] finding every slot the draw
/// reads, which the flush's settle and the wait for any moved slot do not,
/// and a wrong bake stays on a face for the scene. The count
/// `bake.waited_for_others_only` says what it would save.
/// (Without use where the slots are written behind the card, [`bake_behind`].)
fn wait_sources_only() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_WAIT_SOURCES").is_some_and(|v| v == "1"))
}

/// Whether a slot a bake has to have pointed elsewhere is written at a point
/// of the queue behind the lists in the air, with nobody standing for the card
/// ([`crate::host::Host::behind_the_card`]; `VICTORY_BAKE_BEHIND=0`: the list
/// thread stands for the card and writes it, as before, which was 5 to 40 ms
/// at a bake with new textures). The lists sent before read what the slot
/// held; the bake's list and all after it start when the slot is written,
/// which is after the upload. Not with a compute queue, whose lists the point
/// does not hold, nor where the upload itself is waited for.
fn bake_behind() -> bool {
    crate::toggled!("VICTORY_BAKE_BEHIND")
        && crate::host::late()
        && crate::host::relay()
        && crate::toggled!("VICTORY_SYNC_FLOWN")
        && !crate::host::compute_queue_in_use()
}

/// Pending descriptor publications for a bake's upload pass: slots stay on
/// `neutral()` (or their previous compatible view) until the dedicated upload
/// list has finished executing on the host GPU.
pub(super) struct BakeSync {
    /// The slots the bake draw picks from ([`State::bring_bake_sources`]).
    sources: Vec<(u32, u64, u64)>,
    pub(super) publish: Vec<(u32, u64, u64)>,
    pub(super) keep: Vec<std::sync::Arc<crate::resource::HostTexture>>,
}

/// The pixel shaders of the title's decoration bake, by the first 16 hex digits
/// of their hash as the frame listings print it (`draw.bake_pixel` of the
/// title's facts, [`victory_core::title`]; none without them). They draw into
/// a 256x256 corner of 2048x2048 targets and name no texture in a table. Made
/// once: asked at every draw of a pipeline not yet judged.
pub(crate) fn bake_pixel_shaders() -> &'static [&'static str] {
    static LIST: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| victory_core::title::list("draw.bake_pixel"))
}

/// Geometry stages shared by every ped texture compositor / decoration bake
/// permutation (a fullscreen-triangle ped baker and a decoration projection
/// mesh program; `draw.bake_geometry`), catching pixel-shader permutations
/// beyond [`bake_pixel_shaders`].
fn bake_geometry_shaders() -> &'static [&'static str] {
    static LIST: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| victory_core::title::list("draw.bake_geometry"))
}

/// Since the start: early runs of the texture pass, and those of them
/// made for a bake draw.
pub(crate) static EARLY_TEXTURE_PASSES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

impl State {
    /// Ensures textures claimed by background copy-queue uploads
    /// (`VICTORY_UPLOAD_AHEAD=1`) or deferred behind the `neutral()` gray
    /// stand-in (`VICTORY_SHOW_AFTER=1` / `shows_other`) have finished
    /// uploading and flipped to their real descriptors before a one-shot
    /// decoration bake draw samples them.
    ///
    /// One settle, for what is in the air when the bake comes: a settle
    /// sends nothing, so flips of lists not yet submitted stay pending
    /// however often it is made (they are promoted below), and it holds no
    /// lock while it waits (`VICTORY_SETTLE_UNLOCKED`), so another would
    /// wait for whatever was submitted meanwhile, without end; and flips of
    /// unsubmitted lists alone call for none. A flip whose
    /// list is submitted during the wait needs none: the wait that follows
    /// in [`State::early_textures`] lands behind that list, and
    /// [`State::bring_bake_sources`] publishes its slot after it.
    fn flush_for_bake(
        &self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
    ) {
        static RESCUED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
        let drained = crate::texture::ahead::drain();
        // (Behind the card, the flips in the air are shown with the bake's
        // own slots; only views to be made again are stood for here.)
        let settled = match (sync.is_some(), sync.is_some() && bake_behind()) {
            (_, true) => host.remakes_wait(),
            (sync, false) => !(sync && wait_sources_only()),
        } && host.needs_gpu_settle_for_bake();
        if settled {
            crate::tally!("bake.settled", 1);
            crate::host::settle_for_fence();
        }
        let flipped = host.texture_views_remade() + host.texture_slots_flip();
        let pending = host.take_pending_list_flips();
        let mut promoted = 0usize;
        if !pending.is_empty() {
            let this_list = (std::ptr::from_ref(list) as usize, list.epoch());
            let sampled = UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 0,
            };
            for item in pending {
                let (origin, index, handle, key) = (item.origin, item.index(), item.handle(), item.key());
                if !host.slot_still_at(handle, key) {
                    continue;
                }
                let Some(view) = crate::descriptor::view(handle) else {
                    continue;
                };
                if let View::Placed(_, resource, desc) = &view {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let len = crate::resource::placed_bytes(resource).unwrap_or(1);
                    if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                        host.restore_pending_list_flip(item);
                        continue;
                    }
                }
                if sync.is_some() || origin != this_list {
                    let placed = crate::descriptor::host::placed_texture(&view);
                    if let Some(&View::Shader(resource, _)) = placed.as_ref().or(Some(&view)) {
                        let resource = resource as This;
                        let texture = crate::resource::host_resource(resource);
                        let title_fills = texture.is_some_and(crate::texture::title_written);
                        let first = match (&placed, &view) {
                            (Some(_), View::Placed(_, _, desc)) => crate::resource::first_mip(desc),
                            _ => 0,
                        };
                        if let (Some(sync), Some(copy)) = (sync.as_deref_mut(), crate::resource::host_copy(resource)) {
                            sync.keep.push(copy);
                        }
                        if title_fills
                            && !crate::texture::ahead::there(resource)
                            && (sync.is_some() || !crate::texture::unchanged(resource, first))
                        {
                            let was_staged = crate::texture::is_staged(resource);
                            let _ = crate::residency::take_staging_deferred();
                            readable(list, sampled.kind, &view);
                            let failed = crate::residency::take_staging_deferred() || crate::residency::upload_refused();
                            if !was_staged {
                                crate::texture::unstage(resource);
                            }
                            if failed {
                                host.restore_pending_list_flip(item);
                                continue;
                            }
                        }
                    }
                }
                if let Some(sync) = sync.as_deref_mut() {
                    sync.publish.push((index, handle, key));
                } else {
                    let _ = host.mirror(index, handle, true);
                }
                promoted += 1;
            }
        }
        if drained > 0 || settled || flipped > 0 || promoted > 0 {
            let n = RESCUED[0].fetch_add(1, Ordering::Relaxed) + 1;
            let all_drained = RESCUED[1].fetch_add(drained as u64, Ordering::Relaxed) + drained as u64;
            let all_flipped = RESCUED[2].fetch_add(flipped as u64, Ordering::Relaxed) + flipped as u64;
            let all_promoted = RESCUED[3].fetch_add(promoted as u64, Ordering::Relaxed) + promoted as u64;
            if n.is_power_of_two() {
                tracing::info!(
                    frame = crate::frame::current(),
                    flushes = n,
                    drained_ahead = all_drained,
                    flipped = all_flipped,
                    promoted_from_lists = all_promoted,
                    settled,
                    "flushed deferred texture stand-ins before decoration bake"
                );
            }
        }
    }

    /// Whether a graphics draw is a one-shot texture compositor / decoration
    /// bake whose bindless texture inputs must be flushed and up to date
    /// before recording the draw. Matches known bake pixel/geometry shaders
    /// and structurally detects depth-less 4+ MRT square atlas bakes
    /// (`>= 512x512`) so unseen NPC/head/clothing shader permutations never
    /// bake `neutral()` or `null` stand-ins into permanent ped textures.
    /// The lists name the title's own containers; a pipeline made from pieces
    /// is taken for its program (`Shader::is`).
    fn is_bake_draw(&self, p: &HostPipeline) -> bool {
        let by_shader = || {
            p.stages.iter().any(|s| {
                bake_pixel_shaders().iter().chain(bake_geometry_shaders()).any(|h| s.shader.is(h))
            })
        };
        // Nine string compares a stage at every graphics draw, asked once a pipeline
        // (`VICTORY_EARLY_QUICK=0`: at every draw).
        let by_shader = if crate::toggled!("VICTORY_EARLY_QUICK") {
            *p.bake_shader.get_or_init(by_shader)
        } else {
            by_shader()
        };
        if by_shader {
            return true;
        }
        self.depth == 0
            && self.targets.len() >= 4
            && self
                .targets
                .first()
                .and_then(|&t| crate::resource::texture_kind(t as This))
                .is_some_and(|(w, h, _)| w >= 512 && w == u64::from(h))
    }

    /// The title slots a draw of the title's bake can pick textures from.
    ///
    /// The bake programs (the decoration bake and blend programs,
    /// from their native code) name no texture in a table: the skin's own
    /// texture is the heap slot at byte 0x20 of the constants at table 1,
    /// and each decoration's textures are slots named in its record of the
    /// structured buffer at table 1 (304 bytes a record), the records from
    /// the one the constants hold at 0x78 to the one at 0x7c. So: every
    /// word of the draw's constants (root and table) and of the records of
    /// its buffers that is the number of a slot holding a texture view. The
    /// records of a buffer are those the constants' words at 0x78 and 0x7c
    /// name when they make a range of a few records inside it; else its
    /// first 64 KiB. A word that is a slot number by chance costs one look
    /// at that texture's memory (and its upload if the card's copy is not
    /// what that memory holds).
    fn bake_sources(&self, p: &HostPipeline, heap: &crate::descriptor::Heap) -> Vec<u32> {
        const MOST_BYTES: u64 = 64 << 10;
        let read = |address: u64, len: u64, words: &mut Vec<u32>| {
            let mut bytes = vec![0u8; (len.min(MOST_BYTES) as usize) & !3];
            if !bytes.is_empty() && crate::host::read_into(address as *const u8, &mut bytes) {
                words.extend(bytes.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)));
            }
        };
        let roots = self.roots_ref(false);
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = roots.get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut words = Vec::new();
        // (Vertex or mesh stage, then the pixel stage: the one that samples.)
        let last = p.stages.len().saturating_sub(1);
        for (i, stage) in p.stages.iter().enumerate() {
            let t = stage.translated();
            // Constants first: they say which records the buffers' are.
            let mut range = None;
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Cbv) {
                let Some(View::Constant(address, size)) = entry(u.slot, u.table_offset_dwords) else {
                    continue;
                };
                let from = words.len();
                read(address, u64::from(size), &mut words);
                range = bake_record_range(&words[from..]).or(range);
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Constants) {
                if let Some(Root::Constants(constants)) = roots.get(usize::from(u.slot)) {
                    words.extend_from_slice(constants);
                }
            }
            // The pixel stage's buffers alone: a mesh stage's are vertices and
            // meshlets, whose small integers would name slots by the hundred.
            if i != last {
                continue;
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Srv) {
                let Some((address, len)) = entry(u.slot, u.table_offset_dwords)
                    .as_ref()
                    .and_then(crate::descriptor::host::buffer_range)
                else {
                    continue;
                };
                let stride = u64::from(u.stride);
                match range {
                    Some((first, end)) if stride > 0 && u64::from(end) * stride <= len => {
                        let at = u64::from(first) * stride;
                        read(address + at, u64::from(end - first) * stride, &mut words);
                    }
                    _ => read(address, len, &mut words),
                }
            }
        }
        // (Not a null view: slot 1 and others hold views of no resource,
        // which small numbers among the words name all the time; they were
        // the "failed" sources of the first runs, 588 of 3,720.)
        bake_candidates(words, |w| {
            heap.handle(w).and_then(crate::descriptor::view).as_ref().is_some_and(|view| {
                crate::descriptor::host::is_texture_view(view) && !matches!(view, View::Shader(0, _))
            })
        })
    }

    /// Before a draw of the title's bake: every slot it can pick a texture
    /// from ([`State::bake_sources`]) shows that texture as title memory
    /// holds it now, whatever the pass over the queue got to. That pass
    /// serves due slots newest write first within a budget, refuses new
    /// host copies while the card has no room (and holds such slots back
    /// for about four seconds), and does not look at a slot it served
    /// before unless something told of a change: a bake that ran with one
    /// of its sources missed baked that slot's stand-in (another texture of
    /// the same kind, `VICTORY_KEEP_SHOWN`) or the texture's old bytes, for
    /// good. Here, a source whose host slot is not made from its present
    /// view, or whose host copy was not filled from the bytes its memory
    /// holds now (`crate::texture::unchanged`), is uploaded on `list` (the
    /// bake's own, run before the bake) whatever the card's room and the
    /// pass's budget, and published with the others in `sync`. Returns
    /// the counts for the line ([`BAKE_SOURCES`]). `VICTORY_BAKE_SOURCES=0`:
    /// not done (only the pass, as before).
    fn bring_bake_sources(
        &self,
        list: &HostList,
        p: &HostPipeline,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        sync: &mut BakeSync,
    ) -> Option<[u64; BAKE_SOURCE_COUNTS]> {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_SOURCES").is_none_or(|v| v != "0")) {
            return None;
        }
        let mut n = [0u64; BAKE_SOURCE_COUNTS];
        n[0] = 1;
        for index in self.bake_sources(p, heap) {
            let Some(handle) = heap.handle(index) else { continue };
            let Some((view, key)) = host.prepare_bake_slot(index, handle) else { continue };
            n[1] += 1;
            sync.sources.push((index, handle, key));
            let placed = crate::descriptor::host::placed_texture(&view);
            let resource = match placed.as_ref().or(Some(&view)) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => continue,
            };
            let mut first = 0;
            if let View::Placed(false, desc_words, desc) = &view {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                first = crate::resource::first_mip(desc);
                let len = crate::resource::placed_bytes_from(desc_words, first).unwrap_or(1);
                if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                    // Not there (yet): what the console reads there is no
                    // texture either.
                    n[6] += 1;
                    continue;
                }
            }
            let shown = host.texture_slot_made_from(index, handle);
            let had_copy = crate::resource::made_copy(resource).is_some();
            let Some(texture) = crate::resource::host_resource(resource) else {
                // The host refused it (its creation failed).
                n[8] += 1;
                bake_source_failed(index, &view, "the host has no copy of it (refused)");
                continue;
            };
            // A view placed in the memory of a texture the host writes, in
            // another format (`crate::resource::alias_of`): `readable`
            // copies that texture's texels into it on the host, no upload.
            // (Lighting tables read as R9G9B9E5: 6 to 13 sources a run were
            // counted as failed for want of an upload.)
            if crate::resource::alias_of(resource).is_some() {
                readable(list, ResourceType::Srv, &view);
                n[if shown { 2 } else { 5 }] += 1;
                if !shown {
                    sync.publish.push((index, handle, key));
                }
                continue;
            }
            if !crate::texture::title_written(texture) || crate::texture::host_wrote(resource as usize) {
                // A texture the host renders to, writes or copied into: its
                // contents are the host's own; the slot only has to show it.
                if shown {
                    n[2] += 1;
                } else {
                    n[5] += 1;
                    sync.publish.push((index, handle, key));
                }
                continue;
            }
            // A slot with a flip waiting: its upload is on a list already
            // submitted (during the flush's wait, say), so `readable` would
            // record none; the bake's own wait lands behind that list.
            if (shown || host.flip_waits(index, key)) && crate::texture::unchanged(resource, first) {
                n[2] += 1;
                if !shown {
                    sync.keep.extend(crate::resource::host_copy(resource));
                    sync.publish.push((index, handle, key));
                }
                continue;
            }
            // Why it is not what the bake must read: the slot shows
            // another view; the texture has no host copy yet; its host copy
            // holds other bytes than its memory now.
            n[if !shown { 3 } else if !had_copy { 4 } else { 7 }] += 1;
            // The pass recorded its upload on this list already (with
            // `BAKING`: read exactly at submission): nothing more to do.
            if crate::texture::upload_listed(list, resource, first) {
                sync.publish.push((index, handle, key));
                continue;
            }
            let was_staged = crate::texture::is_staged(resource);
            let _ = crate::residency::take_staging_deferred();
            crate::texture::UPLOAD_STAGED.set(false);
            readable(list, ResourceType::Srv, &view);
            let why = if crate::residency::take_staging_deferred() {
                Some("its staging buffer was deferred")
            } else if crate::residency::upload_refused() {
                Some("uploads are refused for a moment after the host ran out of memory")
            } else if !crate::texture::UPLOAD_STAGED.get() {
                Some("no upload was recorded (no console layout, an XOR mode, or no staging buffer)")
            } else {
                None
            };
            if !was_staged {
                crate::texture::unstage(resource);
            }
            if let Some(why) = why {
                n[8] += 1;
                bake_source_failed(index, &view, why);
                continue;
            }
            if let Some(copy) = crate::resource::host_copy(resource) {
                sync.keep.push(copy);
            }
            sync.publish.push((index, handle, key));
        }
        Some(n)
    }

    /// Runs the pass that uploads textures picked by index
    /// ([`State::heap_textures`]) where nothing has asked for it yet
    /// ([`early_budgets`]): once a frame for a few milliseconds, at the
    /// frame's first draw with a view heap set, and with a larger budget
    /// of its own before every draw whose pixel shader is one of the
    /// title's bake programs. For decoration bakes, uploads go on a dedicated
    /// internal command list that is sent before this returns, so concurrent
    /// `VICTORY_THIN=1` lists can never submit a bake draw ahead of its texture
    /// uploads. A slot pointed elsewhere is published only after the GPU copy
    /// finishes; with every slot already showing what it will, nothing is
    /// waited for.
    pub(super) fn early_textures(&self, list: &HostList, p: &HostPipeline, compute: bool) {
        let (early_ms, bake_ms) = early_budgets();
        if compute || (early_ms == 0 && bake_ms == 0) {
            return;
        }
        let is_bake = bake_ms > 0 && self.is_bake_draw(p);
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        // The milliseconds this frame's bake draws have taken so far: a
        // frame has several, and together they get `bake_ms`.
        static BAKED_MS: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        // The frame's word is read before it is written: every graphics draw of the list
        // threads wrote it, and the line moved between their cores; one write a frame is
        // left. Whoever sees the old frame still swaps, so one thread is first, as before
        // (`VICTORY_EARLY_QUICK=0`: swapped at every draw).
        let first = if crate::toggled!("VICTORY_EARLY_QUICK") {
            FRAME.load(Ordering::Relaxed) != frame && FRAME.swap(frame, Ordering::Relaxed) != frame
        } else {
            FRAME.swap(frame, Ordering::Relaxed) != frame
        };
        if first {
            BAKED_MS.store(0, Ordering::Relaxed);
            // Once a frame, so what a bake's upload held does not stay until the next bake.
            if let Ok(mut lists) = BAKE_UPLOAD.try_lock() {
                recycle_bake_lists(&mut lists);
            }
        }
        if !is_bake && !(first && early_ms > 0) {
            return;
        }
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return;
        };
        let Some(host) = heap.host() else {
            return;
        };
        if is_bake {
            let began = std::time::Instant::now();
            let mut bake_lists = BAKE_UPLOAD.lock().unwrap_or_else(|e| e.into_inner());
            let gpu = crate::host::host();
            let free = gpu.and_then(|gpu| free_bake_list(&mut bake_lists, gpu));
            let exact = bake_exact();
            if let (Some(gpu), Some(free)) = (gpu, free) {
                let bake = &mut bake_lists[free];
                let bake_list = &bake.list;
                let mut sync = BakeSync { publish: Vec::new(), keep: Vec::new(), sources: Vec::new() };
                crate::texture::BAKING.set(exact);
                self.flush_for_bake(bake_list, host, Some(&mut sync));
                let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
                let run_pass = left > 0
                    && (first
                        || !exact
                        || {
                            let (writes, noted) = host.texture_news();
                            noted || BAKE_SERVED.load(Ordering::Relaxed) != writes + 1
                        });
                let mut served = false;
                if run_pass {
                    let n = EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_power_of_two() {
                        let [slots, due, ..] = HEAP_TEXTURES_QUEUE.each_ref().map(|c| c.load(Ordering::Relaxed));
                        tracing::info!(
                            frame,
                            bakes = n,
                            queued_at_the_last_pass = slots,
                            due_at_the_last_pass = due,
                            uploaded_so_far = HEAP_TEXTURES.load(Ordering::Relaxed),
                            "a draw of the title's decoration bake: textures picked by index are uploaded synchronously first (VICTORY_BAKE_TEXTURES_MS=0: not)"
                        );
                    }
                    BAKE_SERVED.store(0, Ordering::Relaxed);
                    PASS_BUDGET.set(Some((left, 2 << 30, true)));
                    served = self.heap_textures(bake_list, heap, host, Some(&mut sync));
                    PASS_BUDGET.set(None);
                }
                // Whatever the pass got to: the slots this very draw picks
                // from are what title memory holds (still uploading with
                // `BAKING`, on the bake's own list).
                if let Some(n) = self.bring_bake_sources(bake_list, p, heap, host, &mut sync) {
                    note_bake_sources(frame, n);
                }
                crate::texture::BAKING.set(false);
                let recorded = bake_list.has_recorded_work();
                let mut flown = 0;
                if recorded {
                    bake_list.close();
                    flown = gpu.execute_unwaited(bake_list);
                }
                // The upload is on the queue before the bake's list is sent,
                // which is all that list and those after it need. A slot
                // pointed elsewhere is another matter: the card reads a
                // descriptor when it runs, so a list already in the air would
                // read the new texture before the upload that went behind it.
                // Only then, or for a view to be made again, is the card
                // stood for; and for a source whose flip still waits (its
                // upload went with another list, or was put off here), which
                // the bake would read on what the slot showed before.
                // (Looked at after the submission, which may have grown a
                // host copy.)
                let moved = |&(index, _, key): &(u32, u64, u64)| !host.bake_slot_published(index, key);
                let any_moved = sync.publish.iter().any(moved);
                let sources_moved = sync.sources.iter().any(|source| {
                    moved(source) && (sync.publish.contains(source) || host.flip_waits(source.0, source.2))
                });
                let remakes = host.remakes_wait();
                let mut wait = remakes || sources_moved || (!wait_sources_only() && any_moved);
                // The same slots written behind the lists in the air instead,
                // with those of the flips still waiting; nobody stands.
                let mut behind = false;
                let mut shown = None;
                if bake_behind() && !remakes && (flown != 0 || !recorded) {
                    let mut wanted: Vec<(u32, u64, u64)> = sync.publish.iter().copied().filter(|p| moved(p)).collect();
                    wanted.extend(sync.sources.iter().copied().filter(|s| moved(s) && host.flip_waits(s.0, s.2)));
                    wanted.extend(host.flips_in_the_air().into_iter().filter(|f| moved(f)));
                    wanted.sort_unstable();
                    wanted.dedup();
                    wait = !wanted.is_empty();
                    if let Some((made, all)) = host.show_later_than_the_card(&wanted) {
                        if made.is_empty() {
                            // Nothing to write: written by somebody since, or
                            // the record is no longer this one.
                            wait = !all;
                        } else if all {
                            let asked = std::time::Instant::now();
                            let task = Box::new(move || {
                                made.show();
                                // (The card's way to the point, and our waking.)
                                crate::tally!("bake.behind_us", asked.elapsed().as_micros());
                            });
                            match gpu.behind_the_card(task) {
                                Ok(()) => (behind, wait) = (true, false),
                                Err(task) => shown = Some(task),
                            }
                        } else {
                            shown = Some(Box::new(move || made.show()) as Box<dyn FnOnce() + Send>);
                        }
                    }
                }
                if wait {
                    crate::tally!("bake.waited", 1);
                    if remakes {
                        crate::tally!("bake.waited_for_remakes", 1);
                    }
                    if !remakes && !sources_moved {
                        crate::tally!("bake.waited_for_others_only", 1);
                    }
                    if !recorded {
                        crate::host::settle_for_fence();
                    } else if flown != 0 {
                        gpu.wait_sent();
                    }
                } else if behind {
                    crate::tally!("bake.sent_behind", 1);
                } else if recorded && flown != 0 {
                    crate::tally!("bake.sent_unwaited", 1);
                }
                // (Slots made aside that could not be left to the queue's
                // point: the lists in the air have run now.)
                if let Some(show) = shown {
                    show();
                }
                let after = if flown != 0 { flown } else { crate::host::submissions().0 };
                // (Behind the card, every slot that moved is noted as shown,
                // and the others show what they did.)
                for (index, handle, key) in sync.publish.into_iter().filter(|_| !behind) {
                    if wait || host.bake_slot_published(index, key) {
                        let _ = host.publish_uploaded_slot(index, handle, key);
                    } else {
                        host.flip_after(after, index, handle, key);
                    }
                }
                host.texture_views_remade();
                host.texture_slots_flip();
                if flown != 0 {
                    bake.flown = flown;
                    bake.keep = sync.keep;
                    recycle_bake_lists(&mut bake_lists);
                } else if recorded {
                    bake_list.reset();
                }
                if run_pass && served && exact {
                    BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
                }
                BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                return;
            }
            // Fallback when no host GPU list can be created (e.g. headless tests).
            crate::texture::BAKING.set(exact);
            self.flush_for_bake(list, host, None);
            crate::texture::BAKING.set(false);
            let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
            if left == 0 {
                return;
            }
            if !first && exact {
                let (writes, noted) = host.texture_news();
                if !noted && BAKE_SERVED.load(Ordering::Relaxed) == writes + 1 {
                    return;
                }
            }
            EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed);
            PASS_BUDGET.set(Some((left, 2 << 30, true)));
            crate::texture::BAKING.set(exact);
            let _ = self.heap_textures(list, heap, host, None);
            crate::texture::BAKING.set(false);
            PASS_BUDGET.set(None);
            BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
            return;
        }
        let budget = if first && early_ms > 0 {
            (early_ms, 64 << 20)
        } else {
            return;
        };
        EARLY_TEXTURE_PASSES[0].fetch_add(1, Ordering::Relaxed);
        PASS_BUDGET.set(Some((budget.0, budget.1, false)));
        let _ = self.heap_textures(list, heap, host, None);
        PASS_BUDGET.set(None);
    }

    /// The queue's side of the card accounting line
    /// (`crate::resource::card_accounting`, which says what the line
    /// holds): the slots that are due, by what their texture has on the
    /// card. Off unless `VICTORY_CARD_ACCOUNTING=1`; then at the first pass
    /// that finds the card without room, and every five seconds after it.
    /// Nothing is made, uploaded or counted as used here. For 18,000 due
    /// slots: 18,000 looks at a title slot and at the texture it views, a
    /// lock each, some milliseconds of the thread that records the frame.
    pub(super) fn card_accounting(
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        frame: u64,
        room: bool,
    ) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ACCOUNTING").is_some_and(|v| v == "1")) {
            return;
        }
        // When the next line is due (0: none yet, the card has had room).
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms().max(1);
        let next = NEXT.load(Ordering::Relaxed);
        // (With levels on demand the card may never be without room: the
        // lines then start with the first texture made that way.)
        let by_level = crate::tiles::STATS[4].load(Ordering::Relaxed) > 0;
        let due_now = if next == 0 { !room || by_level } else { now >= next };
        if !due_now || NEXT.compare_exchange(next, now + 5000, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        // Due slots; of them uploaded before; of them viewing nothing the
        // title fills; and the textures (each once) whose host copy is
        // alive, with their bytes on the card.
        let mut due = [0u64; 5];
        // Textures (each once) that never had a host copy, and ones whose
        // host copy was let go: where their memory is, and its bytes.
        let (mut never, mut gone) = (Vec::new(), Vec::new());
        let mut seen = std::collections::BTreeSet::new();
        for (index, uploaded) in host.texture_slots_all_due(frame) {
            due[0] += 1;
            due[1] += u64::from(uploaded);
            let state = match heap.handle(index).and_then(crate::descriptor::view) {
                Some(View::Placed(false, resource, desc)) if resource[0] != 1 => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    match crate::resource::placed_known(address, &resource) {
                        Some(texture) => crate::resource::copy_state(texture),
                        // No title texture was made for it: the pass never
                        // got as far as making one.
                        None => Some((0, crate::resource::placed_bytes(&resource).unwrap_or(0), address)),
                    }
                }
                Some(View::Shader(object, _)) if crate::resource::title_fills(object as This) => {
                    crate::resource::copy_state(object as This)
                }
                _ => None,
            };
            let Some((state, bytes, memory)) = state else {
                due[2] += 1;
                continue;
            };
            if !seen.insert(memory) {
                continue;
            }
            match state {
                2 => {
                    due[3] += 1;
                    due[4] += bytes;
                }
                1 => gone.push((memory, bytes)),
                _ => never.push((memory, bytes)),
            }
        }
        crate::resource::card_accounting(room, due, never, gone);
    }
}
