//! What a console program reads and writes, found from its code: the descriptors of its tables (buffers,
//! textures, samplers), the descriptors it takes from the heap by a number it read, and the dwords of its buffers
//! it reads at places the code gives. The last two are what [`super`] shapes: a number that picks a descriptor has
//! to name one of the right kind, and the shape search changes the dwords the program reads and no others.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use victory_shader::gfx10::{Fields, Operand};
use victory_shader::ir::{Inst, Program, Reg, Value};
use victory_shader::native::{NativeProgram, ResourceType, RootType};
use victory_shader::resource::{Resources, Role, Site, Source};
use victory_shader::{resource, spill, structure};

use super::WORDS;

/// What the console code does with one descriptor of a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Use {
    Raw,
    Typed,
    Constants,
    /// The dimension field of the image instructions: 0 1D, 1 2D, 2 3D, 5 2D array.
    Texture(u8),
}

/// A descriptor the code picks from the heap by a number: what has to lie where that number points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Raw,
    Typed,
    Texture(u8),
    /// A ray-tracing structure view a walk picks.
    Structure,
}

impl Kind {
    pub(super) const ALL: [Kind; 7] = [
        Kind::Raw,
        Kind::Typed,
        Kind::Texture(0),
        Kind::Texture(1),
        Kind::Texture(2),
        Kind::Texture(5),
        Kind::Structure,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Kind::Raw => "raw",
            Kind::Typed => "typed",
            Kind::Texture(0) => "tex1d",
            Kind::Texture(2) => "tex3d",
            Kind::Texture(5) => "tex2darray",
            Kind::Texture(_) => "tex2d",
            Kind::Structure => "structure",
        }
    }

    /// The first heap slot of the descriptors of this kind. Above the tables of the harness and far below the
    /// heap's end, so that a number no shape wrote names a null view, not a resource of another kind.
    pub(super) fn first_slot(self) -> u32 {
        0x8000 + 0x100 * Kind::ALL.iter().position(|&k| k == self).unwrap_or(0) as u32
    }
}

/// Descriptors of each kind in the heap; a shaped number picks one of the first [`PICKED`].
pub(super) const POOL: u32 = 16;
const PICKED: u32 = 8;

/// Where a dword the program reads lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Place {
    /// The view of root parameter `.0` at byte `.1` of its table.
    Table(u8, u32),
    /// Every heap descriptor of one kind.
    Pool(Kind),
}

/// A dword the program reads: at `offset` bytes, and every `step` bytes after it `count` times in all (a member of
/// an array of records).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Field {
    pub(super) place: Place,
    pub(super) offset: u32,
    pub(super) count: u32,
    pub(super) step: u32,
}

/// A dword whose number picks a descriptor from the heap, and the values that pick one of the right kind.
#[derive(Debug, Clone, Copy)]
pub(super) struct Index {
    pub(super) field: Field,
    /// The dword is `u low..high` shifted left by `shift`.
    pub(super) low: u32,
    pub(super) high: u32,
    pub(super) shift: u32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Descriptor {
    pub(super) used: Use,
    pub(super) unordered: bool,
    pub(super) stored: bool,
    /// Whether the console's used-resource list names it, and so says its kind.
    pub(super) listed: bool,
    /// Bytes per element as that list says (0: it says none).
    pub(super) stride: u32,
    /// Instructions that take a texel of it as an integer, less those that take one as a float.
    pub(super) integer: i32,
}

#[derive(Default)]
pub(super) struct Inputs {
    /// By (root parameter, byte in the table).
    pub(super) tables: BTreeMap<(u8, u32), Descriptor>,
    /// Root parameters that are tables of samplers.
    pub(super) sampler_tables: BTreeSet<u8>,
    /// The kinds of descriptor the code takes from the heap.
    pub(super) heap: BTreeSet<Kind>,
    pub(super) indices: Vec<Index>,
    /// Every dword of a view the code reads at a place it gives.
    pub(super) reads: BTreeSet<Field>,
    /// What the harness does not make, by name.
    pub(super) refused: BTreeSet<String>,
    /// Heap numbers whose source the harness did not find: they stay random, and name null views.
    pub(super) unplaced: usize,
    /// The numbers the code compares words with: a word it tests passes only as one of them.
    pub(super) literals: BTreeSet<u32>,
}

/// One term of the number that picks a heap descriptor: `((dword >> right) & mask) << left`.
struct Term {
    field: Field,
    right: u32,
    left: u32,
    bits: u32,
    /// Added to another term of the same number, so it does not have to name the heap slot itself.
    extra: bool,
}

struct Code<'a> {
    program: &'a Program,
    tracked: &'a Resources,
    native: &'a NativeProgram,
    /// The instruction or phi (block, index) that writes each value.
    writers: HashMap<Value, (usize, usize, bool)>,
}

fn constant(op: &Operand) -> Option<u32> {
    match *op {
        Operand::Const(c @ 128..=192) => Some(u32::from(c) - 128),
        Operand::Const(c @ 193..=208) => Some((192 - i32::from(c)) as u32),
        Operand::Literal(x) => Some(x),
        Operand::Scalar { code: 125, .. } => Some(0),
        _ => None,
    }
}

fn register(op: &Operand) -> Option<Reg> {
    match *op {
        Operand::Scalar { code: 125, .. } => None,
        Operand::Scalar { code, .. } => Some(Reg::S(code)),
        Operand::Vector { reg, .. } => Some(Reg::V(reg)),
        _ => None,
    }
}

fn sources(inst: &Inst) -> Vec<Operand> {
    match &inst.fields {
        Fields::Sop { src, .. } => src.clone(),
        Fields::Valu(v) => v.src.clone(),
        _ => Vec::new(),
    }
}

/// The number an operand adds to an offset: its constant part, and the bytes its variable part is a multiple of
/// (0: it has none).
struct Linear {
    add: u32,
    step: u32,
}

impl Code<'_> {
    fn linear(&self, inst: &Inst, op: &Operand, depth: u32) -> Linear {
        if let Some(c) = constant(op) {
            return Linear { add: c, step: 0 };
        }
        let unknown = Linear { add: 0, step: 4 };
        let Some(value) = register(op).and_then(|r| inst.read(r)) else { return unknown };
        let Some(&(b, i, false)) = self.writers.get(&value) else { return unknown };
        let writer = &self.program.blocks[b].insts[i];
        let src = sources(writer);
        if depth == 0 {
            return unknown;
        }
        let name = writer.name();
        match name {
            "s_mov_b32" | "v_mov_b32" | "v_readfirstlane_b32" => self.linear(writer, &src[0], depth - 1),
            "s_add_i32" | "s_add_u32" | "v_add_nc_u32" => {
                let (a, b) = (self.linear(writer, &src[0], depth - 1), self.linear(writer, &src[1], depth - 1));
                let step = match (a.step, b.step) {
                    (0, s) | (s, 0) => s,
                    (x, y) => x.min(y),
                };
                Linear { add: a.add.wrapping_add(b.add), step }
            }
            "s_mulk_i32" | "s_addk_i32" => {
                let Fields::Sop { imm: Some(imm), .. } = &writer.fields else { return unknown };
                if name == "s_mulk_i32" {
                    Linear { add: 0, step: u32::from(*imm).max(4) }
                } else {
                    unknown
                }
            }
            "s_mul_i32" | "v_mul_lo_u32" | "v_mul_u32_u24" => Linear {
                add: 0,
                step: src.iter().filter_map(constant).next().unwrap_or(4).max(4),
            },
            "s_lshl_b32" => Linear { add: 0, step: constant(&src[1]).map_or(4, |k| 1 << (k & 31)).max(4) },
            "v_lshlrev_b32" => Linear { add: 0, step: constant(&src[0]).map_or(4, |k| 1 << (k & 31)).max(4) },
            _ => unknown,
        }
    }

    /// Where the dword `lane` of what `load` (block, instruction) reads lies, if the code gives the place.
    fn read_at(&self, tables: &BTreeMap<(u8, u32), Descriptor>, load: Site, lane: u32) -> Option<Field> {
        let inst = &self.program.blocks[load.0].insts[load.1];
        let descriptor = self.tracked.descriptors.iter().find(|d| d.site == load && d.role == Role::Resource)?;
        let Source::Loaded { load: from, first } = &descriptor.source else { return None };
        let address = self.tracked.scalar.iter().find(|s| s.0 == *from).map(|s| s.1)?;
        let parameter = self.native.layout.get(address.param)?;
        let (place, stride) = match parameter.root {
            RootType::Table if address.dynamic.is_none() => {
                let byte = address.offset + 4 * u32::from(*first);
                (Place::Table(parameter.slot, byte), tables.get(&(parameter.slot, byte))?.stride)
            }
            RootType::ResourceHeap => (Place::Pool(self.kind_of(*from)?), 0),
            _ => return None,
        };
        let (start, step, indexed) = match &inst.fields {
            Fields::Smem { offset, soffset, .. } => {
                let s = self.linear(inst, soffset, 8);
                let start = (*offset as u32).wrapping_add(s.add);
                (start, if stride != 0 { stride } else { s.step }, s.step != 0)
            }
            Fields::Buffer { addr, soffset, offset, idxen, offen, .. } => {
                let s = self.linear(inst, soffset, 8);
                let mut start = u32::from(*offset).wrapping_add(s.add);
                let mut step = s.step;
                let mut indexed = s.step != 0;
                let Operand::Vector { reg, .. } = *addr else { return None };
                let vector = |k: u8| Operand::Vector { reg: reg + k, dwords: 1 };
                if *idxen {
                    let n = self.linear(inst, &vector(0), 8);
                    let element = if stride != 0 { stride } else { 16 };
                    start = start.wrapping_add(n.add.wrapping_mul(element));
                    if n.step != 0 {
                        (step, indexed) = (element, true);
                    }
                }
                if *offen {
                    let n = self.linear(inst, &vector(u8::from(*idxen)), 8);
                    start = start.wrapping_add(n.add);
                    if n.step != 0 {
                        (step, indexed) = (if stride != 0 { stride } else { n.step }, true);
                    }
                }
                (start, step, indexed)
            }
            _ => return None,
        };
        let start = start.wrapping_add(4 * lane);
        let step = if indexed { (step.max(4)).next_multiple_of(4) } else { 0 };
        let offset = if step != 0 { start % step } else { start } & !3;
        (offset < 4 * WORDS as u32).then(|| Field {
            place,
            offset,
            count: if step != 0 { (4 * WORDS as u32 - offset).div_ceil(step) } else { 1 },
            step,
        })
    }

    /// The kind of the descriptor the scalar load at `load` takes from the heap, from what is done with it.
    fn kind_of(&self, load: Site) -> Option<Kind> {
        let mut found = None;
        for d in &self.tracked.descriptors {
            if d.role != Role::Resource || !matches!(&d.source, Source::Loaded { load: l, .. } if *l == load) {
                continue;
            }
            let inst = &self.program.blocks[d.site.0].insts[d.site.1];
            let name = inst.name();
            let kind = match &inst.fields {
                Fields::Image { dim, .. } => Kind::Texture(*dim),
                _ if name.starts_with("tbuffer_") || name.contains("_format") => Kind::Typed,
                _ => Kind::Raw,
            };
            // (a buffer read both ways is viewed typed: a raw load reads the same bytes of it)
            found = Some(match (found, kind) {
                (Some(Kind::Typed), Kind::Raw) => Kind::Typed,
                _ => kind,
            });
        }
        found
    }

    /// The loads the number `value` is made of, each with the shifts between the dword and the number.
    fn terms(
        &self,
        tables: &BTreeMap<(u8, u32), Descriptor>,
        value: Value,
        (right, left, bits): (u32, u32, u32),
        seen: &mut BTreeSet<Value>,
        out: &mut Vec<Term>,
    ) {
        if !seen.insert(value) {
            return;
        }
        let Some(&(b, i, phi)) = self.writers.get(&value) else { return };
        if phi {
            for &arg in &self.program.blocks[b].phis[i].args {
                self.terms(tables, arg, (right, left, bits), seen, out);
            }
            return;
        }
        let inst = &self.program.blocks[b].insts[i];
        let name = inst.name();
        if name.starts_with("s_buffer_load") || name.starts_with("buffer_load") {
            let data = match &inst.fields {
                Fields::Smem { data, .. } | Fields::Buffer { data, .. } => *data,
                _ => None,
            };
            let lane = inst.writes.iter().position(|w| w.1 == value).unwrap_or(0);
            if data.is_some()
                && let Some(field) = self.read_at(tables, (b, i), lane as u32)
            {
                out.push(Term { field, right, left, bits, extra: false });
            }
            return;
        }
        let src = sources(inst);
        let mut go = |op: &Operand, how: (u32, u32, u32), out: &mut Vec<Term>| {
            if let Some(v) = register(op).and_then(|r| inst.read(r)) {
                self.terms(tables, v, how, seen, out);
            }
        };
        let k = |n: usize| src.get(n).and_then(constant);
        // The operands whose numbers add up to the result, each with its shifts.
        let added: Vec<(usize, (u32, u32, u32))> = match name {
            "s_mov_b32" | "v_mov_b32" | "v_readfirstlane_b32" => vec![(0, (right, left, bits))],
            "s_lshl_b32" => vec![(0, (right, left + k(1).unwrap_or(0), bits))],
            "v_lshlrev_b32" => vec![(1, (right, left + k(0).unwrap_or(0), bits))],
            "s_lshr_b32" => vec![(0, (right + k(1).unwrap_or(0), left, bits))],
            "v_lshrrev_b32" => vec![(1, (right + k(0).unwrap_or(0), left, bits))],
            "v_bfe_u32" => vec![(0, (right + k(1).unwrap_or(0), left, bits.min(k(2).unwrap_or(32))))],
            "s_bfe_u32" => {
                let range = k(1).unwrap_or(32 << 16);
                vec![(0, (right + (range & 31), left, bits.min(range >> 16 & 127)))]
            }
            "v_lshl_or_u32" | "v_lshl_add_u32" => {
                vec![(0, (right, left + k(1).unwrap_or(0), bits)), (2, (right, left, bits))]
            }
            "v_and_or_b32" => vec![(0, (right, left, bits)), (2, (right, left, bits))],
            "s_and_b32" | "v_and_b32" | "s_or_b32" | "v_or_b32" | "s_add_i32" | "s_add_u32" | "v_add_nc_u32"
            | "v_add_co_u32" | "v_add3_u32" | "v_or3_b32" | "v_min_u32" | "s_min_u32" => {
                (0..src.len()).map(|n| (n, (right, left, bits))).collect()
            }
            // (one or the other, not their sum)
            "v_cndmask_b32" | "s_cselect_b32" => {
                go(&src[0], (right, left, bits), out);
                go(&src[1], (right, left, bits), out);
                return;
            }
            _ => return,
        };
        let first = out.len();
        for (n, how) in added {
            let before = out.len();
            go(&src[n], how, out);
            if before > first {
                for t in &mut out[before..] {
                    t.extra = true;
                }
            }
        }
    }

    /// Whether the texels `inst` loads are used as integers (positive), floats (negative) or neither.
    fn integer(&self, readers: &HashMap<Value, Vec<(usize, usize, bool)>>, inst: &Inst) -> i32 {
        let mut vote = 0;
        let mut seen = BTreeSet::new();
        let mut left: Vec<Value> = inst.writes.iter().filter(|w| matches!(w.0, Reg::V(_))).map(|w| w.1).collect();
        while let Some(value) = left.pop() {
            if !seen.insert(value) {
                continue;
            }
            for &(b, i, phi) in readers.get(&value).into_iter().flatten() {
                if phi {
                    left.push(self.program.blocks[b].phis[i].value);
                    continue;
                }
                let reader = &self.program.blocks[b].insts[i];
                let name = reader.name();
                if matches!(name, "v_mov_b32" | "s_mov_b32" | "v_readfirstlane_b32" | "v_cndmask_b32") {
                    left.extend(reader.writes.iter().map(|w| w.1));
                } else if name.starts_with("v_cvt_f32_u")
                    || name.starts_with("v_cvt_f32_i")
                    || name.ends_with("_u32") && name.starts_with("v_cmp")
                    || name.ends_with("_i32") && name.starts_with("v_cmp")
                    || ["v_and_", "v_or_", "v_or3", "v_xor", "v_lsh", "v_ashr", "v_bf", "v_add_nc", "s_"]
                        .iter()
                        .any(|p| name.starts_with(p))
                {
                    vote += 1;
                } else if name.ends_with("_f32") {
                    vote -= 1;
                }
            }
        }
        vote
    }
}

/// What the console program `native` reads and writes.
pub(super) fn inputs(native: &NativeProgram) -> Result<Inputs, String> {
    let program = spill::build(native).map_err(|e| e.to_string())?;
    let structured = structure::structure(&program).map_err(|e| e.to_string())?;
    let tracked = resource::track(&program, &native.layout, native.stage, Some(&structured)).map_err(|e| e.to_string())?;
    let mut writers = HashMap::new();
    let mut readers: HashMap<Value, Vec<(usize, usize, bool)>> = HashMap::new();
    for (b, block) in program.blocks.iter().enumerate() {
        for (i, phi) in block.phis.iter().enumerate() {
            writers.insert(phi.value, (b, i, true));
            for &arg in &phi.args {
                readers.entry(arg).or_default().push((b, i, true));
            }
        }
        for (i, inst) in block.insts.iter().enumerate() {
            for w in &inst.writes {
                writers.insert(w.1, (b, i, false));
            }
            for r in &inst.reads {
                readers.entry(r.1).or_default().push((b, i, false));
            }
        }
    }
    let code = Code { program: &program, tracked: &tracked, native, writers };
    let mut out = Inputs::default();
    let mut refuse = |what: &str| {
        out.refused.insert(what.to_owned());
    };
    let mut heap_loads = BTreeSet::new();
    for d in &tracked.descriptors {
        let inst = &program.blocks[d.site.0].insts[d.site.1];
        let name = inst.name();
        // (the walks' node tests: the host's query stands in their place)
        if name.starts_with("image_bvh") {
            continue;
        }
        let image = match &inst.fields {
            Fields::Image { dim, .. } if name.starts_with("image_") => Some(*dim),
            _ => None,
        };
        let used = if let Some(dim) = image {
            if !matches!(dim, 0 | 1 | 2 | 5) {
                refuse("a cube or multisampled texture");
                continue;
            }
            Use::Texture(dim)
        } else if name.starts_with("tbuffer_") || name.starts_with("buffer_") && name.contains("_format") {
            Use::Typed
        } else if name.starts_with("buffer_") {
            Use::Raw
        } else if name.starts_with("s_buffer_") {
            Use::Constants
        } else {
            refuse("a descriptor used by an instruction the harness does not know");
            continue;
        };
        let stored = name.contains("store") || name.contains("atomic");
        for source in d.source.leaves() {
            let (load, first) = match source {
                Source::Loaded { load, first } => (load, first),
                // (an immediate sampler is in the root signature; a view built around an address is title memory:
                // the translation says whether it still reads any)
                Source::Built { .. } | Source::Constant(_) => continue,
                _ => {
                    refuse("a descriptor the harness cannot place");
                    continue;
                }
            };
            let Some(address) = tracked.scalar.iter().find(|s| s.0 == *load).map(|s| s.1) else {
                refuse("an untracked descriptor load");
                continue;
            };
            let parameter = native.layout.get(address.param);
            if parameter.is_some_and(|p| p.root == RootType::ResourceHeap) && d.role == Role::Resource {
                // (the pool's descriptors are read views, and nothing reads them back)
                if stored {
                    refuse("a store through a heap descriptor");
                }
                heap_loads.insert(*load);
                continue;
            }
            if address.dynamic.is_some() {
                refuse("a descriptor picked by a computed table offset");
                continue;
            }
            let Some(parameter) = parameter.filter(|p| p.root == RootType::Table) else {
                refuse("a descriptor outside the root tables");
                continue;
            };
            if d.role == Role::Sampler {
                out.sampler_tables.insert(parameter.slot);
                continue;
            }
            let byte = address.offset + 4 * u32::from(*first);
            let listed = native.used.iter().find(|u| u.slot == parameter.slot && u.table_offset_dwords * 4 == byte);
            let kind = listed.map(|u| u.kind);
            // (what lies in the heap is what the title's signature says, however the code reads it: a constant
            // buffer view it reads with `buffer_load` is a constant buffer view there, and a shader resource it
            // reads with `s_buffer_load` is a raw buffer)
            let used = match (kind, used) {
                (_, Use::Texture(dim)) => Use::Texture(dim),
                (Some(ResourceType::Cbv), _) => Use::Constants,
                (Some(_), Use::Constants) => Use::Raw,
                _ => used,
            };
            let entry = out.tables.entry((parameter.slot, byte)).or_insert(Descriptor {
                used,
                unordered: kind == Some(ResourceType::Uav) || kind.is_none() && stored,
                stored: false,
                listed: listed.is_some(),
                stride: listed.map_or(0, |u| u.stride),
                integer: 0,
            });
            entry.stored |= stored;
            entry.unordered |= kind.is_none() && stored;
            if entry.used != used {
                match (entry.used, used) {
                    // (a descriptor read both ways is viewed raw)
                    (Use::Typed | Use::Constants, Use::Raw) => entry.used = Use::Raw,
                    (Use::Raw, Use::Typed | Use::Constants) | (Use::Constants, Use::Typed) => {}
                    (Use::Typed, Use::Constants) => {}
                    _ => refuse("one descriptor used as two kinds of resource"),
                }
            }
            if matches!(used, Use::Texture(_)) && name.starts_with("image_load") {
                entry.integer += code.integer(&readers, inst);
            }
        }
    }
    // The structure views a walk picks from the heap: loads of four dwords no instruction
    // names as a descriptor (the walk reads the structure's root through them).
    let named: BTreeSet<Site> = tracked
        .descriptors
        .iter()
        .flat_map(|d| d.source.leaves())
        .filter_map(|s| match s {
            Source::Loaded { load, .. } | Source::Fetched { load, .. } => Some(*load),
            _ => None,
        })
        .collect();
    let structures: BTreeSet<Site> = tracked
        .scalar
        .iter()
        .filter(|(load, address)| {
            program.blocks[load.0].insts[load.1].name() == "s_load_dwordx4"
                && !named.contains(load)
                && native.layout.get(address.param).is_some_and(|p| p.root == RootType::ResourceHeap)
        })
        .map(|s| s.0)
        .collect();
    heap_loads.extend(&structures);
    // The heap: what kind each load takes, and which dwords the number comes from.
    for load in heap_loads {
        let Some(kind) = structures.contains(&load).then_some(Kind::Structure).or_else(|| code.kind_of(load)) else {
            out.refused.insert("a heap descriptor of no known kind".into());
            continue;
        };
        out.heap.insert(kind);
        let Some(dynamic) = tracked.scalar.iter().find(|s| s.0 == load).and_then(|s| s.1.dynamic) else {
            out.unplaced += 1;
            continue;
        };
        let mut terms = Vec::new();
        code.terms(&out.tables, dynamic, (0, 0, 32), &mut BTreeSet::new(), &mut terms);
        if terms.is_empty() {
            out.unplaced += 1;
        }
        // The descriptor's place in the heap is the number over 32: the first term takes the pool's first slot,
        // the others pick among the pool's first few (or add nothing to it).
        for t in &terms {
            let first = kind.first_slot();
            let unit = |x: u32| ((u64::from(x) << 5 >> t.left) as u32) << (t.right & 31);
            let (low, high) = if t.extra { (0, 0) } else { (first, first + PICKED - 1) };
            let step = unit(1).max(1);
            let scale = step.trailing_zeros();
            let (low, high) = (unit(low) >> scale, unit(high) >> scale);
            if t.bits < 32 && u64::from(high) >= 1 << t.bits {
                out.unplaced += 1;
                continue;
            }
            out.indices.push(Index { field: t.field, low, high, shift: scale });
        }
    }
    // Every dword the code reads of a view, and what it compares words with.
    for (b, block) in program.blocks.iter().enumerate() {
        for (i, inst) in block.insts.iter().enumerate() {
            let name = inst.name();
            if (name.starts_with("s_cmp") || name.starts_with("v_cmp")) && !name.ends_with("_f32") {
                out.literals.extend(sources(inst).iter().filter_map(|op| match *op {
                    Operand::Literal(x) if x != u32::MAX => Some(x),
                    _ => None,
                }));
            }
            if !(name.starts_with("s_buffer_load") || name.starts_with("buffer_load")) {
                continue;
            }
            for lane in 0..inst.writes.len().min(16) {
                if let Some(field) = code.read_at(&out.tables, (b, i), lane as u32) {
                    out.reads.insert(field);
                }
            }
        }
    }
    Ok(out)
}
