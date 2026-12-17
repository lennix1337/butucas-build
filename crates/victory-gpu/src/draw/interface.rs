//! Placing the title's interface in the output picture: the composite check, the native front-end
//! viewport, the band and the place a draw is given (`interface_composite`, `interface_band`, ...).
//! Runs on the list threads (`victory-list-*`).
//! Must not change the title's own viewports; only what we draw for the output is placed here.
//! Neighbours: `calls.rs`, `crate::streamline` (what receives the picture).

use super::*;

// This is an evidence collector, not permission to warp or replay the UI.
// No descriptor, resource state, submission or ownership is changed here.
// The local log can contain title binding data; never copy it into the repo.
#[cfg(feature = "diagnostics")]
const UI_PROBE_LIMIT: u64 = 16;
#[cfg(feature = "diagnostics")]
const UI_PROBE_EVENTS: u32 = 128;

// Actual title-plane observations, independent of DLSS-G's HUDless ring.
// A pointer is only a cheap prefilter; an incarnation must match as well.
#[cfg(feature = "diagnostics")]
pub(crate) type UiPlane = (usize, u64, u32);
#[cfg(feature = "diagnostics")]
static PRESENT_PLANES: std::sync::Mutex<[Option<UiPlane>; 16]> = std::sync::Mutex::new([None; 16]);
#[cfg(feature = "diagnostics")]
static PRESENT_POINTERS: [std::sync::atomic::AtomicUsize; 16] = [const { std::sync::atomic::AtomicUsize::new(0) }; 16];

#[cfg(feature = "diagnostics")]
fn take_budget(counter: &AtomicU64, limit: u64) -> Option<u64> {
    counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < limit).then_some(n + 1)).ok().map(|n| n + 1)
}

#[cfg(feature = "diagnostics")]
fn plane_matches(plane: UiPlane, pointer: usize, serial: u64) -> bool {
    pointer != 0 && serial != 0 && plane.0 == pointer && plane.1 == serial
}

/// Called where the title's actual plane copies are selected, even without
/// FG. This is an intended present, not evidence of DXGI success or scanout.
#[cfg(feature = "diagnostics")]
pub(crate) fn ui_probe_present(frame: u64, token: u64, planes: u32, base: Option<UiPlane>, overlay: Option<UiPlane>) {
    if !ui_probe_enabled() { return; }
    let i = (frame % 8) as usize * 2;
    {
        let mut known = PRESENT_PLANES.lock().unwrap_or_else(|e| e.into_inner());
        for (j, plane) in [(i, base), (i + 1, overlay)] {
            known[j] = plane.filter(|p| p.0 != 0 && p.1 != 0);
            PRESENT_POINTERS[j].store(known[j].map_or(0, |p| p.0), Ordering::Relaxed);
        }
    }
    static MENU: AtomicU64 = AtomicU64::new(0);
    static WORLD: AtomicU64 = AtomicU64::new(0);
    let world = crate::pipeline::failures::world_up();
    if take_budget(if world { &WORLD } else { &MENU }, if world { 256 } else { 64 }).is_some() {
        tracing::info!(frame, token, planes, ?base, ?overlay, world,
            "Frame Warp UI probe: title present planes (pointer, incarnation, state; not scanout)");
    }
}

#[cfg(feature = "diagnostics")]
thread_local! {
    static UI_PROBE: std::cell::Cell<(u64, u32)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(feature = "diagnostics")]
pub(crate) fn ui_probe_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FRAME_WARP_UI_PROBE").is_some_and(|v| v == "1"))
}

#[cfg(feature = "diagnostics")]
fn next_event(state: (u64, u32)) -> (Option<u64>, (u64, u32)) {
    match state {
        (id, left) if id != 0 && left != 0 => (Some(id), (id, left - 1)),
        _ => (None, state),
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn exact_ui_probe_stages(stages: &[crate::pipeline::host::Stage]) -> bool {
    let hashes = crate::streamline::interface_composite();
    if hashes.len() != 2 || hashes[0] == hashes[1] { return false; }
    let [vs, ps] = stages else { return false; };
    vs.shader.stage == "vertex" && ps.shader.stage == "pixel"
        && ((vs.shader.is(hashes[0]) && ps.shader.is(hashes[1]))
            || (vs.shader.is(hashes[1]) && ps.shader.is(hashes[0])))
}

#[cfg(feature = "diagnostics")]
pub(super) fn ui_probe_event() -> Option<u64> {
    if !ui_probe_enabled() { return None; }
    UI_PROBE.with(|s| {
        let (id, next) = next_event(s.get());
        s.set(next);
        id
    })
}

#[cfg(feature = "diagnostics")]
pub(super) struct UiProbe {
    id: u64,
    pso: usize,
    recorded: bool,
    exact: bool,
}

#[cfg(feature = "diagnostics")]
impl Drop for UiProbe {
    fn drop(&mut self) {
        let (_, left) = UI_PROBE.with(|s| s.replace((0, 0)));
        tracing::info!(probe = self.id, recorded = self.recorded, events_exhausted = left == 0,
            "Frame Warp UI probe: end (recording evidence only)");
    }
}

#[cfg(feature = "diagnostics")]
impl State {
    /// An exact current incarnation which corroborates a bound native RTV
    /// and a recently observed title present. No resource is made here.
    fn ui_present_targets(&self) -> Vec<(usize, u64)> {
        let Some((bound, _)) = &self.host_targets else { return Vec::new(); };
        if !bound.iter().any(|k| k.0 != 0 && PRESENT_POINTERS.iter().any(|p| p.load(Ordering::Relaxed) == k.0)) {
            return Vec::new();
        }
        let known = PRESENT_PLANES.lock().unwrap_or_else(|e| e.into_inner());
        self.targets.iter().filter_map(|&t| {
            let copy = crate::resource::made_copy(t as This)?;
            let pointer = copy.texture.as_raw() as usize;
            (bound.iter().any(|k| k.0 == pointer) && known.iter().flatten().any(|&p| plane_matches(p, pointer, copy.serial)))
                .then_some((pointer, copy.serial))
        }).collect()
    }

    /// Discover actual writers independently of historical shader hashes.
    /// Output-size fallback is a hypothesis only. Separate world budgets
    /// prevent thousands of menu presents exhausting gameplay discovery.
    pub(super) fn ui_probe_begin(&self, count: u32, instances: u32, indexed: bool) -> Option<UiProbe> {
        if !ui_probe_enabled() || count == 0 || instances == 0 || self.targets.is_empty()
            || UI_PROBE.with(|s| s.get().0 != 0) { return None; }
        let observed = !self.ui_present_targets().is_empty();
        let small = count == 3 && instances == 1 && self.depth == 0 && self.targets.len() == 1 && matches!(self.topology, 4 | 5);
        let output = self.targets.len() == 1 && self.depth == 0 && output_sized(self.single_target_kind(), crate::dxgi::display_size());
        if !observed && !small && !output { return None; }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        if p.compute || p.mesh { return None; }
        let exact = !indexed && small && !p.rects && exact_ui_probe_stages(&p.stages);
        static NEXT: AtomicU64 = AtomicU64::new(0);
        static EXACT: AtomicU64 = AtomicU64::new(0);
        // Deduplicate discovery by PSO and observation class, never use
        // the pointer key as evidence of stable content or ownership.
        static DISCOVERY: std::sync::Mutex<Vec<(bool, usize, bool, bool)>> = std::sync::Mutex::new(Vec::new());
        let world = crate::pipeline::failures::world_up();
        let pso = p.pso.as_raw() as usize;
        if exact { take_budget(&EXACT, UI_PROBE_LIMIT)?; }
        else {
            if !observed && !output { return None; }
            let key = (world, pso, indexed, observed);
            let mut seen = DISCOVERY.lock().unwrap_or_else(|e| e.into_inner());
            if seen.contains(&key) || seen.iter().filter(|k| k.0 == world).count() >= 32 { return None; }
            seen.push(key);
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed) + 1;
        UI_PROBE.with(|s| s.set((id, UI_PROBE_EVENTS)));
        tracing::info!(probe = id, pso, stages = %p.name, native_tables = native::on(), exact, observed, output, indexed, world,
            "Frame Warp UI probe: candidate (discovery is not composite identification)");
        Some(UiProbe { id, pso, recorded: false, exact })
    }

    pub(super) fn ui_probe_recorded(&self, probe: &mut UiProbe, list: &HostList, p: &HostPipeline,
        kind: &'static str, args: [u32; 5], frontend: Option<&(D3D12_VIEWPORT, Option<RECT>)>)
    {
        if self.host_pipeline != probe.pso || p.pso.as_raw() as usize != probe.pso
            || probe.exact && !exact_ui_probe_stages(&p.stages) { return; }
        let viewports = frontend.map_or(self.viewports.as_slice(), |(v, _)| std::slice::from_ref(v));
        let scissors = frontend.and_then(|(_, s)| s.as_ref()).map_or(self.scissors.as_slice(), std::slice::from_ref);
        // The actual bound RTV key is authoritative for the recording; the
        // title's current resource is merely a corroboration if it matches.
        let target = self.targets.first().and_then(|&t| crate::resource::made_copy(t as This));
        let corroborated = target.as_ref().filter(|t| self.host_targets.as_ref().is_some_and(|(v, _)|
            v.len() == 1 && v[0].0 == t.texture.as_raw() as usize));
        let texture = corroborated.map(|t| (t.serial, list.recorded_texture_state(t), t.written.load(Ordering::Relaxed),
            crate::streamline::presented(&t.texture)));
        probe.recorded = true;
        tracing::info!(probe = probe.id, recording = ?list.warp_workload_recording(), epoch = list.epoch(),
            pso = probe.pso, workload_pso = ?p.workload_identity.as_ref().map(|i| i.pso),
            kind, exact = probe.exact, args = ?args, topology = self.topology, targets = ?self.host_targets,
            corroborated_texture = ?texture, viewports = ?viewports, scissors = ?scissors,
            blend_factor = ?self.blend, state = %p.state, heap = self.rt_heap_bound,
            "Frame Warp UI probe: native draw recorded (not GPU completion; no replay authority)");
    }

    /// Independent writer observations even when detailed probe budget is
    /// exhausted. The matching allocation is the actual native RTV, not a
    /// shape guess. This is not an exhaustive GPU writer ledger (merged
    /// indirect, UAV, copies, clears and async work still require coverage).
    pub(super) fn ui_writer_recorded(&self, list: &HostList, p: &HostPipeline, kind: &'static str, args: &[u32]) {
        if !ui_probe_enabled() || self.host_pipeline != p.pso.as_raw() as usize { return; }
        let targets = self.ui_present_targets();
        if targets.is_empty() { return; }
        static MENU: AtomicU64 = AtomicU64::new(0);
        static WORLD: AtomicU64 = AtomicU64::new(0);
        let world = crate::pipeline::failures::world_up();
        let Some(row) = take_budget(if world { &WORLD } else { &MENU }, if world { 4096 } else { 256 }) else { return; };
        tracing::info!(row, world, recording = ?list.warp_workload_recording(), epoch = list.epoch(), kind, ?args,
            pso = self.host_pipeline, workload_pso = ?p.workload_identity.as_ref().map(|i| i.pso), stages = %p.name,
            ?targets, bound_targets = ?self.host_targets, "Frame Warp UI probe: observed present-plane writer recording (partial coverage)");
    }
}

/// whether `kind` (width, height, format, as `crate::resource::texture_kind` answers) is a
/// target of the `output` size. kept apart from `State::interface_composite` so it can be
/// tested without a device.
fn output_sized(kind: Option<(u64, u32, u32)>, output: (u32, u32)) -> bool {
    kind.is_some_and(|(w, h, _)| w == u64::from(output.0) && h == output.1)
}

impl State {
    /// With frame generation (`crate::streamline`), before a draw into one
    /// colour target without depth: if the target is one the title presents,
    /// the draw is told there, where the colour without the interface is
    /// copied in front of the title's interface composite. `triangle`: one
    /// triangle, one instance (the composite's shape). Only copies and
    /// barriers are recorded; the target is moved back to a render target by
    /// the draw's own preparation.
    pub(super) fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::streamline::before_target_draw(list, target as This, &p, triangle);
    }

    /// With `VICTORY_PIPELINE_PIECES=1`: names once per pipeline from pieces
    /// what its dropped draw or dispatch (`what`, with its counts) was aimed
    /// at, when it has no host pipeline: the topology and every target's
    /// size and format, and whether the target is a texture the title
    /// presents. A scene composite that was lost shows as a presented
    /// target of the output's size drawn with one triangle.
    pub(super) fn note_unbuilt(&self, what: &str, n: [u32; 3]) {
        if !crate::pipeline::pieces::enabled() || crate::pipeline::host_pipeline(self.pipeline as This).is_some() {
            return;
        }
        crate::pipeline::note_unbuilt(self.pipeline as This, || {
            let targets: Vec<String> = self
                .targets
                .iter()
                .map(|&t| match crate::resource::host_resource(t as This) {
                    Some(texture) => {
                        // SAFETY: `texture` is a live host resource held by its title resource.
                        let d = unsafe { texture.GetDesc() };
                        format!(
                            "{}x{} format {} presented {}",
                            d.Width,
                            d.Height,
                            d.Format.0,
                            crate::streamline::presented(texture)
                        )
                    }
                    None => "no host texture".to_owned(),
                })
                .collect();
            format!(
                "{what} {}x{}x{}, topology {}, depth {}, targets [{}]",
                n[0],
                n[1],
                n[2],
                self.topology,
                self.depth != 0,
                targets.join("; ")
            )
        });
    }

    /// Width, height and format of the draw's one render target, as the title made it (`crate::resource::texture_kind`, from our record of the title's description: no GetDesc, so it is cheap per draw); `None` for no target, several, or a buffer.
    fn single_target_kind(&self) -> Option<(u64, u32, u32)> {
        let &[target] = self.targets.as_slice() else {
            return None;
        };
        crate::resource::texture_kind(target as This)
    }

    /// whether the bound pipeline's one-triangle draw is the title's interface composite.
    /// `Some(true)`: the title's own hashes (`crate::streamline::interface_composite`, all of
    /// which must be among the stages), trusted as before.
    /// `Some(false)`: by shape (`HostPipeline::over`) when the draw's one target is the
    /// output's size (`output_sized` with `crate::dxgi::display_size()`).
    /// `None`: anything else.
    /// a shape fits more than the composite (a layer blended over another inside the
    /// interface's own target), and the presented texture is not known at draw time (the
    /// present learns it, in queue.rs and pipeline/host.rs), so the shape also has to draw
    /// into a target of the output's size. the output's format is not known here either;
    /// `name_taken` logs the taken target's size and format so a run shows whether it would
    /// tell them apart. a shape-only draw that fails the target says so once, with the
    /// target's kind, so a run explains a band that never fired.
    fn interface_composite(&self, pipeline: &HostPipeline) -> Option<bool> {
        let hashes = crate::streamline::interface_composite();
        let stock = !hashes.is_empty() && hashes.iter().all(|hash| pipeline.stages.iter().any(|stage| stage.shader.is(hash)));
        if stock {
            return Some(true);
        }
        if !pipeline.over {
            return None;
        }
        let kind = self.single_target_kind();
        let output = crate::dxgi::display_size();
        if output_sized(kind, output) {
            return Some(false);
        }
        static WHY: std::sync::Once = std::sync::Once::new();
        WHY.call_once(|| {
            tracing::info!(
                pipeline = %pipeline.name,
                target = ?kind,
                output = ?output,
                "a one-triangle draw of the interface composite's shape draws into a target that is not the output's size, so it is left alone (a layer blended inside the interface's own target); target is width, height, format"
            )
        });
        None
    }

    /// With a 1440p output (`VICTORY_NATIVE_1440P=1`, set by the runner when
    /// it patches the image for it): the frontend's last triangle is drawn
    /// in output pixels, but some screens project it against the legacy
    /// 3840x2160 canvas; for that draw the viewport is the canvas, so that
    /// the projection lands on the output-sized target. The scissor and target
    /// stay output-sized. The draw is found by the title's hashes or by the
    /// composite's shape (`interface_composite`), the same draw
    /// `interface_band` places. From DexNom's fork (`State::native_frontend_viewport`,
    /// GPL-3.0-or-later).
    fn native_frontend_viewport(&self) -> Option<D3D12_VIEWPORT> {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ENABLED.get_or_init(|| std::env::var("VICTORY_NATIVE_1440P").as_deref() == Ok("1"))
            || self.depth != 0
        {
            return None;
        }
        let [viewport] = self.viewports.as_slice() else {
            return None;
        };
        // the output size, not a literal: a wide output (VICTORY_DISPLAY_WIDE)
        // makes the title's viewport that wide too
        let (out_w, out_h) = crate::dxgi::display_size();
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, out_w as f32, out_h as f32) {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        // the same rule as interface_band, so the pair of draws agrees: the
        // title's hashes, or the composite's shape into an output-sized target
        // (the hashes are ours-or-the-title's depending on VICTORY_PIPELINE_PIECES)
        self.interface_composite(&pipeline)?;
        let Root::Table(table) = self.roots_ref(false).first()? else {
            return None;
        };
        let View::Constant(address, 480) = crate::descriptor::view(table.checked_add(64)?)? else {
            return None;
        };
        let mut matrix = [0u8; 64];
        if !crate::host::read_into(address.checked_add(64)? as *const u8, &mut matrix) {
            return None;
        }
        #[rustfmt::skip]
        let legacy_projection: [f32; 16] = [
            2.0 / 3840.0, 0.0, 0.0, 0.0,
            0.0, -2.0 / 2160.0, 0.0, 0.0,
            0.0, 0.0, -1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0,
        ];
        if !matrix.as_chunks::<4>().0.iter().zip(legacy_projection).all(|(word, expected)| f32::from_le_bytes(*word) == expected)
        {
            return None;
        }
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("the frontend's legacy 4K projection drawn on the 1440p target"));
        Some(D3D12_VIEWPORT { Width: 3840.0, Height: 2160.0, ..*viewport })
    }

    /// With a 1440p-class output (`VICTORY_NATIVE_1440P=1`) wider than the
    /// interface's ratio (`VICTORY_UI_LETTERBOX`, parsed once by
    /// `compose::ui_band`): where the title's interface composite (one
    /// triangle into the presented texture: the pair of
    /// `streamline::interface_composite`, or a pipeline of its shape,
    /// `HostPipeline::over`, taken only into a target of the output's size)
    /// goes. Answers the band's left edge, its width
    /// and the scissor for this draw (the title's first rect cut to the
    /// band), or `None` for any other draw and whenever the switches are off.
    /// Called for one-triangle draws.
    fn interface_band(&self) -> Option<(u32, u32, RECT)> {
        static BAND: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
        let (left, band) = (*BAND.get_or_init(|| {
            if std::env::var("VICTORY_NATIVE_1440P").as_deref() != Ok("1") {
                return None;
            }
            let (w, h) = crate::dxgi::display_size();
            crate::compose::ui_band(w, h)
        }))?;
        if self.depth != 0 {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let (w, h) = crate::dxgi::display_size();
        // the composite is the title's pair of programs, or a pipeline of its
        // shape drawing into an output-sized target (`interface_composite`):
        // with VICTORY_PIPELINE_PIECES=1 the stage containers are ours, so the
        // pair has other hashes there (the 2026-11-27 runs with it bound a
        // pair that matched nothing, and the band never fired)
        let stock = self.interface_composite(&pipeline)?;
        // each pipeline taken is named once, with where it draws, so that a
        // run says which draws this took for the interface
        self.name_taken(&pipeline, stock, w, h);
        // the composite is ours; if its viewport is not the whole output the
        // interface stays stretched, and the log says why once
        let placed = match (self.viewports.as_slice(), self.scissors.first()) {
            ([viewport], Some(title))
                if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height)
                    == (0.0, 0.0, w as f32, h as f32) =>
            {
                Some(title)
            }
            _ => None,
        };
        let Some(title) = placed else {
            static WHY: std::sync::Once = std::sync::Once::new();
            WHY.call_once(|| {
                let first = self.viewports.first();
                tracing::warn!(
                    viewports = self.viewports.len(),
                    scissors = self.scissors.len(),
                    x = first.map(|v| v.TopLeftX),
                    y = first.map(|v| v.TopLeftY),
                    width = first.map(|v| v.Width),
                    height = first.map(|v| v.Height),
                    output = ?(w, h),
                    id = "E-GPU-DRAW-INTERFACE-COMPOSITE-PLACED-MIDDLE",
                    "the interface composite is not placed in the middle: its viewport is not the whole output, or the title set no scissor"
                )
            });
            return None;
        };
        // the title's own rect, cut to the band; an empty result draws nothing,
        // as the title's scissor would have had it
        let scissor = RECT {
            left: title.left.max(left as i32),
            top: title.top.max(0),
            right: title.right.min((left + band) as i32),
            bottom: title.bottom.min(h as i32),
        };
        // a title rect wholly outside the band would come out inverted, which
        // d3d12 leaves undefined; collapse it to empty instead
        let scissor = RECT { right: scissor.right.max(scissor.left), bottom: scissor.bottom.max(scissor.top), ..scissor };
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            tracing::info!(
                left,
                band,
                output = ?(w, h),
                title_scissor = ?[title.left, title.top, title.right, title.bottom],
                "the interface composite is drawn in the middle of the wide picture"
            )
        });
        Some((left, band, scissor))
    }

    /// Says once per pipeline (eight at most) that `interface_band` took it
    /// for the interface composite, by the title's hashes or the program they hold
    /// (`stock`, which includes pipelines from pieces) or by its
    /// shape: its shaders and state, the size and format of the target it
    /// draws into and the viewports and scissors in force. The target tells
    /// the draw into the presented texture from a layer drawn inside the
    /// interface's own target; the next wide run reads which draw was placed
    /// in the middle from this line.
    fn name_taken(&self, pipeline: &HostPipeline, stock: bool, w: u32, h: u32) {
        static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
        let key = std::ptr::from_ref(pipeline) as usize;
        {
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            if seen.len() >= 8 || seen.contains(&key) {
                return;
            }
            seen.push(key);
        }
        let target = self
            .targets
            .first()
            .and_then(|t| crate::resource::host_resource(*t as This))
            .map(|texture| {
                // SAFETY: a live host resource, kept by the title's target.
                let d = unsafe { texture.GetDesc() };
                (d.Width, d.Height, d.Format.0)
            });
        let viewports: Vec<_> = self.viewports.iter().map(|v| (v.TopLeftX, v.TopLeftY, v.Width, v.Height)).collect();
        tracing::info!(
            pipeline = %pipeline.name,
            state = %pipeline.state,
            by_hash = stock,
            target = ?target,
            output = ?(w, h),
            viewports = ?viewports,
            scissors = self.scissors.len(),
            "a one-triangle draw is taken for the interface composite (VICTORY_UI_LETTERBOX): by the title's hashes, or by its shape (premultiplied over, one output-sized target); target is width, height, format"
        );
    }

    /// The viewport (and, in the middle band, the scissor) for the title's
    /// one-triangle frontend draw: the legacy-canvas viewport of
    /// `native_frontend_viewport`, narrowed into the band of `interface_band`
    /// when that applies. The triangle spans its whole viewport in clip space
    /// and carries its own uv, so shrinking the viewport to the band puts the
    /// whole 16:9 interface in the band, whichever canvas (the legacy
    /// 3840x2160 one or the output) the projection used; for the canvas
    /// viewport the factor band / output width keeps the mapping, scaled into
    /// the band. The scissor keeps the oversized triangle out of the bars,
    /// which keep the world.
    pub(super) fn frontend_place(&self) -> Option<(D3D12_VIEWPORT, Option<RECT>)> {
        let hacked = self.native_frontend_viewport();
        let Some((left, band, scissor)) = self.interface_band() else {
            return hacked.map(|v| (v, None));
        };
        let (w, _) = crate::dxgi::display_size();
        // interface_band saw exactly one viewport, so indexing is safe
        let (base, width) = match hacked {
            // the legacy projection clips everything past x = 3840, so on a
            // wider output the canvas viewport would show only the left part
            // of the interface; the plain viewport is used and the band
            // spans the triangle's whole clip range
            Some(_) if w > 3840 => {
                static WIDE: std::sync::Once = std::sync::Once::new();
                WIDE.call_once(|| tracing::info!(w, "the legacy 4K projection on a wider output: drawn without the canvas viewport"));
                (self.viewports[0], band as f32)
            }
            Some(canvas) => (canvas, canvas.Width * band as f32 / w as f32),
            None => (self.viewports[0], band as f32),
        };
        Some((D3D12_VIEWPORT { TopLeftX: left as f32, Width: width, ..base }, Some(scissor)))
    }
}

#[cfg(test)]
mod interface_tests {
    use super::*;

    #[cfg(feature = "diagnostics")]
    #[test]
    fn observed_plane_requires_matching_incarnation_not_pointer_alone() {
        assert!(plane_matches((12, 9, 0x800), 12, 9));
        assert!(!plane_matches((12, 9, 0x800), 12, 10));
        assert!(!plane_matches((12, 9, 0x800), 13, 9));
        assert!(!plane_matches((12, 0, 0x800), 12, 0));
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn ui_probe_budget_never_reopens_exhausted_or_inactive_scope() {
        assert_eq!(next_event((0, 0)), (None, (0, 0)));
        assert_eq!(next_event((4, 1)), (Some(4), (4, 0)));
        assert_eq!(next_event((4, 0)), (None, (4, 0)));
        assert_eq!(next_event((5, UI_PROBE_EVENTS)), (Some(5), (5, UI_PROBE_EVENTS - 1)));
    }

    #[test]
    fn only_an_output_sized_target_is_taken_by_shape() {
        assert!(output_sized(Some((5120, 1440, 28)), (5120, 1440)));
        assert!(!output_sized(Some((3840, 2160, 28)), (5120, 1440)));
        assert!(!output_sized(Some((5120, 1080, 28)), (5120, 1440)));
        assert!(!output_sized(None, (5120, 1440)));
    }
}
