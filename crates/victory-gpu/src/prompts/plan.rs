//! Which shapes of a draw are a button prompt's icon, and what takes their
//! place for the device the player uses.
//!
//! An icon is several shapes at one place: a disc or another base (white),
//! its rim (black), and the glyph (black): a letter, `LB`. Glyphs are known
//! by their hash ([`super::GLYPHS`]); the rest of an icon is found by where
//! it is (the element's transform in the draw's constant buffer) and how big
//! it is. The new shapes are made in the size of the icon's base and drawn
//! with the vertex colours the title's own shapes use, so they take the
//! colours the title gives the icon.

use super::shapes::{self, Shape, Symbol};
use super::{Device, Group, VERTEX_BYTES, Vertex};

/// The glyphs the title's pad icons have, by shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    /// The letters of the trigger and stick icons.
    L,
    R,
    T,
    /// The small arrow under a trigger icon.
    Arrow,
}

/// A pad control, by the name the input module's key table gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Control {
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    Lt,
    Rt,
    Ls,
    Rs,
}

impl Control {
    pub fn name(self) -> &'static str {
        match self {
            Control::A => "A",
            Control::B => "B",
            Control::X => "X",
            Control::Y => "Y",
            Control::Lb => "LB",
            Control::Rb => "RB",
            Control::Lt => "LT",
            Control::Rt => "RT",
            Control::Ls => "LS",
            Control::Rs => "RS",
        }
    }
}

/// An element's transform: x = sx * shape x + tx, y = sy * shape y + ty
/// (normalised device coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Tf {
    pub sx: f32,
    pub sy: f32,
    pub tx: f32,
    pub ty: f32,
}

/// The transform of element `e` in the draw's constant buffer (64 bytes
/// each: two colours, then two rows of the transform).
pub(crate) fn transform(cb: &[u8], e: u8) -> Option<Tf> {
    let at = usize::from(e) * 64;
    let f = |i: usize| {
        let o = at + i * 4;
        cb.get(o..o + 4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let tf = Tf { sx: f(8)?, sy: f(13)?, tx: f(11)?, ty: f(15)? };
    (tf.sx.is_finite() && tf.sy.is_finite() && tf.sx != 0.0 && tf.sy != 0.0 && tf.tx.is_finite() && tf.ty.is_finite())
        .then_some(tf)
}

/// The tables the plan reads: what a hash is, what a label is.
pub(crate) struct Tables<'a> {
    pub glyph: &'a dyn Fn(u64) -> Option<Kind>,
    /// Whether a shape is the outline of a trigger icon.
    pub trigger: &'a dyn Fn(u64) -> bool,
    /// The key cap's label for a pad control's name.
    pub label: &'a dyn Fn(&str) -> Option<String>,
}

/// A made shape, in the vertices the draw takes.
pub(crate) struct Part {
    pub verts: Vec<Vertex>,
    pub tris: Vec<[u32; 3]>,
}

/// What becomes of a group of the draw.
pub(crate) enum Edit {
    /// Not drawn.
    Drop,
    /// Not drawn, and these in its place.
    Replace(Vec<Part>),
}

pub(crate) const WHITE: u32 = 0xffff_ffff;
pub(crate) const BLACK: u32 = 0xff00_0000;

/// How much smaller than its icon's base a glyph's box is, when the icon has
/// no base to measure (the title's glyphs are 0.34 to 0.42 of the disc).
const GLYPH_TO_BASE: f32 = 2.6;
/// Shapes this big (a box in normalised device coordinates over 65536) are
/// bases of an icon; text and glyphs are smaller.
const BASE_SCALE: f32 = 3.0e-7;
/// Glyphs this close (largest of x and y, normalised device coordinates)
/// are one icon.
const SAME_ICON: f32 = 0.04;
/// A base this close to its glyph belongs to the icon.
const BASE_NEAR: f32 = 0.02;
/// What sits this close to an arrow goes with it.
const ARROW_NEAR: f32 = 0.004;

fn near(a: (f32, f32), b: (f32, f32), d: f32) -> bool {
    (a.0 - b.0).abs() <= d && (a.1 - b.1).abs() <= d
}

/// A made shape in the transform `design`, as vertices for the element of
/// transform `to`, with the vertex colour `colour`.
fn convert(shape: &Shape, design: Tf, to: Tf, colour: u32, element: u8) -> Part {
    let verts = shape
        .verts
        .iter()
        .map(|v| {
            let (nx, ny) = (design.sx * v.x + design.tx, design.sy * v.y + design.ty);
            Vertex {
                colour,
                aux: (if v.inside { 255 } else { 0 }) << 24 | u32::from(element) << 16,
                x: (nx - to.tx) / to.sx,
                y: (ny - to.ty) / to.sy,
            }
        })
        .collect();
    Part { verts, tris: shape.tris.clone() }
}

/// The edits for a draw's groups: one per group, `None` where it stays.
/// `px` is a pixel in normalised device coordinates.
pub(crate) fn plan(
    groups: &[Group],
    colours: &[u32],
    tf: &dyn Fn(u8) -> Option<Tf>,
    device: Device,
    tables: &Tables,
    px: f32,
) -> Vec<Option<Edit>> {
    let n = groups.len();
    let mut edits: Vec<Option<Edit>> = (0..n).map(|_| None).collect();
    if device == Device::Xbox {
        return edits;
    }
    let kinds: Vec<Option<Kind>> = groups.iter().map(|g| (tables.glyph)(g.hash)).collect();
    let tfs: Vec<Option<Tf>> = groups.iter().map(|g| tf(g.elem)).collect();
    let centre = |g: usize| tfs[g].map(|f| (f.tx, f.ty));
    // Glyphs that sit together are one icon.
    let mut icons: Vec<Vec<usize>> = Vec::new();
    for g in (0..n).filter(|&g| kinds[g].is_some() && tfs[g].is_some()) {
        let c = centre(g).unwrap_or_default();
        match icons.iter_mut().find(|i| i.iter().any(|&m| near(centre(m).unwrap_or_default(), c, SAME_ICON))) {
            Some(icon) => icon.push(g),
            None => icons.push(vec![g]),
        }
    }
    for glyphs in icons {
        let has = |k: Kind| glyphs.iter().any(|&g| kinds[g] == Some(k));
        let first = |k: Kind| glyphs.iter().copied().find(|&g| kinds[g] == Some(k));
        let c0 = centre(glyphs[0]).unwrap_or_default();
        let bases: Vec<usize> = (0..n)
            .filter(|&g| {
                kinds[g].is_none()
                    && !groups[g].loose
                    && tfs[g].is_some_and(|f| f.sx.abs() >= BASE_SCALE)
                    && near(centre(g).unwrap_or_default(), c0, BASE_NEAR)
            })
            .collect();
        let trigger = bases.iter().any(|&b| (tables.trigger)(groups[b].hash));
        let control = if has(Kind::A) {
            Control::A
        } else if has(Kind::B) {
            Control::B
        } else if has(Kind::X) {
            Control::X
        } else if has(Kind::Y) {
            Control::Y
        } else if has(Kind::Lb) {
            Control::Lb
        } else if has(Kind::Rb) {
            Control::Rb
        } else if has(Kind::L) {
            if trigger { Control::Lt } else { Control::Ls }
        } else if has(Kind::R) {
            if trigger || has(Kind::T) { Control::Rt } else { Control::Rs }
        } else {
            continue;
        };
        let white = bases.iter().copied().find(|&b| colours[b] == WHITE);
        let black = bases.iter().copied().find(|&b| colours[b] == BLACK);
        // The icon's size: its base, or what its glyph says of it.
        let glyph_tf = tfs[glyphs[0]].unwrap_or(Tf { sx: 1.0, sy: -1.0, tx: 0.0, ty: 0.0 });
        let design = match white.and_then(|b| tfs[b]) {
            Some(f) => f,
            None => Tf { sx: glyph_tf.sx * GLYPH_TO_BASE, sy: glyph_tf.sy * GLYPH_TO_BASE, ..glyph_tf },
        };
        let design_px = px / design.sx.abs();
        match device {
            Device::Xbox => {}
            Device::Keyboard => {
                let Some(label) = (tables.label)(control.name()) else {
                    continue;
                };
                let cap = shapes::key_cap(&label, design_px);
                let at = white.unwrap_or(glyphs[0]);
                let Some(to) = tfs[at] else { continue };
                let element = groups[at].elem;
                let parts = vec![
                    convert(&cap.fill, design, to, WHITE, element),
                    convert(&cap.rim, design, to, BLACK, element),
                    convert(&cap.label, design, to, BLACK, element),
                ];
                for &g in glyphs.iter().chain(&bases) {
                    // The other base and rim shapes of the icon go too;
                    // shapes of other colours (a halo) stay.
                    if g == at || colours.get(g).is_some_and(|&c| c != WHITE && c != BLACK && bases.contains(&g)) {
                        continue;
                    }
                    edits[g] = Some(Edit::Drop);
                }
                if let Some(b) = black.filter(|&b| b != at) {
                    edits[b] = Some(Edit::Drop);
                }
                // What sits on an arrow goes with it.
                for &a in glyphs.iter().filter(|&&g| kinds[g] == Some(Kind::Arrow)) {
                    for g in (0..n).filter(|&g| g != at && !groups[g].loose && near(centre(g).unwrap_or((9.0, 9.0)), centre(a).unwrap_or_default(), ARROW_NEAR)) {
                        edits[g] = Some(Edit::Drop);
                    }
                }
                edits[at] = Some(Edit::Replace(parts));
            }
            Device::PlayStation => {
                // Only the glyph changes: the title's disc and rim stay.
                let (glyph, shape) = match control {
                    Control::A => (first(Kind::A), shapes::symbol(Symbol::Cross, design_px)),
                    Control::B => (first(Kind::B), shapes::symbol(Symbol::Circle, design_px)),
                    Control::X => (first(Kind::X), shapes::symbol(Symbol::Square, design_px)),
                    Control::Y => (first(Kind::Y), shapes::symbol(Symbol::Triangle, design_px)),
                    Control::Lb => (first(Kind::Lb), shapes::text("L1", 30000.0, 21000.0, design_px)),
                    Control::Rb => (first(Kind::Rb), shapes::text("R1", 30000.0, 21000.0, design_px)),
                    Control::Lt => (first(Kind::L), shapes::text("L2", 30000.0, 21000.0, design_px)),
                    Control::Rt => (first(Kind::R), shapes::text("R2", 30000.0, 21000.0, design_px)),
                    Control::Ls | Control::Rs => continue,
                };
                let Some(glyph) = glyph else { continue };
                let Some(to) = tfs[glyph] else { continue };
                edits[glyph] = Some(Edit::Replace(vec![convert(&shape, design, to, BLACK, groups[glyph].elem)]));
                // The title spells a trigger as two letters, L or R and T; the
                // text made is the whole of the PlayStation name (L2, R2), and
                // the T left standing would read "L2T".
                if matches!(control, Control::Lt | Control::Rt) {
                    for &g in glyphs.iter().filter(|&&g| kinds[g] == Some(Kind::T)) {
                        edits[g] = Some(Edit::Drop);
                    }
                }
            }
        }
    }
    edits
}

/// The vertices and indices of a draw after its edits: the draw's own
/// vertices `lowest..` as they are, the new ones after them, and the
/// triangles group by group. `None` if they do not fit 16-bit indices.
pub(crate) fn build(
    verts: &[Vertex],
    lowest: u32,
    groups: &[Group],
    edits: &[Option<Edit>],
) -> Option<(Vec<u8>, Vec<u16>)> {
    let mut vertex_bytes = Vec::with_capacity(verts.len() * VERTEX_BYTES);
    for v in verts {
        v.write(&mut vertex_bytes);
    }
    let mut next = verts.len();
    let mut indices: Vec<u16> = Vec::new();
    for (g, group) in groups.iter().enumerate() {
        match &edits[g] {
            None => {
                for t in &group.tris {
                    for &i in t {
                        indices.push(u16::try_from(i.checked_sub(lowest)?).ok()?);
                    }
                }
            }
            Some(Edit::Drop) => {}
            Some(Edit::Replace(parts)) => {
                for part in parts {
                    let first = next;
                    for v in &part.verts {
                        v.write(&mut vertex_bytes);
                    }
                    next += part.verts.len();
                    for t in &part.tris {
                        for &i in t {
                            indices.push(u16::try_from(first + i as usize).ok()?);
                        }
                    }
                }
            }
        }
    }
    (next <= usize::from(u16::MAX)).then_some((vertex_bytes, indices))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A draw of groups whose hashes are their numbers: each group a
    /// triangle of its own element.
    fn draw(specs: &[(u64, u8, u32)]) -> (Vec<Vertex>, Vec<Group>, Vec<u32>) {
        let mut verts = Vec::new();
        let mut groups = Vec::new();
        for (k, &(hash, elem, colour)) in specs.iter().enumerate() {
            let base = verts.len() as u32;
            for p in [(0.0, 0.0), (100.0, 0.0), (0.0, 100.0)] {
                verts.push(Vertex { colour, aux: 255 << 24 | u32::from(elem) << 16, x: p.0, y: p.1 });
            }
            groups.push(Group { elem, verts: vec![base, base + 1, base + 2], tris: vec![[base, base + 1, base + 2]], hash, loose: false });
            let _ = k;
        }
        let colours = groups.iter().map(|g| verts[g.verts[0] as usize].colour).collect();
        (verts, groups, colours)
    }

    fn tf_of(e: u8) -> Option<Tf> {
        // Elements 0 and 1: a disc and a glyph at one place, the disc three
        // times the glyph; 2: text elsewhere.
        match e {
            0 => Some(Tf { sx: 4.8e-7, sy: -4.8e-7, tx: 0.9, ty: -0.9 }),
            1 => Some(Tf { sx: 1.6e-7, sy: -1.6e-7, tx: 0.9, ty: -0.9 }),
            2 => Some(Tf { sx: 1.6e-7, sy: -1.6e-7, tx: 0.2, ty: 0.2 }),
            3 => Some(Tf { sx: 4.8e-7, sy: -4.8e-7, tx: 0.9, ty: -0.9 }),
            _ => None,
        }
    }

    const GLYPH_A: u64 = 11;
    const GLYPH_L: u64 = 12;
    const OUTLINE_T: u64 = 13;
    const GLYPH_LB: u64 = 14;
    const GLYPH_T: u64 = 15;

    fn glyph(h: u64) -> Option<Kind> {
        match h {
            GLYPH_A => Some(Kind::A),
            GLYPH_L => Some(Kind::L),
            GLYPH_LB => Some(Kind::Lb),
            GLYPH_T => Some(Kind::T),
            _ => None,
        }
    }

    fn tables() -> Tables<'static> {
        Tables {
            glyph: &glyph,
            trigger: &|h| h == OUTLINE_T,
            label: &|c| match c {
                "A" => Some("ENTER".to_owned()),
                "LT" => Some("Z".to_owned()),
                _ => None,
            },
        }
    }

    fn edit_kinds(e: &[Option<Edit>]) -> Vec<&'static str> {
        e.iter()
            .map(|e| match e {
                None => "keep",
                Some(Edit::Drop) => "drop",
                Some(Edit::Replace(_)) => "replace",
            })
            .collect()
    }

    #[test]
    fn xbox_changes_nothing() {
        let (_, groups, colours) = draw(&[(1, 0, WHITE), (2, 0, BLACK), (GLYPH_A, 1, BLACK)]);
        let e = plan(&groups, &colours, &tf_of, Device::Xbox, &tables(), 0.0005);
        assert_eq!(edit_kinds(&e), ["keep", "keep", "keep"]);
    }

    #[test]
    fn a_draw_without_an_icon_is_left_alone() {
        let (_, groups, colours) = draw(&[(1, 2, WHITE), (2, 2, WHITE)]);
        for d in [Device::PlayStation, Device::Keyboard] {
            let e = plan(&groups, &colours, &tf_of, d, &tables(), 0.0005);
            assert_eq!(edit_kinds(&e), ["keep", "keep"]);
        }
    }

    #[test]
    fn playstation_replaces_only_the_glyph() {
        let (_, groups, colours) = draw(&[(1, 0, WHITE), (2, 0, BLACK), (GLYPH_A, 1, BLACK), (3, 2, WHITE)]);
        let e = plan(&groups, &colours, &tf_of, Device::PlayStation, &tables(), 0.0005);
        assert_eq!(edit_kinds(&e), ["keep", "keep", "replace", "keep"]);
    }

    #[test]
    fn keyboard_makes_a_cap_of_the_base_and_drops_the_rest() {
        let (_, groups, colours) = draw(&[(1, 0, WHITE), (2, 3, BLACK), (GLYPH_A, 1, BLACK), (3, 2, WHITE)]);
        let e = plan(&groups, &colours, &tf_of, Device::Keyboard, &tables(), 0.0005);
        assert_eq!(edit_kinds(&e), ["replace", "drop", "drop", "keep"]);
        let Some(Edit::Replace(parts)) = &e[0] else { panic!() };
        // Fill, rim and label.
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| !p.tris.is_empty()));
    }

    #[test]
    fn a_letter_in_a_trigger_outline_is_a_trigger_and_in_a_disc_a_stick() {
        let (_, groups, colours) = draw(&[(1, 0, WHITE), (OUTLINE_T, 3, BLACK), (GLYPH_L, 1, BLACK)]);
        let e = plan(&groups, &colours, &tf_of, Device::PlayStation, &tables(), 0.0005);
        assert_eq!(edit_kinds(&e), ["keep", "keep", "replace"], "LT gets L2");
        let (_, groups, colours) = draw(&[(1, 0, WHITE), (2, 3, BLACK), (GLYPH_L, 1, BLACK)]);
        let e = plan(&groups, &colours, &tf_of, Device::PlayStation, &tables(), 0.0005);
        assert_eq!(edit_kinds(&e), ["keep", "keep", "keep"], "the left stick keeps its L");
        // On a keyboard the trigger has a key (Z), the stick none in this table.
        let (_, groups, colours) = draw(&[(1, 0, WHITE), (OUTLINE_T, 3, BLACK), (GLYPH_L, 1, BLACK)]);
        let e = plan(&groups, &colours, &tf_of, Device::Keyboard, &tables(), 0.0005);
        assert_eq!(edit_kinds(&e), ["replace", "drop", "drop"]);
    }

    #[test]
    fn a_trigger_loses_its_t_on_a_playstation_pad() {
        let (_, groups, colours) = draw(&[(1, 0, WHITE), (OUTLINE_T, 3, BLACK), (GLYPH_L, 1, BLACK), (GLYPH_T, 1, BLACK)]);
        let e = plan(&groups, &colours, &tf_of, Device::PlayStation, &tables(), 0.0005);
        assert_eq!(edit_kinds(&e), ["keep", "keep", "replace", "drop"], "L2, not L2T");
    }

    #[test]
    fn shoulder_text_becomes_l1() {
        let (_, groups, colours) = draw(&[(1, 0, WHITE), (GLYPH_LB, 1, BLACK)]);
        let e = plan(&groups, &colours, &tf_of, Device::PlayStation, &tables(), 0.0005);
        assert_eq!(edit_kinds(&e), ["keep", "replace"]);
    }

    #[test]
    fn two_icons_apart_are_two_icons() {
        let far = |e: u8| match e {
            5 => Some(Tf { sx: 1.6e-7, sy: -1.6e-7, tx: 0.5, ty: 0.5 }),
            e => tf_of(e),
        };
        let (_, groups, colours) = draw(&[(GLYPH_A, 1, BLACK), (GLYPH_A, 5, BLACK)]);
        let e = plan(&groups, &colours, &far, Device::PlayStation, &tables(), 0.0005);
        assert_eq!(edit_kinds(&e), ["replace", "replace"]);
    }

    #[test]
    fn the_built_draw_has_the_new_shapes_after_the_old_vertices() {
        let (verts, groups, colours) = draw(&[(1, 0, WHITE), (2, 3, BLACK), (GLYPH_A, 1, BLACK), (3, 2, WHITE)]);
        let e = plan(&groups, &colours, &tf_of, Device::Keyboard, &tables(), 0.0005);
        let (bytes, indices) = build(&verts, 0, &groups, &e).unwrap();
        let count = bytes.len() / VERTEX_BYTES;
        assert!(count > verts.len());
        assert!(indices.iter().all(|&i| usize::from(i) < count));
        assert_eq!(indices.len() % 3, 0);
        // The kept text group's triangle is still there, by its old indices.
        assert!(indices.ends_with(&[9, 10, 11]));
    }

    #[test]
    fn the_new_shapes_land_where_the_old_ones_were() {
        // A cap made for the disc's element, seen through that element's
        // transform, is centred on the disc's centre.
        let (_, groups, colours) = draw(&[(1, 0, WHITE), (GLYPH_A, 1, BLACK)]);
        let e = plan(&groups, &colours, &tf_of, Device::Keyboard, &tables(), 0.0005);
        let Some(Edit::Replace(parts)) = &e[0] else { panic!() };
        let to = tf_of(0).unwrap();
        let fill = &parts[0].verts;
        let (mut x0, mut x1) = (f32::MAX, f32::MIN);
        for v in fill {
            let x = to.sx * v.x + to.tx;
            x0 = x0.min(x);
            x1 = x1.max(x);
        }
        assert!(((x0 + x1) / 2.0 - 0.9).abs() < 1e-3, "{x0} {x1}");
    }

    #[test]
    fn transform_reads_the_second_row() {
        let mut cb = vec![0u8; 128];
        let put = |cb: &mut Vec<u8>, i: usize, v: f32| cb[64 + i * 4..64 + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut cb, 8, 2e-7);
        put(&mut cb, 11, 0.5);
        put(&mut cb, 13, -3e-7);
        put(&mut cb, 15, -0.25);
        assert_eq!(transform(&cb, 1), Some(Tf { sx: 2e-7, sy: -3e-7, tx: 0.5, ty: -0.25 }));
        assert_eq!(transform(&cb, 0), None, "a zero scale is not a transform");
        assert_eq!(transform(&cb, 2), None, "past the buffer");
    }
}
