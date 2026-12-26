//! The hooks of `VICTORY_COPYBACK`, `VICTORY_VIDEO_PLANES` and `VICTORY_CAPACITIES` (each off unless 1), at the places of the
//! title's facts (`copyback.*`, `video_planes.*`, `capacities.*`). Each set goes in whole or not at all: every place is
//! compared before the first is written. Ported from the fork "CNF-Larp" by recklessfish.

use victory_core::title;
use victory_hle::{capacities, copyback, video_planes};
use victory_loader::title_detour::{bytes_at, call, entry, matches, near_data};

struct At {
    base: usize,
    size: usize,
    hash: blake3::Hash,
}

fn number(key: &str) -> Option<usize> {
    title::number(key).and_then(|n| usize::try_from(n).ok())
}

/// The addresses of the offsets under `keys`, all or none.
fn addresses<const N: usize>(at: &At, keys: [&str; N]) -> Option<[usize; N]> {
    let mut out = [0; N];
    for (slot, key) in out.iter_mut().zip(keys) {
        let rva = number(key).filter(|&rva| rva < at.size)?;
        *slot = at.base + rva;
    }
    Some(out)
}

/// `pager`: the stream pager's hooks are placed. It replaces the readback sizing function that `VICTORY_COPYBACK` also
/// takes, so the copy-back is refused with it.
pub(crate) fn install(image: &victory_loader::LoadedImage, hash: &blake3::Hash, pager: bool) {
    let at = At { base: image.base(), size: image.info().size_of_image as usize, hash: *hash };
    let said = |switch: &str, placed: Option<usize>| match placed {
        Some(n) => println!("{switch}: installed {n} hooks"),
        None => println!("{switch}: asked for and not hooked (facts missing or bytes differ)"),
    };
    if copyback::on() && pager {
        println!("VICTORY_COPYBACK: refused with VICTORY_STREAM_PAGER=1: both replace the title's readback sizing function; unset one");
    } else if copyback::on() {
        said("VICTORY_COPYBACK", copy_back(&at));
    }
    if video_planes::on() {
        said("VICTORY_VIDEO_PLANES", video(&at));
    }
    if capacities::on() {
        said("VICTORY_CAPACITIES", room(&at));
    }
}

fn copy_back(at: &At) -> Option<usize> {
    let [bits, target, square, buffer, fill0, fill1, fill2, free, begin, getter, layout, view0, view1, view2, sampler, scale] =
        addresses(
            at,
            [
                "copyback.bits_per_element",
                "copyback.uav_target_create",
                "copyback.uav_target_create_square",
                "copyback.query_item_buffer",
                "copyback.fill0",
                "copyback.fill1",
                "copyback.fill2",
                "copyback.free",
                "copyback.cmdlist_begin",
                "copyback.item_getter",
                "copyback.region_map_layout",
                "copyback.view0",
                "copyback.view1",
                "copyback.view2",
                "copyback.query_sampler",
                "copyback.query_scale",
            ],
        )?;
    let hooks = copyback::hooks();
    if !hooks.iter().map(|h| h.0).chain(["copyback.query_read"]).all(|key| {
        // SAFETY: the image at `at.base` (`at.size` bytes, `at.hash`) stays mapped and no title code has run yet.
        unsafe { matches(at.base, at.size, &at.hash, key) }
    }) {
        return None;
    }
    copyback::set_title(copyback::Title {
        bits_per_element: bits,
        uav_target_create: target,
        uav_target_create_square: square,
        query_item_buffer: buffer,
        fills: [fill0, fill1, fill2],
        free,
        cmdlist_begin: begin,
        item_getter: getter,
        region_map_layout: layout,
        views: [view0, view1, view2],
        query_sampler: sampler,
        query_scale: scale,
        context_list: number("copyback.context_list")?,
        context_begin: number("copyback.context_begin")?,
    });
    // SAFETY: as above.
    let placed = unsafe { call(at.base, at.size, &at.hash, "copyback.query_read", copyback::query_read_hook()) }
        && hooks.iter().all(|&(key, hook, original)| unsafe { entry(at.base, at.size, &at.hash, key, hook, original) });
    // A set half in would hand the title memory the card never filled.
    assert!(placed, "VICTORY_COPYBACK: a hook was not placed after its bytes were compared");
    copyback::arm();
    Some(hooks.len() + 1)
}

fn video(at: &At) -> Option<usize> {
    let windows = addresses(at, ["streamed.window_a", "streamed.window_size", "streamed.window_b"])?;
    video_planes::set_windows(windows);
    // SAFETY: as above.
    unsafe { entry(at.base, at.size, &at.hash, "video_planes.writeback", video_planes::hook(), &video_planes::WRITEBACK) }.then_some(1)
}

fn room(at: &At) -> Option<usize> {
    const ENTRIES: [&str; 2] = ["capacities.wc_alloc", "capacities.wc_free"];
    if !ENTRIES.iter().all(|key| {
        // SAFETY: the image at `at.base` (`at.size` bytes, `at.hash`) stays mapped and no title code has run yet.
        unsafe { matches(at.base, at.size, &at.hash, key) }
    }) {
        return None;
    }
    let allocator = at.base + number("capacities.wc_allocator")?;
    let wc_size = title::number("capacities.wc_heap_new")?;
    let pages = u32::try_from(title::number("capacities.alias_pages_new")?).ok()?;
    let table = at.base + number("capacities.alias_table")?;
    let bytes = |key: String| title::bytes(&key);
    // Every other patch's (place, old bytes, new bytes), compared whole before the first write.
    let mut patches: Vec<(usize, Vec<u8>, Vec<u8>)> = Vec::new();
    for i in 0..2 {
        let rva = number(&format!("capacities.wc_size{i}.rva"))?;
        patches.push((rva, bytes(format!("capacities.wc_size{i}.expect"))?, wc_size.to_le_bytes().to_vec()));
    }
    let moved = near_data(table, pages as usize * 8)?;
    for i in 0..4 {
        // `lea reg, [rip + disp32]` of seven bytes that names the pool's page table.
        let rva = number(&format!("capacities.alias_table_use{i}.rva"))?;
        let old = bytes(format!("capacities.alias_table_use{i}.expect"))?;
        if old.len() != 7 || (at.base + rva + 7).wrapping_add_signed(i32::from_le_bytes(old[3..].try_into().ok()?) as isize) != table {
            return None;
        }
        let mut new = old.clone();
        new[3..].copy_from_slice(&i32::try_from(moved as i64 - (at.base + rva + 7) as i64).ok()?.to_le_bytes());
        patches.push((rva, old, new));
    }
    for i in 0..2 {
        // `mov reg, imm32`: the count of the pool's pages.
        let rva = number(&format!("capacities.alias_pages{i}.rva"))?;
        let old = bytes(format!("capacities.alias_pages{i}.expect"))?;
        if old.len() != 5 {
            return None;
        }
        let mut new = old.clone();
        new[1..].copy_from_slice(&pages.to_le_bytes());
        patches.push((rva, old, new));
    }
    let there = |(rva, old, _): &(usize, Vec<u8>, Vec<u8>)| {
        // SAFETY: inside the mapped image, checked first.
        rva + old.len() <= at.size && unsafe { std::slice::from_raw_parts((at.base + rva) as *const u8, old.len()) } == old.as_slice()
    };
    if !patches.iter().all(there) {
        return None;
    }
    let kind = u32::try_from(title::number("capacities.wc_kind")?).ok()?;
    let (flags, protect) = (title::number("capacities.wc_flags")?, u32::try_from(title::number("capacities.wc_protect")?).ok()?);
    // SAFETY: as above.
    let placed = unsafe {
        entry(at.base, at.size, &at.hash, ENTRIES[0], capacities::alloc_hook(), &capacities::ALLOC)
            && entry(at.base, at.size, &at.hash, ENTRIES[1], capacities::free_hook(), &capacities::FREE)
            && patches.iter().all(|(rva, old, new)| bytes_at(at.base, at.size, *rva, old, new))
    };
    assert!(placed, "VICTORY_CAPACITIES: a place was not written after its bytes were compared");
    capacities::arm(allocator, kind, flags, protect);
    victory_hle::alias_pool_pages(pages as usize);
    Some(2 + patches.len())
}
