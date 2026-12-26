//! Recording the jobs on the host list: `record_jobs` (positions, instances, triangles, builds,
//! updates, copies), scratch memory, compaction sizes and the barriers between passes.
//! Runs on the list threads (`victory-list-*`) and the submit thread for the post builds.
//! Must not wait for the card; sizes come back through the post-build receipts.
//! Neighbours: `passes.rs` (the programs it runs), `structures.rs`, `pool.rs`, `calls.rs`.

use super::*;

/// Puts the jobs' transforms ([`Job::transforms`]) in `l`'s upload memory, 48 bytes each (on
/// 16 bytes, as D3D12 asks), and points their geometries' `Transform3x4` there. Without
/// upload memory the jobs that have transforms are taken out (counted: no buffer) and their
/// structures lose any host structure. In diagnostics builds the title's bytes are read again when the list is submitted, where the mirror read
/// them before, and compared ([`transforms_checked`]).
fn place_transforms(l: &HostList, jobs: &mut Vec<Job>) {
    let n: usize = jobs.iter().map(|j| j.transforms.len()).sum();
    if n == 0 {
        return;
    }
    let Some((gpu, data)) = l.scratch(48 * n as u64) else {
        C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
        jobs.retain(|j| {
            if j.transforms.is_empty() {
                return true;
            }
            lost(j.dest, "no upload memory for its transforms");
            if let Some(ticket) = &j.ticket { ticket.refuse_recording(); }
            false
        });
        return;
    };
    let mut at = 0u64;
    for job in jobs.iter_mut() {
        for &(g, _, bytes) in &job.transforms {
            // SAFETY: `data` maps `48 * n` bytes of upload memory the list holds until it is
            // reset; `at` stays below that.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<u8>(), data.add(at as usize), 48) };
            job.geometries[g].Anonymous.Triangles.Transform3x4 = gpu + at;
            at += 48;
        }
    }
    C[C_TRANSFORMS].fetch_add(n as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        let kept: Vec<(u64, [u32; 12])> =
            jobs.iter().flat_map(|j| j.transforms.iter().map(|&(_, at, bytes)| (at, bytes))).collect();
        l.defer_host(move || transforms_checked(&kept));
    }
}

/// The transforms' check (diagnostics builds), at the
/// submission of the list a call's builds were recorded on: the title's 48 bytes at each
/// transform's address against those read at the call ([`TRANSFORM_CHECK`]).
#[cfg(feature = "diagnostics")]
fn transforms_checked(kept: &[(u64, [u32; 12])]) {
    for &(at, bytes) in kept {
        let mut now = [0u32; 12];
        // SAFETY: plain data of 48 bytes.
        let to = unsafe { std::slice::from_raw_parts_mut(now.as_mut_ptr().cast::<u8>(), 48) };
        let i = if !crate::host::read_into(at as *const u8, to) {
            T_UNREADABLE
        } else if now != bytes {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    "host ray tracing: a geometry transform changed in title memory between the title's build call and \
                     the submission of its list, the build used the bytes at the call (the first 8 are said)"
                );
            }
            T_CHANGED
        } else {
            T_SAME
        };
        TRANSFORM_CHECK[i].fetch_add(1, Ordering::Relaxed);
    }
}

/// The transforms' check since the last report: the same at the submission, changed, not
/// readable.
#[cfg(feature = "diagnostics")]
pub(super) static TRANSFORM_CHECK: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
#[cfg(feature = "diagnostics")]
pub(super) const T_SAME: usize = 0;
#[cfg(feature = "diagnostics")]
pub(super) const T_CHANGED: usize = 1;
#[cfg(feature = "diagnostics")]
pub(super) const T_UNREADABLE: usize = 2;

/// Work handed to the thread that records the title's list: D3D12 objects and our own
/// reference-counted records.
pub(super) struct Sent<T>(pub(super) T);

// SAFETY: D3D12 objects are free-threaded, and what else is sent is owned by the closure.
unsafe impl<T> Send for Sent<T> {}

impl<T> Sent<T> {
    pub(super) fn take(self) -> T {
        self.0
    }
}

/// Records `jobs` on the host list of the title's list `list`: the decodes and instance
/// passes, then the builds and the compacted sizes.
pub(super) fn record(list: usize, jobs: Vec<Job>, rehydrate: bool) {
    let copies = COPIES.with(|c| std::mem::take(&mut *c.borrow_mut()));
    if jobs.is_empty() {
        return;
    }
    let Some(ready) = made() else { return };
    let first = jobs[0].dest;
    let work = Sent((copies, jobs));
    // at this place of the title's list: now, or when its words are translated. Our passes set
    // the compute root signature and pipeline: true has the title's state set again.
    let done = crate::list::external(
        list as crate::object::This,
        Box::new(move |l: &HostList| {
            let (copies, jobs) = work.take();
            for (copy, at, len) in &copies {
                copy.refresh(l, *at, *len);
            }
            record_jobs(ready, l, jobs, rehydrate)
        }),
    );
    if !done {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
        lost(first, "a build on a list that is not ours");
    }
}

/// Advance through a sparse table sorted by job index. Both callers' job
/// passes enumerate the same vector in order; skipped jobs add no entry.
pub(super) fn next_indexed<'a, T>(items: &'a [T], cursor: &mut usize, index: usize, key: impl Fn(&T) -> usize) -> Option<&'a T> {
    while items.get(*cursor).is_some_and(|item| key(item) < index) {
        *cursor += 1;
    }
    let item = items.get(*cursor)?;
    if key(item) != index {
        return None;
    }
    *cursor += 1;
    Some(item)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlasBacking {
    Direct,
    Reuse,
    New,
    Refuse,
}

/// A live guest allocation keeps its actual host VA for every subsequent
/// build/update. `mapped`: absent, direct, or a lease with this capacity.
fn blas_backing(direct: bool, mapped: Option<Option<u64>>, need: u64, updating: bool) -> BlasBacking {
    match mapped {
        Some(Some(capacity)) if need != 0 && need <= capacity => BlasBacking::Reuse,
        Some(Some(_)) => BlasBacking::Refuse,
        _ if direct => BlasBacking::Direct,
        None if !updating && need != 0 => BlasBacking::New,
        _ => BlasBacking::Refuse,
    }
}

#[cfg(test)]
#[test]
fn blas_backing_never_migrates_an_existing_structure_or_invents_an_update() {
    use BlasBacking::*;
    assert_eq!(blas_backing(false, None, 512, false), New);
    assert_eq!(blas_backing(false, None, 512, true), Refuse);
    assert_eq!(blas_backing(false, Some(None), 512, false), Refuse);
    assert_eq!(blas_backing(true, Some(None), 512, true), Direct);
    for direct in [false, true] {
        assert_eq!(blas_backing(direct, Some(Some(512)), 256, true), Reuse);
        assert_eq!(blas_backing(direct, Some(Some(512)), 512, false), Reuse);
        assert_eq!(blas_backing(direct, Some(Some(512)), 513, false), Refuse);
    }
}

/// Scratch offsets are 256-byte aligned, including a zero-size request.
fn scratch_bytes(need: u64) -> Option<u64> {
    need.max(1).checked_add(255).map(|n| n & !255)
}

fn scratch_budget(needs: impl IntoIterator<Item = u64>) -> Option<u64> {
    needs.into_iter().try_fold(0u64, |sum, need| sum.checked_add(scratch_bytes(need)?))
}

/// Admission and all publication stay behind the successful reservation.
/// On failure invalidate the rejected recordings, never expose old data as new.
fn with_recording_scratch<J, S, T>(
    jobs: J,
    budget: Option<u64>,
    reserve: impl FnOnce(u64) -> Option<S>,
    record: impl FnOnce(J, S) -> T,
    refuse: impl FnOnce(J),
) -> Option<T> {
    match budget.and_then(reserve) {
        Some(scratch) => Some(record(jobs, scratch)),
        None => {
            refuse(jobs);
            None
        }
    }
}

fn backing_snapshot_current(uses_snapshot: bool, captured: Option<u64>, current: Option<u64>) -> bool {
    !uses_snapshot || captured == current
}

#[cfg(test)]
#[test]
fn scratch_reservation_precedes_visibility_and_handles_overflow() {
    use std::cell::RefCell;
    let visible = RefCell::new(BTreeMap::from([(7u64, 1u64)]));
    let budget = scratch_budget([0, 256, 257]).unwrap();
    assert_eq!(budget, 1024);
    let publish = |generation, _: ()| { visible.borrow_mut().insert(7, generation); };
    let refuse = |generation| {
        let mut m = visible.borrow_mut();
        if m.get(&7).is_some_and(|&old| old <= generation) { m.remove(&7); }
    };
    assert_eq!(with_recording_scratch(2, Some(budget), |_| None, publish, refuse), None);
    assert_eq!(visible.borrow().get(&7), None);
    visible.borrow_mut().insert(7, 3);
    assert_eq!(with_recording_scratch(2, None, |_| panic!("overflow must not allocate"), publish, refuse), None);
    assert_eq!(visible.borrow().get(&7), Some(&3));
    assert_eq!(with_recording_scratch(4, Some(budget), |n| (n == 1024).then_some(()), publish, refuse), Some(()));
    assert_eq!(visible.borrow().get(&7), Some(&4));
    assert_eq!(scratch_budget([u64::MAX]), None);
    assert_eq!(scratch_budget([u64::MAX - 255, 256]), None);
}

#[cfg(test)]
#[test]
fn stale_lease_route_never_uses_a_replaced_or_newly_mapped_backing() {
    assert!(backing_snapshot_current(true, Some(7), Some(7)));
    assert!(backing_snapshot_current(true, None, None));
    assert!(!backing_snapshot_current(true, Some(7), Some(8)));
    assert!(!backing_snapshot_current(true, Some(7), None));
    assert!(!backing_snapshot_current(true, None, Some(8)));
    assert!(backing_snapshot_current(false, Some(7), Some(8)));
}

/// [`record`] on the host list `l`; whether a pass of ours ran.
fn record_jobs(ready: &Ready, l: &HostList, mut jobs: Vec<Job>, rehydrate: bool) -> bool {
    let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else {
        for job in &jobs {
            lost(job.dest, "a build on a list without ray tracing");
        }
        return false;
    };
    // (not those whose memory the title ended since their call)
    jobs.retain(|j| !j.ticket.as_ref().is_some_and(Ticket::ended));
    if jobs.is_empty() {
        return false;
    }
    // Reserve a conservative bound before transforms, instance arrays or
    // MAP admission. The accepted subset is not yet known. A failed reserve
    // refuses every affected ticket before it drops; no old mapping may
    // masquerade as the requested build, and newer generations are untouched.
    let budget = scratch_budget(jobs.iter().map(|job| {
        if job.flags & PERFORM_UPDATE != 0 {
            job.info.UpdateScratchDataSizeInBytes
        } else {
            job.info.ScratchDataSizeInBytes
        }
    }));
    if let Some(bytes) = budget {
        SCRATCH_RESERVED_MOST.fetch_max(bytes, Ordering::Relaxed);
    } else {
        tracing::warn!("host ray tracing: scratch size overflow before admission");
    }
    with_recording_scratch(jobs, budget, Scratch::take, |jobs, scratch| {
        record_prepared(ready, l, jobs, rehydrate, l4, scratch)
    }, |jobs| {
        SCRATCH_PREFLIGHT_FAILED.fetch_add(1, Ordering::Relaxed);
        for job in &jobs {
            lost(job.dest, "no scratch buffer for its build");
            if let Some(ticket) = &job.ticket { ticket.refuse_recording(); }
        }
    }).unwrap_or(false)
}

fn record_prepared(
    ready: &Ready,
    l: &HostList,
    mut jobs: Vec<Job>,
    rehydrate: bool,
    l4: ID3D12GraphicsCommandList4,
    mut scratch: Scratch,
) -> bool {
    jobs.retain(|j| !j.ticket.as_ref().is_some_and(Ticket::ended));
    place_transforms(l, &mut jobs);
    if jobs.is_empty() {
        return false;
    }
    // Native builds and position/instance passes can write the RT pool.
    // Mark before recording any of them.
    l.note_rt_write();
    // Decoded indices ([`decoded_indices`]) and positions (12 bytes a vertex): one buffer for
    // the call.
    let decoded: u64 = jobs
        .iter()
        .flat_map(|j| {
            let indices = j.decodes.iter().map(|d| decoded_indices(d.2));
            indices.chain(j.positions.iter().map(|p| (u64::from(p.2) * 12).next_multiple_of(256)))
        })
        .sum();
    let mut passes = false;
    let mut written: Vec<ID3D12Resource> = Vec::new();
    if decoded > 0
        && let Some(out) = super::spare::of_list(l, decoded)
    {
        // Decoding reads the original geometry buffers, not just its new
        // private output. Order preceding shader writes before these reads;
        // the later build barrier is too late for the decoder itself.
        // SAFETY: open command list; global UAV barrier orders prior shader writes.
        unsafe { l4.ResourceBarrier(&[uav_barrier()]) };
        l.used_pipeline("[layer: ray-tracing input decode]");
        // SAFETY: a live buffer.
        let base = unsafe { out.GetGPUVirtualAddress() };
        let mut at = 0u64;
        if jobs.iter().any(|j| !j.decodes.is_empty()) {
            ready.decode.bind(l);
        }
        for job in &mut jobs {
            for &(g, (source, bias), triangles, swap, bytes) in &job.decodes {
                // SAFETY: an open list, live buffers (the copy is held by the list), triangle descriptions.
                unsafe {
                    let vertices = job.geometries[g].Anonymous.Triangles.VertexCount;
                    let constants = [triangles, u32::from(swap), bias as u32, vertices, bytes];
                    l.list.SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
                    l.list.SetComputeRootShaderResourceView(1, source);
                    l.list.SetComputeRootUnorderedAccessView(2, base + at);
                    l.list.Dispatch(triangles.div_ceil(2).div_ceil(64).max(1), 1, 1);
                    job.geometries[g].Anonymous.Triangles.IndexBuffer = base + at;
                }
                at += decoded_indices(triangles);
                C[C_DECODED].fetch_add(1, Ordering::Relaxed);
            }
        }
        if jobs.iter().any(|j| !j.positions.is_empty()) {
            ready.positions.bind(l);
        }
        for job in &mut jobs {
            for &(g, (source, bias), vertices, stride) in &job.positions {
                // SAFETY: an open list, live buffers (the copy is held by the list).
                unsafe {
                    let constants = [vertices, stride, bias as u32, 0];
                    l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                    l.list.SetComputeRootShaderResourceView(1, source);
                    l.list.SetComputeRootUnorderedAccessView(2, base + at);
                    l.list.SetComputeRootUnorderedAccessView(
                        3,
                        ready.counts.GetGPUVirtualAddress() + u64::from(victory_shader::emit::sites::RT_COUNTS) * 4,
                    );
                    l.list.Dispatch(vertices.div_ceil(64).max(1), 1, 1);
                    job.geometries[g].Anonymous.Triangles.VertexBuffer.StartAddress = base + at;
                }
                at += (u64::from(vertices) * 12).next_multiple_of(256);
                C[C_POSITIONS].fetch_add(1, Ordering::Relaxed);
                C[C_POSITION_VERTICES].fetch_add(u64::from(vertices), Ordering::Relaxed);
            }
        }
        passes = true;
        written.push(out);
    } else if decoded > 0 {
        // No buffer: the structures with packed indices or quantised positions get none.
        jobs.retain(|j| {
            if j.decodes.is_empty() && j.positions.is_empty() {
                return true;
            }
            lost(j.dest, "no buffer to decode its indices or positions");
            if let Some(ticket) = &j.ticket { ticket.refuse_recording(); }
            false
        });
    }
    // Prepare private inputs now. Shared instance arrays are written only
    // after the corresponding build and scratch have passed admission.
    let mut tables = Vec::new();
    // VICTORY_RT_LIVE_UPLOAD_REUSE (0 disables): share the immutable BLAS table upload
    // within this batch. VICTORY_RT_LIST_LIVE_UPLOAD (0 disables) extends this to the
    // same HostList recording, never to another list or after reset.
    // Each TLAS still translates its own mutable instance data.
    let reuse_list = crate::toggled!("VICTORY_RT_LIST_LIVE_UPLOAD");
    let reuse_upload = crate::toggled!("VICTORY_RT_LIVE_UPLOAD_REUSE");
    let mut uploaded = None;
    let instance_batch = if super::instance_index::batch_enabled() {
        super::instance_index::batch_layout(jobs.iter().map(|job| job.instances.map(|_| job.count)))
            .and_then(|(offsets, bytes)| {
                // The list's through retirement regardless of which builds
                // pass admission. Only recorded writers need a transition.
                let resource = super::spare::of_list(l, bytes)?;
                // SAFETY: live private buffer with this call's disjoint outputs.
                let gpu = unsafe { resource.GetGPUVirtualAddress() };
                Some((resource, gpu, offsets))
            })
    } else {
        None
    };
    for (k, job) in jobs.iter_mut().enumerate() {
        // (an empty top level has its array too: a list recorded while it was empty binds it, and
        // may run after a build with instances)
        if job.top {
            job.array = instance_array(job);
        }
        if job.instances.is_none() || job.array.is_none() {
            continue;
        }
        let (out, out_gpu) = if let Some((resource, gpu, offsets)) = &instance_batch
            && let Some(at) = offsets[k]
        {
            (InstanceOutput::Batch(resource), gpu + at)
        } else {
            let Some(out) = super::spare::of_list(l, u64::from(job.count) * 64) else { continue };
            // SAFETY: live buffer.
            let gpu = unsafe { out.GetGPUVirtualAddress() };
            (InstanceOutput::Private(out), gpu)
        };
        let live = live();
        let indexed = ready.copies.indexed_instances.as_ref()
            .and_then(|pass| super::instance_index::get(&live).map(|upload| (pass, upload)));
        let (table_gpu, offsets_gpu) = if let Some((_, upload)) = &indexed {
            (upload.table, upload.offsets)
        } else {
            let mut list_hit = false;
            let mut make = || {
                if reuse_list && let Some(pair) = l.rt_live_upload(&live) {
                    list_hit = true;
                    return Some(pair);
                }
                let pair = upload_live(l, &live)?;
                if reuse_list {
                    l.remember_rt_live_upload(&live, pair);
                }
                Some(pair)
            };
            let pair = if reuse_upload {
                memo_upload(&mut uploaded, &live, make)
            } else {
                make().map(|pair| (pair, false))
            };
            let Some(((table_gpu, offsets_gpu), hit)) = pair else { continue };
            if hit || list_hit {
                let bytes = (live.table.len() * 8 + live.offsets.len() * 4) as u64;
                C[C_LIVE_UPLOAD_HIT].fetch_add(1, Ordering::Relaxed);
                C[C_LIVE_UPLOAD_BYTES].fetch_add(bytes, Ordering::Relaxed);
                if list_hit {
                    LIVE_LIST_UPLOAD_HIT.fetch_add(1, Ordering::Relaxed);
                    LIVE_LIST_UPLOAD_BYTES.fetch_add(bytes, Ordering::Relaxed);
                }
            }
            (table_gpu, offsets_gpu)
        };
        tables.push(InstanceWork { job: k, out, out_gpu, live, table_gpu, offsets_gpu, indexed });
    }
    if !written.is_empty() {
        let mut barriers = vec![uav_barrier()];
        barriers.extend(written.iter().map(|w| {
            transition(w, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)
        }));
        // SAFETY: an open list, live buffers in unordered access.
        unsafe { l.list.ResourceBarrier(&barriers) };
        for w in &written {
            l.keep(w);
        }
    }
    // The builds.
    let mut descs = Vec::new();
    // Each build's scratch: a range of the layer's buffer (an
    // offset in it).
    let mut scratch_at: Vec<(u64, (u64, u64))> = Vec::new();
    let mut scratch_len = 0u64;
    // The bottom levels' copies to write (job, range).
    let mut writes: Vec<(usize, Arc<Range>)> = Vec::new();
    // A qword of the call's post-build buffer for each structure built with ALLOW_COMPACTION
    // (one taken by a structure skipped below stays unused).
    let post = {
        let compactable = jobs.iter().filter(|j| j.flags & ALLOW_COMPACTION != 0 && !plain_update(j.flags)).count() as u64;
        (compactable > 0).then(|| post_build(compactable)).flatten()
    };
    let mut slots = 0u32;
    let mut leased_builds = 0u64;
    // Immutable producer occurrences, attached only after the native build
    // commands have been recorded. No dependency promotion at recording.
    let mut tops: Vec<Arc<TopBuild>> = Vec::new();
    // The bottom levels' marks. Our instance passes run before every build of this call, so what
    // stands ahead of the first top level here is marked before them (its build is in front of the
    // top level's, on this list), the rest behind the builds.
    let (mut marks, mut marks_after) = (Vec::new(), Vec::new());
    {
        let mut table_cursor = 0;
        for (k, job) in jobs.iter_mut().enumerate() {
            let instances = next_indexed(&tables, &mut table_cursor, k, |t| t.job);
            if job.top && job.array.is_none() {
                // No room for its instance array (counted).
                lost(job.dest, "no room for its instance array");
                if let Some(ticket) = &job.ticket { ticket.refuse_recording(); }
                continue;
            }
            if job.top && job.count > 0 && instances.is_none() {
                Refusal::NoCopy.count();
                lost(job.dest, "no buffer to translate its instances");
                if let Some(ticket) = &job.ticket { ticket.refuse_recording(); }
                continue;
            }
            // The structure mapped there now (its level, whether it takes updates, its size,
            // buffer and address, its range of a slab): the map is not locked over the host's
            // calls below.
            let mapped = map()
                .as_ref()
                .and_then(|m| m.get(&job.dest))
                .map(|s| (s.top, s.updatable, s.size, s.resource.clone(), s.gpu, s.lease.clone(), s.generation));
            let flags = job.flags;
            let layout = UpdateLayout::capture(job.top, flags, job.count, &job.geometries).map(Arc::new);
            let instance_descs = instances.map_or(0, |t| t.out_gpu);
            let updating = flags & 0x20 != 0;
            // (with the query and the flag left off, what the build said of the structure stands)
            let plain = plain_update(flags);
            let built_flags = if plain { flags & !ALLOW_COMPACTION } else { flags };
            let inputs = host_inputs(job.top, built_flags, job.count, &job.geometries, instance_descs);
            let info = job.info;
            let compactable = flags & ALLOW_COMPACTION != 0;
            // (buffer, address, the structure's range of a slab) it is built into. One the
            // title allocated: at its destination, in its block ([`placed`]), the console's
            // structure the same bytes; an update is in place there. A rehydrate's (a prebuilt
            // structure, [`Lease`]): a bottom level's into a new range even where one stands, and
            // the standing one's goes back with the last top level and list that hold it. The
            // title rehydrates a blob again while a top level built over it is still traced (1 to
            // 15 a frame, the most as the world loads). On the console that writes the same bytes;
            // here it is a new build, and D3D12 has a top level invalid once a bottom level it
            // names is built again. (A rule kept, not a fault cured: the card still faulted in the
            // reflections' program with it in.)
            // `VICTORY_RT_REHYDRATE_ASIDE=0`: into the standing one's range where it is large enough.
            let fallback = !rehydrate && !job.top && lease_fallback_enabled();
            let mapped_generation = mapped.as_ref().map(|s| s.6);
            let route = fallback.then(|| blas_backing(
                job.block.is_some(),
                mapped.as_ref().map(|s| s.5.as_ref().map(|l| l.len)),
                if updating { mapped.as_ref().map_or(0, |s| s.2) } else { info.ResultDataMaxSizeInBytes },
                updating,
            ));
            let placed = match route {
                Some(BlasBacking::Reuse) => mapped.as_ref().filter(|s| !s.0)
                    .map(|s| (s.3.clone(), s.4, s.5.clone())),
                Some(BlasBacking::New) if lease_build_enabled() => Lease::take(info.ResultDataMaxSizeInBytes)
                    .map(|l| (l.resource.clone(), l.gpu, Some(Arc::new(l)))),
                Some(BlasBacking::New | BlasBacking::Refuse) => None,
                _ => match &job.block {
                Some(block) => Some((block.clone(), job.dest, None)),
                None => match mapped.as_ref().filter(|s| {
                    s.0 == job.top && s.2 >= info.ResultDataMaxSizeInBytes && s.5.is_some()
                        && (job.top || !crate::toggled!("VICTORY_RT_REHYDRATE_ASIDE"))
                }) {
                    Some(s) => {
                        C[C_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                        Some((s.3.clone(), s.4, s.5.clone()))
                    }
                    None => Lease::take(info.ResultDataMaxSizeInBytes)
                        .map(|l| (l.resource.clone(), l.gpu, Some(Arc::new(l)))),
                },
                },
            };
            let mut m = map();
            let m = m.get_or_insert_with(BTreeMap::new);
            // (asked under the map's lock: an end after this finds the record)
            let Some(ticket) = job.ticket.as_ref() else { continue };
            if ticket.ended() {
                continue;
            }
            // Lists are translated beside each other, so a later one of the title's may have mapped
            // its structure here already while this one still goes to the card first and is traced
            // before it ([`behind_takes`]).
            let behind = m.get(&job.dest).is_some_and(|s| s.generation > ticket.epoch);
            if behind && !placed.as_ref().is_some_and(|(resource, gpu, lease)| m.get(&job.dest).is_some_and(|s| {
                let range = job.top || copy_len(&job.geometries).1 == 0
                    || s.reusable_geometry(resource, *gpu, copy_len(&job.geometries).0).is_some();
                range && behind_takes(s, job.top, resource, *gpu, lease)
            })) {
                BUILT_BEHIND[1].fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let current = m.get(&job.dest);
            let uses_snapshot = rehydrate || (fallback
                && (route != Some(BlasBacking::Direct) || current.is_some_and(|s| s.lease.is_some())));
            if !backing_snapshot_current(uses_snapshot, mapped_generation, current.map(|s| s.generation)) {
                // This lease/new allocation was chosen outside MAP. A racing
                // replacement invalidates that decision, including rehydrate.
                // The earlier guard excluded newer generations and release.
                // Refuse the requested generation rather than let an older
                // structure masquerade as its successful result.
                STALE_BACKING.fetch_add(1, Ordering::Relaxed);
                if !behind {
                    lost(job.dest, "its range changed while one was chosen for it");
                    gone(m, job.dest);
                }
                continue;
            }
            let Some((resource, gpu, lease)) = placed else {
                // (a build with no block of the title's was let through for a range of ours)
                if !rehydrate && job.block.is_none() {
                    let what = if updating { "an update with no structure to update" } else { "a build" };
                    no_room(job.dest, info.ResultDataMaxSizeInBytes, None, what);
                } else if !behind {
                    lost(job.dest, "no range of ours for it");
                }
                if !behind { gone(m, job.dest); }
                continue;
            };
            if updating && !m.get(&job.dest).is_some_and(|s| {
                s.updatable && (behind || s.generation < ticket.epoch) && s.gpu == gpu
                    && s.resource.as_raw() == resource.as_raw() && s.size <= ticket.size
                    && UpdateLayout::compatible(s.layout.as_deref(), layout.as_deref())
            }) {
                // Incompatible or missing source: do not silently turn an
                // update into a full build in a possibly compact allocation.
                C[C_UPDATE_WITHOUT].fetch_add(1, Ordering::Relaxed);
                if !behind {
                    lost(job.dest, "an update with no structure of its layout to update");
                    gone(m, job.dest);
                }
                continue;
            }
            // In a reserved block the build writes only bytes its span was taken for at the call
            // ([`built`]): an update the structure there no longer takes is a full build here,
            // larger than the standing structure the span covers, and is refused as a structure
            // larger than its range.
            if lease.is_none() && let Some((_, spanned)) = &job.span {
                let full = info.ResultDataMaxSizeInBytes;
                let writes = if updating { m.get(&job.dest).map_or(full, |s| s.size) } else { full };
                if writes > *spanned {
                    C[C_LARGER].fetch_add(1, Ordering::Relaxed);
                    no_room(job.dest, writes, Some(*spanned), "a full build in an update's span");
                    if !behind { gone(m, job.dest); }
                    continue;
                }
            }
            let need = if updating { info.UpdateScratchDataSizeInBytes } else { info.ScratchDataSizeInBytes };
            // (a range of a slab keeps its size; an update keeps the structure's)
            let size = match &lease {
                _ if updating => m.get(&job.dest).map_or(info.ResultDataMaxSizeInBytes, |s| s.size),
                Some(l) if rehydrate => l.len,
                _ => info.ResultDataMaxSizeInBytes,
            };
            let Some(end) = gpu.checked_add(size).filter(|&end| end > gpu) else {
                C[C_LARGER].fetch_add(1, Ordering::Relaxed);
                if !behind {
                    lost(job.dest, "its range runs past the address space");
                    gone(m, job.dest);
                }
                continue;
            };
            // Every admitted job was included in the checked preflight;
            // omissions can only make the used scratch smaller.
            scratch_at.push((scratch_len, (gpu, end)));
            scratch_len += scratch_bytes(need).expect("preflight scratch size");
            debug_assert!(scratch_len <= scratch.1);
            l.keep(&resource);
            let span = if lease.is_none() { job.span.as_ref().map(|s| s.0.clone()) } else { None };
            keep_span(l, &span);
            // (a prebuilt structure's range: not handed out again before this list has run,
            // should its memory be taken back first)
            if let Some(lease) = &lease {
                l.hold(Box::new(lease.clone()));
                if fallback { leased_builds += 1; }
            }
            let holds = instances.map(|t| t.live.holds.clone());
            if let Some(h) = &holds {
                keep_holds(l, h);
            }
            let ranges = instances.map(|t| t.live.ranges.clone());
            if let Some(r) = &ranges {
                keep_position_owner(l, r);
            }
            // A bottom level's copy: in its own range again where its structure is built in
            // place (an update always is) and the range is large enough, else in a new one. A
            // top level built before keeps the range it was built with, so a structure built
            // in place whose copy moved is read through its old copy until the next top-level
            // build: positions of before, bounded by that copy's own counts.
            let mut geometry_payload = None;
            let range = if job.top {
                job.array.clone()
            } else {
                let (len, triangles) = copy_len(&job.geometries);
                let own = m.get(&job.dest).and_then(|s| s.reusable_geometry(&resource, gpu, len));
                let range = if triangles == 0 {
                    None
                } else if let Some(own) = own {
                    POS[X_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                    Some(own)
                } else {
                    allocate(len, triangles, false)
                };
                if let Some(r) = &range {
                    geometry_payload = Some(GeometryPayload { bytes: len, triangles });
                    writes.push((k, r.clone()));
                }
                range
            };
            // Its compacted size's qword.
            let slot = post.as_ref().filter(|_| compactable && !plain && !behind).map(|p| {
                slots += 1;
                PostSlot::new(p.clone(), job.dest, ticket.epoch, slots - 1)
            });
            let at = slot.clone();
            // (an update keeps the full build's qword of the structure it updates, and its own
            // is its newest update's, [`Structure::compacted_size`])
            if updating && m.get(&job.dest).is_some_and(Structure::resized) {
                C[C_UPDATE_RESIZED].fetch_add(1, Ordering::Relaxed);
            }
            let (compacted, updated, last_update, sized) = match m.get(&job.dest) {
                Some(s) if plain => (s.compacted.clone(), s.updated.clone(), s.last_update, s.sized),
                Some(s) if updating => (s.compacted.clone(), slot, true, ticket.epoch),
                _ => (slot, None, updating, ticket.epoch),
            };
            // The same backing keeps its mark: a structure stood there already.
            let mark = if job.top {
                None
            } else {
                m.get(&job.dest)
                    .filter(|s| !s.top && s.gpu == gpu && s.resource.as_raw() == resource.as_raw())
                    .and_then(|s| s.mark.clone())
                    .or_else(super::marks::Mark::take)
            };
            if tops.is_empty() { &mut marks } else { &mut marks_after }.extend(mark.clone());
            // (a build in the standing one's own range leaves nothing of it)
            let before = m.get(&job.dest)
                .filter(|s| rehydrate && !job.top && !s.top && s.gpu != gpu)
                .and_then(Before::of);
            #[cfg(feature = "aftermath")]
            crate::aftermath::note(format_args!(
                "build list={:x} dest={:x} gpu={gpu:x} size={size:x} host={:x} top={} flags={flags:x} rehydrate={rehydrate} epoch={} lease={} count={} triangles={} behind={behind}",
                l.list.as_raw() as usize, job.dest, info.ResultDataMaxSizeInBytes, job.top, ticket.epoch,
                lease.is_some(), job.count, copy_len(&job.geometries).1,
            ));
            let mut made = Structure {
                generation: ticket.epoch,
                incarnation: ticket.epoch,
                resource,
                gpu,
                size,
                lease,
                span,
                top: job.top,
                updatable: flags & 0x1 != 0,
                layout,
                holds,
                top_backing: None,
                range,
                geometry_payload,
                ranges,
                compactable,
                compacted,
                updated,
                last_update,
                sized,
                mark,
                before,
            };
            if behind {
                // Built in the list's own turn; the map keeps the later one.
                BUILT_BEHIND[0].fetch_add(1, Ordering::Relaxed);
                if job.top && let Some(s) = m.get(&job.dest) {
                    #[cfg(feature = "aftermath")]
                    tracing::info!(epoch = ticket.epoch, later = s.generation, count = job.count, "a top level built behind a later list's");
                    made.stand_behind(s);
                    tops.push(TopBuild::new(job.dest, &made, None));
                }
            } else {
                put(m, job.dest, made);
                if job.top && let Some(s) = m.get(&job.dest) {
                    tops.push(TopBuild::new(job.dest, s, None));
                }
            }
            descs.push((
                D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: gpu,
                    Inputs: inputs,
                    SourceAccelerationStructureData: if updating { gpu } else { 0 },
                    ScratchAccelerationStructureData: 0,
                },
                k,
                at,
            ));
            let counter = match (rehydrate, job.top, updating) {
                (true, ..) => C_REHYDRATES,
                (_, true, _) => C_TOPS,
                (_, _, true) => C_UPDATES,
                _ => C_BUILDS,
            };
            C[counter].fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            if job.top {
                let described = Arc::new(std::mem::take(&mut job.described));
                with(&TOPS, |m| {
                    let builds = m.entry(job.dest).or_default();
                    builds.push_front(described);
                    builds.truncate(KEPT_BUILDS);
                });
            } else {
                let how = match (rehydrate, updating, job.flags & 0x20 != 0) {
                    (true, ..) => "rehydrated",
                    (_, true, _) => "updated",
                    (_, false, true) => "built (an update without a structure)",
                    _ => "built",
                };
                let geometries = job
                    .geometries
                    .iter()
                    .enumerate()
                    .map(|(g, d)| {
                        // SAFETY: triangle descriptions (`geometry` makes only those).
                        let t = unsafe { d.Anonymous.Triangles };
                        Geometry {
                            vertex_format: t.VertexFormat.0 as u32,
                            stride: t.VertexBuffer.StrideInBytes,
                            vertices: t.VertexCount,
                            index_format: t.IndexFormat.0 as u32,
                            indices: t.IndexCount,
                            transform: t.Transform3x4 != 0,
                            packed: job.decodes.iter().any(|x| x.0 == g),
                            quantised: job.positions.iter().any(|x| x.0 == g),
                            opaque: d.Flags.0 & 1 != 0,
                            source: job.sources[g],
                        }
                    })
                    .collect();
                with(&MADE, |m| m.insert(job.dest, Made { how: how.to_owned(), geometries }));
            }
        }
    }
    if descs.is_empty() {
        return passes;
    }
    // The scratch owner was acquired before any MAP mutation.
    SCRATCH_MOST.fetch_max(scratch_len, Ordering::Relaxed);
    // Keep old spares reusable, but never retain a new, oversized allocation
    // that was needed only for jobs refused by this conservative preflight.
    scratch.2 |= scratch_len.checked_add((1 << 20) - 1)
        .is_some_and(|n| n & !((1 << 20) - 1) == scratch.1);
    // SAFETY: the reservation owns a live buffer for every admitted slice.
    let base = unsafe { scratch.0.as_ref().expect("reserved scratch buffer").GetGPUVirtualAddress() };
    // One barrier for the builds and the copies of the positions: both read what shaders
    // wrote earlier on this list (skinned vertices), and a copy written again in place may
    // have been read by a dispatch before it.
    let before = vec![uav_barrier()];
    super::marks::write(l, &ready.marks, &marks);
    // A refused build or failed scratch allocation must not modify the
    // shared array of a standing TLAS. Only accepted descriptors get here.
    let mut cursor = 0;
    let batch_outputs = instance_output_reads(
        descs.iter().filter_map(|(_, k, _)| {
            let work = next_indexed(&tables, &mut cursor, *k, |t| t.job)?;
            Some((work, &jobs[*k]))
        }),
        |(work, job)| {
            work.record(ready, l, job);
            passes = true;
            &work.out
        },
        before,
        |out| transition(out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
        |mut before| {
            if let Some(p) = &post {
                before.push(transition(&p.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
            }
            // SAFETY: an open list; the post-build buffer is new, in the common state.
            unsafe { l4.ResourceBarrier(&before) };
        },
    );
    if batch_outputs != 0 {
        super::instance_index::batched(batch_outputs);
    }
    l.used_pipeline("[layer: host ray-tracing builds]");
    // The copies of the positions, from what the builds read.
    if !writes.is_empty() {
        write_copies(&ready.copies, l, &jobs, &writes);
        passes = true;
    }
    // SAFETY: an open list; the structures, scratch and inputs live while the list holds
    // them; the geometry descriptions live through the calls.
    unsafe {
        let mut active_dest = BTreeMap::new();
        let mut active_top = None;
        for ((desc, k, slot), &(at, dest)) in descs.iter_mut().zip(&scratch_at) {
            // Scratch is private and disjoint in this tree. Destinations
            // can overlap, and a TLAS reads BLASes even when its output is
            // disjoint. Order both directions of a mixed build sequence.
            if batch_build_barrier(&mut active_dest, &mut active_top, dest, jobs[*k].top) {
                l4.ResourceBarrier(&[uav_barrier()]);
            }
            desc.ScratchAccelerationStructureData = base + at;
            let info = slot.as_ref().map(PostSlot::info);
            l4.BuildRaytracingAccelerationStructure(desc, info.as_ref().map(std::slice::from_ref));
        }
        l4.ResourceBarrier(&[uav_barrier()]);
    }
    super::marks::write(l, &ready.marks, &marks_after);
    // (for the frame recorder: what stands where)
    #[cfg(feature = "diagnostics")]
    for ((_, k, _), &(_, (gpu, end))) in descs.iter().zip(&scratch_at) {
        crate::replay::record::structure(&l.list, gpu, end - gpu, jobs[*k].top);
    }
    for top in tops {
        l.keep_rt_top(top);
    }
    C[C_LEASE_BUILD].fetch_add(leased_builds, Ordering::Relaxed);
    give_sizes(l, post.as_ref(), &jobs, &descs);
    l.hold(Box::new(scratch));
    drop(jobs);
    passes
}

/// Both ranges are immutable list scratch, retained until reset.
fn upload_live(l: &HostList, live: &Live) -> Option<(u64, u64)> {
    let (table, offsets, marks) = (&live.table, &live.offsets, &live.marks);
    let bytes = (table.len() as u64 * 8).max(16);
    let (table_gpu, data) = l.scratch(bytes)?;
    // SAFETY: list-owned upload memory; the table fits.
    unsafe { std::ptr::copy_nonoverlapping(table.as_ptr().cast::<u8>(), data, table.len() * 8) };
    let bytes = (offsets.len() as u64 * 36).max(16);
    let (offsets_gpu, data) = l.scratch(bytes)?;
    // SAFETY: list-owned upload memory; the offsets and the marks after them fit (an entry of each a structure).
    unsafe {
        std::ptr::copy_nonoverlapping(offsets.as_ptr().cast::<u8>(), data, offsets.len() * 4);
        std::ptr::copy_nonoverlapping(marks.as_ptr().cast::<u8>(), data.add(offsets.len() * 4), marks.len() * 32);
    }
    Some((table_gpu, offsets_gpu))
}

type UploadMemo<T> = Option<(Arc<T>, (u64, u64))>;

fn memo_upload<T>(
    memo: &mut UploadMemo<T>,
    snapshot: &Arc<T>,
    make: impl FnOnce() -> Option<(u64, u64)>,
) -> Option<((u64, u64), bool)> {
    if let Some((_, pair)) = memo.as_ref().filter(|(old, _)| Arc::ptr_eq(old, snapshot)) {
        return Some((*pair, true));
    }
    let pair = make()?;
    *memo = Some((snapshot.clone(), pair));
    Some((pair, false))
}

#[cfg(test)]
#[test]
fn live_upload_reuse_requires_exact_snapshot_and_complete_pair() {
    let a = Arc::new(vec![1, 2]);
    let b = Arc::new(vec![1, 2]); // equal bytes are not identity
    let mut memo = None;
    assert_eq!(memo_upload(&mut memo, &a, || Some((256, 512))), Some(((256, 512), false)));
    assert_eq!(memo_upload(&mut memo, &a, || panic!("duplicate upload")), Some(((256, 512), true)));
    assert_eq!(memo_upload(&mut memo, &b, || None), None);
    assert_eq!(memo_upload(&mut memo, &a, || panic!("failed allocation replaced memo")), Some(((256, 512), true)));
    assert_eq!(memo_upload(&mut memo, &b, || Some((768, 1024))), Some(((768, 1024), false)));
}

/// The resource that backs the GPU address in this job's build descriptor.
enum InstanceOutput<'a, R> {
    Private(R),
    Batch(&'a R),
}

/// Consume the admitted writers before submitting the group's barriers.
/// `transition` only creates CPU descriptors; `emit` records them together
/// after all dispatches, irrespective of the order of private and batch entries.
fn instance_output_reads<'a, W, R: 'a, B>(
    admitted: impl Iterator<Item = W>,
    record_writer: impl FnMut(W) -> &'a InstanceOutput<'a, R>,
    mut before: Vec<B>,
    mut transition: impl FnMut(&R) -> B,
    emit: impl FnOnce(Vec<B>),
) -> u64 {
    let mut batch = None;
    let mut count = 0;
    // Finish recording every admitted dispatch before even preparing a read
    // barrier. A refused job neither writes an output nor changes its state.
    let written: Vec<_> = admitted.into_iter().map(record_writer).collect();
    for output in written {
        match output {
            InstanceOutput::Private(out) => before.push(transition(out)),
            InstanceOutput::Batch(out) => {
                batch = Some(*out);
                count += 1;
            }
        }
    }
    if let Some(out) = batch {
        before.push(transition(out));
    }
    emit(before);
    count
}

#[test]
fn one_admitted_batch_slice_transitions_even_with_missing_outputs() {
    let shared = 17;
    let skipped = InstanceOutput::Batch(&shared);
    let private = InstanceOutput::Private(6);
    let batch = InstanceOutput::Batch(&shared);
    let work = [Some(&skipped), None, Some(&private), Some(&batch)];
    let mut reads = Vec::new();
    let count = instance_output_reads(
        work[1..].iter().copied().flatten(), |out| out, Vec::new(), |out| *out, |group| reads = group,
    );
    assert_eq!((count, reads), (1, vec![6, 17]));
}

#[test]
fn build_read_barrier_phase_begins_after_all_admitted_writers() {
    use std::cell::RefCell;
    #[derive(Debug, PartialEq, Eq)]
    enum Event {
        Dispatch(usize),
        Transition(usize),
        Emit(Vec<usize>),
    }
    let shared = 17;
    let work = [InstanceOutput::Batch(&shared), InstanceOutput::Private(6), InstanceOutput::Batch(&shared)];
    let events = RefCell::new(Vec::new());
    let count = instance_output_reads(
        work.iter().enumerate(),
        |(i, out)| {
            events.borrow_mut().push(Event::Dispatch(i));
            out
        },
        vec![0], // The leading UAV barrier.
        |out| {
            events.borrow_mut().push(Event::Transition(*out));
            *out
        },
        |group| events.borrow_mut().push(Event::Emit(group)),
    );
    assert_eq!(count, 2);
    assert_eq!(events.into_inner(), [
        Event::Dispatch(0), Event::Dispatch(1), Event::Dispatch(2),
        Event::Transition(6), Event::Transition(17), Event::Emit(vec![0, 6, 17]),
    ]);
}

/// Prepared instance input. Only an admitted build emits the shared array
/// writer; its private output and input owners survive list retirement.
struct InstanceWork<'a> {
    job: usize,
    out: InstanceOutput<'a, ID3D12Resource>,
    out_gpu: u64,
    live: Arc<Live>,
    table_gpu: u64,
    offsets_gpu: u64,
    indexed: Option<(&'a Pass, Arc<super::instance_index::Upload>)>,
}

impl InstanceWork<'_> {
    fn record(&self, ready: &Ready, l: &HostList, job: &Job) {
        let (source, bias) = job.instances.expect("prepared instance input");
        let array = job.array.as_ref().expect("admitted instance array");
        let index_mask = if let Some((pass, upload)) = &self.indexed {
            // Keep the immutable upload and budget lease through list retirement.
            l.hold(Box::new(upload.clone()));
            pass.bind(l);
            upload.mask
        } else {
            ready.copies.instances.bind(l);
            0
        };
        keep_position_owner(l, array);
        #[cfg(feature = "diagnostics")]
        count_instances(&job.described, &self.live.table, &self.live.offsets);
        // The card addresses the pass reads from upload memory, for a capture: the host's half of each (title, host)
        // pair, and the structure that stood before, in each entry's marks.
        #[cfg(feature = "diagnostics")]
        {
            let entries = self.live.offsets.len() as u64;
            crate::replay::record::addresses(&l.list, self.table_gpu + 8, 16, || {
                self.live.table.as_chunks::<2>().0.iter().map(|pair| pair[1]).collect()
            });
            crate::replay::record::addresses(&l.list, self.offsets_gpu + 4 * entries + 16, 32, || {
                self.live.marks.iter().map(|m| u64::from(m[4]) | u64::from(m[5]) << 32).collect()
            });
        }
        let array_gpu = ready.copies.gpu + array.at;
        // SAFETY: an open list; the array, output, input and BLAS owners
        // are retained through list retirement.
        unsafe {
            let constants = [job.count, (self.live.table.len() / 2) as u32, bias, index_mask];
            l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
            l.list.SetComputeRootShaderResourceView(1, source - u64::from(bias));
            l.list.SetComputeRootShaderResourceView(2, self.table_gpu);
            l.list.SetComputeRootShaderResourceView(3, self.offsets_gpu);
            l.list.SetComputeRootShaderResourceView(4, ready.marks.GetGPUVirtualAddress());
            l.list.SetComputeRootUnorderedAccessView(5, self.out_gpu);
            l.list.SetComputeRootUnorderedAccessView(
                6,
                ready.counts.GetGPUVirtualAddress() + u64::from(victory_shader::emit::sites::RT_COUNTS) * 4,
            );
            l.list.SetComputeRootUnorderedAccessView(7, array_gpu);
            // Preserve ordering against any earlier reader of this array.
            l.list.ResourceBarrier(&[uav_barrier()]);
            l.list.Dispatch(job.count.div_ceil(64), 1, 1);
            // Common again, for a later list of the same submission that writes it.
            l.list.ResourceBarrier(&[transition(
                &ready.marks,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
        let legacy_bytes = (self.live.table.len() * 8 + self.live.offsets.len() * 4) as u64;
        super::instance_index::dispatched(index_mask != 0, job.count, legacy_bytes);
        if let InstanceOutput::Private(out) = &self.out {
            l.keep(out);
        }
        l.keep(&ready.counts);
        POS[X_ARRAYS].fetch_add(1, Ordering::Relaxed);
    }
}

/// The scratch of one call's builds, a card buffer of the layer's: the title's own scratch range
/// is title memory, of which the layer has no copy the card alone writes. Held by the list until
/// it is reset, then spare for a later call ([`super::spare`]).
struct Scratch(Option<ID3D12Resource>, u64, bool); // capacity, eligible as spare

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Scratch {}

impl Scratch {
    /// The smallest spare of at least `len` bytes, else a new buffer.
    fn take(len: u64) -> Option<Self> {
        if let Some((buffer, bytes)) = super::spare::take_scratch(len) {
            return Some(Self(Some(buffer), bytes, true));
        }
        let size = len.checked_add((1 << 20) - 1)? & !((1 << 20) - 1);
        buffer(size, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing scratch").map(|b| Self(Some(b), size, false))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(buffer) = self.0.take() {
            super::spare::give_scratch(buffer, self.1, self.2);
        }
    }
}

/// D3D12's (and the title's build descriptions') `ALLOW_COMPACTION` build flag.
const ALLOW_COMPACTION: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;

/// A [`PostBuild`] of `qwords` qwords, zeroed; `None` (counted: no buffer) when it cannot be
/// made, and then the call's structures have no compacted size.
pub(super) fn post_build(qwords: u64) -> Option<Arc<PostBuild>> {
    let (resource, data) = host()?.shared_buffer(qwords * 8).or_else(|| {
        C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
        None
    })?;
    crate::host::name(&resource, || "host ray tracing: compacted sizes".into());
    // SAFETY: the mapping of a buffer of that many bytes.
    unsafe { std::ptr::write_bytes(data, 0, qwords as usize * 8) };
    // SAFETY: fresh live private allocation.
    let gpu = unsafe { resource.GetGPUVirtualAddress() };
    Some(Arc::new(PostBuild { resource, data, gpu, qwords: qwords as usize, receipt: Mutex::new(PostReceipt::default()) }))
}

/// After the builds of [`record_jobs`] on `l` (their post-build information
/// written into `post`, in unordered access), each title ask for a compacted size of a
/// structure built here is answered: the qword copied from `post` into the host copy of the
/// title's destination, declared written, so that the layer puts it back into title memory
/// after the submission, where the title reads it (`gbuf_readback_size_qword_then_alloc_q`,
/// two BVH frames later). As a title copy into that memory is (`list.rs` `copy_owned`): a
/// buffer object there leaves its class first; a destination whose copy is the GPU's own
/// memory, or that has no copy, is not answered (counted).
fn give_sizes(
    l: &HostList,
    post: Option<&Arc<PostBuild>>,
    jobs: &[Job],
    descs: &[(D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC, usize, Option<PostSlot>)],
) {
    if let Some(post) = post {
        // SAFETY: an open list; `record_jobs` already ended the build passes
        // on this list with a UAV barrier, so only the post-build resource
        // transition to COPY_SOURCE is needed here (larpcity/larp#6757).
        unsafe {
            l.list.ResourceBarrier(&[transition(
                &post.resource,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
        }
        l.keep(&post.resource);
        l.keep_rt_post(post.clone());
    }
    let mode = stage_mode();
    let mut run = StageRun::default();
    let mut copied_any = false;
    for (_, k, slot) in descs {
        let job = &jobs[*k];
        if job.posts.is_empty() {
            continue;
        }
        let Some(slot) = slot else {
            // Built without ALLOW_COMPACTION, or the call's post-build buffer could not be
            // made.
            let why = if job.flags & ALLOW_COMPACTION == 0 { C_POST_UNFLAGGED } else { C_POST_NO_BUFFER };
            C[why].fetch_add(job.posts.len() as u64, Ordering::Relaxed);
            continue;
        };
        for &dest in &job.posts {
            // Record the real GPU staging copy. The title's subsequent copy
            // is ordinary work; a staging address does not identify an immutable
            // post-build slot across list rollover or a subsequent build.
            let Some(copy) = crate::shadow::find(dest, 8).filter(|c| c.left(dest) >= 8)
            else {
                C[C_POST_NO_COPY].fetch_add(1, Ordering::Relaxed);
                continue;
            };
            if mode == 0 {
                slot.record_staging(l, copy, dest);
            } else {
                run.push(l, slot, copy, dest, mode);
            }
            copied_any = true;
            C[C_POST_GIVEN].fetch_add(1, Ordering::Relaxed);
        }
    }
    run.flush(l, mode);
    // The private post buffer has no other GPU use after these copies.
    // Normalize its state too, before a possible repeated execution in
    // the same ExecuteCommandLists call (which cannot rely on decay).
    // SAFETY: an open list; give_sizes transitioned this buffer to COPY_SOURCE.
    unsafe {
        if let Some(post) = post {
            l.list.ResourceBarrier(&[transition(&post.resource, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        }
        if copied_any {
            l.list.ResourceBarrier(&[uav_barrier()]);
        }
    }
}

/// Thread groups a pass of ours dispatches at most in x; its threads step by the threads
/// dispatched (D3D12's limit is 65535).
pub(super) const MOST_GROUPS: u32 = 65535;

/// The instance counts the title asked top-level sizes for ([`prebuild`]): the host's size to
/// the largest count answered with it. The title sizes a top level's memory once, by a
/// prebuild of its capacity (`xmem_bvh_tlas_prebuild`), and builds any count up to that there.
static TOP_ASKS: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());

pub(super) fn top_asks() -> std::sync::MutexGuard<'static, BTreeMap<u64, u32>> {
    TOP_ASKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stable instance array for an observed title allocation lifetime.
/// Lock order: MAP (if held), PENDING, ARRAYS. No guest query or pool
/// allocation under PENDING or ARRAYS.
static ARRAYS: Mutex<BTreeMap<u64, Arc<Range>>> = Mutex::new(BTreeMap::new());

fn arrays() -> std::sync::MutexGuard<'static, BTreeMap<u64, Arc<Range>>> {
    ARRAYS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Called with PENDING held, at the same boundary as the release journal.
/// Drop the returned owners outside both locks.
pub(super) fn take_arrays(at: u64, len: u64) -> Vec<Arc<Range>> {
    let mut a = arrays();
    let names: Vec<u64> = a.range(at..at.saturating_add(len.max(1))).map(|(&n, _)| n).collect();
    names.into_iter().filter_map(|n| a.remove(&n)).collect()
}

/// Once registered, the root binding cannot move until allocation release.
fn claim_array<T: Clone>(
    a: &mut BTreeMap<u64, T>, dest: u64, need: u64, candidate: Option<&T>, len: impl Fn(&T) -> u64,
) -> Result<Option<T>, ()> {
    if let Some(r) = a.get(&dest) {
        return if len(r) >= need { Ok(Some(r.clone())) } else { Err(()) };
    }
    if let Some(r) = candidate {
        if len(r) < need { return Err(()); }
        a.insert(dest, r.clone());
        return Ok(Some(r.clone()));
    }
    Ok(None)
}

/// Both native builds and compaction must use the same registered range.
/// A release during allocation invalidates the old ticket before publication.
pub(super) fn array_for_ticket(ticket: &Ticket, need: u64, make: impl FnOnce() -> Option<Arc<Range>>) -> Option<Arc<Range>> {
    let claim = |candidate: Option<&Arc<Range>>| {
        let p = pending();
        if ticket.ended_in(&p) { return Err(()); }
        claim_array(&mut arrays(), ticket.dest, need, candidate, |r| r.len)
    };
    match claim(None) {
        Ok(Some(r)) => return Some(r),
        Ok(None) => {},
        Err(()) => {
            POS[X_ARRAYS_REFUSED].fetch_add(1, Ordering::Relaxed);
            return None;
        }
    }
    let made = make();
    match claim(made.as_ref()) {
        Ok(r) => r,
        Err(()) => {
            POS[X_ARRAYS_REFUSED].fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

/// The title sizes the allocation for its largest prebuild count. If an
/// already bound array cannot fit a later build, refuse instead of moving
/// it and invalidating earlier recorded root bindings.
fn instance_array(job: &Job) -> Option<Arc<Range>> {
    let len = u64::from(job.count) * 4;
    array_for_ticket(job.ticket.as_ref()?, len, || {
        let given = range_at(job.dest).map_or(0, |r| r.1);
        let most = top_asks().range(..=given).map(|(_, &count)| count).max().unwrap_or(0);
        allocate(u64::from(most.max(job.count)) * 4, 0, true)
    })
}

/// Records [`TRIANGLES`] for each bottom level of `writes` (its job in `jobs`, its range):
/// one dispatch a geometry, from the geometry descriptions as the build takes them (the
/// decoded indices and positions in place of the console's formats).
fn write_copies(copies: &Copies, l: &HostList, jobs: &[Job], writes: &[(usize, Arc<Range>)]) {
    l.used_pipeline("[layer: position copies]");
    copies.triangles.bind(l);
    let align = |a: u64| (a & !15, (a & 15) as u32);
    let mut active = BTreeMap::new();
    for (k, range) in writes {
        // Different jobs can reuse one position range for an in-place BLAS
        // rebuild. Its header and triangles are UAV writes, so dispatch
        // ordering alone does not protect them from the preceding writer.
        // The pool allocation bounds all writes of this job.
        if batch_dest_barrier(&mut active, (range.at, range.at + range.len)) {
            // SAFETY: open command list; global UAV barrier orders prior position-copy writes.
            unsafe { l.list.ResourceBarrier(&[uav_barrier()]) };
        }
        let job = &jobs[*k];
        let geometries = job.geometries.len() as u32;
        let mut first = 0u32;
        for (g, d) in job.geometries.iter().enumerate() {
            let triangles = triangles_of(d);
            // SAFETY: triangle descriptions (`geometry` makes only those).
            let t = unsafe { d.Anonymous.Triangles };
            let index_size = match t.IndexFormat {
                DXGI_FORMAT_R16_UINT => 2,
                DXGI_FORMAT_R32_UINT => 4,
                _ => 0,
            };
            // (a view nothing reads, where a geometry has no such buffer: the vertices', or the
            // pool's)
            let any = if t.VertexBuffer.StartAddress != 0 { t.VertexBuffer.StartAddress } else { copies.gpu };
            let (vb, vbias) = align(any);
            let (ib, ibias) = align(if index_size != 0 && t.IndexBuffer != 0 { t.IndexBuffer } else { any });
            let (tf, tbias) = align(if t.Transform3x4 != 0 { t.Transform3x4 } else { any });
            let groups = triangles.div_ceil(64).clamp(1, MOST_GROUPS);
            let constants = [
                triangles,
                first,
                g as u32,
                geometries,
                t.VertexFormat.0 as u32,
                t.VertexBuffer.StrideInBytes as u32,
                t.VertexCount,
                vbias,
                index_size,
                ibias,
                u32::from(t.Transform3x4 != 0),
                tbias,
                groups * 64,
                0,
                0,
                0,
            ];
            // SAFETY: an open list; the inputs live while the list holds them (their copies, the
            // call's decode buffer), the pool as long as the process.
            unsafe {
                l.list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootShaderResourceView(1, vb);
                l.list.SetComputeRootShaderResourceView(2, ib);
                l.list.SetComputeRootShaderResourceView(3, tf);
                l.list.SetComputeRootUnorderedAccessView(4, copies.gpu + range.at);
                l.list.Dispatch(groups, 1, 1);
            }
            first += triangles;
        }
        keep_position_owner(l, range);
        POS[X_WRITTEN].fetch_add(1, Ordering::Relaxed);
        POS[X_TRIANGLES].fetch_add(u64::from(first), Ordering::Relaxed);
    }
}

/// Counts (diagnostics) the instances of a top-level build (`described`, as the call read them)
/// whose bottom level has a copy, and those whose bottom level has a host structure without
/// one, by the instance pass's table of (title, host) pairs and the copies' offsets beside it;
/// and those that name no host structure at an address whose structure ended with its memory
/// ([`ENDED`]).
#[cfg(feature = "diagnostics")]
fn count_instances(described: &[[u32; 16]], table: &[u64], offsets: &[u32]) {
    let (mut with, mut without) = (0u64, 0u64);
    let mut unnamed: Vec<u64> = Vec::new();
    for d in described {
        let bottom = u64::from(d[14]) | u64::from(d[15]) << 32;
        if bottom == 0 {
            continue;
        }
        // (the table's title addresses are sorted, as the pass searches them)
        let (mut lo, mut hi) = (0, offsets.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if table[2 * mid] < bottom {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo < offsets.len() && table[2 * lo] == bottom {
            if offsets[lo] != NONE {
                with += 1;
            } else {
                without += 1;
            }
        } else {
            unnamed.push(bottom);
        }
    }
    POS[X_WITH].fetch_add(with, Ordering::Relaxed);
    POS[X_WITHOUT].fetch_add(without, Ordering::Relaxed);
    if !unnamed.is_empty() {
        let n = self::with(&ENDED, |e| unnamed.iter().filter(|a| e.contains_key(a)).count());
        C[C_NAMED_ENDED].fetch_add(n as u64, Ordering::Relaxed);
    }
}

/// The active intervals are disjoint; only the nearest predecessor and
/// successor can overlap. A global UAV barrier resets the active set.
pub(super) fn batch_dest_barrier(active: &mut BTreeMap<u64, u64>, (start, end): (u64, u64)) -> bool {
    debug_assert!(start < end);
    let overlaps = active.range(..=start).next_back().is_some_and(|(_, &e)| e > start)
        || active.range(start..end).next().is_some();
    if overlaps {
        active.clear();
    }
    active.insert(start, end);
    overlaps
}

/// A TLAS consumes BLAS memory that is not represented by its own output
/// interval. A mixed batch therefore needs a barrier when changing kind,
/// even if the output intervals are disjoint. Homogeneous batches retain
/// the existing overlap-only policy.
fn batch_build_barrier(active: &mut BTreeMap<u64, u64>, active_top: &mut Option<bool>, dest: (u64, u64), top: bool) -> bool {
    let mixed = active_top.is_some_and(|previous| previous != top);
    if mixed {
        active.clear();
    }
    *active_top = Some(top);
    batch_dest_barrier(active, dest) || mixed
}

#[cfg(test)]
#[test]
fn mixed_builds_order_blas_reads_and_writes_even_with_disjoint_destinations() {
    let mut active = BTreeMap::new();
    let mut kind = None;
    for (range, top, expected) in [
        ((0, 256), false, false),
        ((256, 512), false, false),
        ((512, 768), true, true),
        ((768, 1024), true, false),
        ((512, 768), true, true),
        ((1024, 1280), false, true),
        ((0, 256), false, false),
    ] {
        assert_eq!(batch_build_barrier(&mut active, &mut kind, range, top), expected);
    }
}

#[cfg(test)]
#[test]
fn reused_position_range_orders_writes_but_neighbors_do_not() {
    let mut active = BTreeMap::new();
    assert!(!batch_dest_barrier(&mut active, (0, 256)));
    assert!(!batch_dest_barrier(&mut active, (256, 512)));
    assert!(batch_dest_barrier(&mut active, (0, 256)));
    assert!(!batch_dest_barrier(&mut active, (256, 512)));
    assert!(batch_dest_barrier(&mut active, (128, 384)));
}

pub(super) fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    }
}

#[cfg(test)]
mod array_identity_tests {
    use super::*;

    #[test]
    fn competing_candidates_keep_the_first_range_until_release() {
        let mut a = BTreeMap::new();
        let first = Arc::new((1, 32u64));
        let second = Arc::new((2, 64u64));
        let len = |r: &Arc<(i32, u64)>| r.1;
        assert_eq!(claim_array(&mut a, 10, 16, None, len), Ok(None));
        assert!(Arc::ptr_eq(&claim_array(&mut a, 10, 16, Some(&first), len).unwrap().unwrap(), &first));
        assert!(Arc::ptr_eq(&claim_array(&mut a, 10, 16, Some(&second), len).unwrap().unwrap(), &first));
        assert_eq!(claim_array(&mut a, 10, 48, Some(&second), len), Err(()));
        assert!(Arc::ptr_eq(a.get(&10).unwrap(), &first));
        a.remove(&10);
        assert!(Arc::ptr_eq(&claim_array(&mut a, 10, 48, Some(&second), len).unwrap().unwrap(), &second));
    }
}
