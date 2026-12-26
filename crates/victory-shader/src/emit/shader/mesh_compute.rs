//! `VICTORY_MESH_COMPUTE` (off unset): a mesh program does its work in a compute pass in front of its draws. `auto`
//! (or `1`): every program the form takes and the cost rule ([`MESH_RULE_OUTPUTS`]) picks; `<hash>,<hash>,..`: those
//! programs (the first 16 hex digits of the BLAKE3 of the container), for comparing by hand. A mesh group of 128 vertices
//! and 128 primitives reserves output memory for all of them while it runs, so few groups run at once; a compute
//! group reserves none.
//!
//! One translation of a taken program gives two programs beside the plain one ([`super::MeshCompute`]):
//!
//! - compute: the program as `cs`, which writes its outputs to a raw buffer;
//! - mesh (the program's own code after): it reads the outputs where its group has a place in the buffer and runs
//!   its own body where it has none.
//!
//! The buffer as a program sees it at root UAV `u<SLOT_MESH_OUT>` (`ROOT_CBV_SPACE`): a counter in its first word,
//! in units of 16 bytes, and the outputs from [`MESH_OUT_BASE`] bytes on. `u<SLOT_MESH_ROW>` is the draw's row, one
//! word a group by `groupId.x`: the group's place in units of 16 bytes, or all ones. A group's part is 128 words for
//! each output (signature, row, column) and then one word a triangle with its three 8-bit indices.
//!
//! What a program must be to take this form is what [`Shader::mesh_refusal`] asks: one wave of 32 (so no store, atomic,
//! group memory, derivative or operation across lanes but the first lane's value), 128 vertices and primitives, no id
//! the draw gives, no per-primitive output. The compute form is then the program's own operations with the output calls
//! replaced. `VICTORY_MESH_COMPUTE_CAP_MB` (128): bytes of outputs the buffer holds; the layer reads the same.

use super::super::bitcode::{Attr, Bin, Term, Ty, V, pred};
use super::Shader;

/// Root UAVs in `ROOT_CBV_SPACE` of both forms: the outputs' buffer and the draw's row.
pub const SLOT_MESH_OUT: u8 = 250;
pub const SLOT_MESH_ROW: u8 = 249;
/// Words of a row: one a group, the last for a group that has none.
pub const MESH_ROW_ENTRIES: u32 = 2048;
/// Bytes from the start of the buffer's view to the outputs.
pub const MESH_OUT_BASE: u32 = 4096;
/// The most outputs a taken program writes.
const MOST_OUTPUTS: usize = 60;
/// Bytes of the largest group (the buffer keeps as much past its end for the groups with no place).
pub const MESH_GROUP_MOST: u32 = (MOST_OUTPUTS as u32 * 512 + 512).next_multiple_of(4096);
const NONE: u32 = u32::MAX;
/// The cost rule of `VICTORY_MESH_COMPUTE=auto`: a program is taken where it writes this many scalars a vertex or more
/// (position included). A mesh group holds output memory for all 128 vertices while it runs, so these are the programs
/// that run few groups at once. The depth and shadow programs write 4 to 10 and are left, the two heavy cascade programs
/// of the hand list among them. Not timed on the turning frame (`docs/findings-geo-all-2026-12-24.md`).
pub const MESH_RULE_OUTPUTS: usize = 24;

/// Bytes of outputs the buffer holds (`VICTORY_MESH_COMPUTE_CAP_MB`): part of the compute form.
pub fn mesh_compute_cap() -> u32 {
    let mb = crate::asked::var("VICTORY_MESH_COMPUTE_CAP_MB").ok().and_then(|v| v.trim().parse::<u32>().ok());
    mb.unwrap_or(128).clamp(1, 1024) << 20
}

/// The hashes of `VICTORY_MESH_COMPUTE`.
pub fn mesh_compute_names(value: &str) -> impl Iterator<Item = u64> {
    value.split(',').filter_map(|h| u64::from_str_radix(h.trim(), 16).ok())
}

/// Whether `VICTORY_MESH_COMPUTE` leaves the choice of programs to the cost rule.
fn mesh_compute_by_rule(value: &str) -> bool {
    matches!(value.trim(), "auto" | "1")
}

/// Whether a value of `VICTORY_MESH_COMPUTE` asks for the forms of any program.
pub fn mesh_compute_asked(value: &str) -> bool {
    mesh_compute_by_rule(value) || mesh_compute_names(value).next().is_some()
}

/// Whether the forms of the program of this hash are asked for: by name, or because the rule decides.
pub(crate) fn listed(hash: u64) -> bool {
    crate::asked::var("VICTORY_MESH_COMPUTE").is_ok_and(|v| mesh_compute_by_rule(&v) || mesh_compute_names(&v).any(|h| h == hash))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    /// The plain program, unchanged: the translation only says whether the program takes the other two.
    Ask,
    /// The mesh program that reads the outputs or does the work itself.
    Mesh,
    Compute,
}

thread_local! {
    /// The form the translation under way makes of its program, and whether it did (then: whether the program takes
    /// a texture): set and read around one translation (`emit::mesh_forms`).
    static FORM: std::cell::Cell<Option<Form>> = const { std::cell::Cell::new(None) };
    static MADE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `translate` for `form`; with `None` if the program did not take it, else whether it takes a texture.
pub(crate) fn with_form<T>(form: Form, translate: impl FnOnce() -> T) -> (T, Option<bool>) {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            FORM.set(None);
        }
    }
    let _restore = Restore;
    FORM.set(Some(form));
    MADE.set(None);
    let out = translate();
    (out, MADE.get())
}

/// One output of the program: `(opcode, signature id, row, column, value type suffix)`.
type Output = (u32, u32, u32, u32, String);

impl Shader {
    /// The last step before the module is described: nothing changes unless a form was asked for and the program
    /// may take it. `folded`: the program was folded to one wave of 32 (`try_fold_mesh_wave32`), which also says
    /// it has no store, atomic, group memory, quad or cross-lane wave operation and no thread id but the group's x.
    pub(super) fn mesh_form(&mut self, folded: bool) {
        let Some(form) = FORM.get() else { return };
        let by_rule = crate::asked::var("VICTORY_MESH_COMPUTE").is_ok_and(|v| mesh_compute_by_rule(&v));
        let outputs = match self.mesh_refusal(folded) {
            Ok(outputs) if by_rule && outputs.len() < MESH_RULE_OUTPUTS => return,
            Ok(outputs) => outputs,
            Err(why) => {
                // (Under the rule every mesh program is asked: a refusal is no news. A named one is asked once first.)
                if !by_rule {
                    eprintln!("mesh compute: a listed program is left as it is: {why}");
                }
                return;
            }
        };
        match form {
            Form::Ask => {}
            Form::Compute => {
                self.mesh_as_compute(&outputs);
                self.m.drop_unused_functions();
            }
            Form::Mesh => self.mesh_reads(&outputs),
        }
        MADE.set(Some(self.takes_textures));
    }

    fn mesh_refusal(&self, folded: bool) -> Result<Vec<Output>, &'static str> {
        let Some(mesh) = self.mesh else { return Err("no mesh program") };
        if !folded || self.threads != Some([32, 1, 1]) {
            return Err("not folded to one wave of 32");
        }
        if mesh.max_vertices != 128 || mesh.max_primitives != 128 {
            return Err("not 128 vertices and 128 primitives");
        }
        if !matches!(self.m.term_of(0), Some(Term::Br(_))) {
            return Err("its entry does not end in a plain branch");
        }
        let mut counts = 0;
        let mut outputs: Vec<Output> = Vec::new();
        for block in 0..self.m.block_count() {
            for (_, code, args) in self.m.calls(block) {
                match code {
                    Some(168) => {
                        counts += 1;
                        if block != 0 || self.m.int_value(args[1]) != Some(128) || self.m.int_value(args[2]) != Some(128) {
                            return Err("its output counts are not 128 and 128 in the entry");
                        }
                    }
                    // sampling and level of detail with implicit derivatives, derivatives
                    Some(60 | 61 | 64 | 81 | 83..=86) => return Err("derivatives"),
                    // view id, the mesh payload, start vertex and instance
                    Some(138 | 170 | 256 | 257) => return Err("an id the draw gives"),
                    Some(172) => return Err("per-primitive outputs"),
                    _ => {}
                }
            }
        }
        if counts != 1 {
            return Err("not one setMeshOutputCounts");
        }
        for block in 0..self.m.block_count() {
            for (i, code, args) in self.m.calls(block) {
                if code != Some(171) {
                    continue;
                }
                let at = |k: usize| args.get(k).and_then(|&a| self.m.int_value(a)).and_then(|v| u32::try_from(v).ok());
                let (Some(sig), Some(row), Some(col)) = (at(1), at(2), at(3)) else { return Err("an output row or column made at run time") };
                let ty = self.m.call_suffix(i).to_owned();
                if ty != "f32" && ty != "i32" {
                    return Err("an output that is not f32 or i32");
                }
                if !outputs.iter().any(|o| (o.1, o.2, o.3) == (sig, row, col)) {
                    outputs.push((171, sig, row, col, ty));
                }
            }
        }
        if outputs.is_empty() || outputs.len() > MOST_OUTPUTS {
            return Err("no outputs, or more than 60");
        }
        Ok(outputs)
    }

    fn group_bytes(outputs: usize) -> u32 {
        outputs as u32 * 512 + 512
    }

    /// The group's id along `axis`.
    fn group_id(&mut self, block: usize, axis: u32) -> V {
        let axis = self.m.i32(axis);
        self.op(block, "groupId.i32", Attr::ReadNone, self.t.i32, 94, &[axis])
    }

    /// Whether the group has a word in its draw's row, and which (the last word for a group without).
    fn mesh_row_entry(&mut self, block: usize) -> (V, V) {
        let (x, y, z) = (self.group_id(block, 0), self.group_id(block, 1), self.group_id(block, 2));
        let zero = self.m.i32(0);
        let most = self.m.i32(MESH_ROW_ENTRIES - 1);
        let yz = self.m.bin(block, Bin::Or, y, z);
        let flat = self.m.cmp(block, pred::EQ, yz, zero);
        let in_row = self.m.cmp(block, pred::IULT, x, most);
        let listed = self.m.bin(block, Bin::And, flat, in_row);
        let word = self.m.select(block, listed, x, most);
        let four = self.m.i32(4);
        (listed, self.m.bin(block, Bin::Mul, word, four))
    }

    fn load_word(&mut self, block: usize, h: V, at: V) -> V {
        let i32t = self.t.i32;
        let res = self.m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let undef = self.m.undef(i32t);
        let (mask, align) = (self.m.i8(1), self.m.i32(4));
        let r = self.op(block, "rawBufferLoad.i32", Attr::ReadOnly, res, 139, &[h, at, undef, mask, align]);
        self.m.extract(block, r, 0)
    }

    fn store_words(&mut self, block: usize, h: V, at: V, ty: &str, values: &[V]) {
        let value_ty: Ty = self.m.type_of(values[0]);
        let undef_at = self.m.undef(self.t.i32);
        let undef = self.m.undef(value_ty);
        let mut v = [undef; 4];
        v[..values.len()].copy_from_slice(values);
        let mask = self.m.i8((1 << values.len()) - 1);
        let align = self.m.i32(4);
        let void = self.t.void;
        self.op(block, &format!("rawBufferStore.{ty}"), Attr::NoUnwind, void, 140, &[h, at, undef_at, v[0], v[1], v[2], v[3], mask, align]);
    }

    /// `MESH_OUT_BASE + place + base + index * 4`.
    fn output_address(&mut self, block: usize, place: V, base: u32, index: V) -> V {
        let base = self.m.i32(MESH_OUT_BASE + base);
        let g = self.m.bin(block, Bin::Add, place, base);
        let four = self.m.i32(4);
        let i = self.m.bin(block, Bin::Mul, index, four);
        self.m.bin(block, Bin::Add, g, i)
    }

    /// The program as a compute program: a group takes its place by an atomic addition, writes it in its draw's row
    /// and writes its outputs there (with no place, into the part past the buffer's end that nothing reads).
    fn mesh_as_compute(&mut self, outputs: &[Output]) {
        // (What is appended to the entry from here on goes in front of what it had.)
        let had = self.m.block_len(0);
        let h = self.root_uav_handle(SLOT_MESH_OUT);
        let row = self.root_uav_handle(SLOT_MESH_ROW);
        let zero = self.m.i32(0);
        let (listed, entry) = self.mesh_row_entry(0);
        let cap = mesh_compute_cap();
        let own = Self::group_bytes(outputs.len());
        let i32t = self.t.i32;
        let undef = self.m.undef(i32t);
        let add = self.m.i32(0);
        // (Every lane runs this: the first adds the group's units, the others nothing, and all take its answer.)
        let lane = self.op(0, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let first = self.m.cmp(0, pred::EQ, lane, zero);
        let adds = self.m.bin(0, Bin::And, first, listed);
        let units = self.m.i32(own / 16);
        let size = self.m.select(0, adds, units, zero);
        let old = self.op(0, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[h, add, zero, undef, undef, size]);
        self.flags |= super::flags::WAVE_OPS;
        let old = self.op(0, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[old]);
        let most = self.m.i32(cap.saturating_sub(own) / 16 + 1);
        let fits = self.m.cmp(0, pred::IULT, old, most);
        let ok = self.m.bin(0, Bin::And, fits, listed);
        let none = self.m.i32(NONE);
        let told = self.m.select(0, ok, old, none);
        self.store_words(0, row, entry, "i32", &[told]);
        let dump = self.m.i32(cap);
        let four = self.m.i32(4);
        let bytes = self.m.bin(0, Bin::Shl, old, four);
        let place = self.m.select(0, ok, bytes, dump);
        self.m.front(0, had);
        let primitives = outputs.len() as u32 * 512;
        for block in 0..self.m.block_count() {
            let calls = self.m.calls(block);
            if !calls.iter().any(|c| matches!(c.1, Some(168 | 169 | 171))) {
                continue;
            }
            let mine = self.m.take_body(block);
            for i in mine {
                let Some(call) = calls.iter().find(|c| c.0 == i) else {
                    self.m.put_back(block, i);
                    continue;
                };
                match call.1 {
                    Some(168) => {}
                    Some(169) => {
                        let at = self.output_address(block, place, primitives, call.2[1]);
                        let (eight, sixteen) = (self.m.i32(8), self.m.i32(16));
                        let b = self.m.bin(block, Bin::Shl, call.2[3], eight);
                        let c = self.m.bin(block, Bin::Shl, call.2[4], sixteen);
                        let ab = self.m.bin(block, Bin::Or, call.2[2], b);
                        let abc = self.m.bin(block, Bin::Or, ab, c);
                        self.store_words(block, h, at, "i32", &[abc]);
                    }
                    Some(171) => {
                        let of = |k: usize| self.m.int_value(call.2[k]);
                        let (sig, out_row, col) = (of(1), of(2), of(3));
                        let slot = outputs
                            .iter()
                            .position(|o| Some(i64::from(o.1)) == sig && Some(i64::from(o.2)) == out_row && Some(i64::from(o.3)) == col)
                            .expect("collected");
                        let ty = outputs[slot].4.clone();
                        let at = self.output_address(block, place, slot as u32 * 512, call.2[5]);
                        self.store_words(block, h, at, &ty, &[call.2[4]]);
                    }
                    _ => self.m.put_back(block, i),
                }
            }
        }
        // (a compute program has no signatures)
        self.mesh = None;
        self.outputs.clear();
        self.prims.clear();
    }

    /// The mesh program that reads its group's outputs where its draw's row has a place for it, and else goes on
    /// into its own body.
    fn mesh_reads(&mut self, outputs: &[Output]) {
        let Some(Term::Br(own_body)) = self.m.term_of(0) else { unreachable!("asked by mesh_refusal") };
        let i32t = self.t.i32;
        let h = self.root_uav_handle(SLOT_MESH_OUT);
        let row = self.root_uav_handle(SLOT_MESH_ROW);
        let zero = self.m.i32(0);
        let lane = self.op(0, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let (listed, entry) = self.mesh_row_entry(0);
        let told = self.load_word(0, row, entry);
        let none = self.m.i32(NONE);
        let told = self.m.select(0, listed, told, none);
        let four = self.m.i32(4);
        let place = self.m.bin(0, Bin::Shl, told, four);
        let body = self.m.new_block();
        let exit = self.m.new_block();
        let without = self.m.cmp(0, pred::EQ, told, none);
        self.m.terminate(0, Term::CondBr(without, own_body, body));
        // (the same four passes of 32 lanes the fold makes)
        let pass = self.m.phi(body, i32t);
        let five = self.m.i32(5);
        let base = self.m.bin(body, Bin::Shl, pass, five);
        let vid = self.m.bin(body, Bin::Add, lane, base);
        let res_i32 = self.m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let (void, res_f32) = (self.t.void, self.t.res_ret);
        let undef_at = self.m.undef(i32t);
        let align = self.m.i32(4);
        for (slot, o) in outputs.iter().enumerate() {
            let at = self.output_address(body, place, slot as u32 * 512, vid);
            let mask = self.m.i8(1);
            let (ty, ret) = if o.4 == "f32" { ("f32", res_f32) } else { ("i32", res_i32) };
            let r = self.op(body, &format!("rawBufferLoad.{ty}"), Attr::ReadOnly, ret, 139, &[h, at, undef_at, mask, align]);
            let value = self.m.extract(body, r, 0);
            let (sig, out_row) = (self.m.i32(o.1), self.m.i32(o.2));
            let col = self.m.i8(o.3 as u8);
            self.op(body, &format!("storeVertexOutput.{ty}"), Attr::NoUnwind, void, o.0, &[sig, out_row, col, value, vid]);
        }
        let at = self.output_address(body, place, outputs.len() as u32 * 512, vid);
        let abc = self.load_word(body, h, at);
        let (byte, eight, sixteen) = (self.m.i32(255), self.m.i32(8), self.m.i32(16));
        let a = self.m.bin(body, Bin::And, abc, byte);
        let b = self.m.bin(body, Bin::LShr, abc, eight);
        let b = self.m.bin(body, Bin::And, b, byte);
        let c = self.m.bin(body, Bin::LShr, abc, sixteen);
        let c = self.m.bin(body, Bin::And, c, byte);
        self.op(body, "emitIndices", Attr::NoUnwind, void, 169, &[vid, a, b, c]);
        let one = self.m.i32(1);
        let next = self.m.bin(body, Bin::Add, pass, one);
        let limit = self.m.i32(4);
        let more = self.m.cmp(body, pred::IULT, next, limit);
        self.m.terminate(body, Term::CondBr(more, body, exit));
        self.m.terminate(exit, Term::Ret);
        self.m.set_phi(pass, vec![(zero, 0), (next, body)]);
    }
}
