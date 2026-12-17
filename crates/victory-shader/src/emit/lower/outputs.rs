//! Exports (`export`), mesh index packing and the per-vertex row of mesh outputs.
//! It does not decide the signature (see `signature`); it emits the stores for it.

use super::*;

/// Map hardware color export slots to signature element IDs. Full-width
/// export patches can number slots densely across the nonzero CB_SHADER_MASK
/// nibbles. Port of clancy-larp 82fd0f60 (PR #3260).
///
/// A strict subset of enabled rows is ambiguous and keeps its direct mapping.
/// Missing signature rows and unknown masks also keep the direct mapping.
pub(super) fn color_outputs(
    stage: &StageIo,
    outputs: &[SigElement],
    exports: &[Export],
) -> [Option<usize>; 8] {
    let mut direct = [None; 8];
    for (id, output) in outputs.iter().enumerate() {
        if output.kind == 16 && let Some(row @ 0..=7) = output.row {
            direct[row as usize].get_or_insert(id);
        }
    }
    let StageIo::Ps { cb_shader_mask, .. } = stage else {
        return direct;
    };
    if *cb_shader_mask == 0 {
        return direct;
    }
    let mut compact = [None; 8];
    let mut count = 0;
    for (row, id) in direct.iter().enumerate() {
        if (cb_shader_mask >> (4 * row)) & 0xf != 0 {
            let Some(id) = *id else { return direct };
            compact[count] = Some(id);
            count += 1;
        }
    }
    let mut slots = 0u16;
    for export in exports {
        if let Target::Color(n @ 0..=7) = export.target {
            slots |= 1 << n;
        }
    }
    if slots == (1 << count) - 1 {
        compact
    } else {
        direct
    }
}

impl<'a> Lower<'a> {
    pub(super) fn export(&mut self, b: usize, i: usize) -> Result<(), Why> {
        let e = *self
            .exports
            .get(&(b, i))
            .ok_or("an export I/O raising did not see")?;
        // A compressed export holds two 16-bit values in each of its two
        // dwords: channel c in half c % 2 of dword c / 2. It is taken apart
        // for a render target the signature declares as 16-bit floats (a
        // program whose exports are final, made from loose pieces, with the
        // `FP16_ABGR` export format) or as 16-bit integers (`UINT16_ABGR`,
        // `SINT16_ABGR`); what the halves are under any other format is not
        // known here.
        let packed = match e.target {
            // (only for a program made from pieces: a title's container
            // keeps the refusal)
            Target::Color(n) if e.compressed && self.made_from_pieces() => {
                let declared = self.s.outputs.iter().any(|o| {
                    o.kind == 16 && o.row == Some(u32::from(n)) && o.half && matches!(o.comp, 4 | 5 | 9)
                });
                if !declared {
                    return Err("a compressed export");
                }
                true
            }
            _ if e.compressed => return Err("a compressed export"),
            _ => false,
        };
        let mut guard = self.guard(b, i)?;
        let mesh = self.s.mesh.is_some();
        let c = self.cur;
        // An export that is not the last one, under the condition the last one is under
        // too (the compiler restores the lane mask of its caller before both): the lanes
        // outside it are discarded by the last export, so this one is made as if
        // unconditional, and what its inactive lanes would carry never reaches a target.
        if guard.is_some()
            && !mesh
            && self.s.pixel
            && !e.done
            && let Some(g) = self.x.st.guards[b][i]
            && self
                .exports
                .values()
                .any(|d| d.done && self.x.st.guards[d.site.0][d.site.1] == Some(g))
        {
            guard = None;
        }
        if let Some(g) = guard
            && !mesh
        {
            if !(e.done && self.s.pixel) {
                return Err("a conditional export");
            }
            let t = self.s.m.bool(true);
            let kill = self.s.m.bin(c, Bin::Xor, g, t);
            self.s
                .op(c, "discard", Attr::NoUnwind, self.s.t.void, 82, &[kill]);
        }
        if mesh && e.target == Target::Primitive {
            return self.emit_indices(e, guard);
        }
        let param_row = |usage: Usage, row: u8| match usage {
            // The 2020 compiler leaves a mesh program's first entry zeroed
            // (usage "position"): its row is the one no other entry names.
            Usage::Other(0) if mesh => self.unnamed_row(),
            _ => Some(row),
        };
        // (output element, channel) per exported channel; per-primitive
        // outputs are elements of `prims`.
        let mut stores = Vec::new();
        let primitive = matches!(e.target, Target::PrimitiveParam { .. });
        let outputs = if primitive {
            &self.s.prims
        } else {
            &self.s.outputs
        };
        let by_kind = |kind: u8| outputs.iter().position(|o| o.kind == kind);
        // 16-bit vertex outputs: the halves each dword carries, as (output
        // element, channel, high half) per channel.
        let halves = match e.target {
            Target::Param { usage, row } => {
                param_row(usage, row).and_then(|r| self.half_outputs.get(&r).map(|&h| (r, h)))
            }
            _ => None,
        };
        if let Some((row, (pack2, _))) = halves {
            let packs: Vec<(u8, Option<u8>)> = self
                .half_outputs
                .iter()
                .filter(|(_, h)| h.0)
                .map(|(&r, h)| (r, h.1))
                .collect();
            for ch in 0..4u8 {
                let Some(value) = e.values[usize::from(ch)] else {
                    continue;
                };
                for high in [false, true] {
                    let h = 2 * ch + u8::from(high);
                    let src = if pack2 {
                        packed_half(outputs, &packs, row, h)
                    } else {
                        (!high).then_some((row, ch))
                    };
                    let found = src.and_then(|(r, c)| {
                        outputs.iter().position(|o| {
                            o.row == Some(u32::from(r)) && c >= o.col && c < o.col + o.cols
                        })
                    });
                    if let Some(id) = found {
                        let col = src.expect("found").1 - outputs[id].col;
                        stores.push((id, col, value, Some(high)));
                    }
                }
            }
        }
        for ch in 0..4u8 {
            let Some(value) = e.values[usize::from(ch)] else {
                continue;
            };
            if halves.is_some() {
                break;
            }
            if packed {
                // (the element is all four channels of its register)
                if let Target::Color(n) = e.target
                    && let Some(id) = outputs.iter().position(|o| {
                        o.kind == 16 && o.row == Some(u32::from(n)) && ch >= o.col && ch < o.col + o.cols
                    })
                {
                    stores.push((id, ch - outputs[id].col, value, Some(ch % 2 == 1)));
                }
                continue;
            }
            let found = match e.target {
                Target::Color(n) => self.color_outputs
                    .get(usize::from(n))
                    .copied()
                    .flatten()
                    .map(|id| (id, ch)),
                Target::Position(0) => by_kind(3).map(|id| (id, ch)),
                Target::Depth => match ch {
                    0 => by_kind(17)
                        .or(by_kind(18))
                        .or(by_kind(19))
                        .map(|id| (id, 0)),
                    1 => by_kind(20).map(|id| (id, 0)),
                    2 => by_kind(14).map(|id| (id, 0)),
                    _ => None,
                },
                Target::Param { usage, row } | Target::PrimitiveParam { usage, row } => {
                    let row = param_row(usage, row);
                    outputs
                        .iter()
                        .position(|o| {
                            row.is_some_and(|r| o.row == Some(u32::from(r)))
                                && ch >= o.col
                                && ch < o.col + o.cols
                        })
                        .map(|id| (id, ch - outputs[id].col))
                }
                Target::Null | Target::Unread => None,
                Target::Position(n @ 1..=2) => {
                    // shortcut: without the misc vector (point size, render
                    // target or viewport index) pos1 and pos2 carry the clip
                    // then cull distances, in semantic order.
                    if outputs.iter().any(|o| matches!(o.kind, 4 | 5)) {
                        return Err("render-target or viewport index exports");
                    }
                    let mut dists: Vec<usize> = (0..outputs.len())
                        .filter(|&i| matches!(outputs[i].kind, 6 | 7))
                        .collect();
                    dists.sort_by_key(|&i| (outputs[i].kind, outputs[i].index));
                    let flat: Vec<(usize, u8)> = dists
                        .iter()
                        .flat_map(|&i| (0..outputs[i].cols).map(move |c| (i, c)))
                        .collect();
                    // Channels past the distances the signature declares are
                    // ones the clipper does not enable (`PA_CL_VS_OUT_CNTL`).
                    let k = usize::from(n - 1) * 4 + usize::from(ch);
                    flat.get(k).copied()
                }
                // (pos3 exists only behind a misc vector in pos1, whose point
                // size, layer and viewport D3D12 does not take from a
                // vertex program the way the hardware does)
                Target::Position(_) if self.made_from_pieces() => {
                    return Err(
                        "pos3 (PA_CL_VS_OUT_CNTL USE_VTX_POINT_SIZE / VS_OUT_MISC_VEC_ENA: a misc vector in pos1)",
                    );
                }
                Target::Position(_) => return Err("clip, cull or point-size exports"),
                Target::Primitive => return Err("a primitive export"),
            };
            if let Some((id, col)) = found {
                stores.push((id, col, value, None));
            }
        }
        fn elements<'l>(l: &'l mut Lower, primitive: bool) -> &'l mut Vec<SigElement> {
            if primitive {
                &mut l.s.prims
            } else {
                &mut l.s.outputs
            }
        }
        if stores
            .iter()
            .any(|s| s.3.is_none() && elements(self, primitive)[s.0].half)
        {
            return Err("a 16-bit output the stage data does not mark");
        }
        // A mesh lane writes its own vertex or primitive, where it exports.
        let at = if mesh {
            let flat = self.mesh_thread();
            let limit = if let Some(m) = self.s.mesh {
                if primitive {
                    m.max_primitives
                } else {
                    m.max_vertices
                }
            } else {
                0
            };
            let threads = self.s.threads.map(|t| t[0]).unwrap_or(u32::MAX);
            let mesh_guard = if limit > 0 && threads > limit {
                let lim = self.s.m.i32(limit);
                let in_bounds = self.s.m.cmp(self.cur, pred::IULT, flat, lim);
                match guard {
                    Some(g) => Some(self.s.m.bin(self.cur, Bin::And, g, in_bounds)),
                    None => Some(in_bounds),
                }
            } else {
                guard
            };
            self.begin_guarded(mesh_guard)
        } else {
            None
        };
        let (name, opcode) = match (mesh, primitive) {
            (false, _) => ("storeOutput", 5),
            (true, false) => ("storeVertexOutput", 171),
            (true, true) => ("storePrimitiveOutput", 172),
        };
        for (id, col, value, half) in stores {
            let mut x = self.i32_of(value)?;
            let comp = elements(self, primitive)[id].comp;
            if let Some(high) = half
                && packed
                && matches!(comp, 4 | 5)
            {
                // A half of a compressed export under a 16-bit integer
                // format, declared a 32-bit integer on the host: zero extended where unsigned (comp 5), sign extended
                // where signed (comp 4).
                let c = self.cur;
                let k16 = self.s.m.i32(16);
                x = match (comp, high) {
                    (5, true) => self.s.m.bin(c, Bin::LShr, x, k16),
                    (5, false) => {
                        let mask = self.s.m.i32(0xffff);
                        self.s.m.bin(c, Bin::And, x, mask)
                    }
                    (_, true) => self.s.m.bin(c, Bin::AShr, x, k16),
                    (_, false) => {
                        let up = self.s.m.bin(c, Bin::Shl, x, k16);
                        self.s.m.bin(c, Bin::AShr, up, k16)
                    }
                };
            } else if let Some(high) = half
                && packed
                && elements(self, primitive)[id].norm != 0
            {
                // A half of a compressed export under UNORM16_ABGR or
                // SNORM16_ABGR: what `v_cvt_pknorm_u16_f32` and
                // `v_cvt_pknorm_i16_f32` packed (clamped, scaled by 65535 or
                // 32767, rounded to nearest) back to the float the target
                // takes, as the exact quotient the loads of such formats use.
                let snorm = elements(self, primitive)[id].norm == 2;
                x = self.unpack_norm16(x, high, snorm);
            } else if let Some(high) = half {
                // An f16 half, declared a 32-bit float on the host.
                let c = self.cur;
                if high {
                    let k16 = self.s.m.i32(16);
                    x = self.s.m.bin(c, Bin::LShr, x, k16);
                }
                let f32t = self.s.t.f32;
                let f = self
                    .s
                    .op(c, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[x]);
                x = self.as_int(f);
            }
            let el = &mut elements(self, primitive)[id];
            el.usage |= 1 << col;
            let (suffix, x) = match el.comp {
                9 if half.is_some() => (".f32", self.as_float(x)),
                9 => {
                    let f = match self.floats.get(&value) {
                        Some(&f) => f,
                        None => self.as_float(x),
                    };
                    (".f32", f)
                }
                _ => (".i32", x),
            };
            let mut args = vec![
                self.s.m.i32(id as u32),
                self.s.m.i32(0),
                self.s.m.i8(col),
                x,
            ];
            if mesh {
                args.push(self.mesh_thread());
            }
            let void = self.s.t.void;
            self.s.op(
                self.cur,
                &format!("{name}{suffix}"),
                Attr::NoUnwind,
                void,
                opcode,
                &args,
            );
        }
        self.end_guarded(at, &[]);
        Ok(())
    }

    /// Mesh: `exp prim` as the lane's primitive. Each corner takes ten
    /// bits: a 9-bit vertex index and, above it, its edge flag (bits 9, 19
    /// and 29), which only the console's edge-flag rasterisation reads and
    /// which is no part of the index. Bit 31 culls it (all indices 0: no
    /// area).
    fn emit_indices(&mut self, e: &Export, guard: Option<V>) -> Result<(), Why> {
        let v = e.values[0].ok_or("a primitive export without its indices")?;
        let x = self.i32_of(v)?;
        let flat = self.mesh_thread();
        let guard = if let Some(mesh) = self.s.mesh {
            let threads = self.s.threads.map(|t| t[0]).unwrap_or(u32::MAX);
            if threads > mesh.max_primitives {
                let p = self.s.m.i32(mesh.max_primitives);
                let in_bounds = self.s.m.cmp(self.cur, pred::IULT, flat, p);
                match guard {
                    Some(g) => Some(self.s.m.bin(self.cur, Bin::And, g, in_bounds)),
                    None => Some(in_bounds),
                }
            } else {
                guard
            }
        } else {
            guard
        };
        let at = self.begin_guarded(guard);
        let c = self.cur;
        let z = self.s.m.i32(0);
        let mut culled = self.s.m.cmp(c, pred::SLT, x, z);
        // A primitive that names a vertex past the declared count, or one
        // no lane writes (lane n writes vertex n alone), is culled too: the
        // host would read a vertex nothing set, at any position.
        let written = self.s.mesh.map(|m| {
            m.max_vertices
                .min(self.s.threads.map_or(u32::MAX, |t| t[0]))
        });
        let mut indices = [z; 3];
        for (k, slot) in indices.iter_mut().enumerate() {
            let (shift, mask) = (self.s.m.i32(10 * k as u32), self.s.m.i32(0x1FF));
            let i = self.s.m.bin(c, Bin::LShr, x, shift);
            let i = self.s.m.bin(c, Bin::And, i, mask);
            if let Some(n) = written {
                let n = self.s.m.i32(n);
                let past = self.s.m.cmp(c, pred::IUGE, i, n);
                culled = self.s.m.bin(c, Bin::Or, culled, past);
            }
            *slot = i;
        }
        let mut args = vec![flat];
        for i in indices {
            args.push(self.s.m.select(c, culled, z, i));
        }
        let void = self.s.t.void;
        self.s
            .op(c, "emitIndices", Attr::NoUnwind, void, 169, &args);
        self.end_guarded(at, &[]);
        Ok(())
    }

    /// The per-vertex arbitrary row no mesh output entry names but one
    /// (the 2020 compiler's zeroed entry).
    fn unnamed_row(&self) -> Option<u8> {
        let StageIo::Ms(ms) = &self.x.native.io else {
            return None;
        };
        let named = |r: u32| {
            ms.outputs
                .iter()
                .any(|o| o.param & 0x80 == 0 && o.usage != Usage::Other(0) && u32::from(o.row) == r)
        };
        let free: std::collections::BTreeSet<u32> = self
            .s
            .outputs
            .iter()
            .filter(|o| o.kind == 0)
            .filter_map(|o| o.row)
            .filter(|&r| !named(r))
            .collect();
        match free.into_iter().collect::<Vec<_>>()[..] {
            [r] => u8::try_from(r).ok(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod color_output_tests {
    use super::*;

    fn routes(rows: &[u32], cb_shader_mask: u32, slots: &[u8]) -> [Option<usize>; 8] {
        let stage = StageIo::Ps {
            inputs: vec![],
            input_addr: 0,
            db_shader_control: 0,
            cb_shader_mask,
            patches: vec![],
        };
        // A depth element precedes the colors: a signature ID is not a row.
        let element = |kind, row: Option<u32>| SigElement {
            name: String::new(),
            index: row.unwrap_or(0),
            kind,
            comp: 9,
            interp: 0,
            row,
            col: 0,
            cols: 4,
            usage: 0,
            half: false,
            norm: 0,
        };
        let outputs: Vec<_> = std::iter::once(element(17, None))
            .chain(rows.iter().map(|&row| element(16, Some(row))))
            .collect();
        let exports: Vec<_> = slots.iter().copied().map(Target::Color)
            .chain([Target::Depth, Target::Null])
            .map(|target| Export {
                site: (0, 0),
                target,
                values: [None; 4],
                compressed: false,
                done: false,
            })
            .collect();
        color_outputs(&stage, &outputs, &exports)
    }

    #[test]
    fn compact_and_direct_exports_for_every_target_mask() {
        for mask in 0u16..256 {
            let rows: Vec<u32> = (0..8).rev().filter(|r| mask & (1 << r) != 0).collect();
            let channels = rows.iter().fold(0, |m, r| m | (0x5 << (4 * r)));
            let count = rows.len();
            let dense: Vec<_> = (0..count as u8).rev().collect();
            let direct: Vec<_> = rows.iter().map(|&row| row as u8).collect();
            let compact_routes = routes(&rows, channels, &dense);
            let direct_routes = routes(&rows, channels, &direct);
            for (n, &row) in rows.iter().rev().enumerate() {
                assert_eq!(compact_routes[n], Some(count - n), "compact {mask:#x}");
                assert_eq!(direct_routes[row as usize], Some(count - n), "direct {mask:#x}");
            }
        }
    }

    #[test]
    fn ambiguous_or_unknown_exports_keep_direct_rows() {
        let rows = [0, 2, 4];
        for (mask, slots) in [
            (0xf0f0f, &[0, 2][..]),
            (0xf000f0f, &[0, 1, 2]),
            (0, &[0, 1, 2]),
        ] {
            assert_eq!(
                routes(&rows, mask, slots),
                [Some(1), None, Some(2), None, Some(3), None, None, None]
            );
        }
        // A dual-source pixel shader may expose two outputs for one attachment.
        assert_eq!(&routes(&[0, 1], 0xf, &[0, 1])[..2], &[Some(1), Some(2)]);
    }

    #[test]
    fn repeated_exports_and_declared_but_disabled_rows() {
        let map = routes(&[0, 1, 2, 3, 4], 0xf0f0f, &[2, 0, 1, 2]);
        assert_eq!(&map[..3], &[Some(1), Some(3), Some(5)]);
    }
}
