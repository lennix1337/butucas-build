//! The title's button prompts, drawn for the device the player uses.
//!
//! The title draws a prompt's button icon as vector shapes: its UI draws
//! indexed meshes of 16-byte vertices (`colour: u32, aux: u32, x: f32, y: f32`)
//! with one constant buffer of 64-byte elements per draw (two colours and a
//! 2D transform each). Every shape (a disc, a ring, a letter) is tessellated
//! once, in a box of -32768..32768 on each axis, and a draw holds many of them:
//! the byte 2 of a vertex's `aux` says which element, so which position and
//! colour, the vertex has. The same shape has the same bytes wherever it is
//! drawn, so a shape is known by a hash of them ([`groups`]).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

static MOVIE_PROMPTS: AtomicBool = AtomicBool::new(false);

/// The title has received the redrawn icon movie; its complete button
/// symbols now arrive in the title's draws. Never rewrite those again.
pub fn movie_installed() {
    MOVIE_PROMPTS.store(true, Ordering::Release);
}

mod plan;
mod shapes;

use plan::Kind;

/// What the player uses, as far as the prompts are concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Xbox,
    PlayStation,
    Keyboard,
}

/// `VICTORY_PROMPTS`: which device's buttons the title's prompts show.
/// `auto` (the default of `Play-VIctory.cmd`): those of the device the player
/// touched last; `xbox` leaves the title's own icons; `ps` (PlayStation) and
/// `keys` (keyboard and mouse) fix the choice. Read through
/// [`crate::keybinds::setting`] (the launcher's and the F1 menu's choice first), and again
/// after each change, so the menu's choice shows at once. Unset: `xbox`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Fixed(Device),
}

fn parse_mode(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("auto") => Mode::Auto,
        Some(v) if v.eq_ignore_ascii_case("ps") || v.eq_ignore_ascii_case("playstation") => {
            Mode::Fixed(Device::PlayStation)
        }
        Some(v) if v.eq_ignore_ascii_case("keys") || v.eq_ignore_ascii_case("keyboard") => {
            Mode::Fixed(Device::Keyboard)
        }
        _ => Mode::Fixed(Device::Xbox),
    }
}

/// See [`Mode`].
pub fn mode() -> Mode {
    use std::sync::atomic::AtomicU32;
    // the mode as a number (0 xbox, 1 auto, 2 ps, 3 keys) and the generation of the settings it was read at
    static CODE: AtomicU8 = AtomicU8::new(0);
    static AT: AtomicU32 = AtomicU32::new(u32::MAX);
    let generation = crate::keybinds::generation();
    // The generation is published after the code it belongs to: a thread that
    // finds it current reads the new code, not the 0 (xbox) the static starts as.
    if AT.load(Ordering::Acquire) != generation {
        let mode = parse_mode(crate::keybinds::setting("VICTORY_PROMPTS").as_deref());
        CODE.store(
            match mode {
                Mode::Fixed(Device::Xbox) => 0,
                Mode::Auto => 1,
                Mode::Fixed(Device::PlayStation) => 2,
                Mode::Fixed(Device::Keyboard) => 3,
            },
            Ordering::Relaxed,
        );
        AT.store(generation, Ordering::Release);
    }
    match CODE.load(Ordering::Relaxed) {
        1 => Mode::Auto,
        2 => Mode::Fixed(Device::PlayStation),
        3 => Mode::Fixed(Device::Keyboard),
        _ => Mode::Fixed(Device::Xbox),
    }
}

static LAST: AtomicU8 = AtomicU8::new(0);

/// The device the player touched last; the input module says it.
pub fn set_device(device: Device) {
    LAST.store(device as u8, Ordering::Relaxed);
}

/// The device whose buttons the prompts show now.
pub fn device() -> Device {
    device_for(mode(), LAST.load(Ordering::Relaxed))
}

fn device_for(mode: Mode, last: u8) -> Device {
    match mode {
        Mode::Fixed(d) => d,
        Mode::Auto => match last {
            1 => Device::PlayStation,
            2 => Device::Keyboard,
            _ => Device::Xbox,
        },
    }
}

/// A shape of one draw: the vertices that name one element, and its
/// triangles.
pub(crate) struct Group {
    pub elem: u8,
    /// The vertices, as indices of the draw's vertex data.
    pub verts: Vec<u32>,
    /// Triangles, as indices of the draw's vertex data.
    pub tris: Vec<[u32; 3]>,
    /// The shape's hash ([`shape_hash`]).
    pub hash: u64,
    /// Triangles that are not of the title's shapes (another kind of vertex,
    /// a word out of the constant buffer): kept as they are, never matched.
    pub loose: bool,
}

/// One vertex of the title's UI meshes.
#[derive(Clone, Copy)]
pub(crate) struct Vertex {
    pub colour: u32,
    pub aux: u32,
    pub x: f32,
    pub y: f32,
}

pub(crate) const VERTEX_BYTES: usize = 16;

impl Vertex {
    pub fn read(b: &[u8]) -> Vertex {
        let w = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Vertex { colour: w(0), aux: w(4), x: f32::from_bits(w(8)), y: f32::from_bits(w(12)) }
    }

    pub fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.colour.to_le_bytes());
        out.extend_from_slice(&self.aux.to_le_bytes());
        out.extend_from_slice(&self.x.to_le_bytes());
        out.extend_from_slice(&self.y.to_le_bytes());
    }

    /// The element of the draw's constant buffer the vertex is drawn with.
    pub fn element(&self) -> u8 {
        (self.aux >> 16) as u8
    }
}

/// The shapes of a draw's triangles, by element. A triangle is of a shape if
/// every vertex it names has `aux` bytes 0 and 3 of the kind the meshes have
/// (byte 0 zero, byte 3 either 0 or 255), an element the constant buffer holds
/// (`elements` of them), a position in the shape's box, and its vertices are
/// of one element; the others go to one `loose` group, so a prompt drawn
/// together with other kinds of mesh (a HUD) is still found. `None` only if a
/// triangle names a vertex the draw does not hold. `verts` are the draw's
/// vertices, the first being the one `lowest` of the indices names.
pub(crate) fn groups(verts: &[Vertex], lowest: u32, ids: &[u32], elements: usize) -> Option<Vec<Group>> {
    if ids.len() < 3 || !ids.len().is_multiple_of(3) || elements == 0 {
        return None;
    }
    let at = |i: u32| verts.get(i.checked_sub(lowest)? as usize);
    let mut out: Vec<Group> = Vec::new();
    for t in ids.as_chunks::<3>().0 {
        let first = at(t[0])?;
        let mut valid = true;
        for &i in t {
            let v = at(i)?;
            let flag = v.aux >> 24;
            valid &= v.aux & 0xff == 0
                && (flag == 0 || flag == 255)
                && usize::from(v.element()) < elements
                && v.element() == first.element()
                && v.x.is_finite()
                && v.y.is_finite()
                && v.x.abs() <= 100_000.0
                && v.y.abs() <= 100_000.0;
        }
        let e = if valid { first.element() } else { 0 };
        let g = match out.iter().position(|g| g.elem == e && g.loose != valid) {
            Some(g) => g,
            None => {
                out.push(Group { elem: e, verts: Vec::new(), tris: Vec::new(), hash: 0, loose: !valid });
                out.len() - 1
            }
        };
        out[g].tris.push([t[0], t[1], t[2]]);
    }
    for g in &mut out {
        let mut seen: Vec<u32> = g.tris.iter().flatten().copied().collect();
        seen.sort_unstable();
        seen.dedup();
        g.verts = seen;
        if !g.loose {
            g.hash = shape_hash(verts, lowest, g);
        }
    }
    Some(out)
}

/// A shape's hash: the colour, the position and whether it fades of each
/// vertex, and the triangles by the rank of their vertices in the shape. The
/// rest of `aux` is left out: its other bytes change with the size a shape is
/// drawn at, the shape does not, and the element is where the shape sits in
/// the draw's constant buffer.
pub(crate) fn shape_hash(verts: &[Vertex], lowest: u32, g: &Group) -> u64 {
    let mut bytes = Vec::with_capacity(g.verts.len() * 13 + g.tris.len() * 6);
    for &i in &g.verts {
        let v = verts[(i - lowest) as usize];
        bytes.extend_from_slice(&v.colour.to_le_bytes());
        bytes.extend_from_slice(&v.x.to_le_bytes());
        bytes.extend_from_slice(&v.y.to_le_bytes());
        bytes.push((v.aux >> 24) as u8);
    }
    for t in &g.tris {
        for i in t {
            let rank = g.verts.binary_search(i).unwrap_or(0) as u16;
            bytes.extend_from_slice(&rank.to_le_bytes());
        }
    }
    let h = blake3::hash(&bytes);
    u64::from_le_bytes(h.as_bytes()[..8].try_into().unwrap_or([0; 8]))
}

/// The glyph shapes of the title's pad icons, by [`shape_hash`]: what the
/// title draws for each pad control. Hashes only (the title's shapes are not
/// kept); `VICTORY_DUMP_UI` (diagnostics builds) lists the shapes a run draws,
/// to find those of controls not here yet (the d-pad, Menu and View).
const GLYPHS: &[(u64, Kind)] = &[
    (0xfe7b_1c20_5cd8_0eaf, Kind::A),
    (0xf13a_9128_95c8_b41d, Kind::B),
    (0xd84d_1be1_65dd_22e5, Kind::X),
    (0x8dc6_8704_36cb_e199, Kind::Y),
    (0x241c_1ef8_e84a_d85a, Kind::Lb),
    (0xc9c1_ae4d_f4b3_7220, Kind::Rb),
    // The letters of the trigger and stick icons: one shape each by the
    // size the title makes the icon at.
    (0x02d3_e2d5_e678_fc76, Kind::L),
    (0xd44e_e064_ec0d_f246, Kind::L),
    (0x768f_8157_e9f3_b21d, Kind::R),
    (0x7756_2865_684f_98ae, Kind::R),
    (0x91f1_ce65_43c6_47e3, Kind::R),
    (0x52f6_ef83_3773_c3d3, Kind::T),
    (0x5076_f30b_4e2d_5e10, Kind::Arrow),
];

/// The outlines of the trigger icons (a letter inside one is `LT` or `RT`,
/// inside a disc the stick).
const TRIGGER_OUTLINES: &[u64] = &[0x6e46_523d_f4f2_33e1, 0xe3e7_4809_dadc_e671, 0xe8a9_230c_6c51_b9ff];

fn glyph_kind(hash: u64) -> Option<Kind> {
    GLYPHS.iter().find(|g| g.0 == hash).map(|g| g.1)
}

/// UI draws a frame, for the report of what they cost: draws, indices, the
/// time the submitting thread spent recording them (nanoseconds), the time
/// of the part this module takes, icons replaced.
pub(crate) static STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The line the log carries for [`STATS`] since the last one, per frame.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn stats_line(frames: f64) -> String {
    let [draws, indices, record, own, replaced] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64);
    format!(
        "title UI meshes per frame: {:.1} draws, {:.0} indices, {:.3} ms recording them on the submitting thread; \
         prompts {}: {:.3} ms, {:.2} icons replaced",
        draws / frames,
        indices / frames,
        record / 1e6 / frames,
        mode_name(),
        own / 1e6 / frames,
        replaced / frames
    )
}

fn mode_name() -> &'static str {
    match mode() {
        Mode::Auto => "auto",
        Mode::Fixed(Device::Xbox) => "xbox",
        Mode::Fixed(Device::PlayStation) => "ps",
        Mode::Fixed(Device::Keyboard) => "keys",
    }
}

/// Whether the prompts may differ from the title's now.
pub(crate) fn active() -> bool {
    if MOVIE_PROMPTS.load(Ordering::Acquire) {
        return false;
    }
    device() != Device::Xbox
}

/// Where a UI draw's bytes are in the title's memory.
#[derive(Clone, Copy)]
struct Source {
    index: u64,
    vertex: u64,
    cbv: (u64, u32),
    width: f32,
    indices: u32,
    first: u32,
    base: i32,
}

/// What a UI draw becomes: vertices and 16-bit indices, the first vertex being
/// the draw's lowest one (indices are relative to it, the draw's base is 0).
struct Built {
    vertices: Vec<u8>,
    indices: Vec<u16>,
    /// Icons replaced; 0 when the draw is the title's own.
    changed: usize,
}

/// Reads the draw's indices, vertices and constants from the title's memory
/// and makes the draw for `device`: the icons replaced if it has some,
/// else its own shapes unchanged. `None` if the bytes cannot be read.
///
/// Bytes: title memory -> this call's buffers -> the list's scratch (upload
/// memory); no other copy. Called twice for a draw: at recording, to size the
/// scratch, and at the list's submission, for what is drawn (rule 1 of the
/// frame: the title may write these bytes until it submits the list).
fn remake(src: &Source, device: Device) -> Option<Built> {
    let mut raw = vec![0u8; src.indices as usize * 2];
    let at = src.index + u64::from(src.first) * 2;
    if src.index == 0 || !crate::host::read_into(at as *const u8, &mut raw) {
        return None;
    }
    let ids: Vec<u32> = raw.as_chunks::<2>().0.iter().map(|c| u32::from(u16::from_le_bytes(*c))).collect();
    let (lo, hi) = ids.iter().fold((u32::MAX, 0), |(lo, hi), &i| (lo.min(i), hi.max(i)));
    let from = i64::from(src.base) + i64::from(lo);
    if from < 0 || src.vertex == 0 {
        return None;
    }
    let mut vb = vec![0u8; (hi - lo + 1) as usize * VERTEX_BYTES];
    if !crate::host::read_into((src.vertex + from as u64 * VERTEX_BYTES as u64) as *const u8, &mut vb) {
        return None;
    }
    let plain = |vb: Vec<u8>| -> Option<Built> {
        let indices = ids.iter().map(|&i| u16::try_from(i - lo).ok()).collect::<Option<Vec<u16>>>()?;
        Some(Built { vertices: vb, indices, changed: 0 })
    };
    let verts: Vec<Vertex> = vb.as_chunks::<VERTEX_BYTES>().0.iter().map(|c| Vertex::read(c)).collect();
    let (caddr, csize) = src.cbv;
    let Some(found) = groups(&verts, lo, &ids, (csize / 64) as usize) else {
        return plain(vb);
    };
    // Most draws have no glyph of ours.
    if !found.iter().any(|g| glyph_kind(g.hash).is_some()) {
        return plain(vb);
    }
    let mut cb = vec![0u8; csize as usize];
    if !crate::host::read_into(caddr as *const u8, &mut cb) {
        return plain(vb);
    }
    let colours: Vec<u32> = found.iter().map(|g| verts[(g.verts[0] - lo) as usize].colour).collect();
    let labels = |control: &str| crate::keyicons::cap(control);
    let tables = plan::Tables { glyph: &glyph_kind, trigger: &|h| TRIGGER_OUTLINES.contains(&h), label: &labels };
    let edits = plan::plan(&found, &colours, &|e| plan::transform(&cb, e), device, &tables, 2.0 / src.width);
    let changed = edits.iter().filter(|e| matches!(e, Some(plan::Edit::Replace(_)))).count();
    if changed == 0 {
        return plain(vb);
    }
    let (vertices, indices) = plan::build(&verts, lo, &found, &edits)?;
    Some(Built { vertices, indices, changed })
}

/// A draw of the title's UI meshes (the device is not an Xbox pad): its
/// icons made for the device, and the draw issued from them. False if the
/// draw has none, or cannot be remade: the caller issues it as it is.
///
/// Recording only looks: it reads the bytes as they stand to decide that the
/// draw has icons and how much scratch memory it needs (room for what was
/// seen and a quarter more). What the card draws is made when the list is
/// submitted, from the bytes the title holds then; if those do not fit the
/// room, or cannot be read, the draw is what recording saw.
pub(crate) fn redraw(
    state: &crate::draw::State,
    list: &crate::host::HostList,
    indices: u32,
    first: u32,
    base: i32,
    first_instance: u32,
    workload_owner: Option<[u8;32]>,
) -> bool {
    use windows::Win32::Graphics::Direct3D12::{D3D12_INDEX_BUFFER_VIEW, D3D12_VERTEX_BUFFER_VIEW};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UINT;
    let device = device();
    if device == Device::Xbox || indices < 3 || !indices.is_multiple_of(3) || indices > 65_535 {
        return false;
    }
    let started = std::time::Instant::now();
    let Some(mesh) = state.ui_mesh() else {
        return false;
    };
    let src = Source {
        index: mesh.index.address,
        vertex: mesh.vertex.address,
        cbv: mesh.cbv,
        width: mesh.width,
        indices,
        first,
        base,
    };
    let Some(seen) = remake(&src, device).filter(|b| b.changed > 0) else {
        return false;
    };
    // Room: what was seen, and a quarter more (and at least the draw's own
    // indices, which a submission that finds no icon draws unchanged).
    let room = |n: usize| n + n / 4 + 3;
    let vroom = room(seen.vertices.len().max(indices as usize * VERTEX_BYTES / 3));
    let iroom = room(seen.indices.len().max(indices as usize)).div_ceil(3) * 3;
    if iroom > 65_535 {
        return false;
    }
    let Some((vgpu, vptr)) = list.scratch(vroom as u64) else {
        return false;
    };
    let Some((igpu, iptr)) = list.scratch(iroom as u64 * 2) else {
        return false;
    };
    let (vptr_at, iptr_at) = (vptr as usize, iptr as usize);
    // (no range: the step waits for no flight, as the rectangle path's does not by default)
    list.defer_host_read(src.vertex as usize, 0, move || {
        let made = remake(&src, device).filter(|b| b.vertices.len() <= vroom && b.indices.len() <= iroom);
        let made = made.as_ref().unwrap_or(&seen);
        // SAFETY: scratch memory of the sizes asked for, the list's until it
        // is reset; every index below is written, the vertices up to what the
        // indices name.
        unsafe {
            std::ptr::copy_nonoverlapping(made.vertices.as_ptr(), vptr_at as *mut u8, made.vertices.len());
            let out = std::slice::from_raw_parts_mut(iptr_at as *mut u16, iroom);
            out[..made.indices.len()].copy_from_slice(&made.indices);
            // degenerate triangles fill the rest of the draw
            out[made.indices.len()..].fill(0);
        }
        STATS[3].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        STATS[4].fetch_add(made.changed as u64, Ordering::Relaxed);
    });
    // SAFETY: an open list; the views name the scratch memory above.
    unsafe {
        list.list.IASetVertexBuffers(
            0,
            Some(&[D3D12_VERTEX_BUFFER_VIEW { BufferLocation: vgpu, SizeInBytes: vroom as u32, StrideInBytes: VERTEX_BYTES as u32 }]),
        );
        list.list.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW {
            BufferLocation: igpu,
            SizeInBytes: iroom as u32 * 2,
            Format: DXGI_FORMAT_R16_UINT,
        }));
        list.list.DrawIndexedInstanced(iroom as u32, 1, 0, 0, first_instance);
    }
    if crate::host::workload_receipt::enabled() {
        list.workload_op(crate::host::workload_receipt::VERTEX_VIEW, None, &[0, 1, vroom as u64, VERTEX_BYTES as u64], Some(vroom as u64));
        list.workload_op(crate::host::workload_receipt::INDEX_VIEW, None, &[iroom as u64 * 2, DXGI_FORMAT_R16_UINT.0 as u64], Some(iroom as u64 * 2));
        list.workload_op(crate::host::workload_receipt::INDEXED, workload_owner,
            &[iroom as u64, 1, 0, 0, first_instance as u64, 0, 1], Some(iroom as u64));
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| tracing::info!(device = ?device, "button prompts remade for the device in use"));
    true
}

/// `VICTORY_DUMP_UI=<folder>` (diagnostics builds): every distinct shape of
/// the title's UI meshes ([`groups`]) the draws bring, once, to the folder as
/// `<hash>.shape` (vertices, then triangles by rank), and a line for it in
/// `shapes.txt` (the frame, the draw, its pipeline, the element's colours and
/// transform, the vertex colours). Game data: it stays outside the repository.
#[cfg(feature = "diagnostics")]
pub(crate) fn collect(state: &crate::draw::State, indices: u32, first: u32, base: i32) {
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    static SEEN: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    static PIPES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let Some(dir) = DIR.get_or_init(|| {
        let dir = std::path::PathBuf::from(std::env::var_os("VICTORY_DUMP_UI")?);
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir)
    }) else {
        return;
    };
    let (vertex, index, hashes, inputs) = state.mesh_inputs();
    if vertex.stride != 16 || index.format != 57 || indices > 65_535 || vertex.address == 0 {
        return;
    }
    let frame = crate::queue::presented() + 1;
    let constants = state.constant_views();
    let Some(&(caddr, csize)) = constants.first() else {
        return;
    };
    let mut raw = vec![0u8; indices as usize * 2];
    let at = index.address + u64::from(first) * 2;
    if !crate::host::read_into(at as *const u8, &mut raw) {
        return;
    }
    let ids: Vec<u32> = raw.as_chunks::<2>().0.iter().map(|c| u32::from(u16::from_le_bytes(*c))).collect();
    let lo = ids.iter().copied().min().unwrap_or(0);
    let hi = ids.iter().copied().max().unwrap_or(0);
    let from = i64::from(base) + i64::from(lo);
    if from < 0 {
        return;
    }
    let count = (hi - lo + 1) as usize;
    let mut vb = vec![0u8; count * VERTEX_BYTES];
    if !crate::host::read_into((vertex.address + from as u64 * 16) as *const u8, &mut vb) {
        return;
    }
    let verts: Vec<Vertex> = vb.as_chunks::<VERTEX_BYTES>().0.iter().map(|c| Vertex::read(c)).collect();
    let Some(found) = groups(&verts, lo, &ids, (csize / 64) as usize) else {
        return;
    };
    let mut cb = vec![0u8; csize as usize];
    let _ = crate::host::read_into(caddr as *const u8, &mut cb);
    let f = |o: usize| f32::from_le_bytes([cb[o], cb[o + 1], cb[o + 2], cb[o + 3]]);
    let mut log = String::new();
    {
        let key = format!("{} {} {inputs:?} cbv {csize}", hashes[0], hashes[1]);
        let mut pipes = PIPES.lock().unwrap_or_else(|e| e.into_inner());
        if !pipes.contains(&key) {
            log.push_str(&format!("pipeline {key} frame {frame}\n"));
            pipes.push(key);
        }
    }
    for g in found.iter().filter(|g| !g.loose) {
        {
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            if seen.contains(&g.hash) || seen.len() > 6000 {
                continue;
            }
            seen.push(g.hash);
        }
        let mut out = Vec::new();
        out.extend_from_slice(&(g.verts.len() as u32).to_le_bytes());
        out.extend_from_slice(&(g.tris.len() as u32).to_le_bytes());
        for &i in &g.verts {
            verts[(i - lo) as usize].write(&mut out);
        }
        for t in &g.tris {
            for i in t {
                out.extend_from_slice(&(g.verts.binary_search(i).unwrap_or(0) as u16).to_le_bytes());
            }
        }
        let _ = std::fs::write(dir.join(format!("{:016x}.shape", g.hash)), out);
        let e = usize::from(g.elem) * 64;
        if e + 64 > cb.len() {
            continue;
        }
        let colour = verts[(g.verts[0] - lo) as usize].colour;
        log.push_str(&format!(
            "{:016x} frame {frame} tris {} verts {} elem {} vs {} indices {indices} colour {colour:08x} a [{:.3} {:.3} {:.3} {:.3}] b [{:.3} {:.3} {:.3} {:.3}] sx {:e} sy {:e} tx {:.4} ty {:.4}\n",
            g.hash,
            g.tris.len(),
            g.verts.len(),
            g.elem,
            &hashes[0][..8.min(hashes[0].len())],
            f(e),
            f(e + 4),
            f(e + 8),
            f(e + 12),
            f(e + 16),
            f(e + 20),
            f(e + 24),
            f(e + 28),
            f(e + 32),
            f(e + 52),
            f(e + 44),
            f(e + 60),
        ));
    }
    if !log.is_empty()
        && let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("shapes.txt"))
    {
        let _ = file.write_all(log.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prints the hashes of shapes the collector wrote (`VICTORY_DUMP_UI`):
    /// `VICTORY_SHAPES=<folder> VICTORY_SHAPE_LIST=<file>` with a line `<file
    /// stem> <label>` for each, and `cargo test -p victory-gpu --lib
    /// hashes_of_collected_shapes -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads shapes a run collected"]
    fn hashes_of_collected_shapes() {
        let dir = std::path::PathBuf::from(std::env::var("VICTORY_SHAPES").unwrap());
        let list = std::fs::read_to_string(std::env::var("VICTORY_SHAPE_LIST").unwrap()).unwrap();
        for line in list.lines() {
            let (stem, label) = line.split_once(' ').unwrap();
            let b = std::fs::read(dir.join(format!("{stem}.shape"))).unwrap();
            let w = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
            let (nv, nt) = (w(0) as usize, w(4) as usize);
            let verts: Vec<Vertex> = (0..nv).map(|i| Vertex::read(&b[8 + i * 16..])).collect();
            let at = 8 + nv * 16;
            let tris: Vec<[u32; 3]> = (0..nt)
                .map(|t| std::array::from_fn(|k| u32::from(u16::from_le_bytes([b[at + (t * 3 + k) * 2], b[at + (t * 3 + k) * 2 + 1]]))))
                .collect();
            let g = Group { elem: 0, verts: (0..nv as u32).collect(), tris, hash: 0, loose: false };
            println!("HASH {label} {:#018x} tris {} stem {stem}", shape_hash(&verts, 0, &g), g.tris.len());
        }
    }

    /// The tables name each shape once, and every face button, bumper and
    /// the letters and arrow of the triggers and sticks are in them.
    #[test]
    fn the_glyph_tables_are_one_entry_a_shape() {
        let mut hashes: Vec<u64> = GLYPHS.iter().map(|g| g.0).chain(TRIGGER_OUTLINES.iter().copied()).collect();
        let total = hashes.len();
        hashes.sort_unstable();
        hashes.dedup();
        assert_eq!(hashes.len(), total, "a shape listed twice");
        for kind in [Kind::A, Kind::B, Kind::X, Kind::Y, Kind::Lb, Kind::Rb, Kind::L, Kind::R, Kind::T, Kind::Arrow] {
            assert!(GLYPHS.iter().any(|g| g.1 == kind), "{kind:?} has no shape");
            let hash = GLYPHS.iter().find(|g| g.1 == kind).map(|g| g.0).unwrap();
            assert_eq!(glyph_kind(hash), Some(kind));
        }
        assert_eq!(glyph_kind(0), None);
    }

    #[test]
    fn a_triangle_of_another_kind_is_loose_and_the_rest_still_grouped() {
        let v = |aux: u32, x: f32| Vertex { colour: 0, aux, x, y: x };
        // vertices 0..3 a shape of element 0; 3..6 a word with byte 0 set
        let verts = [v(255 << 24, 0.0), v(255 << 24, 1.0), v(255 << 24, 2.0), v(7, 0.0), v(7, 1.0), v(7, 2.0)];
        let found = groups(&verts, 0, &[0, 1, 2, 3, 4, 5], 1).unwrap();
        assert_eq!(found.len(), 2);
        assert!(!found[0].loose && found[1].loose);
    }

    #[test]
    fn mode_names() {
        assert_eq!(parse_mode(None), Mode::Fixed(Device::Xbox));
        assert_eq!(parse_mode(Some("auto")), Mode::Auto);
        assert_eq!(parse_mode(Some("PS")), Mode::Fixed(Device::PlayStation));
        assert_eq!(parse_mode(Some("keys")), Mode::Fixed(Device::Keyboard));
        assert_eq!(parse_mode(Some("xbox")), Mode::Fixed(Device::Xbox));
        assert_eq!(parse_mode(Some("nonsense")), Mode::Fixed(Device::Xbox));
    }

    #[test]
    fn auto_follows_the_last_device_and_fixed_does_not() {
        assert_eq!(device_for(Mode::Auto, 0), Device::Xbox);
        assert_eq!(device_for(Mode::Auto, 1), Device::PlayStation);
        assert_eq!(device_for(Mode::Auto, 2), Device::Keyboard);
        assert_eq!(device_for(Mode::Fixed(Device::PlayStation), 2), Device::PlayStation);
    }
}
