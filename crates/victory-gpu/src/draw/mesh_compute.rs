//! A converted mesh draw (`VICTORY_MESH_COMPUTE`, `crate::host::mesh_compute`): after it is prepared like any mesh
//! draw, its work is dispatched on the compute list of the open run, with the arguments its bind set, and the draw
//! is told where the group outputs lie. The dispatch reads the draw's own argument record: no root argument is set
//! by the card.
//!
//! A run stays open while nothing that works, and no barrier, is recorded into the host list but draws whose programs
//! write no buffer (textures they may; `Rec::worked`: every use of the list but a state setting one;
//! [`State::mesh_run_holds`]). A barrier or sync of the title's counts as one even where the list records nothing
//! for it (`Rec::title_ordered`). Anything else ends it at the next converted draw, which cuts the list there, so its
//! compute list comes after that work and the barriers it waits for.
//!
//! Why such a draw may stay: a dispatch moved in front of it writes our own buffer alone, which the draw does not
//! read (a converted pipeline's draw left to its mesh program has the empty row, which no dispatch writes). It reads
//! argument records, constants, tables, vertex memory and textures. The first four are buffers, which the draw
//! does not write. It may write a texture, and which one is not known (a program takes a view by a number it reads
//! from memory, and so may the reader): after such a draw a converted program that takes any texture cuts first.
//!
//! Render targets and depth written earlier in the run and read by a number from memory have no transition of ours
//! to tell of them. The title's own barrier does: D3D12 orders no draw's writes before a later draw's reads of them
//! as a texture without one, and that barrier ends the run
//! ([findings](../../../../docs/findings-run-ends-2026-12-24.md)).
//!
//! Thread: the one that records the host list.

use std::time::Instant;


use super::*;
use crate::host::mesh_compute::{self as mesh, Bound};

/// What a converted draw's work is dispatched with.
pub(super) enum Groups<'a> {
    Direct(u32),
    /// The record the mesh draw runs, and the dispatch signature of its stride.
    Indirect { signature: &'a ID3D12CommandSignature, records: &'a ID3D12Resource, at: u64 },
    /// No dispatch: the mesh program does the work.
    Body,
}

/// What the draw state keeps for this with the option on.
#[derive(Default)]
pub(crate) struct Notes {
    /// Whether the bind under way is a converted draw's, and what it set, by root parameter.
    on: bool,
    arguments: Vec<Option<Bound>>,
    /// The descriptor heaps the host list was given last.
    heaps: [Option<ID3D12DescriptorHeap>; 2],
    /// Whether nothing but state stood on the list when the draw's dispatch was decided ([`State::mesh_drawn`]).
    clean: bool,
    /// Whether a draw that stores into textures stands in the open run.
    stored: bool,
    /// The render target and depth views the host list was given last, to give a new list the same ones.
    targets: Option<Targets>,
}

type Targets = (
    Vec<(Option<ID3D12Resource>, Option<D3D12_RENDER_TARGET_VIEW_DESC>)>,
    Option<(ID3D12Resource, Option<D3D12_DEPTH_STENCIL_VIEW_DESC>)>,
);

impl State {
    fn notes(&mut self) -> &mut Notes {
        self.mesh.get_or_insert_with(Default::default)
    }

    /// The bind that follows is a converted draw's: what it sets is kept.
    pub(super) fn mesh_note_start(&mut self) {
        let notes = self.notes();
        notes.on = true;
        notes.arguments.clear();
    }

    /// A root argument of the graphics side being set (or found set).
    pub(super) fn mesh_note(&mut self, param: u32, argument: impl FnOnce() -> Bound) {
        if let Some(notes) = self.mesh.as_mut()
            && notes.on
        {
            if notes.arguments.len() <= param as usize {
                notes.arguments.resize(param as usize + 1, None);
            }
            notes.arguments[param as usize] = Some(argument());
        }
    }

    pub(super) fn mesh_note_heaps(&mut self, view: Option<&ID3D12DescriptorHeap>, sampler: Option<&ID3D12DescriptorHeap>) {
        if mesh::on() {
            self.notes().heaps = [view.cloned(), sampler.cloned()];
        }
    }

    pub(super) fn mesh_note_targets(
        &mut self,
        views: &[(Option<&ID3D12Resource>, Option<D3D12_RENDER_TARGET_VIEW_DESC>)],
        depth: Option<(&ID3D12Resource, Option<D3D12_DEPTH_STENCIL_VIEW_DESC>)>,
    ) {
        if mesh::on() {
            self.notes().targets = Some((
                views.iter().map(|&(r, d)| (r.cloned(), d)).collect(),
                depth.map(|(r, d)| (r.clone(), d)),
            ));
        }
    }

    /// What the title set so far on the list after a cut ([`State::replay`]), its render targets the very views
    /// the list before had.
    fn mesh_continue(&mut self, list: &HostList) {
        let (set, host_targets) = (self.targets_set, self.host_targets.take());
        self.targets_set = false;
        self.replay(list);
        self.targets_set = set;
        let targets = self.mesh.as_ref().and_then(|n| n.targets.as_ref());
        if let Some(host) = crate::host::host()
            && let Some((views, depth)) = targets
        {
            let rtvs: Vec<_> = views.iter().map(|(r, d)| host.rtv(r.as_ref(), d.as_ref())).collect();
            let dsv = depth.as_ref().map(|(r, d)| host.dsv(r, d.as_ref()));
            // SAFETY: an open list; the views were just made.
            unsafe {
                list.list.OMSetRenderTargets(
                    rtvs.len() as u32,
                    (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                    false,
                    dsv.as_ref().map(std::ptr::from_ref),
                )
            };
            self.host_targets = host_targets;
        }
    }

    /// Dispatches the work of the converted draw of `p` just prepared (with [`State::mesh_note_start`] before), and
    /// binds what the draw reads. False if the draw cannot run: it must not be recorded then. The caller records
    /// the draw and then says so ([`State::mesh_drawn`]).
    pub(super) fn mesh_compute(&mut self, list: &HostList, p: &HostPipeline, groups: Groups) -> bool {
        let Some(mc) = p.mesh_compute.as_deref() else {
            return true;
        };
        let started = Instant::now();
        let ran = self.mesh_compute_in(list, p, mc, groups);
        if let Some(notes) = self.mesh.as_mut() {
            notes.on = false;
        }
        mesh::took(started.elapsed().as_nanos() as u64);
        ran
    }

    /// The converted draw of `p` is recorded: it is the run's own, unless work or a barrier of its preparation came in
    /// behind the dispatches, or its programs write a buffer: the next converted draw then cuts after it.
    pub(super) fn mesh_drawn(&mut self, list: &HostList, p: &HostPipeline) {
        if !p.writes_buffers
            && let Some(notes) = self.mesh.as_mut()
            && notes.clean
        {
            notes.stored |= p.stores_textures;
            list.list.settle();
        }
    }

    /// Right before a draw that is not converted is recorded: whether it stays in the open run. `p` is the pipeline
    /// bound, none of its programs writes a buffer, and nothing but state was recorded since the run's own
    /// draws (nor is a barrier held, which the draw would record). One that stores into textures is noted: a
    /// converted program that takes one cuts behind it. After the draw, [`State::mesh_run_held`].
    pub(super) fn mesh_run_holds(&mut self, list: &HostList, p: Option<&HostPipeline>) -> bool {
        let Some(p) = p else { return false };
        let holds = mesh::on()
            && list.list.compute_list().is_some()
            && !list.list.worked()
            && !list.list.holds_barriers()
            && !p.writes_buffers
            && p.mesh_compute.is_none()
            && p.pso.as_raw() as usize == self.host_pipeline;
        if holds && p.stores_textures {
            self.notes().stored = true;
        }
        holds
    }

    /// The draw asked about is the last thing recorded. What is recorded after it ends the run as before.
    pub(super) fn mesh_run_held(&self, list: &HostList, holds: bool) {
        if holds {
            list.list.settle();
            mesh::stayed();
        }
    }

    fn mesh_compute_in(&mut self, list: &HostList, p: &HostPipeline, mc: &crate::pipeline::host::MeshCompute, groups: Groups) -> bool {
        let (Some(buffer), Some(host)) = (mesh::buffer(), crate::host::host()) else {
            return false;
        };
        if list.engine != crate::host::two_queues::Engine::Direct {
            return false;
        }
        let behind_a_store = mc.takes_textures && self.mesh.as_ref().is_some_and(|n| n.stored);
        if list.list.compute_list().is_none() || list.list.worked() || behind_a_store {
            list.flush_indirect();
            let Some(compute) = list.list.cut(&host.device) else {
                return false;
            };
            list.batches_run_start();
            buffer.open(&mut list.mesh(), compute);
            self.mesh_continue(list);
            // (What the new list was given so far is state, the views of depth bounds included.)
            list.list.settle();
            self.notes().stored = false;
            self.mesh_note_start();
            if !self.prepare_with(list, p, false) {
                return false;
            }
        }
        let Some(compute) = list.list.compute_list() else {
            return false;
        };
        // Work or a barrier recorded by this draw's own preparation in the new list, or held for the draw, would be
        // behind the dispatch: the mesh program does the work then.
        let clean = !list.list.worked() && !list.list.holds_barriers();
        if let Some(notes) = self.mesh.as_mut() {
            notes.clean = clean;
        }
        let dispatch = clean && !matches!(groups, Groups::Body);
        let mut runs = list.mesh();
        let (places, own) = buffer.places(&mut runs, dispatch);
        if own && let Some(notes) = self.mesh.as_ref() {
            // (The title may release the pipeline before it submits the list.)
            list.bind_pipeline(&p.name, &mc.pso, &mc.root);
            let arguments = mc
                .arguments
                .iter()
                .filter_map(|&(from, to)| Some((to, notes.arguments.get(from as usize)?.as_ref()?)));
            // SAFETY: the run's open compute list; the draw's heaps, our root signature and pipeline, which the
            // list keeps with the draw's; the arguments the draw's own bind set, for the same parameters.
            unsafe {
                runs.bind(compute, &notes.heaps, &mc.root, &mc.pso, (mc.out.1, places.out), arguments);
                compute.SetComputeRootUnorderedAccessView(mc.row.1, places.row);
                match groups {
                    Groups::Direct(x) => compute.Dispatch(x.min(65_535), 1, 1),
                    Groups::Indirect { signature, records, at } => compute.ExecuteIndirect(signature, 1, records, at, None, 0),
                    Groups::Body => {}
                }
            }
        }
        // SAFETY: an open list with the draw's root signature; addresses in our buffer.
        unsafe {
            list.list.SetGraphicsRootUnorderedAccessView(mc.out.0, places.out);
            list.list.SetGraphicsRootUnorderedAccessView(mc.row.0, places.row);
        }
        true
    }
}
