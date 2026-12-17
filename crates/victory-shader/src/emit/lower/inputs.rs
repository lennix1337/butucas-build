//! Stage inputs and user data: vertex, pixel and compute inputs, barycentrics and
//! interpolation (`interp`), vertex fetch, the host words of the root arguments, and the
//! user-data zero rule. Reads `crate::io` and `crate::native`; it does not touch memory
//! loads (`memory`) or descriptors (`descriptors`).

use super::*;

/// VICTORY_USER_ZERO=1: avoid NVIDIA stale graphics user-data reads at
/// constant rows. Only use a gap in an already required row, never expand
/// the graphics root signature or move later synthetic bindings.
fn user_zero_wanted(stage: HwStage) -> bool {
    #[cfg(test)]
    if let Some((on, nvidia)) = TEST_USER_ZERO.get() {
        return user_zero_for(on, nvidia, stage);
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    user_zero_for(
        *ON.get_or_init(|| std::env::var_os("VICTORY_USER_ZERO").is_some_and(|v| v == "1")),
        host_nvidia(),
        stage,
    )
}

pub(super) fn user_zero_for(on: bool, nvidia: bool, stage: HwStage) -> bool {
    on && nvidia && stage != HwStage::Cs
}

/// A synthetic zero must occupy a genuine gap in the complete native layout,
/// strictly below its end (host_word allocates only at or after that end).
/// Restrict it to the first already-read row: root constants are rounded to
/// four words, so this cannot add even one DWORD to the host root signature.
pub(super) fn user_zero_slot(layout: &[crate::native::RootParam], first: u32, index: u32, occupied: &BTreeMap<u32, UserData>) -> Option<u32> {
    let end = layout.iter().try_fold(0u32, |max, e| {
        Some(max.max(u32::from(e.user_data).checked_add(e.sgprs)?))
    })?;
    let row = index / 4 * 4;
    (row..row.checked_add(4)?).find(|&slot| {
        let Some(absolute) = first.checked_add(slot) else { return false };
        absolute < end && !occupied.contains_key(&slot)
            && layout.iter().all(|e| {
                let start = u32::from(e.user_data);
                absolute < start || absolute >= start + e.sgprs
            })
    })
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_USER_ZERO: std::cell::Cell<Option<(bool, bool)>> = const { std::cell::Cell::new(None) };
}

/// The DXIL interpolation mode of a kind of barycentrics (none for the
/// pull model).
fn interp_mode(kind: Barycentric) -> Option<u8> {
    Some(match kind {
        Barycentric::PerspectiveCenter => 2,
        Barycentric::PerspectiveCentroid => 3,
        Barycentric::PerspectiveSample => 6,
        Barycentric::LinearCenter => 4,
        Barycentric::LinearCentroid => 5,
        Barycentric::LinearSample => 7,
        Barycentric::PerspectivePullModel => return None,
    })
}

impl<'a> Lower<'a> {
    /// Values of the program's input registers.
    pub(super) fn inputs(&mut self) -> Result<(), Stop> {
        let io_inputs: HashMap<Value, Input> = self.x.io.inputs.iter().copied().collect();
        for &(reg, v) in &self.x.p.inputs {
            let val = match reg {
                Reg::S(_) if self.params.contains_key(&v) => continue, // loaded on first use
                // Most programs only interpolate with them: loaded on first
                // use as a value (`get`).
                Reg::V(_) if matches!(io_inputs.get(&v), Some(Input::Barycentric { .. })) => {
                    continue;
                }
                Reg::S(n) => match io_inputs.get(&v) {
                    Some(&input) => self.input(input),
                    // Above the SGPRs the hardware initializes, a register
                    // holds what the last wave left, so no program depends
                    // on it: a read the paths only seem to allow (a branch
                    // past the write, taken only with one past the read)
                    // reads zero, as VGPRs do.
                    None if n <= 105 && self.x.io.initialized_sgprs.is_some_and(|k| n >= k) => {
                        Val::I32(self.s.m.i32(0))
                    }
                    // A scalar parked in a VGPR lane (`ir::unspill`), read where the
                    // paths only seem to allow it before any save: the lane of a VGPR
                    // nobody wrote, and VGPRs nobody set read as zero.
                    None if n >= crate::ir::PARKED => Val::I32(self.s.m.i32(0)),
                    // No wave overlaps this one (see `ordered_section`).
                    None if self.pops_collision(v) => Val::I32(self.s.m.i32(0)),
                    None => Val::Missing("a hardware SGPR input"),
                },
                Reg::Scc => Val::Missing("SCC on entry"),
                Reg::V(_) => match io_inputs.get(&v) {
                    Some(&input) => self.input(input),
                    // Registers no one set read as zero (the validator
                    // refuses reads of undef).
                    None => Val::I32(self.s.m.i32(0)),
                },
            };
            self.vals.insert(v, val);
        }
        Ok(())
    }

    /// Whether the input SGPR `v` is the POPS collision wave id: a program
    /// with an ordered section only takes its fields apart (bit 31 says
    /// that the wave overlaps another, the others which packer and waves).
    fn pops_collision(&self, v: Value) -> bool {
        if self.ordered.is_empty() {
            return false;
        }
        let mut packer = false;
        for block in &self.x.p.blocks {
            if block.phis.iter().any(|p| p.args.contains(&v)) {
                return false;
            }
            for i in &block.insts {
                if !i.reads.iter().any(|r| r.1 == v) {
                    continue;
                }
                let Fields::Sop { src, .. } = &i.fields else {
                    return false;
                };
                match (i.name(), src.get(1)) {
                    // bits 28 and 29: the packer
                    ("s_bfe_u32", Some(Operand::Literal(0x0002_001C))) => packer = true,
                    ("s_bfe_u32" | "s_lshr_b32", _) => {}
                    _ => return false,
                }
            }
        }
        packer
    }

    pub(super) fn input(&mut self, input: Input) -> Val {
        let (kind, col) = match input {
            Input::VertexId => (1, 0),
            Input::InstanceId => (2, 0),
            Input::Position(c) => (3, c),
            Input::Attribute { row, channel } => {
                return match self.find_input(row, channel) {
                    Some((id, col)) => self.load_input(id, col),
                    None => Val::Missing("a vertex input the signature lacks"),
                };
            }
            Input::Barycentric { kind, index } => return self.barycentric(kind, index),
            Input::PrimitiveId => return Val::Missing("the primitive id"),
            // The console code tests it against 0 (`v_cmp_ne_u32`), as the
            // host's value can be.
            Input::FrontFace => (13, 0),
            Input::ThreadIdInGroup(c) => return self.thread_id(c),
            Input::GroupId(c) => return self.compute_id("groupId.i32", 94, c),
            Input::GroupInfo => return Val::Missing("the thread-group info SGPR"),
            Input::GsOffsets(k) => return self.gs_offsets(k),
            Input::MeshGroup => {
                let Val::I32(g) = self.compute_id("groupId.i32", 94, 0) else {
                    unreachable!()
                };
                let n = self.s.m.i32(self.x.mesh_stride);
                return Val::I32(self.s.m.bin(self.s.entry, Bin::Mul, g, n));
            }
            Input::MergedWaveInfo => {
                // shortcut: only the wave index (bits 24-27) is set; the
                // console's other bits (lane counts) are read by no program.
                let f = self.mesh_thread();
                let shift = self.s.m.i32(self.wave().trailing_zeros());
                let w = self.s.m.bin(self.s.entry, Bin::LShr, f, shift);
                let k24 = self.s.m.i32(24);
                return Val::I32(self.s.m.bin(self.s.entry, Bin::Shl, w, k24));
            }
            Input::FixedPosition if pack16() => return self.fixed_position(),
            _ => return Val::Missing("a pixel system input"),
        };
        let free = self
            .s
            .inputs
            .iter()
            .filter_map(|e| e.row)
            .map(|r| r + 1)
            .max()
            .unwrap_or(0);
        let id = match self.s.inputs.iter().position(|e| e.kind == kind) {
            Some(id) => {
                if kind != 3 {
                    self.s.inputs[id].row.get_or_insert(free);
                }
                id
            }
            None if kind >= 3 => return Val::Missing("a pixel system input the signature lacks"),
            None => {
                // The console signature leaves out vertex and instance ids; PC
                // gives them a row after the others.
                let row = self
                    .s
                    .inputs
                    .iter()
                    .filter_map(|e| e.row)
                    .map(|r| r + 1)
                    .max()
                    .unwrap_or(0);
                self.s.inputs.push(SigElement {
                    name: ["", "SV_VertexID", "SV_InstanceID"][kind as usize].into(),
                    index: 0,
                    kind,
                    comp: 5,
                    interp: 0,
                    row: Some(row),
                    col: 0,
                    cols: 1,
                    usage: 0,
                    half: false,
                    norm: 0,
                });
                self.s.inputs.len() - 1
            }
        };
        self.load_input(id, col)
    }

    /// A component of a compute thread or group id, read in the entry block.
    pub(super) fn compute_id(&mut self, name: &str, opcode: u32, c: u8) -> Val {
        let (entry, c) = (self.s.entry, self.s.m.i32(u32::from(c)));
        Val::I32(
            self.s
                .op(entry, name, Attr::ReadNone, self.s.t.i32, opcode, &[c]),
        )
    }

    pub(super) fn find_input(&self, row: u8, channel: u8) -> Option<(usize, u8)> {
        self.s.inputs.iter().enumerate().find_map(|(id, e)| {
            let r = e.row?;
            // `then`, not `then_some`: the channel is only past `col` when
            // the condition holds.
            (r == u32::from(row) && channel >= e.col && channel < e.col + e.cols)
                .then(|| (id, channel - e.col))
        })
    }

    fn load_input(&mut self, id: usize, col: u8) -> Val {
        if self.s.inputs[id].half {
            // shortcut: 16-bit vertex inputs (the fetch routine's) are not
            // unpacked; pixel inputs are (`interp`).
            return Val::Missing("a 16-bit input");
        }
        self.load_any_input(id, col)
    }

    /// An input element's channel as declared (16-bit ones as 32-bit floats).
    fn load_any_input(&mut self, id: usize, col: u8) -> Val {
        let e = &mut self.s.inputs[id];
        e.usage |= 1 << col;
        let (int, bit) = (e.comp != 9, e.comp == 1);
        let ty = if bit {
            self.s.t.i1
        } else if int {
            self.s.t.i32
        } else {
            self.s.t.f32
        };
        let suffix = if bit {
            ".i1"
        } else if int {
            ".i32"
        } else {
            ".f32"
        };
        let entry = self.s.entry;
        let args = [
            self.s.m.i32(id as u32),
            self.s.m.i32(0),
            self.s.m.i8(col),
            self.s.m.undef(self.s.t.i32),
        ];
        let v = self.s.op(
            entry,
            &format!("loadInput{suffix}"),
            Attr::ReadNone,
            ty,
            4,
            &args,
        );
        if bit {
            let z = self.s.m.cast(entry, Cast::ZExt, v, self.s.t.i32);
            Val::I32(z)
        } else if int {
            Val::I32(v)
        } else {
            Val::I32(self.s.m.cast(entry, Cast::Bitcast, v, self.s.t.i32))
        }
    }

    /// Loads `v` if it is a barycentric input VGPR not loaded yet (see
    /// `inputs`): `None` if it is not one.
    pub(super) fn lazy_barycentric(&mut self, v: Value) -> Option<Result<(), Why>> {
        let (kind, index) = self.x.io.inputs.iter().find_map(|&(w, i)| match i {
            Input::Barycentric { kind, index } if w == v => Some((kind, index)),
            _ => None,
        })?;
        let val = self.barycentric(kind, index);
        self.vals.insert(v, val);
        Some(match val {
            Val::Missing(w) => Err(w),
            _ => Ok(()),
        })
    }

    /// Barycentric `index` (0 i, 1 j) of `kind` as a value: a channel of
    /// `SV_Barycentrics` declared with the same interpolation mode.
    ///
    /// GFX10 interpolates P0 + i (P1 - P0) + j (P2 - P0), so i and j are
    /// the weights of vertices 1 and 2. The host's weights (x, y, z) are
    /// those of vertices 0, 1 and 2, vertex 0 being the provoking vertex,
    /// which is the console's P0 (`v_interp_mov` P0 is lowered to a flat
    /// input): i is y and j is z.
    /// shortcut: triangles only; on lines and points the console's i and j
    /// are not checked against the host's weights.
    pub(super) fn barycentric(&mut self, kind: Barycentric, index: u8) -> Val {
        let Some(mode) = interp_mode(kind) else {
            return Val::Missing("pull-model barycentrics");
        };
        if index > 1 {
            return Val::Missing("pull-model barycentrics");
        }
        // One element per interpolation mode (the console's own, if its
        // signature declares one): DXIL allows two.
        let bary = |e: &SigElement| e.kind == 28;
        let id = match self
            .s
            .inputs
            .iter()
            .position(|e| bary(e) && (e.interp == mode || e.usage == 0))
        {
            Some(id) => id,
            None => {
                let index = self.s.inputs.iter().filter(|e| bary(e)).count() as u32;
                if index >= 2 {
                    return Val::Missing("barycentrics of a third interpolation mode");
                }
                // A system value the validator wants unpacked (packing
                // location -1), like other non-packed system values.
                self.s.inputs.push(SigElement {
                    name: "SV_Barycentrics".into(),
                    index,
                    kind: 28,
                    comp: 9,
                    interp: mode,
                    row: None,
                    col: 0,
                    cols: 3,
                    usage: 0,
                    half: false,
                    norm: 0,
                });
                self.s.inputs.len() - 1
            }
        };
        let e = &mut self.s.inputs[id];
        if e.col != 0 || e.cols < 3 {
            return Val::Missing("a console barycentrics element without i and j");
        }
        e.row = None;
        e.interp = mode;
        self.s.flags |= flags::BARYCENTRICS;
        self.load_any_input(id, index + 1)
    }

    /// A user-data dword: a root parameter's value.
    pub(super) fn user(&mut self, param: usize, dword: u32) -> Val {
        let rp = self.x.native.layout[param];
        match rp.root {
            RootType::ResourceHeap | RootType::SamplerHeap => return Val::I32(self.s.m.i32(0)),
            RootType::Constants | RootType::Table => {}
            _ => return Val::Missing("a root descriptor"),
        }
        let index = u32::from(rp.user_data) + dword - self.user_first();
        self.user_reads.insert(
            index,
            UserData {
                index,
                slot: rp.slot,
                root: rp.root,
                dword,
            },
        );
        Val::I32(self.user_at(index))
    }

    /// The user-data index that is dword 0 of the host's user data: 0, or
    /// 16 for a program with a spilled user-data table, whose parameters
    /// all sit at 16 and above. (The host's root signature has 64 dwords:
    /// a builder stage with constants up to index 45, eight root views,
    /// their biases and the memory directory would not fit with 16 dwords
    /// nothing reads in front.)
    fn user_first(&self) -> u32 {
        if crate::spill::is_spilled(self.x.native) {
            16
        } else {
            0
        }
    }

    /// A user-data dword no register of the console's holds: one the host
    /// computes when it binds (`root` says what, an `Other` code of
    /// `shader.rs`), placed after the layout's own dwords.
    pub(super) fn host_word(&mut self, root: RootType, slot: u8, dword: u32) -> V {
        let known = self
            .user_reads
            .values()
            .find(|u| u.root == root && u.slot == slot && u.dword == dword)
            .map(|u| u.index);
        let index = match known {
            Some(index) => index,
            None => {
                let first = self.user_first();
                let layout = &self.x.native.layout;
                let mut index = layout
                    .iter()
                    .map(|e| u32::from(e.user_data) + e.sgprs)
                    .max()
                    .unwrap_or(0)
                    .saturating_sub(first);
                while self.user_reads.contains_key(&index) {
                    index += 1;
                }
                self.user_reads.insert(
                    index,
                    UserData {
                        index,
                        slot,
                        root,
                        dword,
                    },
                );
                index
            }
        };
        self.user_at(index)
    }

    /// User-data dword `index`, loaded in the entry block.
    fn user_at(&mut self, index: u32) -> V {
        self.s.user_data = self.s.user_data.max(index + 1);
        let h = match self.user_data {
            Some(h) => h,
            None => {
                let h = self.s.user_data_handle();
                self.user_data = Some(h);
                h
            }
        };
        let entry = self.s.entry;
        let row = self.s.m.i32(index / 4);
        let zero = if !user_zero_wanted(self.x.native.stage) {
            None
        } else {
            match self.user_zero {
                Some(z) => z,
                None => {
                    self.user_zero = Some(None);
                    let z = user_zero_slot(&self.x.native.layout, self.user_first(), index, &self.user_reads).map(|slot| {
                        self.user_reads.insert(slot, UserData { index: slot, slot: 0, root: RootType::Other(super::super::shader::USER_ZERO), dword: 0 });
                        self.user_at(slot)
                    });
                    self.user_zero = Some(z);
                    z
                }
            }
        };
        let row = zero.map_or(row, |zero| self.s.m.bin(entry, Bin::Add, row, zero));
        let r = self.s.op(
            entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            self.s.t.cbuf_ret,
            59,
            &[h, row],
        );
        self.s.m.extract(entry, r, index % 4)
    }

    pub(super) fn interp(&mut self, inst: &Inst, site: Site) -> Result<(), Why> {
        let Some(&interp) = self.interps.get(&site) else {
            // The first half of a pair: its second half interpolates the
            // attribute itself, so nothing needs this half's partial sum.
            // But an f16 second half that writes the high half of the
            // register this one wrote keeps the low half as it was (the
            // console compiler reuses the register; the low half is not
            // read), so the register needs a value: 0.
            let name = inst.name();
            if name == "v_interp_p1_f32" || name == "v_interp_p1ll_f16" {
                let dst = match &inst.fields {
                    Fields::Vintrp { dst, .. } => Some(*dst),
                    Fields::Valu(v) => v.dst,
                    _ => None,
                };
                if let Some(Operand::Vector { reg, .. }) = dst {
                    let zero = self.s.m.i32(0);
                    self.write(inst, Reg::V(reg), zero, None);
                    return Ok(());
                }
            }
            return Err(FIRST_HALF);
        };
        let name = inst.name();
        let (dst, src) = match &inst.fields {
            Fields::Vintrp { dst, src, .. } => (*dst, Some(*src)),
            Fields::Valu(v) => {
                if v.abs != 0 || v.neg != 0 {
                    return Err("interpolation operand modifiers");
                }
                (v.dst.ok_or("an interpolation")?, v.src.get(1).copied())
            }
            _ => unreachable!(),
        };
        let Operand::Vector { reg, .. } = dst else {
            return Err("an interpolation");
        };
        // A float operand of the instruction.
        let float = |l: &mut Self, op: Option<Operand>| -> Result<V, Why> {
            let x = l.operand(inst, &op.ok_or("an interpolation operand")?)?;
            Ok(l.as_float(x))
        };
        // An input that is a constant (SPI_PS_INPUT_CNTL OFFSET 0x20, made
        // from loose pieces) is held by no signature element: whatever the
        // vertex program exports, the input is DEFAULT_VAL's value. It is
        // the vertex values P0, and what an interpolation weighs P10 and
        // P20 by is the difference of equal values, zero, so a first half
        // gives the constant, a second half leaves what it was given, and
        // a read of P10 or P20 gives zero.
        let held = match *interp {
            Interp::Interpolated { attribute, .. }
            | Interp::Vertex { attribute, .. }
            | Interp::Weighted { attribute } => attribute,
        };
        if let Some(value) = crate::native::PsInput::default_value(held.row) {
            if name.ends_with("_f16") || held.high {
                return Err("a 16-bit read of a constant input");
            }
            let constant = crate::native::PsInput::default_channel(value, held.channel);
            let x = match *interp {
                Interp::Weighted { .. } if !name.starts_with("v_interp_p1") => {
                    let old = match &inst.fields {
                        Fields::Valu(v) => v.src.get(2).copied(),
                        _ => Some(dst),
                    };
                    float(self, old)?
                }
                Interp::Vertex { vertex, .. } if vertex != 2 => self.s.m.f32(0f32.to_bits()),
                _ => self.s.m.f32(constant.to_bits()),
            };
            let x = self.as_int(x);
            self.write(inst, Reg::V(reg), x, None);
            return Ok(());
        }
        // What the result adds to the evaluated channel (a second half's
        // first half, when the halves evaluate on their own).
        let mut add = None;
        let (attribute, eval) = match *interp {
            Interp::Interpolated {
                attribute,
                barycentric,
                ..
            } => {
                let mode = interp_mode(barycentric).ok_or("pull-model interpolation")?;
                let eval = if self.per_vertex(attribute.row) {
                    // The element is read per vertex elsewhere, so it is
                    // constant: weigh its vertices with SV_Barycentrics.
                    let mut ij = [None; 2];
                    for (index, w) in ij.iter_mut().enumerate() {
                        let x = match self.barycentric(barycentric, index as u8) {
                            Val::I32(x) => x,
                            Val::Missing(w) => return Err(w),
                            Val::Bit(_) => unreachable!(),
                        };
                        *w = Some(self.as_float(x));
                    }
                    Eval::Weights {
                        p0: true,
                        i: ij[0],
                        j: ij[1],
                    }
                } else {
                    Eval::Mode(mode)
                };
                (attribute, eval)
            }
            // P0, the provoking vertex: a flat (nointerpolation) input.
            Interp::Vertex {
                attribute,
                vertex: 2,
            } => (attribute, Eval::Mode(1)),
            // P10 and P20: what the first and second halves weigh, P1 - P0
            // and P2 - P0, which is what the hardware holds for an
            // attribute the program also interpolates.
            Interp::Vertex { attribute, vertex } if self.interpolated(attribute.row) => {
                let one = Some(self.s.m.f32(1f32.to_bits()));
                let (i, j) = if vertex == 0 {
                    (one, None)
                } else {
                    (None, one)
                };
                (attribute, Eval::Weights { p0: false, i, j })
            }
            Interp::Vertex { .. } => return Err("a non-provoking vertex value"),
            // A half of an interpolation with computed i or j: P0 + i P10,
            // or the old dst (f16: the third operand) + j P20.
            Interp::Weighted { attribute } if name.starts_with("v_interp_p1") => {
                let i = Some(float(self, src)?);
                (
                    attribute,
                    Eval::Weights {
                        p0: true,
                        i,
                        j: None,
                    },
                )
            }
            Interp::Weighted { attribute } => {
                let old = match &inst.fields {
                    Fields::Valu(v) => v.src.get(2).copied(),
                    _ => Some(dst),
                };
                add = Some(float(self, old)?);
                let j = Some(float(self, src)?);
                (
                    attribute,
                    Eval::Weights {
                        p0: false,
                        i: None,
                        j,
                    },
                )
            }
        };
        let packing = match &self.x.native.io {
            StageIo::Ps { inputs, .. } => inputs
                .iter()
                .find(|i| i.row == attribute.row && i.fp16)
                .map(|i| {
                    let packs = if i.pack2 {
                        input_packs(&self.x.native.io, &self.s.inputs)
                    } else {
                        Vec::new()
                    };
                    (i.pack2, packs)
                }),
            _ => None,
        };
        let f16 = name.ends_with("_f16");
        // The evaluated channel plus `add`, as a float.
        let total = |l: &mut Self, row: u8, ch: u8| -> Result<V, Why> {
            let x = l.eval_channel(row, ch, eval)?;
            let x = l.as_float(x);
            Ok(match add {
                Some(a) => l.s.m.bin(l.cur, Bin::Add, a, x),
                None => x,
            })
        };
        let x = match packing {
            None if f16 || attribute.high => return Err("a 16-bit read of a 32-bit input"),
            None => {
                let x = total(self, attribute.row, attribute.channel)?;
                self.as_int(x)
            }
            Some((pack2, packs)) => {
                // 16-bit values: one in the low half of each dword, or two
                // per dword (`packed_half`); the host's are 32-bit floats.
                let half = |l: &mut Self, h: u8| -> Result<Option<V>, Why> {
                    let src = if pack2 {
                        packed_half(&l.s.inputs, &packs, attribute.row, h)
                    } else {
                        h.is_multiple_of(2).then_some((attribute.row, h / 2))
                    };
                    match src {
                        Some((row, ch)) => total(l, row, ch).map(Some),
                        None => Ok(None),
                    }
                };
                let to_f16 = |l: &mut Self, f: V| {
                    let i32t = l.s.t.i32;
                    l.s.op(l.cur, "legacyF32ToF16", Attr::ReadNone, i32t, 130, &[f])
                };
                let h = 2 * attribute.channel + u8::from(attribute.high);
                let c = self.cur;
                if name == "v_interp_p1ll_f16" {
                    // An f32 result from 16-bit vertex values.
                    let f = half(self, h)?.ok_or("a packed input half no element holds")?;
                    self.as_int(f)
                } else if f16 {
                    let mut f = half(self, h)?.ok_or("a packed input half no element holds")?;
                    if let Fields::Valu(v) = &inst.fields {
                        // omod, then clamp, before the one rounding to 16 bits; op_sel[3]
                        // picks the destination half (VIctory e29391f: the low half was
                        // always written, the high one's value never arrived).
                        let (omod, clamp) = (v.omod, v.clamp);
                        if omod != 0 {
                            let factor = [1.0f32, 2.0, 4.0, 0.5][usize::from(omod)];
                            let k = self.s.m.f32(factor.to_bits());
                            f = self.s.m.bin(c, Bin::Mul, f, k);
                        }
                        if clamp {
                            f = self.unary(7, f);
                        }
                        // Keep the old low-half write form for unmodified
                        // title shaders; only the high half needs write_half.
                        if v.opsel >> 3 & 1 != 0 || v.sdwa.is_some() {
                            let lo = to_f16(self, f);
                            return self.write_half(inst, lo, None);
                        }
                    }
                    let lo = to_f16(self, f);
                    self.low_half(inst, reg, lo)
                } else if matches!(eval, Eval::Mode(1)) {
                    // The whole dword of a flat input: both halves.
                    let h = 2 * attribute.channel;
                    let z = self.s.m.i32(0);
                    let lo = match half(self, h)? {
                        Some(f) => to_f16(self, f),
                        None => z,
                    };
                    let hi = match half(self, h + 1)? {
                        Some(f) => to_f16(self, f),
                        None => z,
                    };
                    let k16 = self.s.m.i32(16);
                    let hi = self.s.m.bin(c, Bin::Shl, hi, k16);
                    self.s.m.bin(c, Bin::Or, lo, hi)
                } else {
                    return Err("32-bit interpolation of a 16-bit input");
                }
            }
        };
        // A pixel interpolates in every lane; guards only hide inactive ones.
        self.write(inst, Reg::V(reg), x, None);
        Ok(())
    }

    /// Whether the program reads attribute row `row` per vertex (an
    /// interpolation with computed barycentrics, or P10 or P20): then its
    /// element is declared constant and read with `attributeAtVertex`.
    pub(super) fn per_vertex(&self, row: u8) -> bool {
        // `VICTORY_SHADER_PS_MIXED_INTERP=1`: a row the program reads in two interpolation
        // modes (centre and centroid, say), or both interpolated and as the provoking vertex's
        // flat value, is read per vertex too: one element cannot carry two modes in DXIL, and
        // the vertex values weighed by SV_Barycentrics give each read its own mode. The weights
        // are the rasteriser's, so this rounds as the hardware does to within an ulp, not bit
        // for bit; hence the switch (load-time, part of the translation's key).
        if crate::emit::mixed_interp() && self.mixed_ways(row) {
            return true;
        }
        self.x.io.interps.iter().any(|(_, i)| match *i {
            Interp::Weighted { attribute } => attribute.row == row,
            Interp::Vertex { attribute, vertex } => {
                attribute.row == row && vertex != 2 && self.interpolated(row)
            }
            Interp::Interpolated { .. } => false,
        })
    }

    /// Whether the program reads attribute row `row` as more than one thing a single DXIL
    /// element cannot be: interpolated in two modes, or interpolated and flat (P0).
    fn mixed_ways(&self, row: u8) -> bool {
        let (mut mode, mut flat, mut two) = (None, false, false);
        for (_, i) in &self.x.io.interps {
            match *i {
                Interp::Interpolated { attribute, barycentric, .. } if attribute.row == row => {
                    let m = interp_mode(barycentric);
                    two |= mode.is_some_and(|seen| seen != m);
                    mode = Some(m);
                }
                Interp::Vertex { attribute, vertex: 2 } if attribute.row == row => flat = true,
                _ => {}
            }
        }
        two || flat && mode.is_some()
    }

    /// Whether the program interpolates attribute row `row` (so the
    /// hardware holds P1 - P0 and P2 - P0 for it).
    fn interpolated(&self, row: u8) -> bool {
        self.x.io.interps.iter().any(|(_, i)| match *i {
            Interp::Interpolated { attribute, .. } | Interp::Weighted { attribute } => {
                attribute.row == row
            }
            Interp::Vertex { .. } => false,
        })
    }

    /// Channel `ch` of input row `row` evaluated as `eval` says, as raw bits.
    fn eval_channel(&mut self, row: u8, ch: u8, eval: Eval) -> Result<V, Why> {
        let (id, col) = self
            .find_input(row, ch)
            .ok_or("an input the signature lacks")?;
        let mode = match eval {
            Eval::Mode(mode) => mode,
            Eval::Weights { .. } => 1,
        };
        let e = &mut self.s.inputs[id];
        if e.interp != mode && e.usage != 0 {
            return Err("one input interpolated two ways");
        }
        e.interp = mode;
        let Eval::Weights { p0, i, j } = eval else {
            return match self.load_any_input(id, col) {
                Val::I32(x) => Ok(x),
                _ => Err("an input"),
            };
        };
        let v0 = self.vertex_input(id, col, 0);
        let c = self.cur;
        let mut acc = p0.then_some(v0);
        for (k, w) in [(1, i), (2, j)] {
            let Some(w) = w else { continue };
            let vk = self.vertex_input(id, col, k);
            let d = self.s.m.bin(c, Bin::Sub, vk, v0);
            acc = Some(match acc {
                Some(a) => self.fmad(w, d, a),
                None => self.s.m.bin(c, Bin::Mul, w, d),
            });
        }
        let acc = acc.ok_or("an interpolation")?;
        Ok(self.as_int(acc))
    }

    /// Vertex `k` (0 the provoking vertex, as `barycentric` orders them)
    /// of a constant input element's channel, as a float.
    fn vertex_input(&mut self, id: usize, col: u8, k: u8) -> V {
        let e = &mut self.s.inputs[id];
        e.usage |= 1 << col;
        let int = e.comp != 9;
        let (ty, suffix) = if int {
            (self.s.t.i32, ".i32")
        } else {
            (self.s.t.f32, ".f32")
        };
        self.s.flags |= flags::BARYCENTRICS;
        let entry = self.s.entry;
        let args = [
            self.s.m.i32(id as u32),
            self.s.m.i32(0),
            self.s.m.i8(col),
            self.s.m.i8(k),
        ];
        let v = self.s.op(
            entry,
            &format!("attributeAtVertex{suffix}"),
            Attr::ReadNone,
            ty,
            137,
            &args,
        );
        if int {
            self.s.m.cast(entry, Cast::Bitcast, v, self.s.t.f32)
        } else {
            v
        }
    }

    /// `x` (an f16 in the low bits) as the low half of VGPR `reg`: 16-bit
    /// results keep the register's high half (GFX10).
    pub(super) fn low_half(&mut self, inst: &Inst, reg: u8, x: V) -> V {
        let c = self.cur;
        let old = match inst.read(Reg::V(reg)).map(|o| self.i32_of(o)) {
            Some(Ok(o)) => o,
            _ => self.s.m.i32(0),
        };
        let (high, low) = (self.s.m.i32(0xFFFF_0000), self.s.m.i32(0xFFFF));
        let old = self.s.m.bin(c, Bin::And, old, high);
        let x = self.s.m.bin(c, Bin::And, x, low);
        self.s.m.bin(c, Bin::Or, old, x)
    }

    /// Whether the program was made from loose pieces ([`crate::pieces`])
    /// and not passed by a title in a container. Those programs carry a
    /// layout entry whose `RootType::Other` code is in the 0x200 range (the
    /// vertex buffer table, [`crate::native::VERTEX_BUFFERS`], is the
    /// first); a title's programs never do, the codes the host computes
    /// for them lie in the 0x100 range. What the pieces added to the
    /// translation is taken only where this holds, so a title's shaders
    /// translate as they did before the pieces existed.
    pub(super) fn made_from_pieces(&self) -> bool {
        from_pieces(self.x.native)
    }

    /// Whether layout entry `param` is the table of vertex buffer
    /// descriptors of a program that fetches its own attributes.
    pub(super) fn vertex_table(&self, param: usize) -> bool {
        let entry = self.x.native.layout.get(param);
        entry.is_some_and(|p| p.root == RootType::Other(crate::native::VERTEX_BUFFERS))
    }

    /// A vertex program's own fetch of an attribute: a buffer load through
    /// the descriptor at byte `entry` of the vertex buffer table (16 bytes
    /// a slot), at the vertex index and a constant byte of the vertex. It
    /// becomes a read of the input signature, so the host's input assembler
    /// fetches (and adds the base vertex, as the code does with s2).
    ///
    /// Only the forms seen are taken: whole dwords of a 32-bit float
    /// element, and an `R8G8B8A8_UNORM` element through a typed load of
    /// that format or of one of its bytes. Anything else is refused: a
    /// fetch that reads what the element does not hold would draw wrong.
    pub(super) fn vertex_fetch(&mut self, inst: &Inst, entry: u32, guard: Option<V>) -> Result<(), Why> {
        let Fields::Buffer {
            data,
            addr,
            soffset,
            offset,
            offen,
            idxen,
            format,
            lds,
            tfe,
            ..
        } = &inst.fields
        else {
            unreachable!()
        };
        let name = inst.name();
        let plain = matches!(soffset, Operand::Scalar { code: NULL, .. } | Operand::Const(128));
        if !*idxen || *offen || !plain || *lds || *tfe || !entry.is_multiple_of(16) {
            return Err("a vertex fetch that is not by vertex index at a constant byte");
        }
        // The index must be the vertex's own: v0 as it arrives plus s2 as
        // it arrives (the base vertex), which is what the host adds too.
        let Operand::Vector { reg: areg, .. } = *addr else {
            return Err("a buffer address");
        };
        let index = inst.read(Reg::V(areg)).ok_or("a buffer address")?;
        let p = self.x.p;
        let arrives = |reg: Reg| p.inputs.iter().find(|i| i.0 == reg).map(|i| i.1);
        let own = p.blocks.iter().flat_map(|b| &b.insts).any(|i| {
            i.name() == "v_add_nc_u32"
                && i.writes.iter().any(|w| w.1 == index)
                && i.read(Reg::S(2)).is_some_and(|v| Some(v) == arrives(Reg::S(2)))
                && i.read(Reg::V(0)).is_some_and(|v| Some(v) == arrives(Reg::V(0)))
                && matches!(&i.fields, Fields::Valu(f) if f.src.len() == 2
                    && f.sdwa.is_none()
                    && f.dpp.is_none()
                    && f.src.iter().any(|s| matches!(s, Operand::Scalar { code: 2, .. }))
                    && f.src.iter().any(|s| matches!(s, Operand::Vector { reg: 0, .. })))
        });
        if !own {
            return Err("a vertex fetch at an index that is not the vertex's own");
        }
        // The element of the input layout that holds the byte.
        let StageIo::Vs { fetch, .. } = &self.x.native.io else {
            return Err("a vertex fetch outside a vertex program");
        };
        let (slot, byte) = (entry / 16, u32::from(*offset));
        let e = fetch
            .iter()
            .find(|e| e.slot == slot && byte >= e.offset && byte - e.offset < e.bytes)
            .ok_or("a vertex fetch outside the elements whose format is handled")?;
        let within = byte - e.offset;
        let channels = crate::pieces::element_shape(e.format).map_or(0, |s| u32::from(s.1));
        // The first channel read and how many, by the load and the format.
        let dwords = match name {
            "buffer_load_dword" => Some(1),
            "buffer_load_dwordx2" => Some(2),
            "buffer_load_dwordx3" => Some(3),
            "buffer_load_dwordx4" => Some(4),
            _ => None,
        };
        let typed = match name.strip_prefix("tbuffer_load_format_") {
            Some("x") => Some(1),
            Some("xy") => Some(2),
            Some("xyz") => Some(3),
            Some("xyzw") => Some(4),
            _ => None,
        };
        let bytes = e.format == crate::pieces::R8G8B8A8_UNORM;
        let packed = e.format == crate::pieces::R10G10B10A2_UNORM && crate::pieces::packed_fetch();
        let loaded = (dwords, typed, format.and_then(buffer_format));
        // `VICTORY_SHADER_FETCH_FORMATS=1`: an element of the wider list of formats, loaded
        // through a typed format of its own channel width and numeric kind, or by dwords when
        // its channels are 32 bits (a load of anything else would read what the assembler
        // converted as if it were the memory).
        let wide = match crate::pieces::wide_element(e.format) {
            Some(w) => {
                use crate::pieces::Num;
                let cw = u32::from(w.width / 8);
                let form = match loaded {
                    (Some(n), None, None) if w.width == 32 && within.is_multiple_of(4) => {
                        Some((within / 4, n))
                    }
                    (None, Some(n), Some((bits, numeric)))
                        if within.is_multiple_of(cw)
                            && bits.len() as u32 >= n
                            && bits.iter().all(|&b| b == u32::from(w.width))
                            && matches!(
                                (w.num, numeric),
                                (Num::Float, Numeric::Float)
                                    | (Num::Unorm, Numeric::Unorm)
                                    | (Num::Snorm, Numeric::Snorm)
                                    | (Num::Uint, Numeric::Uint)
                                    | (Num::Sint, Numeric::Sint)
                            ) =>
                    {
                        Some((within / cw, n))
                    }
                    _ => None,
                };
                Some(form.ok_or("a vertex fetch of a form or format that is not handled")?)
            }
            None => None,
        };
        let (first, count) = match loaded {
            _ if packed => match loaded {
                (None, Some(n), Some((&[10, 10, 10, 2], Numeric::Unorm))) if within == 0 => (0, n),
                _ => return Err("a packed vertex fetch of a form or format that is not handled"),
            },
            _ if wide.is_some() => wide.unwrap_or_default(),
            // Whole dwords of a float element.
            (Some(n), None, None) if !bytes && within.is_multiple_of(4) => (within / 4, n),
            // All four bytes as normalized values, or some of the first.
            (None, Some(n), Some((&[8, 8, 8, 8], Numeric::Unorm))) if bytes && within == 0 => (0, n),
            // One byte as a normalized value.
            (None, Some(1), Some((&[8], Numeric::Unorm))) if bytes => (within, 1),
            // Some of the element's channels from its channel `within` on, as normalized values
            // of 8 bits (a typed load of format 8_8 at byte 2 of an R8G8B8A8 element: its last
            // two channels; the assembler hands each channel over as the load converts it).
            (None, Some(n), Some((bits, Numeric::Unorm)))
                if bytes && bits.len() as u32 >= n && bits.iter().all(|&b| b == 8) =>
            {
                (within, n)
            }
            _ => return Err("a vertex fetch of a form or format that is not handled"),
        };
        // The (element row, channel) of each dword loaded. Dwords past the element go on into
        // the next ones when those follow it at once and are 32-bit float elements too (a
        // `buffer_load_dwordx4` over two `R32G32_FLOAT` elements, the compiler's way of fetching
        // them with one instruction); the assembler hands each over as the bits the memory has.
        let mut targets: Vec<(u8, u8)> = (0..count).map(|k| (e.row, (first + k) as u8)).collect();
        if first + count > channels {
            let plain = |format: u32| matches!(format, 2 | 6 | 16 | 41);
            if !(matches!(loaded, (Some(_), None, None)) && wide.is_none() && !bytes && plain(e.format)) {
                return Err("a vertex fetch past its element");
            }
            targets.clear();
            for k in 0..count {
                let at = byte + 4 * k;
                let part = fetch
                    .iter()
                    .find(|p| p.slot == slot && at >= p.offset && at - p.offset < p.bytes)
                    .filter(|p| plain(p.format))
                    .ok_or("a vertex fetch past its element")?;
                targets.push((part.row, ((at - part.offset) / 4) as u8));
            }
        }
        let Some(Operand::Vector { reg, .. }) = *data else {
            return Err("a buffer result");
        };
        for (k, &(row, channel)) in targets.iter().enumerate() {
            let k = k as u32;
            let (id, col) = self
                .find_input(row, channel)
                .ok_or("a vertex input the signature lacks")?;
            // (float elements arrive as their bits, normalized ones as the
            // float the typed load gives)
            if packed && self.s.inputs[id].comp != 5 {
                return Err("a packed vertex fetch without an integer input");
            }
            let x = match self.load_input(id, col) {
                Val::I32(x) => x,
                Val::Bit(x) => self.s.m.cast(self.cur, Cast::ZExt, x, self.s.t.i32),
                Val::Missing(w) => return Err(w),
            };
            let x = if packed {
                self.unorm_vertex_channel(x, if channel == 3 { 2 } else { 10 })
            } else {
                x
            };
            self.write(inst, Reg::V(reg + k as u8), x, guard);
        }
        Ok(())
    }
}
