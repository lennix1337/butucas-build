//! The draw calls themselves: `State::draw`, `draw_indexed`, `rectangles` (console-only primitives
//! expanded to triangles) and the views of the UI meshes.
//! Runs on the list threads (`victory-list-*`).
//! Must not bind state here: `bind.rs` already did, and `interface.rs` decides the picture's place.
//! Neighbours: `bind.rs`, `interface.rs`, `crate::primitive`.

use super::*;

/// A draw of the title's UI meshes ([`State::ui_mesh`]).
pub(crate) struct UiMesh {
    pub(crate) vertex: VertexView,
    pub(crate) index: IndexView,
    /// The constant buffer view: title address and size.
    pub(crate) cbv: (u64, u32),
    /// The viewport's width, in pixels.
    pub(crate) width: f32,
}

/// The expanded draw count must fit the host's u32 DrawInstanced argument,
/// even when the pipeline has no vertex inputs to expand.
pub(super) fn expanded_rect_vertices(count: u32) -> Option<u32> {
    (count / 3).checked_mul(6)
}

/// Source address and bytes, followed by expanded scratch bytes. Check the
/// source range, address arithmetic and the host vertex view's u32 size
/// before asking for a buffer or constructing a slice of its memory.
pub(super) fn rectangle_ranges(address: u64, size: u32, stride: u32, first: u32, count: u32) -> Option<(u64, u64, u32)> {
    if address == 0 || stride == 0 {
        return None;
    }
    let stride = u64::from(stride);
    let first = u64::from(first);
    if (first + u64::from(count)).checked_mul(stride)? > u64::from(size) {
        return None;
    }
    let from = address.checked_add(first * stride)?;
    let rects = u64::from(count / 3);
    let vertex_len = rects.checked_mul(3)?.checked_mul(stride)?;
    from.checked_add(vertex_len)?;
    let scratch_len = u32::try_from(rects.checked_mul(6)?.checked_mul(stride)?).ok()?;
    Some((from, vertex_len, scratch_len))
}

impl State {
    /// The bound draw's meshes if it is one of the title's UI meshes: its
    /// pipeline reads vertices of a colour, a word and a position (`aux`
    /// bytes, `crate::prompts`), and one constant buffer view; with the
    /// view, and the width of the first viewport.
    pub(crate) fn ui_mesh(&self) -> Option<UiMesh> {
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        // An idle PSO may be recreated at the same COM address as a different
        // pipeline. The three layout entries are cheap to check on the owner.
        const FORMATS: [(u32, u32, u32); 3] = [(0, 0, 28), (0, 4, 28), (0, 8, 16)];
        let is_ui = p.inputs.len() == 3
            && p.inputs.iter().zip(FORMATS).all(|(i, f)| (i.slot, i.offset, i.format) == f && !i.per_instance);
        if !is_ui || self.vertex[0].stride != 16 || self.index.format != 57 {
            return None;
        }
        let cbv = self.constant_views().into_iter().next()?;
        let width = self.viewports.first().map_or(1920.0, |v| v.Width.max(1.0));
        Some(UiMesh { vertex: self.vertex[0], index: self.index, cbv, width })
    }

    #[cfg(feature = "diagnostics")]
    /// The vertex buffer of slot 0, the index buffer, and the bound
    /// pipeline's vertex and pixel shader hashes (empty: no host pipeline).
    pub(crate) fn mesh_inputs(&self) -> (VertexView, IndexView, [String; 2], Vec<(u32, u32, u32)>) {
        let hashes = crate::pipeline::host_pipeline(self.pipeline as This)
            .map(|p| {
                let of = |stage: &str| p.stages.iter().find(|s| s.shader.stage == stage).map(|s| s.shader.hash.clone());
                [of("vertex").unwrap_or_default(), of("pixel").unwrap_or_default()]
            })
            .unwrap_or_default();
        let inputs = crate::pipeline::host_pipeline(self.pipeline as This)
            .map(|p| p.inputs.iter().map(|i| (i.slot, i.offset, i.format)).collect())
            .unwrap_or_default();
        (self.vertex[0], self.index, hashes, inputs)
    }

    /// The constant buffer views the bound pipeline's stages read through
    /// their tables, in the stages' order: title address and size.
    pub(crate) fn constant_views(&self) -> Vec<(u64, u32)> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            for u in &stage.translated().used {
                if u.kind != ResourceType::Cbv || u.root != RootType::Table {
                    continue;
                }
                if let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot))
                    && let Some(View::Constant(address, size)) =
                        crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4)
                {
                    out.push((address, size));
                }
            }
        }
        out
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        crate::pipeline::note_packed_demand(self.pipeline as This, 0, vertices, instances);
        if crate::streamline::hudless_wanted() {
            self.before_shown_target(list, vertices == 3 && instances == 1);
        }
        #[cfg(feature = "diagnostics")]
        let mut ui_probe = self.ui_probe_begin(vertices, instances, false);
        let owner = self.prepare_owner(list, false, false);
        // A pipeline with the rectangle geometry stage draws the title's
        // vertices as they are; any other gets its rectangles expanded.
        let rects = self.topology == RECTANGLES && owner.as_ref().is_none_or(|p| !p.rects);
        let count = if rects { expanded_rect_vertices(vertices) } else { Some(vertices) };
        let ran = owner.as_ref().is_some_and(|p| count.is_some() && (!rects || self.rectangles(list, p, vertices, first)));
        if let Some(count) = count.filter(|_| ran) {
            // Rectangles were expanded into their own vertex buffers.
            let from = if rects { 0 } else { first };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            let frontend = if count == 3 && instances == 1 { self.frontend_place() } else { None };
            if let Some((viewport, scissor)) = &frontend {
                viewports(list, &[*viewport]);
                if let Some(rect) = scissor {
                    scissors(list, &[*rect]);
                }
            }
            // SAFETY: an open list with everything set.
            if !null_gpu(true) {
                let sampled = owner.as_deref().and_then(|p| {
                    let eligible = p.packed_proof.is_some() && self.host_pipeline == p.pso.as_raw() as usize
                        && !rects && instances != 0 && count != 0
                        && u64::from(from) + u64::from(count) <= self.packed_proof_bounds[0];
                    let sample = eligible.then(|| list.begin_packed_draw(p)).flatten();
                    crate::pipeline::note_packed_physical(self.pipeline as This, p, 0,
                        self.packed_proof_bounds, (self.host_pipeline, self.topology), eligible, sample.as_ref().map(|s| s.ticket()));
                    sample.map(|sample| (p, sample))
                });
                let recovered = owner.as_deref().and_then(|p| {
                    (p.recovered_proof != 0 && !rects && count != 0 && instances != 0)
                        .then(|| list.begin_recovered(p, self.host_pipeline)).flatten().map(|s| (p, s))
                });
                let holds = self.mesh_run_holds(list, owner.as_deref());
                // SAFETY: open command list with graphics pipeline and draw state bound.
                unsafe {
                    list.list.DrawInstanced(count, instances, from, first_instance)
                };
                self.mesh_run_held(list, holds);
                #[cfg(feature = "diagnostics")]
                if let (Some(probe), Some(p)) = (ui_probe.as_mut(), owner.as_deref()) {
                    self.ui_probe_recorded(probe, list, p, "direct", [count, instances, from, 0, first_instance], frontend.as_ref());
                }
                #[cfg(feature = "diagnostics")]
                if let Some(p) = owner.as_deref() {
                    self.ui_writer_recorded(list, p, "direct", &[count, instances, from, first_instance]);
                }
                if let Some((p, sample)) = recovered {
                    list.recovered_recorded(p, sample, "direct",
                        [count.into(), instances.into(), from.into(), first_instance.into(), 0, 0]);
                }
                if crate::host::workload_receipt::enabled() {
                    use crate::host::workload_receipt as w;
                    list.workload_op(w::DIRECT, w::owner(owner.as_deref(), self.host_pipeline),
                        &[count as u64, instances as u64, from as u64, first_instance as u64, self.topology as u64, u64::from(rects)],
                        Some(u64::from(count) * u64::from(instances)));
                }
                if let Some((p, sample)) = sampled {
                    list.packed_draw_recorded(p, sample, "direct", count, instances, from, 0, first_instance);
                }
            }
            if let Some((_, scissor)) = &frontend {
                viewports(list, &self.viewports);
                // interface_band only answers with a scissor when the title set one
                if scissor.is_some() {
                    scissors(list, &self.scissors);
                }
            }
            self.drew(owner.as_deref());
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            dropped_for(DropReason::Draw);
            self.note_unbuilt("draw", [vertices, instances, 1]);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&mut self, list: &HostList, p: &HostPipeline, count: u32, first: u32) -> bool {
        // Never reconstruct a remapped packed element on the CPU, even
        // when the diagnostic receipt is disabled or targets another VS.
        if p.packed_vertex {
            return false;
        }
        for slot in 0..32 {
            let Some(elements) = p.rectangle_elements(slot) else {
                continue;
            };
            let v = self.vertex[slot as usize];
            let Some((from, vertex_len, scratch_len)) = rectangle_ranges(v.address, v.size, v.stride, first, count) else {
                once!(slot, id = "E-GPU-DRAW-RECTANGLE-VERTICES-OUTSIDE-THEIR", "rectangle vertices or expanded scratch outside their buffer");
                return false;
            };
            if crate::shadow::find(from, vertex_len).is_none() {
                once!(slot, id = "E-GPU-DRAW-RECTANGLE-VERTICES-OUTSIDE-THEIR", "rectangle vertices outside their buffer");
                return false;
            }
            let Some((gpu, to)) = list.scratch(u64::from(scratch_len)) else {
                return false;
            };
            // A piece's address is not memory: its system copy is read, and with no live piece nothing is drawn.
            let (from, piece) = crate::pieces::readable_piece(from, vertex_len, crate::pieces::Reader::Rects);
            if crate::pieces::holds(from, 1) {
                once!(slot, id = "E-GPU-DRAW-RECTANGLE-VERTICES-OUTSIDE-THEIR", "rectangle vertices at a piece's address with no piece");
                return false;
            }
            let (from, to, stride) = (from as usize, to as usize, v.stride as usize);
            let (vertex_len, scratch_bytes) = (vertex_len as usize, scratch_len as usize);
            list.defer_host_read(from, vertex_len, move || {
                // The vertices are read through the kernel, at submission; in
                // place only if that fails, with no change of mapping under
                // the read (see `crate::watch::title_memory_reading`): while
                // the world streams a change is under way most of the time,
                // and this is the thread that submits.
                let mut read = vec![0u8; vertex_len];
                // A readable system VA can belong to a newer piece by now.
                // The certificate protects the snapshot, not its expansion.
                let whole = match piece {
                    Some(piece) => piece.copy(from, &mut read),
                    None => crate::host::read_into(from as *const u8, &mut read),
                };
                if piece.is_some() && !whole {
                    read.fill(0);
                    crate::pieces::rects_gone();
                }
                let held = (!whole && piece.is_none()).then(crate::watch::title_memory_reading);
                // SAFETY: the vertices lie in a title buffer (checked when
                // recorded) and the scratch memory is the list's.
                let (src, dst) = unsafe {
                    (
                        if held.is_some() { std::slice::from_raw_parts(from as *const u8, vertex_len) } else { &read[..] },
                        std::slice::from_raw_parts_mut(to as *mut u8, scratch_bytes),
                    )
                };
                crate::primitive::expand_rects(src, dst, stride, elements.as_ref());
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: scratch_len,
                StrideInBytes: v.stride,
            };
            // (the host list has this slot's view from here on: the next draw sets its own)
            if let Some(d) = self.dedupe.as_mut() {
                d.input.forget_vertex(slot);
            }
            self.vertex_ready = None;
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
            list.workload_op(crate::host::workload_receipt::VERTEX_VIEW, None,
                &[slot as u64, 1, view.SizeInBytes as u64, view.StrideInBytes as u64], Some(view.SizeInBytes as u64));
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        crate::pipeline::note_packed_demand(self.pipeline as This, 1, indices, instances);
        if crate::streamline::hudless_wanted() {
            self.before_shown_target(list, false);
        }
        // The same leased owner must pass the indexed rectangle check
        // and bind; prepare_with performs the check before binding.
        #[cfg(feature = "diagnostics")]
        crate::prompts::collect(self, indices, first, base);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let mut ui_probe = self.ui_probe_begin(indices, instances, true);
        let owner = self.prepare_owner(list, true, false);
        let ran = owner.is_some();
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            // The title's UI meshes, with the button icons of the device in
            // use in place of the title's (`VICTORY_PROMPTS`).
            let remade = instances == 1
                && crate::prompts::active()
                && crate::prompts::redraw(self, list, indices, first, base, first_instance,
                    crate::host::workload_receipt::owner(owner.as_deref(), self.host_pipeline));
            if remade && let Some(d) = self.dedupe.as_mut() {
                // it set the first vertex buffer and the index buffer of its own
                d.input.forget_vertex(0);
                d.input.forget_index();
            }
            if remade {
                self.vertex_ready = None;
                self.index_ready = None;
            }
            if !remade {
                // SAFETY: an open list with everything set.
                if !null_gpu(true) {
                    let sampled = owner.as_deref().and_then(|p| {
                        let eligible = p.packed_proof.is_some() && self.host_pipeline == p.pso.as_raw() as usize
                            && (self.topology != RECTANGLES || p.rects)
                            && indices != 0 && instances != 0 && self.packed_proof_bounds[0] != 0
                            && u64::from(first) + u64::from(indices) <= self.packed_proof_bounds[1];
                        let sample = eligible.then(|| list.begin_packed_draw(p)).flatten();
                        crate::pipeline::note_packed_physical(self.pipeline as This, p, 1,
                            self.packed_proof_bounds, (self.host_pipeline, self.topology), eligible, sample.as_ref().map(|s| s.ticket()));
                        sample.map(|sample| (p, sample))
                    });
                    let recovered = owner.as_deref().and_then(|p| {
                        (p.recovered_proof != 0 && (self.topology != RECTANGLES || p.rects)
                            && indices != 0 && instances != 0)
                            .then(|| list.begin_recovered(p, self.host_pipeline)).flatten().map(|s| (p, s))
                    });
                    let holds = self.mesh_run_holds(list, owner.as_deref());
                    // SAFETY: open command list with graphics pipeline, index buffer, and draw state bound.
                    unsafe {
                        list.list.DrawIndexedInstanced(indices, instances, first, base, first_instance)
                    };
                    self.mesh_run_held(list, holds);
                    #[cfg(feature = "diagnostics")]
                    if let Some(p) = owner.as_deref() {
                        if let Some(probe) = ui_probe.as_mut() {
                            self.ui_probe_recorded(probe, list, p, "indexed", [indices, instances, first, base as u32, first_instance], None);
                        }
                        self.ui_writer_recorded(list, p, "indexed", &[indices, instances, first, base as u32, first_instance]);
                    }
                    if let Some((p, sample)) = recovered {
                        list.recovered_recorded(p, sample, "indexed",
                            [indices.into(), instances.into(), first.into(), u64::from(base as u32), first_instance.into(), 0]);
                    }
                    if crate::host::workload_receipt::enabled() {
                        use crate::host::workload_receipt as w;
                        list.workload_op(w::INDEXED, w::owner(owner.as_deref(), self.host_pipeline),
                            &[indices as u64, instances as u64, first as u64, base as u32 as u64, first_instance as u64, self.topology as u64, 0],
                            Some(u64::from(indices) * u64::from(instances)));
                    }
                    if let Some((p, sample)) = sampled {
                        // Index contents remain GPU data even with VS statistics.
                        list.packed_draw_recorded(p, sample, "indexed", indices, instances, first, base, first_instance);
                    }
                }
            }
            #[cfg(feature = "diagnostics")]
            if self.ui_mesh().is_some() {
                use crate::prompts::STATS;
                STATS[0].fetch_add(1, Ordering::Relaxed);
                STATS[1].fetch_add(u64::from(indices), Ordering::Relaxed);
                STATS[2].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
            }
            self.drew(owner.as_deref());
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            dropped_for(DropReason::Indexed);
            self.note_unbuilt("indexed", [indices, instances, 1]);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}
