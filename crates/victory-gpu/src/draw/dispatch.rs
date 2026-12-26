//! Compute dispatches, mesh dispatches and the census of what a dropped one would have read:
//! `State::dispatch`, `march`, `ambient`, `dispatch_mesh`, `walls_census`, and the thread-group maths.
//! Runs on the list threads (`victory-list-*`).
//! Must not wait for the card; counters here are read by the periodic stats line.
//! Neighbours: `bind.rs`, `indirect.rs` (indirect dispatches), `crate::ambient`.

use super::*;

pub(super) static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
pub(super) fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far.
pub(super) static DISPATCHED: crate::sharded::Counter = crate::sharded::Counter::new();

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

/// Whether this is the first dropped dispatch of `pipeline`. The set is capped
/// so a title that makes endless pipelines cannot grow it without bound; past
/// the cap every pipeline counts as seen.
pub(super) fn first_unbuilt_dispatch(pipeline: usize) -> bool {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    const CAP: usize = 256;
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.contains(&pipeline) || seen.len() >= CAP {
        return false;
    }
    seen.push(pipeline);
    true
}

/// `DispatchX`: the counts are threads (the console's dispatch initiator bit
/// "use thread dimensions"; DexNom/VIctory bc3cd4b0). Taken for groups, a
/// rehydration stage of the structure builder ran up to 64 times its threads
/// and stored over the structures after its own (runs light-1 to light-9).
const THREAD_DIMENSIONS: u32 = 0x20;

/// `VICTORY_THREAD_DIMENSIONS=0`: such counts are taken for groups, as before.
fn thread_dimensions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THREAD_DIMENSIONS").is_none_or(|v| v != "0"))
}

/// The groups of `size` threads that hold `threads`.
fn dispatch_groups(threads: [u32; 3], size: [u32; 3]) -> [u32; 3] {
    std::array::from_fn(|i| threads[i].div_ceil(size[i]))
}

/// Where a compute pipeline's user data has a word the host computes: the
/// root parameter and the dword in it.
fn compute_word(p: &HostPipeline, kind: u32) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let word = stage.translated().host.user_data.iter().find(|u| u.root == RootType::Other(kind))?;
    Some((param, word.index))
}

/// The first words of a dropped dispatch's roots line.
#[cfg(any(test, feature = "diagnostics"))]
fn dropped_root_heading(groups: Option<[u32; 3]>) -> String {
    groups.map_or_else(
        || "  its roots (indirect):".to_owned(),
        |[x, y, z]| format!("  its roots ({x}x{y}x{z}):"),
    )
}

impl State {
    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written (the
    /// ray-tracing structure builder passes its buffers this way).
    ///
    /// An indirect dispatch has no group counts to list (`groups` is `None`):
    /// the heading says so and does not invent a grid.
    #[cfg(feature = "diagnostics")]
    pub(super) fn list_dropped_roots(&self, list: &HostList, groups: Option<[u32; 3]>) {
        crate::capture::op(list as *const _ as usize, || {
            use std::fmt::Write;
            let mut text = dropped_root_heading(groups);
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Runs a dispatch on the host.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, flags: u32) {
        // It may write the arguments a window holds clamped.
        self.window = None;
        let (capture_only, capture_exact) = decal_capture::target(self.pipeline as This);
        if capture_only && !capture_exact {
            decal_capture::suppressed("no exact admitted external container");
            return;
        }
        let exact_producer = !capture_only && decal_capture::producer_requested(self.pipeline as This, false);
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            decal_capture::producer_outcome(exact_producer, "direct producer skipped before binding");
            dropped_for(DropReason::DiagnosticsSkip);
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        // (A builder dispatch's recording is timed in three parts for the
        // by-address memory's line: the all-or-none check, the binding with
        // its memory made ready, and the dispatch with what it writes.)
        let timed = crate::pipeline::is_builder(self.pipeline as This).then(std::time::Instant::now);
        // The ray-tracing structure builder's stages run all or none.
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            decal_capture::producer_outcome(exact_producer, "direct producer builder gate refused");
            dropped_for(DropReason::BuilderDisabled);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_why("a stage of the ray-tracing structure builder, which is off".to_owned());
                self.list_dropped_roots(list, Some([x, y, z]));
            }
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            if capture_only {
                decal_capture::suppressed("selected host pipeline unavailable");
                return;
            }
            if exact_producer {
                decal_capture::producer_outcome(true, if crate::pipeline::is_lost(self.pipeline as This) {
                    "direct producer host pipeline refused or never queued"
                } else { "direct producer host pipeline not ready" });
            }
            // One line per pipeline: a process-wide once named only the first
            // pipeline whose host pipeline was not ready at its first bind, which
            // read as a permanent drop of that one program.
            // A pipeline left out on purpose (`VICTORY_LEAVE_OUT` and the
            // like) is not a fault: `pipeline::make::ready` counted the
            // dispatch in the frame line's left-out figure.
            // One still being made runs once it is made.
            if crate::pipeline::is_lost(self.pipeline as This) && first_unbuilt_dispatch(self.pipeline) {
                tracing::warn!(
                    pipeline = format_args!("{:#x}", self.pipeline),
                    id = "E-DRAW-DISPATCH-NO-PIPELINE",
                    "a dispatch without a host pipeline dropped"
                );
            }
            dropped_for(DropReason::PipelineMissing);
            if drop_reasons_on() {
                crate::pipeline::note_dispatch_missing(self.pipeline as This, [x, y, z]);
            }
            self.note_unbuilt("dispatch", [x, y, z]);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots(list, Some([x, y, z]));
            }
            return;
        };
        if !p.compute {
            once!(id = "E-GPU-DRAW-DISPATCH-GRAPHICS-PIPELINE", "a dispatch with a graphics pipeline");
            decal_capture::producer_outcome(exact_producer, "direct producer host pipeline not compute");
            return;
        }
        let p = p.as_ref();
        let capture = if capture_only {
            // The private replay has exactly one full group and no partial
            // thread-count root argument. Suppress unsupported dispatches
            // before binding or acquiring a capture slot.
            if let Err(why) = decal_capture::dispatch_shape([x, y, z], flags & THREAD_DIMENSIONS != 0 && thread_dimensions()) {
                decal_capture::suppressed(why);
                return;
            }
            let Some(active) = decal_capture::begin(capture_exact, list, p) else {
                decal_capture::suppressed("capture admission refused or exhausted");
                return;
            };
            Some(active)
        } else { None };
        let size = (flags & THREAD_DIMENSIONS != 0 && thread_dimensions())
            .then(|| p.stages.first().and_then(|s| s.translated().threads))
            .flatten();
        let threads = [x, y, z];
        let groups = size.map_or(threads, |size| dispatch_groups(threads, size));
        let producer_command = decal_capture::ProducerCommand::Direct {
            requested: threads, groups, counted: size.is_some(),
        };
        let producer = if !capture_only {
            decal_capture::begin_producer(list, p, exact_producer, producer_command)
        } else { None };
        let timed = timed.map(|began| crate::memory::builder_time(0, began));
        self.march(list, p);
        let observe = if !capture_only { decal_capture::observe() } else { None };
        if !self.bind(list, p, true) {
            if capture_only { decal_capture::suppressed("normal bind failed"); }
            decal_capture::producer_outcome(exact_producer, "direct producer normal binding failed");
            dropped_for(DropReason::DispatchBind);
            // A stage of the structure builder that cannot be bound is a
            // dropped stage: the others stop too.
            if crate::pipeline::is_builder(self.pipeline as This) {
                crate::pipeline::builder_rests("one of its dispatches could not be bound");
            }
            return;
        }
        let timed = timed.map(|began| crate::memory::builder_time(1, began));
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("{}dispatch {x}x{y}x{z}", if capture_only { "capture-only suppressed " } else { "" }), true));
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_builder(self.pipeline as This) {
            crate::capture::op(list as *const _ as usize, || format!("builder {}", p.name));
            self.list_dropped_roots(list, Some([x, y, z]));
        }
        // Counted in threads: whole groups of them, and the program is told
        // how many of the last one run, where it asks (its `bind` set that to
        // all of them).
        let [x, y, z] = groups;
        if size.is_some() {
            if !crate::pipeline::is_builder(self.pipeline as This) {
                once!(pipeline = p.name.as_ref(), id = "E-GPU-DRAW-DISPATCH-COUNTED-THREADS-STRUCTURE", "a dispatch counted in threads that is not the structure builder's");
            }
            if let Some((param, word)) = compute_word(p, victory_shader::emit::USER_DISPATCH_THREADS_X) {
                // (a word of the parameter is set: what was kept of it is not what it has)
                if let Some(d) = self.dedupe.as_mut() {
                    d.roots[1].forget_consts(param);
                }
                // SAFETY: an open list; the root signature has the word.
                unsafe { list.list.SetComputeRoot32BitConstant(param, threads[0], word) };
                list.workload_op(crate::host::workload_receipt::ROOT_CONSTANTS, None, &[1, param as u64, 1, word as u64], Some(1));
            }
        }
        if let Some(active) = capture {
            let recorded = active.capture(list, [x, y, z], self);
            if recorded {
                // The diagnostic changed only compute root/PSO, not heaps.
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
                self.forget_roots(Some(1));
            }
            decal_capture::suppressed(if recorded { "ordered diagnostic gather recorded" } else { "capture refused" });
            return;
        }
        if !null_gpu(false) {
            let recovered = (p.recovered_proof != 0 && x != 0 && y != 0 && z != 0)
                .then(|| list.begin_recovered(p, self.host_pipeline)).flatten();
            // SAFETY: open command list with compute pipeline and root state bound.
            unsafe { list.list.Dispatch(x, y, z) };
            if let Some(sample) = recovered {
                list.recovered_recorded(p, sample, "dispatch", [x.into(), y.into(), z.into(), 0, 0, 0]);
            }
            if crate::host::workload_receipt::enabled() {
                use crate::host::workload_receipt as w;
                list.workload_op(w::DISPATCH, w::owner(Some(p), self.host_pipeline),
                    &[x as u64, y as u64, z as u64, threads[0] as u64, threads[1] as u64, threads[2] as u64, u64::from(size.is_some())],
                    u64::from(x).checked_mul(y as u64).and_then(|n| n.checked_mul(z as u64)));
            }
            decal_capture::producer_recorded(exact_producer, producer_command);
            if let Some(observe) = observe { observe.recorded(p, false); }
        } else {
            decal_capture::producer_outcome(exact_producer, "direct producer null GPU (command not recorded)");
        }
        #[cfg(feature = "diagnostics")]
        crate::indirect::trace::direct(list, p, "dispatch", threads, [x, y, z]);
        if let Some(active) = producer && active.capture_producer(list, producer_command, self) {
            // Only the post-dispatch diagnostic changed compute roots.
            self.host_pipeline = 0;
            self.forget_roots(Some(1));
        }
        self.buffers_written();
        if let Some(began) = timed {
            crate::memory::builder_time(2, began);
        }
        DISPATCHED.fetch_add(1, Ordering::Relaxed);
        if let Some(role) = p.stages.first().and_then(|s| s.shader.role())
            && crate::ambient::on()
            && self.ambient(list, p, role)
        {
            self.host_pipeline = 0;
            self.forget_roots(Some(1));
        }
    }

    /// Before a dispatch of `p` that reads the in-scatter marched along rays
    /// (`crate::ambient::MARCH`), with `VICTORY_AMBIENT_MARCH` on: that image
    /// held to the light of the room. Every such dispatch, not once a frame:
    /// the clamp changes nothing the second time, and a frame may gather
    /// twice. The list then has our heap, root signature and pipeline, so
    /// the next `bind` sets the title's again. With the switch off this
    /// returns at its first test, before any title pointer is read.
    pub(super) fn march(&mut self, list: &HostList, p: &HostPipeline) {
        use crate::ambient::{MARCH, Role};
        if crate::ambient::march() == 0.0 || !crate::ambient::on() {
            return;
        }
        let Some(s) = p.stages.first().filter(|s| s.shader.role() == Some(Role::March)) else {
            return;
        };
        let mut any = false;
        for (slot, offset) in MARCH {
            let reads = s.translated().used.iter().any(|u| {
                u.kind == ResourceType::Srv && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            });
            if !reads {
                continue;
            }
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                continue;
            };
            let Some(view) = crate::descriptor::view(table + u64::from(offset) * 4) else {
                continue;
            };
            let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
            if let View::Shader(r, _) = view
                && r != 0
            {
                any |= crate::ambient::clear_march(list, r as This);
            }
        }
        if any {
            self.host_pipeline = 0;
            self.host_heaps_set = false;
            self.forget_roots(Some(1));
        }
    }

    /// The stand-in for the indirect light after a dispatch of `p`
    /// (`crate::ambient`). Whether it recorded anything.
    pub(super) fn ambient(&self, list: &HostList, p: &HostPipeline, role: crate::ambient::Role) -> bool {
        use crate::ambient::{AIR, DEPTH, LIGHT, MISS_DEPTH, MISS_LIGHT, MissNote, PROBES, RADIANCE, Role, Views};
        // (Before its dispatch: `State::march`.)
        if role == Role::March {
            return false;
        }
        let Some(t) = p.stages.first().map(|s| s.translated()) else {
            return false;
        };
        // Which surfaces the miss program's rays are of (its first root
        // constant): water's reflections are left as they are (the depth
        // here is of what lies under it).
        let layer = match role {
            Role::Miss => t
                .used
                .iter()
                .find(|u| u.root == RootType::Constants)
                .and_then(|u| match self.roots_ref(true).get(usize::from(u.slot)) {
                    Some(Root::Constants(c)) => c.first().copied(),
                    _ => None,
                })
                .unwrap_or(u32::MAX),
            _ => 0,
        };
        // The alpha layer only with VICTORY_AMBIENT_SPECULAR_ALPHA=1 or 2: its
        // pixels are of transparent surfaces (glass, foam, wakes on water) and
        // the depth read is the opaque one behind them; outdoors on water that
        // is the bottom, the reflected direction is wrong and the estimate dark
        // (play session 2026-11-27: dark patches on the water around a boat).
        // With 2 no depth is read: the light the title wrote is only held to a
        // multiple of the room's mean (`Role::MissBound`).
        let alpha = crate::ambient::alpha_layer();
        let mut bound_only = false;
        if role == Role::Miss && !(layer == crate::ambient::MISS_OPAQUE || (alpha == 1 && layer == crate::ambient::MISS_ALPHA)) {
            if alpha == 2 && layer == crate::ambient::MISS_ALPHA {
                bound_only = true;
            } else {
                crate::ambient::note_miss(MissNote::Water);
                return false;
            }
        }
        let Some(heap) = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This).host()).flatten()
        else {
            return false;
        };
        let null_depth = heap.gpu_handle(victory_shader::emit::view_heap_limit());
        let entry = |kind: ResourceType, (slot, offset): (u8, u32)| {
            t.used.iter().find(|u| {
                u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            })?;
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return None;
            };
            // A view of a texture the title placed in its memory is a placed
            // record; its host texture is the one placed_texture names (run
            // final-3: the miss program's depth and most of its textures).
            let view = crate::descriptor::view(table + u64::from(offset) * 4)?;
            let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
            let resource = match (kind, view) {
                (ResourceType::Srv, View::Shader(r, _)) | (ResourceType::Uav, View::Unordered(r, ..)) => r,
                _ => return None,
            };
            let host = crate::resource::host_resource(resource as This)?;
            // SAFETY: a live resource.
            let desc = unsafe { host.GetDesc() };
            if native::on() {
                let &(_, _, index) = self.native.made.iter().find(|m| m.0 == slot && m.1 == offset / 8)?;
                return Some((desc, heap.gpu_handle(index)));
            }
            let start = match self.ambient_tables.iter().find(|m| m.0 == slot) {
                Some(m) => m.1,
                None => self.user_value(true, slot, RootType::Table, 0),
            };
            Some((desc, heap.gpu_handle((start + offset * 4) / 32)))
        };
        let at = match role {
            Role::Resolve => LIGHT,
            Role::Radiance => RADIANCE,
            Role::Air => AIR,
            Role::Probes => PROBES,
            Role::Miss => MISS_LIGHT,
            Role::March | Role::MissBound => return false,
        };
        // Variants of the miss program bind the rays' image and the depth at
        // other places of their tables than the one found first (run
        // final-1: 416 of 472 dispatches had "other tables"): where the
        // usual place has none, the first table entry of that kind that
        // fits (a 2D R11G11B10 image; a 2D 32-bit depth at least its size).
        // A depth-stencil texture's view of its stencil plane (formats
        // X32_TYPELESS_G8X24_UINT, X24_TYPELESS_G8_UINT, or a 2D view of plane
        // 1) is no depth: the estimate made of it puts every point far away
        // with its normal to the camera (flat floors). Seen in the capture
        // haze2: after a reflective caustics variant the
        // place (0,464) named #6481's stencil plane.
        // (The description's words are D3D12_SHADER_RESOURCE_VIEW_DESC's: its
        // union starts at word 4, so a 2D view's plane is word 6; word 5 is
        // its levels, which run final-3 mistook for the plane.)
        fn stencil_view(view: Option<View>) -> bool {
            let view = view.map(|v| crate::descriptor::host::placed_texture(&v).unwrap_or(v));
            match view {
                Some(View::Shader(_, Some(d))) => {
                    matches!(crate::resource::pc_format(d[0]), 22 | 47) || (d[1] == 4 && d[6] == 1)
                }
                _ => false,
            }
        }
        let stencil_at = |(slot, offset): (u8, u32)| {
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return false;
            };
            stencil_view(crate::descriptor::view(table + u64::from(offset) * 4))
        };
        let depth_like = |d: &D3D12_RESOURCE_DESC| {
            use windows::Win32::Graphics::Dxgi::Common::{
                DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                DXGI_FORMAT_R24G8_TYPELESS, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
            };
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && matches!(
                    d.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        | DXGI_FORMAT_R24G8_TYPELESS
                        | DXGI_FORMAT_D24_UNORM_S8_UINT
                )
        };
        let scan = |kind: ResourceType, fits: &dyn Fn(&D3D12_RESOURCE_DESC) -> bool| {
            t.used
                .iter()
                .filter(|u| u.kind == kind && u.root == RootType::Table)
                .filter(|u| kind != ResourceType::Srv || !stencil_at((u.slot, u.table_offset_dwords)))
                .filter_map(|u| entry(kind, (u.slot, u.table_offset_dwords)))
                .find(|(desc, _)| fits(desc))
        };
        let image = match role {
            Role::Miss => entry(ResourceType::Uav, at).or_else(|| {
                scan(ResourceType::Uav, &|d| {
                    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Format.0 == 26
                })
            }),
            _ => entry(ResourceType::Uav, at),
        };
        let usual_depth = |at: (u8, u32)| {
            if stencil_at(at) {
                static STENCIL: AtomicU64 = AtomicU64::new(0);
                if STENCIL.fetch_add(1, Ordering::Relaxed) == 0 {
                    tracing::info!(?role, ?at, "stand-in: the depth place names a stencil plane; another depth view of the tables is taken (counted once)");
                }
                None
            } else {
                entry(ResourceType::Srv, at)
            }
        };
        let depth = match role {
            // (The bound reads none.)
            Role::Miss if bound_only => None,
            Role::Resolve => usual_depth(DEPTH).or_else(|| {
                let size = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                scan(ResourceType::Srv, &|d| depth_like(d) && size == Some((d.Width, d.Height)))
            }),
            Role::Miss => usual_depth(MISS_DEPTH)
                .filter(|(d, _)| {
                    image.as_ref().is_some_and(|(i, _)| {
                        d.Width.abs_diff(i.Width * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(i.Height) * 2) <= 1
                    })
                })
                .or_else(|| {
                let half = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                // The picture's depth: twice the rays' image each way (run
                // final-4: a looser match took another depth texture, which the
                // size check then refused, "another image").
                scan(ResourceType::Srv, &|d| {
                    use windows::Win32::Graphics::Dxgi::Common::{
                        DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_TYPELESS,
                        DXGI_FORMAT_R32G8X24_TYPELESS,
                    };
                    depth_like(d)
                        && matches!(
                            d.Format,
                            DXGI_FORMAT_R32_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT
                                | DXGI_FORMAT_R32G8X24_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        )
                        && half.is_some_and(|(w, h)| {
                            d.Width.abs_diff(w * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(h) * 2) <= 1
                        })
                })
            }),
            // The shared root signature still requires an SRV at the depth
            // slot. These programs never read it; the image's UAV is not one.
            Role::Radiance | Role::Air | Role::Probes | Role::March | Role::MissBound => image.map(|(desc, _)| (desc, null_depth)),
        };
        // A miss variant with the rays' image but no depth of the picture (its
        // depth place holds a 1x1 dummy, the other views are half size) has
        // nothing to estimate from. The title's program has run and its sky
        // light stays as written, so nothing is stale: it is counted in the
        // reflections stats line and said once at info.
        let no_depth = role == Role::Miss && !bound_only && image.is_some() && depth.is_none();
        // No depth to estimate from, or the alpha layer with ALPHA=2: the
        // light is held to a multiple of the room's mean instead (with
        // VICTORY_AMBIENT_SPECULAR_NODEPTH=1 for the first kind).
        if role == Role::Miss && (bound_only || (no_depth && crate::ambient::bounds_without_depth())) {
            let Some((of, image)) = image.filter(|(of, _)| of.Format.0 == 26 && of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D)
            else {
                once!(?role, id = "E-DRAW-NO-INDIRECT-STANDIN", "no stand-in for the indirect light: no image to hold the reflected light to the room's mean");
                crate::ambient::note_miss(MissNote::NotReady);
                return false;
            };
            let ran = crate::ambient::after(list, Role::MissBound, &Views {
                image,
                depth: null_depth,
                size: [of.Width as u32, of.Height],
                slices: 1,
                depth_size: [of.Width as u32, of.Height],
            });
            if ran {
                crate::ambient::note_miss(MissNote::Bound(layer));
            }
            return ran;
        }
        let (Some((of, image)), Some((seen, depth))) = (image, depth) else {
            if no_depth {
                static NO_DEPTH: std::sync::Once = std::sync::Once::new();
                NO_DEPTH.call_once(|| tracing::info!("reflections stand-in: a miss variant with no depth of the picture in its tables is left as the title wrote it"));
                crate::ambient::note_miss(MissNote::NoDepth);
            } else {
                once!(?role, id = "E-DRAW-NO-INDIRECT-STANDIN", "no stand-in for the indirect light: other tables");
            }
            if role == Role::Miss && !no_depth {
                crate::ambient::note_miss(MissNote::NotReady);
                // Once per program: what its tables hold, so one run names
                // the place of the rays' image and of the depth.
                static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                if seen.len() < 16 && !seen.iter().any(|name| name.as_str() == p.name.as_ref()) {
                    seen.push(p.name.to_string());
                    let held: Vec<String> = t
                        .used
                        .iter()
                        .filter(|u| u.root == RootType::Table && matches!(u.kind, ResourceType::Uav | ResourceType::Srv))
                        .map(|u| {
                            let at = (u.slot, u.table_offset_dwords);
                            match entry(u.kind, at) {
                                Some((d, _)) => format!(
                                    "{:?}{:?} {}x{} f{} dim{}{}",
                                    u.kind,
                                    at,
                                    d.Width,
                                    d.Height,
                                    d.Format.0,
                                    d.Dimension.0,
                                    if stencil_at(at) { " stencil" } else { "" }
                                ),
                                None => format!("{:?}{:?} -", u.kind, at),
                            }
                        })
                        .collect();
                    tracing::info!(program = %p.name, tables = %held.join("; "), "reflections stand-in: a miss program whose rays' image or depth was not found");
                }
            }
            return false;
        };
        // (R32_UINT holding R9G9B9E5; R11G11B10_FLOAT; the probes' volume also
        // R16G16B16A16, typeless or float, not known which it is.)
        let format_ok = match role {
            Role::Resolve => of.Format.0 == 42,
            Role::Probes => matches!(of.Format.0, 26 | 9 | 10),
            _ => of.Format.0 == 26,
        };
        let volume = of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        // The miss program's image is of half the picture's size, its depth
        // (32-bit) of the whole.
        let sizes = match role {
            Role::Miss => {
                use windows::Win32::Graphics::Dxgi::Common::{
                    DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_FLOAT,
                    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
                };
                matches!(
                    seen.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_R32_FLOAT
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                ) && seen.Width >= of.Width
                    && seen.Height >= of.Height
                    && seen.Width <= of.Width * 4
            }
            _ => (seen.Width, seen.Height) == (of.Width, of.Height),
        };
        if !format_ok || !sizes || volume != matches!(role, Role::Air | Role::Probes) {
            once!(?role, format = of.Format.0, id = "E-DRAW-NO-INDIRECT-STANDIN", "no stand-in for the indirect light: another image");
            if role == Role::Miss {
                crate::ambient::note_miss(MissNote::NotReady);
            }
            return false;
        }
        let ran = crate::ambient::after(list, role, &Views {
            image,
            depth,
            size: [of.Width as u32, of.Height],
            slices: u32::from(of.DepthOrArraySize),
            depth_size: [seen.Width as u32, seen.Height],
        });
        if ran && role == Role::Miss {
            crate::ambient::note_miss(MissNote::Ran(layer));
        }
        ran
    }

    /// A mesh draw under `VICTORY_MESH_TEST=scissor` rasterises one pixel:
    /// the scissors before it (`on`), the title's after it.
    pub(super) fn mesh_scissor(&self, list: &HostList, on: bool) {
        if mesh_test() != 2 {
            return;
        }
        if on {
            let one = RECT { left: 0, top: 0, right: 1, bottom: 1 };
            crate::draw::scissors(list, &vec![one; self.scissors.len().max(1)]);
        } else if !self.scissors.is_empty() {
            crate::draw::scissors(list, &self.scissors);
        }
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        self.window = None;
        self.proved_written();
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        let kept = mesh_test() != 1 && mesh_kept(self.pipeline);
        // `VICTORY_MESH_COMPUTE`: what the draw's bind sets is kept, for the dispatch in front of it.
        if kept && crate::host::mesh_compute::on() {
            self.mesh_note_start();
        }
        let owner = if kept { self.prepare_owner(list, false, true) } else { None };
        let prepared = owner
            .as_deref()
            .is_some_and(|p| self.mesh_compute(list, p, super::mesh_compute::Groups::Direct(x)));
        // (Asked before the list's mesh interface is taken, which counts as work of the list.)
        let holds = prepared && self.mesh_run_holds(list, owner.as_deref());
        let ran = prepared && match list.list.mesh_list() {
                Some(l6) => {
                    #[cfg(feature = "diagnostics")]
                    list.note_op(|| self.op_text(format!("mesh {x}"), false));
                    self.mesh_scissor(list, true);
                    #[cfg(feature = "diagnostics")]
                    if let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) {
                        list.ran_indirect(p.pso.as_raw() as usize, &p.name, crate::host::indirects::DIRECT, x, &self.user);
                    }
                    // (The host takes 65,535 groups in a dimension: more is
                    // undefined there.)
                    if x > 65_535 {
                        once!(x, id = "E-GPU-DRAW-MESH-DISPATCH-MORE-GROUPS", "a mesh dispatch of more groups than the host takes: cut");
                    }
                    #[cfg(feature = "diagnostics")]
                    let stats = crate::pipeline::host_pipeline(self.pipeline as This).and_then(|p|
                        crate::indirect::stats::begin(list, &p, crate::indirect::stats::Operation::Direct(x.min(65_535))));
                    if !null_gpu(true) {
                        // SAFETY: open command list with mesh pipeline and root state bound.
                        unsafe { l6.DispatchMesh(x.min(65_535), 1, 1) };
                        self.mesh_run_held(list, holds);
                        #[cfg(feature = "diagnostics")]
                        if let Some(p) = owner.as_deref() {
                            self.ui_writer_recorded(list, p, "mesh", &[x.min(65_535), 1, 1]);
                        }
                        if crate::host::workload_receipt::enabled() {
                            use crate::host::workload_receipt as w;
                            list.workload_op(w::MESH, w::owner(owner.as_deref(), self.host_pipeline),
                                &[x.min(65_535) as u64, 1, 1, x as u64], Some(x.min(65_535) as u64));
                        }
                    }
                    #[cfg(feature = "diagnostics")]
                    list.end_mesh_stats(stats);
                    #[cfg(feature = "diagnostics")]
                    if let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) {
                        crate::indirect::trace::direct(list, &p, "mesh", [x, 1, 1], [x.min(65_535), 1, 1]);
                    }
                    self.drew(crate::pipeline::host_pipeline(self.pipeline as This).as_deref());
                    self.mesh_scissor(list, false);
                    if let Some(p) = owner.as_deref().filter(|p| p.mesh_compute.is_some()) {
                        self.mesh_drawn(list, p);
                    }
                    DRAWN.fetch_add(1, Ordering::Relaxed);
                    true
                }
                None => false,
            };
        if !ran {
            dropped_for(DropReason::Mesh);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// The walls trace (`crate::host::walls_trace`): one log line per
    /// frame with the draws of its main pass (four or more colour targets)
    /// by scissor rectangle, and how often each of the title's culling
    /// programs was dispatched. The title clips what it draws
    /// through a window or door to that opening's rectangle while it holds
    /// the camera to be in a room (run 182, frame 1529: 1,386 draws under
    /// `531 0 1789 1337`); in a launch without the room's walls the same
    /// shot has no such rectangle (run 187, frame 1414). The line shows
    /// the frame in which that changes.
    pub(super) fn walls_census(&self, p: &HostPipeline, compute: bool) {
        // the names, in the order of the hashes of `draw.cull` of the title's facts
        // (without them, or with another count, nothing is counted)
        const CULL: [&str; 9] =
            ["tree", "tree_imposter", "grass", "prop", "prop_nocull", "simple", "slod", "meshlet_args", "depth_pyramid_cpu_occlusion"];
        static HASHES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
        let hashes = HASHES.get_or_init(|| victory_core::title::list("draw.cull"));
        type Census = (u64, std::collections::BTreeMap<[i32; 4], u32>, [u32; 9]);
        static CENSUS: std::sync::Mutex<Census> =
            std::sync::Mutex::new((u64::MAX, std::collections::BTreeMap::new(), [0; 9]));
        let frame = crate::frame::current();
        let mut census = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
        if census.0 != frame {
            let draws: u32 = census.1.values().sum();
            if draws > 0 {
                let mut rects: Vec<([i32; 4], u32)> = census.1.iter().map(|(r, n)| (*r, *n)).collect();
                rects.sort_unstable_by_key(|a| std::cmp::Reverse(a.1));
                let scissors: Vec<String> = rects
                    .iter()
                    .take(5)
                    .map(|(r, n)| format!("{} {} {} {} x{n}", r[0], r[1], r[2], r[3]))
                    .collect();
                let counts = census.2;
                let culling: Vec<String> = CULL
                    .iter()
                    .zip(counts)
                    .filter(|(_, n)| *n > 0)
                    .map(|(c, n)| format!("{c}={n}"))
                    .collect();
                tracing::info!(
                    frame = census.0,
                    main_pass_draws = draws,
                    rectangles = rects.len(),
                    scissors = ?scissors,
                    culling = ?culling,
                    "walls trace: the frame's main pass by scissor rectangle, and its culling dispatches"
                );
            }
            census.0 = frame;
            census.1.clear();
            census.2 = [0; 9];
        }
        if compute {
            for (i, h) in hashes.iter().take(CULL.len()).enumerate() {
                if p.stages.iter().any(|s| s.shader.is(h)) {
                    census.2[i] += 1;
                }
            }
        } else if self.targets.iter().filter(|&&t| t != 0).count() >= 4 {
            let r = self.scissors.first().map_or([0; 4], |r| [r.left, r.top, r.right, r.bottom]);
            *census.1.entry(r).or_insert(0) += 1;
        }
    }
}

#[cfg(test)]
mod dropped_root_tests {
    use super::dropped_root_heading;

    #[test]
    fn indirect_root_heading_does_not_invent_a_grid() {
        assert_eq!(dropped_root_heading(None), "  its roots (indirect):");
        assert_eq!(dropped_root_heading(Some([2, 0, 1])), "  its roots (2x0x1):");
    }
}

#[cfg(test)]
mod thread_tests {
    use super::*;

    #[test]
    fn threads_are_counted_in_the_programs_groups() {
        assert_eq!(dispatch_groups([8847, 1, 1], [64, 1, 1]), [139, 1, 1]);
        assert_eq!(dispatch_groups([74, 1, 1], [64, 1, 1]), [2, 1, 1]);
        assert_eq!(dispatch_groups([32, 1, 1], [32, 1, 1]), [1, 1, 1]);
        assert_eq!(dispatch_groups([0, 12, 9], [64, 4, 4]), [0, 3, 3]);
    }
}
