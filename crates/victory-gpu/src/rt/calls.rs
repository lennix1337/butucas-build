//! The title's build, rehydrate and copy calls as the layer sees them: `built`, `rehydrated`,
//! `copied` write down a `Job` (and its post-build asks); the lease and compaction tests are here.
//! Runs on the title's threads (the list recording threads); it only writes down.
//! Must not build here: the jobs are recorded at the list's translation (`record.rs`).
//! Neighbours: `describe.rs` (turns a description into a job), `record.rs`, `structures.rs`.

use super::*;

// ---- the hooks ----

/// Reads a `T` of title memory.
pub(super) fn read<T: Copy + Default>(at: u64) -> Option<T> {
    if at == 0 {
        return None;
    }
    let mut v = T::default();
    // SAFETY: `v` is plain data of that many bytes.
    let bytes = unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_into(at as *const u8, bytes).then_some(v)
}

/// One structure of a call, as the host builds it.
pub(super) struct Job {
    pub(super) dest: u64,
    pub(super) top: bool,
    pub(super) flags: u32,
    pub(super) count: u32,
    /// Bottom level: the geometry descriptions (host addresses).
    pub(super) geometries: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    /// Bottom level: packed index buffers to decode (geometry, source, triangles, corner swap, bytes).
    pub(super) decodes: Vec<(usize, (u64, u64), u32, bool, u32)>,
    /// Bottom level: quantised positions (vertex format 16) to decode (geometry, source of the
    /// header and vertices, vertices, stride).
    pub(super) positions: Vec<(usize, (u64, u64), u32, u32)>,
    /// Bottom level: each geometry's 3x4 transform (geometry, title address, its 48 bytes as
    /// read at the call), put in the list's upload memory where the build reads it
    /// ([`place_transforms`]). The title writes a transform only where it makes the record
    /// that holds it (`rt_MakeBvhRecord_Prebuild`, `rt_make_blob_bvh_record`,
    /// `rt_bvh_record_copy`), before it hands the record to the call, in memory of the
    /// coherent heap no object holds; nothing on the GPU but the builder reads it.
    pub(super) transforms: Vec<(usize, u64, [u32; 12])>,
    /// Top level: the title's instance array (host address, its bias from 16 bytes).
    pub(super) instances: Option<(u64, u32)>,
    /// Top level: its instance array's range ([`instance_array`]).
    pub(super) array: Option<Arc<Range>>,
    /// The host's sizes of the structure, built in full ([`size_job`]).
    pub(super) info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    /// A build's: the [`Block`] its destination lies in ([`placed`]). `None` for a rehydrate's
    /// (a prebuilt structure, in a [`Slab`]).
    pub(super) block: Option<ID3D12Resource>,
    /// A build's in a reserved block: the span of its destination's bytes, and the bytes it was
    /// taken for ([`placed`]).
    pub(super) span: Option<(Arc<Span>, u64)>,
    /// Where the title asks for the structure's compacted size (its post-build
    /// descriptions' destinations).
    pub(super) posts: Vec<u64>,
    /// Its place in the order of the title's calls ([`Ticket`]).
    pub(super) ticket: Option<Ticket>,
    /// Top level: the title's instance descriptions as read at the call, for the report.
    #[cfg(feature = "diagnostics")]
    pub(super) described: Vec<[u32; 16]>,
    /// Bottom level: where each geometry's triangles are in title memory, for the report.
    #[cfg(feature = "diagnostics")]
    pub(super) sources: Vec<Source>,
}

/// In place of the DLL's `BuildRaytracingAccelerationStructureBatched2X(list, count, descs)`:
/// the title's asks for compacted sizes (the descriptions' post-build information) are
/// answered from the host structures.
///
/// Each structure is built at its destination, in the block of the title's structure memory
/// it lies in, when its host size fits the range the title gave it ([`placed`], decided here,
/// where no lock of the layer is held: the arena's entries take a lock of the title's).
pub(crate) fn built(list: usize, count: u32, descs: *const u8) {
    let Some(ready) = ready() else { return };
    C[C_CALL_BUILDS].fetch_add(1, Ordering::Relaxed);
    let count = u64::from(count.min(4096));
    // Every description's scratch address (+0x28): each build's range ends where the next of
    // the call begins.
    let mut jobs = Vec::new();
    for i in 0..count {
        let d = descs as u64 + i * 80;
        let Some(dest) = read::<u64>(d).filter(|&a| a != 0) else { continue };
        // Keep release events from the first observed destination, before any
        // description, prebuild or guest allocation query can delay admission.
        let reservation = PlacementReservation::take(dest);
        let posts = post_asks(d);
        if let Some(mut job) = job(dest, d + 8) {
            job.posts = posts;
            size_job(ready, &mut job);
            // An update writes where its source stands and needs the source's bytes (D3D12: "the
            // memory requirement for the output acceleration structure is the same as in the
            // input"), not a full build's: the title updates a compacted structure in the range
            // it allocated at the compacted size. An update with no structure to update needs a
            // full build's.
            let standing = (job.flags & 0x20 != 0)
                .then(|| {
                    // (a build of an earlier call may not be recorded yet)
                    let coming = pending_at(dest).filter(|c| c.top == job.top && c.updatable).map(|c| c.size);
                    let mapped = map().as_ref().and_then(|m| m.get(&dest)).filter(|s| s.top == job.top && s.updatable).map(|s| s.size);
                    coming.or(mapped)
                })
                .flatten();
            // Nothing stands to update: this layer never built it, or refused or ended it. The
            // title does not know and goes on updating in place (its source is its destination),
            // and an update without a source is refused at the recording, so the structure
            // stayed missing for good. It is built in full from the same inputs, where a full
            // build has room ([`placed`], else a range of ours), and updates go on from it.
            // `VICTORY_RT_UPDATE_BUILDS=0`: as before, the update is refused.
            let (need, what) = match standing {
                Some(size) => (size, "an update"),
                None if job.flags & PERFORM_UPDATE != 0 => (job.info.ResultDataMaxSizeInBytes, "an update with no structure, a full build"),
                None => (job.info.ResultDataMaxSizeInBytes, "a build"),
            };
            // (after `what`: a refusal here still says it was an update)
            if job.flags & PERFORM_UPDATE != 0 && standing.is_none() && crate::toggled!("VICTORY_RT_UPDATE_BUILDS") {
                job.flags &= !PERFORM_UPDATE;
                C[C_UPDATE_WITHOUT].fetch_add(1, Ordering::Relaxed);
            }
            match placed(dest, need) {
                Ok((block, span)) => {
                    job.block = Some(block);
                    job.span = span.map(|s| (s, need));
                }
                // A known guest allocation is too small for this host BLAS.
                // The list worker reserves the slab range, or reuses its
                // exact standing lease; no new allocation on this thread.
                Err(PlacementFailure::TooSmall(_)) if !job.top && lease_fallback_enabled() && need != 0
                    && (lease_build_enabled() || map().as_ref().and_then(|m| m.get(&dest)).is_some_and(|s| !s.top && s.lease.is_some())) => {}
                Err(why) => {
                    match why {
                        PlacementFailure::TooSmall(range) => no_room(dest, need, Some(range), what),
                        PlacementFailure::Unplaced => lost(dest, "its address is in no range the title handed out"),
                        PlacementFailure::Span => lost(dest, "no memory to map its range"),
                    }
                    reservation.refuse();
                    continue;
                }
            }
            let updatable = job.flags & 0x1 != 0;
            let Some(ticket) = reservation.promote(need, job.top, updatable) else { continue };
            job.ticket = Some(ticket);
            jobs.push(job);
        } else {
            reservation.refuse();
        }
    }
    record(list, jobs, false);
}

/// The compacted-size asks of the 80-byte build description at `d`: its post-build
/// descriptions (count at +0x30, pointer at +0x38; each D3D12's 16 bytes, the destination
/// then the info type). Asks of another type are counted and not answered (the first of each
/// type said once).
fn post_asks(d: u64) -> Vec<u64> {
    let (Some(n), Some(at)) = (read::<u32>(d + 0x30), read::<u64>(d + 0x38)) else { return Vec::new() };
    let mut asks = Vec::new();
    for p in 0..u64::from(n.min(16)) {
        let (Some(dest), Some(kind)) = (read::<u64>(at + p * 16), read::<u32>(at + p * 16 + 8)) else { continue };
        if dest == 0 {
            continue;
        }
        if kind == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE.0 as u32 {
            C[C_POST_ASKED].fetch_add(1, Ordering::Relaxed);
            asks.push(dest);
            continue;
        }
        C[C_POST_OTHER_TYPE].fetch_add(1, Ordering::Relaxed);
        static SAID: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.contains(&kind) {
            said.push(kind);
            tracing::warn!(
                kind,
                dest = format_args!("{dest:#x}"),
                "host ray tracing: the title asks for post-build information of a type other \
                 than the compacted size; not answered"
            );
        }
    }
    asks
}

/// In place of the DLL's `RehydrateRaytracingAccelerationStructureBatched2X(list, count, descs,
/// cpu)`: full builds from the descriptions' inputs. Diagnostics builds also count the opaque
/// bits of the dehydrated leaves against the geometries' flags ([`leaf_flags`]).
pub(crate) fn rehydrated(list: usize, count: u32, descs: *const u8, cpu: *const u64) {
    let Some(ready) = ready() else { return };
    C[C_CALL_REHYDRATES].fetch_add(1, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = cpu;
    let mut jobs = Vec::new();
    // Keep each destination's epoch from its first observed address, even
    // while the other descriptions in the batch are read.
    let dests: Vec<(u64, u64, u64, PlacementReservation)> = (0..u64::from(count.min(4096)))
        .filter_map(|i| {
            let d = descs as u64 + i * 48;
            read::<u64>(d).filter(|&a| a != 0).map(|dest| (i, d, dest, PlacementReservation::take(dest)))
        })
        .collect();
    // A rehydrate where a structure stands: the title rehydrates a blob again while its
    // resource is loaded (or names one where its memory was not seen taken back).
    let over = map().as_ref().map_or(0, |m| dests.iter().filter(|e| m.contains_key(&e.2)).count());
    C[C_REHYDRATE_OVER].fetch_add(over as u64, Ordering::Relaxed);
    for (i, d, dest, reservation) in dests {
        #[cfg(not(feature = "diagnostics"))]
        let _ = i;
        if let Some(mut job) = job(dest, d + 8) {
            job.flags = effective_build_flags(job.top, job.flags & !PERFORM_UPDATE);
            size_job(ready, &mut job);
            #[cfg(feature = "diagnostics")]
            leaf_flags(&job, d, cpu as u64, i);
            let (size, updatable) = (job.info.ResultDataMaxSizeInBytes, job.flags & 0x1 != 0);
            let Some(ticket) = reservation.promote(size, job.top, updatable) else { continue };
            job.ticket = Some(ticket);
            jobs.push(job);
        } else {
            reservation.refuse();
        }
    }
    record(list, jobs, true);
}

/// In place of the DLL's `CopyRaytracingAccelerationStructure(list, dest, source, mode)`: a
/// The console DLL records work only in the compacting mode (D3D12's, 1).
/// A compaction needs a recorded source built with ALLOW_COMPACTION and a destination
/// of its compacted size, or of the source's size where that size is not known
/// ([`copied`]). Refusal does not restore fidelity; in particular, never substitute CLONE.
fn compact_copy_mode(mode: u32) -> bool {
    mode == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT.0 as u32
}

/// VICTORY_RT_HOST_LEASE_FALLBACK: off in code; a known undersized BLAS
/// allocation may use the existing slab allocator. TLAS addresses are not
/// relocated: heap views do not retain an independent top-level lease.
pub(super) fn lease_fallback_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("VICTORY_RT_HOST_LEASE_FALLBACK").is_some_and(|v| v == "1"))
}

/// VICTORY_RT_HOST_BLAS_LEASE_BUILD=1 (off): admit a new full BLAS in a slab
/// if its known guest allocation is too small. Reusing an existing lease
/// is a correctness fix and continues to use the original fallback switch.
pub(super) fn lease_build_enabled() -> bool {
    crate::asked_for!("VICTORY_RT_HOST_BLAS_LEASE_BUILD")
}

pub(crate) fn copied(list: usize, dest: u64, source: u64, mode: u32) {
    let Some(ready) = ready() else { return };
    C[C_CALL_COPIES].fetch_add(1, Ordering::Relaxed);
    if !compact_copy_mode(mode) {
        C[C_COPY_OTHER_MODE].fetch_add(1, Ordering::Relaxed);
        return;
    }
    // Keep release events from the start of this call, including across
    // range_at/handed_out. Do not publish a Coming before placement succeeds.
    let reservation = PlacementReservation::take(dest);
    // MAP -> PENDING: capture a single source identity, not a size from one
    // generation and flags from another. No map lock over title allocation.
    let sized = {
        let m = map();
        let p = pending();
        match m.as_ref().and_then(|m| m.get(&source)) {
            Some(from) => {
                let now = from.copy_source();
                CompactTicket::capture(now, p.source_unsettled(source, from.generation), || from.compacted_size())
                    .or_else(|why| {
                        // The compacted size is not known for the source as the title's order has it:
                        // a build or update of it waits for its list's translation (a list with work of
                        // ours is translated at its submission), or the card's answer has not landed.
                        // A refusal here lost the structure: the title frees the source two frames
                        // on, whether the copy was made or not. A compacted structure is never larger
                        // than its source (D3D12), so it is compacted into a range of that size.
                        if why != C_COMPACT_UNREAD || now.top {
                            return Err(why);
                        }
                        let bytes = now.size.max(p.coming.get(&source).map_or(0, |c| c.size));
                        COMPACTED_BOUND.fetch_add(1, Ordering::Relaxed);
                        Ok(CompactTicket { source: CopySource { size: bytes, ..now }, bytes })
                    })
            }
            None if p.coming.contains_key(&source) => Err(C_COMPACT_UNREAD),
            None => Err(C_COPY_WITHOUT),
        }
    };
    // (the overlap is looked at below, against the range written: the title's own range at
    // `dest` is of the compacted size, which may end where the source begins)
    let compact = match sized {
        Ok(compact) if dest != source => compact,
        other => {
            C[other.err().unwrap_or(C_COPY_WITHOUT)].fetch_add(1, Ordering::Relaxed);
            lost(dest, match other {
                Err(C_COMPACT_UNFLAGGED) => "compaction of a source built without it",
                Err(C_COMPACT_UNREAD) => "compaction of a source not recorded yet",
                Err(_) => "compaction of a source that is not there",
                Ok(_) => "compaction onto its own source",
            });
            reservation.refuse();
            return;
        }
    };
    let size = compact.bytes;
    // Earlier TLAS instances may still name a standing destination's host
    // VA. Preserve that VA; never migrate an existing placed BLAS or TLAS.
    let lease_fallback = lease_fallback_enabled() && !compact.source.top;
    let destination = map().as_ref().and_then(|m| m.get(&dest))
        .map(|s| (s.generation, s.top, s.lease.clone()));
    let destination_generation = destination.as_ref().map(|s| s.0);
    let placement = placed(dest, size);
    let known = matches!(&placement, Ok(_) | Err(PlacementFailure::TooSmall(_)));
    let too_small = match &placement {
        Err(PlacementFailure::TooSmall(range)) => Some(*range),
        _ => None,
    };
    let standing_lease = destination.as_ref().and_then(|s| s.2.as_ref());
    let backing = if lease_fallback && known && standing_lease.is_some() {
        standing_lease.filter(|l| l.len >= size && destination.as_ref().is_some_and(|s| !s.1))
            .map(|l| (l.resource.clone(), None, Some(l.clone()), l.gpu))
    } else {
        match placement {
            Ok((block, span)) => Some((block, span, None, dest)),
            Err(PlacementFailure::TooSmall(_)) if lease_fallback && destination.is_none() =>
                Lease::take(size).map(|l| {
                    let l = Arc::new(l);
                    (l.resource.clone(), None, Some(l.clone()), l.gpu)
                }),
            Err(_) => None,
        }
    };
    let Some((block, span, dest_lease, dest_gpu)) = backing else {
        match too_small {
            Some(range) => no_room(dest, size, Some(range), "a compaction copy"),
            None => lost(dest, "compaction with no place for its destination"),
        }
        reservation.refuse();
        return;
    };
    if !compact.disjoint(dest_gpu) {
        C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
        lost(dest, "compaction onto its own source");
        reservation.refuse();
        return;
    }
    let Some(ticket) = reservation.promote(size, compact.source.top, compact.source.updatable) else {
        // A later observed release/replacement already ended this call's
        // destination. Do not erase or overwrite that newer record.
        C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
        return;
    };
    drop(reservation);
    let kept = Sent((block, span, dest_lease, dest_gpu));
    let done = crate::list::external(list as crate::object::This, Box::new(move |l: &HostList| {
        let (block, span, dest_lease, dest_gpu) = kept.take();
        let mut changed = false;
        let mut m = map();
        let m = m.get_or_insert_with(BTreeMap::new);
        if ticket.ended() {
            return false;
        }
        // (a list of the title's after this one was translated before it: [`behind_takes`])
        let behind = m.get(&dest).is_some_and(|s| s.generation > ticket.epoch);
        if behind && !m.get(&dest).is_some_and(|s| behind_takes(s, compact.source.top, &block, dest_gpu, &dest_lease)) {
            BUILT_BEHIND[1].fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let refused = |m: &mut BTreeMap<u64, Structure>, why: &'static str| {
            if !behind {
                lost(dest, why);
                gone(m, dest);
            }
            false
        };
        let current = m.get(&dest);
        if lease_fallback && (dest_lease.is_some() || current.is_some_and(|s| s.lease.is_some()))
            && current.map(|s| s.generation) != destination_generation
        {
            C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
            return refused(m, "compaction whose destination another recording took");
        }
        let Some(from) = m.get(&source) else {
            C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
            return refused(m, "compaction whose source was gone by its list's translation");
        };
        let top_source = from.top_backing.as_ref().and_then(|b| b.copy_source((from.incarnation, from.generation)));
        // A bottom level updated since the call is still the one the copy reads: an update is in
        // place, and one the title recorded before the copy was allowed for above. One the title
        // gave back since its call is another, whatever stands at the address by now. A top level
        // keeps the exact identity.
        let valid = if from.top {
            let p = pending();
            top_source.is_some()
                && compact.matches(from.copy_source(), p.source_unsettled(source, from.generation), || from.compacted_size())
        } else {
            let released = pending().released_since(source, ticket.epoch);
            !released && compact.same_place(from.copy_source(), || from.compacted_size())
        };
        if !valid {
            C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
            return refused(m, "compaction whose source is another structure by its list's translation");
        }
        let (from_gpu, top, holds) = (from.gpu, from.top, from.holds.clone());
        // A compacted structure takes updates as its source did (D3D12 keeps in it what an
        // update needs while ALLOW_UPDATE is set, and an update's output needs its input's
        // bytes: the title updates it in place, in the range of the compacted size) and is not
        // compacted again.
        let updatable = from.updatable;
        let layout = from.layout.clone();
        let (from_resource, from_span) = (from.resource.clone(), from.span.clone());
        // A rehydrated source occupies a lease inside a slab. Keeping the
        // slab's resource alone does not prevent that interval from being
        // handed to another structure after the source leaves MAP.
        // Its recording generation was checked against the title call above.
        let from_lease = from.lease.clone();
        let (from_range, ranges) = (from.range.clone(), from.ranges.clone());
        let geometry_payload = from.geometry_payload;
        let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else {
            return refused(m, "compaction on a list without ray tracing");
        };
        let (resource, gpu) = (block, dest_gpu);
        // The copy's positions: the destination's own range again where it holds them, else a
        // new one.
        // Exact source generation and post-build receipt were verified above.
        // VICTORY_RT_COMPACT_PAYLOAD=1: omit unused capacity, not actual
        // geometry. TLAS arrays keep their full stable allocation policy.
        let trim = !top && crate::switch::rt_compact_payload();
        let copy_bytes = from_range.as_ref().map(|f| {
            if trim && !f.array {
                geometry_payload.and_then(|p| p.rounded(f.len)).unwrap_or(f.len)
            } else {
                f.len
            }
        });
        let range = from_range.as_ref().zip(copy_bytes).and_then(|(f, bytes)| {
            if top {
                // A later build must use this compaction's array too.
                if !f.array { return None; }
                array_for_ticket(&ticket, f.len, || allocate(f.len, 0, true))
            } else {
                if f.array { return None; }
                let own = m.get(&dest).and_then(|s| s.reusable_geometry(&resource, gpu, bytes));
                let triangles = geometry_payload.map_or(f.triangles, |p| p.triangles);
                own.or_else(|| if behind { None } else { allocate(bytes, triangles, false) })
            }
        });
        if behind && range.is_none() && from_range.is_some() {
            // The later one's triangles lie elsewhere, and its mark would vouch for them.
            BUILT_BEHIND[1].fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if top && range.is_none() {
            // No room for the instance array: no host structure.
            return refused(m, "no room for its instance array");
        }
        l.note_rt_write();
        l.used_pipeline("[layer: host ray-tracing compaction]");
        // SAFETY: an open list; both structures live while the list holds them.
        unsafe {
            l4.ResourceBarrier(&[uav_barrier()]);
            l4.CopyRaytracingAccelerationStructure(gpu, from_gpu, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT);
        }
        #[cfg(feature = "diagnostics")]
        crate::replay::record::structure(&l.list, gpu, size, top);
        #[cfg(feature = "aftermath")]
        crate::aftermath::note(format_args!(
            "copy list={:x} dest={dest:x} gpu={gpu:x} size={size:x} source={source:x} from={from_gpu:x} top={top} epoch={} lease={}",
            l.list.as_raw() as usize, ticket.epoch, dest_lease.is_some(),
        ));
        C[C_COMPACTED].fetch_add(1, Ordering::Relaxed);
        if dest_lease.is_some() {
            C[C_LEASE_COPY].fetch_add(1, Ordering::Relaxed);
        }
        C[C_COMPACTED_FROM].fetch_add(compact.source.size, Ordering::Relaxed);
        C[C_COMPACTED_TO].fetch_add(size, Ordering::Relaxed);
        if let (Some(f), Some(r), Some(bytes)) = (&from_range, &range, copy_bytes) {
            let copies = &ready.copies;
            copies.copy.bind(l);
            let quads = (bytes / 16) as u32;
            POS[X_COMPACT_BYTES_AVOIDED].fetch_add(f.len - bytes, Ordering::Relaxed);
            let groups = quads.div_ceil(64).clamp(1, MOST_GROUPS);
            // SAFETY: an open list; the pool lives as long as the process, both ranges while
            // the list holds them.
            unsafe {
                let constants = [f.at as u32, r.at as u32, quads, groups * 64];
                l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootUnorderedAccessView(1, copies.gpu);
                l.list.Dispatch(groups, 1, 1);
            }
            l.hold(Box::new([f.clone(), r.clone()]));
            changed = true;
            POS[X_COPIED].fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: an open list.
        unsafe { l4.ResourceBarrier(&[uav_barrier()]) };
        l.keep(&from_resource);
        l.keep(&resource);
        keep_span(l, &from_span);
        keep_span(l, &span);
        if let Some(lease) = from_lease {
            l.hold(Box::new(lease));
        }
        if let Some(lease) = &dest_lease {
            l.hold(Box::new(lease.clone()));
        }
        // Source TLAS references remain valid even if both MAP entries end
        // before submission or completion of this copying list.
        if let Some(h) = &holds { keep_holds(l, h); }
        if let Some(r) = &ranges { keep_position_owner(l, r); }
        let geometry_payload = range.as_ref().filter(|r| !r.array).and(geometry_payload);
        let mark = if top {
            None
        } else if behind {
            m.get(&dest).and_then(|s| s.mark.clone())
        } else {
            super::marks::Mark::take()
        };
        super::marks::write(l, &ready.marks, mark.as_slice());
        let mut made = Structure {
            generation: ticket.epoch,
            incarnation: ticket.epoch,
            resource,
            gpu,
            size,
            lease: dest_lease,
            span,
            top,
            updatable,
            layout,
            holds,
            top_backing: None,
            range,
            geometry_payload,
            ranges,
            compactable: false,
            compacted: None,
            updated: None,
            last_update: false,
            sized: ticket.epoch,
            mark,
            before: None,
        };
        if behind {
            BUILT_BEHIND[0].fetch_add(1, Ordering::Relaxed);
            if top && let Some(s) = m.get(&dest) {
                made.stand_behind(s);
                l.keep_rt_top(TopBuild::new(dest, &made, top_source));
            }
            return changed;
        }
        put(m, dest, made);
        if top && let Some(s) = m.get(&dest) {
            l.keep_rt_top(TopBuild::new(dest, s, top_source));
        }
        C[C_COPIES].fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        if top {
            with(&TOPS, |m| {
                if let Some(d) = m.get(&source).cloned() {
                    m.insert(dest, d);
                }
            });
        } else {
            with(&MADE, |m| {
                let geometries = m.get(&source).map(|f| f.geometries.clone()).unwrap_or_default();
                m.insert(dest, Made { how: format!("copied from {source:#x}"), geometries });
            });
        }
        changed
    }));
    if !done {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
        lost(dest, "compaction on a list that is not ours");
    }
}

#[cfg(test)]
mod copy_lease_tests {
    use super::{Arc, Mutex, Runs};

    // CPU model of Lease::drop using the same slab free-run allocator.
    // No D3D12 resource or actual flight is created here.
    struct LeaseModel {
        free: Arc<Mutex<Runs>>,
        at: u64,
        len: u64,
    }

    impl Drop for LeaseModel {
        fn drop(&mut self) {
            self.free.lock().unwrap().give(self.at, self.len);
        }
    }

    #[test]
    fn copying_a_prebuilt_structure_pins_its_interval_until_list_release() {
        let free = Arc::new(Mutex::new(Runs::new(768)));
        let source_at = free.lock().unwrap().take(256).unwrap();
        let neighbor = free.lock().unwrap().take(256).unwrap();
        assert_eq!((source_at, neighbor), (0, 256));
        let source = Arc::new(LeaseModel { free: free.clone(), at: source_at, len: 256 });
        // The map and the copying list each own the lease. A retained slab
        // resource without this second Arc would not protect the interval.
        let list: Vec<Box<dyn std::any::Any + Send>> = vec![Box::new(source.clone())];
        drop(source);
        assert_eq!(free.lock().unwrap().take(256), Some(512));
        assert_eq!(free.lock().unwrap().take(256), None);
        drop(list);
        assert_eq!(free.lock().unwrap().take(256), Some(source_at));
        assert_eq!(free.lock().unwrap().take(256), None);
    }
}

#[cfg(test)]
mod compact_ticket_tests {
    use super::*;

    #[test]
    fn exact_update_layout_rejects_incompatible_host_inputs() {
        let triangle = |vertices, indices, stride, index_format, transform, flags, address| D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: flags,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: transform,
                    IndexFormat: index_format,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: indices,
                    VertexCount: vertices,
                    IndexBuffer: address,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: address + 256, StrideInBytes: stride },
                },
            },
        };
        let geom = |address| triangle(9, 9, 12, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE, address);
        let base = UpdateLayout::capture(false, 0x05, 1, &[geom(0x1000)]).unwrap();
        let compatible = |flags, count, g: &[D3D12_RAYTRACING_GEOMETRY_DESC]| {
            UpdateLayout::compatible(Some(&base), UpdateLayout::capture(false, flags, count, g).as_ref())
        };
        assert!(compatible(0x25, 1, &[geom(0x2000)]));
        assert!(!compatible(0x29, 1, &[geom(0x2000)]));
        assert!(!compatible(0x25, 2, &[geom(0x2000), geom(0x3000)]));
        for alt in [
            triangle(10, 9, 12, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE, 0x2000),
            triangle(9, 6, 12, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE, 0x2000),
            triangle(9, 9, 16, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE, 0x2000),
            triangle(9, 9, 12, DXGI_FORMAT_R32_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE, 0x2000),
            triangle(9, 9, 12, DXGI_FORMAT_R16_UINT, 0x3000, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE, 0x2000),
            triangle(9, 9, 12, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_NONE, 0x2000),
        ] {
            assert!(!compatible(0x25, 1, &[alt]));
        }
        let top = UpdateLayout::capture(true, 1, 5, &[]).unwrap();
        assert!(UpdateLayout::compatible(Some(&top), UpdateLayout::capture(true, 0x21, 5, &[]).as_ref()));
        assert!(!UpdateLayout::compatible(Some(&top), UpdateLayout::capture(true, 0x21, 6, &[]).as_ref()));
        assert!(!UpdateLayout::compatible(Some(&base), Some(&top)));
        assert!(!UpdateLayout::compatible(None, Some(&base)));
        let not_updatable = UpdateLayout::capture(true, 0, 5, &[]).unwrap();
        assert!(!UpdateLayout::compatible(Some(&not_updatable), Some(&not_updatable)));
    }

    #[test]
    fn destination_barrier_matches_all_active_intervals() {
        let mut active = BTreeMap::new();
        let mut reference = Vec::<(u64, u64)>::new();
        // Includes touching ends, containment, exact reuse, predecessor and
        // successor overlaps, and a reset that retires all earlier ranges.
        for range in [(8, 12), (12, 16), (0, 4), (4, 8), (2, 3), (12, 16), (9, 13), (9, 13), (0, 20), (20, 24)] {
            let expected = reference.iter().any(|&(a, b)| a < range.1 && range.0 < b);
            assert_eq!(batch_dest_barrier(&mut active, range), expected);
            if expected { reference.clear(); }
            reference.push(range);
            assert_eq!(active.len(), reference.len());
        }
        let mut rng = 7u64;
        for _ in 0..4096 {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            let start = (rng >> 32) % 512;
            let range = (start, start + 1 + (rng & 15));
            let expected = reference.iter().any(|&(a, b)| a < range.1 && range.0 < b);
            assert_eq!(batch_dest_barrier(&mut active, range), expected);
            if expected { reference.clear(); }
            reference.push(range);
        }
    }

    fn source() -> CopySource {
        CopySource { generation: 42, gpu: 0x1000, size: 0x800, top: false, updatable: true, compactable: true }
    }

    #[test]
    fn only_current_compactable_generation_and_exact_size_can_record() {
        let from = source();
        let ticket = CompactTicket::capture(from, false, || Some(0x400)).unwrap();
        assert_eq!(ticket.bytes, 0x400);
        assert!(ticket.matches(from, false, || Some(0x400)));
        // Same address and even exactly the same compacted bytes are not
        // sufficient after a new build/update/copy reuses the address.
        for replacement in [
            CopySource { generation: from.generation + 1, ..from },
            CopySource { gpu: from.gpu + 0x800, ..from },
            CopySource { size: from.size + 0x100, ..from },
            CopySource { top: true, ..from },
            CopySource { updatable: false, ..from },
            CopySource { compactable: false, ..from },
        ] {
            assert!(!ticket.matches(replacement, false, || panic!("must reject identity before reading size")));
        }
        assert!(!ticket.matches(from, true, || panic!("pending writer")));
        for size in [None, Some(0), Some(0x200), Some(0x600), Some(0x801)] {
            assert!(!ticket.matches(from, false, || size));
        }
        for size in [None, Some(0), Some(0x801)] {
            assert_eq!(CompactTicket::capture(from, false, || size), Err(C_COMPACT_UNREAD));
        }
        assert_eq!(CompactTicket::capture(from, true, || panic!("pending writer")), Err(C_COMPACT_UNREAD));
        assert_eq!(CompactTicket::capture(CopySource { compactable: false, ..from }, false, || panic!("unflagged")), Err(C_COMPACT_UNFLAGGED));
        assert_eq!(CompactTicket::capture(CopySource { generation: 0, ..from }, false, || panic!("missing generation")), Err(C_COMPACT_UNREAD));
    }

    #[test]
    fn pending_replacement_and_release_cannot_certify_an_old_source() {
        let from = source();
        let at = 0x8000;
        let mut p = Pending::default();
        let ticket = CompactTicket::capture(from, p.source_unsettled(at, from.generation), || Some(0x400)).unwrap();
        p.coming.insert(at, Coming { epoch: 43, size: from.size, top: from.top, updatable: from.updatable });
        assert!(!ticket.matches(from, p.source_unsettled(at, from.generation), || panic!("pending replacement")));
        assert!(!p.source_unsettled(at + 0x1000, from.generation));
        p.coming.remove(&at);
        p.ended.push((at, at + 1, 44));
        assert!(!ticket.matches(from, p.source_unsettled(at, from.generation), || panic!("released source")));
        let replacement = CopySource { generation: 45, ..from };
        assert!(!p.source_unsettled(at, replacement.generation));
        assert!(!ticket.matches(replacement, false, || panic!("new generation")));
        assert!(CompactTicket::capture(replacement, false, || Some(0x400)).is_ok());
    }

    #[test]
    fn absent_or_unwritten_update_size_never_falls_back_to_build_size() {
        let from = source();
        let build = Some(0x400);
        assert_eq!(newest_post(false, build, None), build);
        for update in [None, Some(0), Some(0x801)] {
            assert_eq!(CompactTicket::capture(from, false, || newest_post(true, build, update)), Err(C_COMPACT_UNREAD));
        }
        assert_eq!(CompactTicket::capture(from, false, || newest_post(true, build, Some(0x600))).unwrap().bytes, 0x600);
    }

    #[test]
    fn console_copy_modes_and_nonoverlapping_extent() {
        for mode in 0..16 {
            assert_eq!(compact_copy_mode(mode), mode == 1);
        }
        assert!(!compact_copy_mode(u32::MAX));
        let ticket = CompactTicket::capture(source(), false, || Some(0x400)).unwrap();
        assert!(ticket.disjoint(0xc00));
        assert!(!ticket.disjoint(0xc01));
        assert!(!ticket.disjoint(0x1000));
        assert!(!ticket.disjoint(0x17ff));
        assert!(ticket.disjoint(0x1800));
        assert!(!ticket.disjoint(u64::MAX));
    }

    #[test]
    fn private_post_fence_requires_actual_issue_and_exact_completion() {
        let mut state = PostState::default();
        assert!(!state.land(1)); // no recorded producer was submitted
        assert_eq!(state, PostState::Revoked);
        let mut state = PostState::default();
        assert!(state.reserve());
        assert!(!state.issue()); // no private fence was bound
        assert!(state.bind());
        assert!(state.issue());
        assert!(state.land(1)); // snapshot exactly once
        assert_eq!(state, PostState::Complete);
        assert!(!state.land(1)); // duplicate landing cannot be certified
        assert_eq!(state, PostState::Revoked);
        assert!(!state.land(1));
        // A reservation, or even binding a private fence, is not execution.
        for bound in [false, true] {
            let mut state = PostState::default();
            assert!(state.reserve());
            if bound {
                assert!(state.bind());
            }
            assert!(!state.land(1));
            assert_eq!(state, PostState::Revoked);
        }
    }

    #[test]
    fn replay_and_invalid_private_fence_values_revoke_post_proof() {
        for stage in [PostState::Reserved, PostState::Bound, PostState::Issued, PostState::Complete] {
            let mut state = PostState::default();
            assert!(state.reserve());
            if stage != PostState::Reserved {
                assert!(state.bind());
            }
            if matches!(stage, PostState::Issued | PostState::Complete) {
                assert!(state.issue());
            }
            if stage == PostState::Complete {
                assert!(state.land(1));
            }
            assert_eq!(state, stage);
            assert!(!state.reserve());
            assert_eq!(state, PostState::Revoked);
            assert!(!state.bind());
            assert!(!state.issue());
            assert!(!state.land(1));
        }
        for impossible in [0, 2, u64::MAX] {
            let mut state = PostState::default();
            assert!(state.reserve() && state.bind() && state.issue());
            assert!(!state.land(impossible));
            assert_eq!(state, PostState::Revoked);
            assert!(!state.land(1));
        }
    }
}
