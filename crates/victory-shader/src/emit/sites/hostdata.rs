//! What the code after a walk reads of the committed hit that the query does not give as one
//! register: the hit triangle's vertex positions (from the host's copies of its bottom
//! levels' triangles), the instance's ObjectToWorld3x4, and two words of the console's
//! format. A program that reads them keeps them in spare registers beside its group's field
//! registers; each listed load becomes moves from them.
//!
//! **The two format words.** Both describe how the console's structure stores a triangle, so
//! the host gives the values that say "the vertices as they stand":
//! - the header's word at +60 ([`HEADER_FRAME`]) is the frame the structure's vertices are
//!   stored in. The programs' own code reads it: top byte 0 (`word <= 0x00FFFFFF`) takes the
//!   vertices as read and turns no normal; else each of its low three bytes is a float
//!   exponent the vertices are divided by (`(0xFEFEFE - word) << 23`, and `<< 15`, `<< 7`),
//!   and bits 24-29 choose a rotation from a table in the code. 0x7F in a byte is exponent
//!   127, a factor of 1: 0x007F7F7F is the identity, and the host's copies hold the
//!   positions the structure was built from, in no other frame.
//! - the triangle node's word at +60 ([`ORDER_WORD`]) says, a byte a node type, which of the
//!   node's vertex slots hold the triangle's vertices: the code extracts from it the offsets
//!   `12 * slot` of its three loads. The recogniser works the same arithmetic out with this
//!   word and node type 0 ([`super::recognise`]) and takes each load for the vertex its slot
//!   then is; 9 is slot k holding vertex k (the offsets 12, 0 and 24 of the three loads).
//!
//! **The positions** need the copy of the hit's bottom level, which a hit may not have (the
//! pool is full, the geometry's format has no copy). The code reads them under its own test of
//! the pointer's kind (`4 > (pointer & 7)`: a triangle); that compare becomes "this lane has
//! a copy", so a lane without one is passed by as a lane whose node is not a triangle.

use crate::gfx10::Encoding;
use crate::ir::{Block, Inst, Reg};

use super::{FIELD_REGS, Field, Site, encoded};

/// The header's frame word of a structure whose vertices are stored as they are (see above).
pub(crate) const HEADER_FRAME: u32 = 0x007F_7F7F;

/// The triangle node's word that orders its vertices: slot k holds vertex k (see above).
pub(crate) const ORDER_WORD: u32 = 9;

/// Registers of the positions: whether the lane has a copy, then each vertex's x, y, z.
const POSITION_REGS: u8 = 10;
/// Registers of ObjectToWorld3x4, row by row.
const MATRIX_REGS: u8 = 12;

/// What a group of sites needs beyond its field registers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Needs {
    pub positions: bool,
    pub matrix: bool,
}

impl Needs {
    /// What the loads of the sites of `group` among `sites` ask for.
    pub(crate) fn of(sites: &[Site], group: usize) -> Needs {
        let mut needs = Needs::default();
        for &(_, field) in sites.iter().filter(|s| s.group == group).flat_map(|s| s.loads) {
            needs.positions |= matches!(field, Field::VertexPosition(_));
            needs.matrix |= matches!(field, Field::ObjectToWorld(_));
        }
        needs
    }

    /// The registers they take, after the group's field registers.
    pub(crate) fn regs(self) -> u8 {
        u8::from(self.positions) * POSITION_REGS + u8::from(self.matrix) * MATRIX_REGS
    }

    /// Where the matrix lies among them.
    fn matrix_at(self) -> u8 {
        u8::from(self.positions) * POSITION_REGS
    }
}

/// The values of the two words that are constants of the format, as `v_mov_b32` sources.
fn constant_source(field: Field) -> Option<Vec<u32>> {
    match field {
        // (a literal follows the instruction)
        Field::HeaderFrame => Some(vec![255, HEADER_FRAME]),
        Field::OrderByte => Some(vec![128 + ORDER_WORD]),
        _ => None,
    }
}

/// The listed load at `offset` (in every block holding it) replaced by moves into its
/// destinations from the registers of `field`, where `fields` is the group's first field
/// register.
pub(super) fn replace_load(
    blocks: &mut [Block],
    offset: usize,
    field: Field,
    fields: u8,
    needs: Needs,
    wave64: bool,
    vgprs: u16,
) -> Result<(), &'static str> {
    const WHY: &str = "listed load of the hit's data";
    let extra = fields + FIELD_REGS;
    let mut found = false;
    for block in blocks.iter_mut() {
        let mut k = 0;
        while k < block.insts.len() {
            if block.insts[k].machine.offset != offset {
                k += 1;
                continue;
            }
            found = true;
            let mut dst: Vec<u8> = block.insts[k]
                .writes
                .iter()
                .filter_map(|w| match w.0 {
                    Reg::V(v) => Some(v),
                    _ => None,
                })
                .collect();
            dst.sort_unstable();
            let sources: Vec<Vec<u32>> = match field {
                Field::HeaderFrame | Field::OrderByte if dst.len() == 1 => vec![constant_source(field).ok_or(WHY)?],
                Field::ObjectToWorld(row) if row < 3 && dst.len() <= 4 => {
                    let at = extra + needs.matrix_at() + 4 * row;
                    (0..dst.len() as u8).map(|c| vec![256 + u32::from(at + c)]).collect()
                }
                Field::VertexPosition(vertex) if vertex < 3 && dst.len() <= 3 => {
                    let at = extra + 1 + 3 * vertex;
                    (0..dst.len() as u8).map(|c| vec![256 + u32::from(at + c)]).collect()
                }
                _ => return Err(WHY),
            };
            if dst.is_empty() {
                return Err(WHY);
            }
            let moves = dst
                .iter()
                .zip(sources)
                .map(|(&d, src)| {
                    let mut words = vec![0x7E00_0000 | u32::from(d) << 17 | 1 << 9 | src[0]];
                    words.extend(&src[1..]);
                    encoded(&words, Encoding::Vop1, 1, "v_mov_b32", offset, wave64, vgprs)
                })
                .collect::<Result<Vec<Inst>, _>>()?;
            let n = moves.len();
            block.insts.splice(k..=k, moves);
            k += n;
        }
    }
    if found { Ok(()) } else { Err(WHY) }
}

/// The compare at `offset`, the code's test that the hit's node is a triangle, replaced by
/// the test of the lane's register that says it has a copy (the first of the positions'
/// registers). `v_cmp_gt_u32` and `v_cmpx_gt_u32` in their short form alone.
pub(super) fn replace_gate(blocks: &mut [Block], offset: usize, fields: u8, wave64: bool, vgprs: u16) -> Result<(), &'static str> {
    const WHY: &str = "the position test";
    let has = u32::from(fields + FIELD_REGS);
    let mut found = false;
    for inst in blocks.iter_mut().flat_map(|b| b.insts.iter_mut()).filter(|i| i.machine.offset == offset) {
        let (opcode, name) = match inst.name() {
            "v_cmp_gt_u32" => (0xC5, "v_cmp_ne_u32"),
            "v_cmpx_gt_u32" => (0xD5, "v_cmpx_ne_u32"),
            _ => return Err(WHY),
        };
        if inst.machine.encoding != Encoding::Vopc {
            return Err(WHY);
        }
        // 0, v<has>
        *inst = encoded(&[0x7C00_0000 | u32::from(opcode) << 17 | has << 9 | 128], Encoding::Vopc, opcode, name, offset, wave64, vgprs)?;
        found = true;
    }
    if found { Ok(()) } else { Err(WHY) }
}
