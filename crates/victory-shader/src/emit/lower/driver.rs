//! Builds a `Lower` for one program and drives it: construction from the program and its
//! structure, the attempt loop (`run`) and the per-instruction dispatch (`inst`).
//! It does not decode operands or emit any instruction itself; it calls the neighbours
//! (`valu`, `sop`, `memory`, `image`, `flow`, ...) and the exchange and input helpers.

use super::*;

impl<'a> Lower<'a> {
    pub(super) fn new(x: &'a Parts<'a>, bad: &'a HashMap<Value, Why>, fixed: &'a Fixed) -> Self {
        let p = x.p;
        let mut s = Shader::new(x.native.stage == HwStage::Ps);
        s.inputs = x.inputs.clone();
        s.outputs = x.outputs.clone();
        if x.native.stage == HwStage::Gs {
            // (`run` refuses a program that has none)
            let max_vertices = geometry::max_vertices(p).unwrap_or(0);
            s.geometry = Some(super::super::shader::Geometry { max_vertices });
        }
        // The console's early depth test, where it asks for one and the
        // switch is on (`VICTORY_EARLY_DEPTH`).
        if let StageIo::Ps { db_shader_control, .. } = &x.native.io
            && matches!(
                super::super::early_depth_of(*db_shader_control, &s.outputs, super::super::early_depth()),
                super::super::EarlyDepth::Given | super::super::EarlyDepth::GivenForMemory
            )
        {
            s.flags |= flags::EARLY_DEPTH_STENCIL;
        }
        let insts = || p.blocks.iter().flat_map(|b| &b.insts);
        let writes_uavs = insts().any(|i| {
            let name = i.name();
            // GLOBAL addresses title memory through UAVs; scratch and LDS-backed
            // flat operations do not. Their stores must not all be treated alike.
            (matches!(i.fields, Fields::Image { .. } | Fields::Buffer { .. })
                || (matches!(i.fields, Fields::Flat { lds: false, .. }) && name.starts_with("global_")))
                && (name.contains("store") || name.contains("atomic"))
        });
        marks::begin(x.native);
        let mut console_lanes = false;
        // LDS accesses get a group barrier each (a console wave split in two host waves)
        let mut split_lds = false;
        // with `split_lds`, LDS accesses in lane branches: the blocks every lane runs, and
        // where the host waves meet around those branches (`lds_meetings`)
        let mut lds_meet: Option<(Vec<bool>, Vec<(bool, bool)>)> = None;
        // a console wave64 program in two host waves of 32 (`exchange`)
        let mut exchange: Option<(u32, bool, Vec<bool>)> = None;
        // a console wave64 program in host waves of 32: the LDS dword of `wave_base`'s counter
        let mut halves: Option<u32> = None;
        // console lanes in a group of several host waves: the LDS dword of `wave_base`'s counter
        let mut ticket: Option<u32> = None;
        // its host waves meet per console wave (`with_pair_meetings`): the first counter's dword
        let mut pairs: Option<u32> = None;
        let mut pair_waves = 0;
        // (and only around the LDS accesses whose order counts)
        let mut lds_order = if is_pair_meetings() { lds_order(p, x.st) } else { LdsOrder::default() };
        if let StageIo::Cs(cs) = x.native.io {
            s.threads = Some(cs.threads);
            s.lds_dwords = cs.lds_bytes() / 4;
            // Code reading other lanes needs the console's wave size and
            // lane order; so do lane masks read as numbers, and LDS shared
            // within one wave, where the console compiler leaves out barriers.
            let pieces = from_pieces(x.native);
            // `VICTORY_COMPUTE_IMPLICIT_LOD`: an implicit-level sample reads its quad's
            // coordinates (`quad_gradients`), which needs the console's lanes too. Cube samples
            // keep level 0 but are not told apart here (the kind comes from the descriptor at
            // the sample), so they get the relabelling needlessly; programs that get it only
            // through this are counted ([`super::super::note_compute_implicit_lanes`]).
            let implicit_lod = super::super::compute_implicit_lod()
                && insts().any(|i| {
                    matches!(
                        i.name(),
                        "image_sample"
                            | "image_sample_o"
                            | "image_sample_cl"
                            | "image_sample_b"
                            | "image_sample_b_cl"
                    )
                });
            let other_lanes = insts().any(|i| {
                let n = i.name();
                n.starts_with("ds_swizzle")
                    || n.contains("permute")
                    || n.starts_with("v_permlane")
                    || n.starts_with("v_mbcnt")
                    || matches!(n, "v_readlane_b32" | "v_writelane_b32")
                    || matches!(&i.fields, Fields::Valu(v) if v.dpp.is_some())
                    || reads_mask_as_data(x.st, i)
                    // (only for a program made from pieces: the console
                    // compiler's programs are decided as they were before)
                    || pieces && selects_by_number(x.st, i)
            }) || lane_constant_masks(x.st)
                // (a branch the wave takes together asks the wave)
                || !x.st.wide.is_empty();
            if implicit_lod && !other_lanes {
                super::super::note_compute_implicit_lanes();
            }
            // (the paired form lowers every console wave64 program as a wave of 64)
            console_lanes = implicit_lod || other_lanes || is_paired() && x.native.wave64;
            let mut wave = if x.native.wave64 { 64 } else { 32 };
            let group = cs.threads.iter().product::<u32>();
            let one_wave = group <= wave;
            // A host whose waves are at most 32 lanes (NVIDIA) refuses `WaveSize(64)`. A console
            // wave64 program whose cross-lane code stays inside 32-lane halves – DPP rows,
            // `ds_swizzle`, `v_permlane16` / `v_permlanex16`, which the ISA confines there – runs
            // exactly in waves of 32: the thread relabelling makes each host wave one half of a
            // console wave (lanes 32k..32k+31). Not when it crosses halves (`v_mbcnt`,
            // `v_readlane`, `v_writelane`, `ds_(b)permute`, masks as numbers or lane-constant
            // masks), nor when LDS may be shared within the console wave without barriers (a
            // group over 32 threads with LDS): those still need 64-lane waves.
            if wave == 64 && host_max_wave() == 32 && !is_paired() && (console_lanes || one_wave && s.lds_dwords > 0) {
                let crosses = insts().any(|i| {
                    let n = i.name();
                    n.starts_with("v_mbcnt")
                        || matches!(n, "v_readlane_b32" | "v_writelane_b32")
                        || n.starts_with("ds_permute")
                        || n.starts_with("ds_bpermute")
                        || reads_mask_as_data(x.st, i)
                }) || lane_constant_masks(x.st)
                    || !x.st.wide.is_empty();
                if !crosses && (s.lds_dwords == 0 || group <= 32) {
                    wave = 32;
                } else {
                    // (Groups of several console waves too: each console wave is two host
                    // waves, which exchange through their own pair of dwords.)
                    // LDS the console shares within its one wave without barriers: split into
                    // two waves of 32, a group barrier before every LDS access keeps their order
                    // – where every thread of the group gets there (no lane branch around it,
                    // no guard), else a barrier would hang the group
                    // (with console waves meeting on their own, only the accesses whose order
                    // counts: [`LdsOrder`])
                    let lds = |b: usize, k: usize, i: &Inst| {
                        matches!(i.fields, Fields::Ds { .. })
                            && !(i.name().starts_with("ds_swizzle") || i.name().contains("permute"))
                            && !lds_order.unordered.contains(&(b, k))
                    };
                    if let Some(all) = fixed.whole_blocks(x.st).map(<[bool]>::to_vec) {
                        let ok = p.blocks.iter().enumerate().all(|(b, blk)| {
                            blk.insts.iter().enumerate().all(|(k, inst)| {
                                !lds(b, k, inst) || all.get(b).copied().unwrap_or(false)
                            })
                        });
                        let mut lds_ok = !(s.lds_dwords > 0 && group > 32) || ok;
                        if !lds_ok && let Some(meet) = lds_meetings(p, x.st, &all, &lds_order.unordered) {
                            lds_meet = Some((all.clone(), meet));
                            lds_ok = true;
                        }
                        // Host waves on their own, still stopped by LDS accesses in lane branches:
                        // those no other access can race with ([`LdsOrder`], and one thread's
                        // own, [`single_thread_lds`]) need no meeting.
                        let mut widened = None;
                        if !lds_ok && is_local_waves() {
                            let mut order = super::lds_order(p, x.st);
                            order.unordered.extend(single_thread_lds(p, x.st, cs.threads));
                            if let Some(meet) = lds_meetings(p, x.st, &all, &order.unordered) {
                                lds_meet = Some((all.clone(), meet));
                                lds_ok = true;
                                widened = Some(order);
                            }
                        }
                        if !lds_ok {
                            // (the blocks whose LDS accesses not every lane runs: with the
                            // branches around them taken wave-wide they get their barriers)
                            for (b, blk) in p.blocks.iter().enumerate() {
                                if !all.get(b).copied().unwrap_or(false)
                                    && blk.insts.iter().enumerate().any(|(k, inst)| lds(b, k, inst))
                                {
                                    need(b);
                                }
                            }
                        }
                        if lds_ok {
                            wave = 32;
                            split_lds = s.lds_dwords > 0 && group > 32;
                            if let Some(order) = widened {
                                lds_order = order;
                            }
                            if crosses {
                                // lanes 32..63 are the other host wave: masks, lane reads and lane
                                // numbers go through two exchange dwords past the program's LDS
                                exchange = Some((s.lds_dwords, group <= 32, all));
                                // (host waves on their own use none, `exchange_halves`: not
                                // asked for where they would not fit the host's LDS)
                                // (four with `VICTORY_FIRSTLANE_FUSE`: the dwords of the pair for the
                                // first-lane value follow those of its flag, `exchange_halves2`)
                                let words = if firstlane_fuse() { 4 } else { 2 }
                                    * if trail() { 2 } else { 1 }
                                    * group.div_ceil(64);
                                if !(is_local_waves() && s.lds_dwords + words + 1 > HOST_LDS_DWORDS) {
                                    s.lds_dwords += words;
                                }
                            }
                        }
                    }
                }
                // `VICTORY_WAVE_WHY=1`: why a program keeps 64-lane waves (one line per reason)
                if wave == 64 && crate::asked::diag_set("VICTORY_WAVE_WHY") {
                    let mut why: Vec<&str> = Vec::new();
                    for i in insts() {
                        let n = i.name();
                        let r = if n.starts_with("v_mbcnt") {
                            "v_mbcnt"
                        } else if n == "v_readlane_b32" {
                            "v_readlane"
                        } else if n == "v_writelane_b32" {
                            "v_writelane"
                        } else if n.starts_with("ds_permute") || n.starts_with("ds_bpermute") {
                            "ds_(b)permute"
                        } else if reads_mask_as_data(x.st, i) {
                            "mask as data"
                        } else {
                            continue;
                        };
                        if !why.contains(&r) {
                            why.push(r);
                        }
                    }
                    if lane_constant_masks(x.st) {
                        why.push("lane-constant mask");
                    }
                    if s.lds_dwords > 0 && group > 32 {
                        why.push("LDS in a group over 32");
                        match fixed.whole_blocks(x.st) {
                            None => why.push("an indirect exit"),
                            Some(all) if lds_meetings(p, x.st, all, &lds_order.unordered).is_none() => {
                                why.push("an LDS read and write in one lane-branch region");
                                for line in lds::lds_conflicts(p, x.st, all, &lds_order.unordered) {
                                    super::super::wave_why!("WAVE64-LDS {line}");
                                }
                            }
                            Some(_) => {}
                        }
                    }
                    why.sort_unstable();
                    super::super::wave_why!("WAVE64-WHY group={group} lds={} [{}]", s.lds_dwords > 0, why.join(", "));
                }
            }
            if wave == 32 && x.native.wave64 {
                // console threads go to host waves in the order the waves take them (`wave_base`)
                // (host waves on their own in a program whose LDS fills the host's 32 KiB, in a
                // group of one dimension, whose host waves take consecutive thread indices:
                // `console_thread` reads the index instead of counting waves)
                let linear = is_local_waves() && cs.threads[1] == 1 && cs.threads[2] == 1;
                if !(linear && s.lds_dwords + 1 > HOST_LDS_DWORDS) {
                    halves = Some(s.lds_dwords);
                    s.lds_dwords += 1;
                }
                if is_pair_meetings() && group > 64 && group % 64 == 0 && (split_lds || exchange.is_some()) {
                    // a counter per console wave, then two exchange buffers of four dwords each
                    // `VICTORY_WAVE_BARRIER_CUT` ([`super::super::barrier_cut`]): the exchange buffers
                    // start on a multiple of four dwords, as the counters before them take a
                    // multiple of four ([`Self::exchange_dword`]). The driver makes the two
                    // adjacent stores of `exchange_pairs` for a double sum one 64-bit store, and
                    // with the buffers an odd dword off the first value was lost (a test of a
                    // double sum on the card, 128 threads: the low words of the sum were the
                    // upper half's high words). Off, the layout is as it was.
                    let aligned = super::super::barrier_cut() && super::super::group_sync() != 0;
                    if aligned {
                        s.lds_dwords = s.lds_dwords.next_multiple_of(4);
                    }
                    pairs = Some(s.lds_dwords);
                    pair_waves = group / 64;
                    s.lds_dwords += if aligned { pair_waves.next_multiple_of(4) } else { pair_waves } + 8 * pair_waves;
                }
            } else if console_lanes && group > wave && ticket_on() && !is_paired() {
                // the flat id rounded down is not a host wave's base on every host (#1243)
                ticket = Some(s.lds_dwords);
                s.lds_dwords += 1;
            }
            if console_lanes || one_wave && s.lds_dwords > 0 {
                s.wave_size = Some(wave);
            }
        }
        // The title's barriers a thread of the group may never reach, which
        // leaves the others waiting on the host: those in blocks some lanes
        // do not run, and all of them in a program with a loop closed by a
        // plain jump (a lane still in it at the iteration limit leaves the
        // program there, `abort_block`).
        let fence_only: HashSet<usize> = if insts().any(|i| i.name() == "s_barrier") {
            let order = crate::ir::reverse_postorder(&p.blocks);
            let mut place = vec![usize::MAX; p.blocks.len()];
            for (n, &b) in order.iter().enumerate() {
                place[b] = n;
            }
            let back = |from: usize, to: usize| {
                let at = |b: usize| place.get(b).copied().unwrap_or(usize::MAX);
                at(from) != usize::MAX && at(to) <= at(from)
            };
            let cut_short = x
                .st
                .exits
                .iter()
                .enumerate()
                .any(|(b, e)| matches!(*e, LaneExit::Jump(t) if back(b, t)));
            // (with console waves meeting on their own, a branch one takes wave-wide may be
            // taken another way by the others)
            let all = all_lane_blocks_of(x.st, pairs.is_some());
            (0..p.blocks.len())
                .filter(|&b| p.blocks[b].insts.iter().any(|i| i.name() == "s_barrier"))
                .filter(|&b| {
                    cut_short
                        || all
                            .as_ref()
                            .is_none_or(|all| !all.get(b).copied().unwrap_or(false))
                })
                .collect()
        } else {
            HashSet::new()
        };
        let mut no_barrier = HashSet::new();
        if let StageIo::Ms(ms) = &x.native.io {
            s.prims = x.prims.clone();
            s.threads = Some([ms.threads, 1, 1]);
            s.lds_dwords = ms.lds_bytes.div_ceil(4);
            s.mesh = Some(super::super::shader::Mesh {
                max_vertices: ms.max_vertices,
                max_primitives: ms.max_primitives,
                topology: ms.topology,
            });
            // Barriers order the lanes' LDS accesses; the console's
            // allocation request needs them too, but the host does not. One
            // lane sends that request, and what it dominates (the path for
            // counts out of range) runs in that lane alone, so its barrier
            // would hang the host.
            let order = crate::ir::reverse_postorder(&p.blocks);
            let mut index = vec![usize::MAX; p.blocks.len()];
            for (n, &b) in order.iter().enumerate() {
                index[b] = n;
            }
            let idom = crate::ir::idoms(&p.blocks, &order, &index);
            let alloc: Vec<usize> = (0..p.blocks.len())
                .filter(|&b| {
                    p.blocks[b].insts.iter().any(|i| {
                        i.name() == "s_sendmsg"
                            && matches!(i.fields, Fields::Sopp { imm } if imm & 0xF == GS_ALLOC_REQ)
                    })
                })
                .collect();
            for &b in &order {
                let mut d = b;
                let dominated = loop {
                    if alloc.contains(&d) {
                        break true;
                    }
                    if idom[d] == d || idom[d] == usize::MAX {
                        break false;
                    }
                    d = idom[d];
                };
                if ms.lds_bytes == 0 || dominated {
                    no_barrier.insert(b);
                }
            }
        }
        let mesh_first = mesh_first::Plan::new(x, &mut s);
        Lower {
            s,
            x,
            bad,
            lane_fail: HashMap::new(),
            vals: HashMap::new(),
            floats: HashMap::new(),
            readers: &fixed.readers,
            descriptor_uses: &fixed.descriptor_uses,
            fixed,
            block: vec![None; p.blocks.len()],
            cur: 0,
            bools: HashMap::new(),
            lane_bits: HashMap::new(),
            phi_at: &fixed.phi_at,
            mask_phis: HashMap::new(),
            pending_masks: Vec::new(),
            data_phis: Vec::new(),
            read_phis: HashSet::new(),
            stale: HashSet::new(),
            coherent: HashSet::new(),
            root_copy: None,
            page_there: None,
            ordered: if x.native.stage == HwStage::Ps {
                ordered_section(p)
            } else {
                HashSet::new()
            },
            params: x.res.params.iter().map(|&(v, p, d)| (v, (p, d))).collect(),
            user_data: None,
            user_reads: BTreeMap::new(),
            user_zero: None,
            hidden_zero: None,
            #[cfg(feature = "diagnostics")]
            watch_ran: false,
            #[cfg(feature = "diagnostics")]
            count: (None, None, None),
            #[cfg(feature = "diagnostics")]
            count_groups: Vec::new(),
            samplers: Vec::new(),
            descriptors: x
                .res
                .descriptors
                .iter()
                .map(|d| ((d.site, d.role == Role::Sampler), &d.source))
                .collect(),
            scalar: x.res.scalar.iter().copied().collect(),
            computed_constants: HashSet::new(),
            constant_ends: HashMap::new(),
            ray_queries: HashMap::new(),
            query_loops: super::super::sites::bodies::query_loops(p),
            exports: x.io.exports.iter().map(|e| (e.site, e)).collect(),
            color_outputs: outputs::color_outputs(&x.native.io, &x.outputs, &x.io.exports),
            interps: {
                let mut m: HashMap<Site, &Interp> = x.io.interps.iter().map(|(s, i)| (*s, i)).collect();
                // A first half whose result is also read as data (an f16 second half keeps
                // the other half of its dst, a deferred textured program): evaluated as the pair it
                // starts. Approximate for those other bits (P0 + i P10 on the console); a
                // first half only the second half reads is gone before lowering.
                // Only in the second translation of a program the first
                // one refused for it ([`with_first_half_pairs`]).
                if is_first_half_pairs() && crate::asked::not_zero("VICTORY_FIRST_HALF") {
                    for (_, i) in &x.io.interps {
                        if let Interp::Interpolated { first, .. } = i {
                            for s in first {
                                m.entry(*s).or_insert(i);
                            }
                        }
                    }
                }
                m
            },
            handles: HashMap::new(),
            strides: HashMap::new(),
            edges: HashMap::new(),
            exported: vec![false; p.blocks.len()],
            rpo: vec![usize::MAX; p.blocks.len()],
            tail: vec![None; p.blocks.len()],
            writes_uavs,
            src0: None,
            console_lanes,
            submerged_volume_columns: crate::emit::title_rules::current().submerged_volume_columns,
            submerged_pixel_uv: None,
            split_lds,
            lds_meet,
            local: exchange.is_some() && is_local_waves(),
            met_in_query_loop: None,
            local_ok: false,
            local_any: is_local_any(),
            uniform: match &exchange {
                Some((_, false, all)) if !is_local_waves() => {
                    lane_uniform(p, x.st, all, split_lds && super::super::group_sync() != 0, &lds_order.unstable)
                }
                _ => HashSet::new(),
            },
            own_bits: match &exchange {
                Some((_, false, _)) if !is_local_waves() && own_bits_on() => {
                    super::super::own_bits::find(p, x.st, crate::asked::diag_set("VICTORY_WAVE_WHY"))
                }
                _ => Default::default(),
            },
            exchange,
            clane: None,
            implicit_noted: false,
            pair: None,
            halves,
            ticket,
            wave_base: None,
            wave_rank: None,
            pairs,
            meeting: None,
            lds_unordered: lds_order.unordered.clone(),
            lds_seen: (true, true),
            water_init_seen: HashSet::new(),
            barrier_cut: super::super::barrier_cut() && super::super::group_sync() != 0,
            pair_waves,
            pair_base: None,
            xcolor: 0,
            flat: None,
            mesh_first,
            no_barrier,
            writes_buffers: p.blocks.iter().flat_map(|b| &b.insts).any(|i| {
                let n = i.name();
                (n.contains("store") || n.contains("atomic")) && !n.starts_with("image_store") && !n.starts_with("image_atomic")
            }),
            fence_only,
            half_outputs: half_outputs(&x.native.io, &x.outputs),
            mask_data: match x.native.stage {
                HwStage::Cs => MaskData::Console,
                HwStage::Ps | HwStage::Vs | HwStage::Gs => MaskData::Host,
                _ => MaskData::None,
            },
            mask_ok: false,
            ballots: HashMap::new(),
            balloting: HashSet::new(),
            def_block: &fixed.def_block,
            cur_ir: 0,
            sections: HashMap::new(),
            section_out: HashSet::new(),
            code_table: None,
            counters: HashMap::new(),
            loop_barriers: HashMap::new(),
            abort: None,
            gs: geometry::State::default(),
        }
    }

    /// The dword of the program's code at byte `byte` (a constant table
    /// the compiler appends to the code), as an internal constant array.
    // shortcut: an index outside the table reads its last dword (the
    // console would read whatever memory follows the code).
    pub(super) fn code_dword(&mut self, byte: V) -> Result<V, Why> {
        let (g, base, len) = match self.code_table {
            Some(t) => t,
            None => {
                let first = self
                    .x
                    .res
                    .scalar
                    .iter()
                    .map(|s| s.1)
                    .chain(self.x.res.descriptors.iter().flat_map(|d| {
                        d.source.leaves().into_iter().filter_map(|l| match l {
                            Source::Built { address, .. } => Some(*address),
                            _ => None,
                        })
                    }))
                    .filter(|a| a.param == CODE)
                    .map(|a| a.offset & !3)
                    .min()
                    .ok_or("a code table")?;
                let code = &self.x.native.code;
                let words: Vec<u32> = code
                    .get(first as usize..)
                    .ok_or("a code table past the code")?
                    .chunks(4)
                    .map(|c| {
                        let mut w = [0u8; 4];
                        w[..c.len()].copy_from_slice(c);
                        u32::from_le_bytes(w)
                    })
                    .collect();
                if words.is_empty() {
                    return Err("a code table past the code");
                }
                let elems: Vec<V> = words.iter().map(|&w| self.s.m.i32(w)).collect();
                let arr = self.s.m.array(words.len() as u32, self.s.t.i32);
                let init = self.s.m.aggregate(arr, &elems);
                let g = self.s.m.constant_global("code", init);
                let t = (g, first, words.len() as u32);
                self.code_table = Some(t);
                t
            }
        };
        let c = self.cur;
        let k = self.s.m.i32(base);
        let rel = self.s.m.bin(c, Bin::Sub, byte, k);
        let two = self.s.m.i32(2);
        let index = self.s.m.bin(c, Bin::LShr, rel, two);
        let last = self.s.m.i32(len - 1);
        let over = self.s.m.cmp(c, pred::IUGT, index, last);
        let index = self.s.m.select(c, over, last, index);
        let at = self.s.m.element(c, g, index);
        Ok(self.s.m.load(c, at))
    }

    /// A global memory load (`global_load_*`): from the program's constant
    /// table, or from a root SRV at the address the title sets.
    pub(super) fn flat(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Flat { dst, .. } = &inst.fields else {
            unreachable!()
        };
        self.root_copy = None;
        let name = inst.name();
        if self.scalar.get(&(b, i)).is_some_and(|a| a.param == MEMORY) {
            if self.s.geometry.is_some() {
                return Err("memory by address in a geometry program");
            }
            return self.memory_flat(inst, b, i);
        }
        let rest = name
            .strip_prefix("global_load_")
            .ok_or("a global memory write")?;
        let (n, sub) = match rest {
            "dword" => (1, None),
            "dwordx2" => (2, None),
            "dwordx3" => (3, None),
            "dwordx4" => (4, None),
            "ubyte" => (1, Some((8, false))),
            "sbyte" => (1, Some((8, true))),
            "ushort" => (1, Some((16, false))),
            "sshort" => (1, Some((16, true))),
            _ => return Err(name),
        };
        let a = *self
            .scalar
            .get(&(b, i))
            .ok_or("an untracked global address")?;
        let guard = self.guard(b, i)?;
        let Some(Operand::Vector { reg, .. }) = *dst else {
            return Err("a global load result");
        };
        let c = self.cur;
        let mut off = self.s.m.i32(a.offset);
        for d in [a.dynamic, a.second].into_iter().flatten() {
            let d = self.i32_of(d)?;
            off = self.s.m.bin(c, Bin::Add, off, d);
        }
        let h = if a.param == CODE {
            None
        } else {
            let src = Source::Built {
                address: a,
                bits: 0,
                words: [0, 0],
            };
            if let Some(bias) = self.root_bias(a.param) {
                off = self.s.m.bin(c, Bin::Add, off, bias);
            }
            match self.root_memory(&src, off, guard, false) {
                Some((h, byte)) => {
                    off = byte;
                    Some(h)
                }
                None => Some(self.handle((b, i), &src, false, (11, 0))?),
            }
        };
        let c = self.cur;
        let dword = |l: &mut Self, byte: V| -> Result<V, Why> {
            match h {
                None => l.code_dword(byte),
                Some(h) => {
                    let c = l.cur;
                    let (u, mask, al) = (l.s.m.undef(l.s.t.i32), l.s.m.i8(1), l.s.m.i32(4));
                    let r = l.s.op(
                        c,
                        "rawBufferLoad.f32",
                        Attr::ReadOnly,
                        l.s.t.res_ret,
                        139,
                        &[h, byte, u, mask, al],
                    );
                    let x = l.s.m.extract(c, r, 0);
                    Ok(l.as_int(x))
                }
            }
        };
        for k in 0..n {
            let x = match sub {
                None => {
                    let four = self.s.m.i32(4 * k);
                    let at = self.s.m.bin(c, Bin::Add, off, four);
                    dword(self, at)?
                }
                Some((width, signed)) => {
                    // shortcut: the field is taken not to cross a dword.
                    let (not3, three) = (self.s.m.i32(!3), self.s.m.i32(3));
                    let at = self.s.m.bin(c, Bin::And, off, not3);
                    let w = dword(self, at)?;
                    let byte = self.s.m.bin(c, Bin::And, off, three);
                    let sh = self.s.m.bin(c, Bin::Shl, byte, three);
                    let x = self.s.m.bin(c, Bin::LShr, w, sh);
                    let left = self.s.m.i32(32 - width);
                    let x = self.s.m.bin(c, Bin::Shl, x, left);
                    self.s
                        .m
                        .bin(c, if signed { Bin::AShr } else { Bin::LShr }, x, left)
                }
            };
            self.write(inst, Reg::V(reg + k as u8), x, guard);
        }
        Ok(())
    }

    pub(super) fn run(mut self, counted: bool) -> Result<Lowered, Stop> {
        let p = self.x.p;
        // A host group has 32 KiB of LDS (D3D12): the program's LDS with the meetings' and
        // exchanges' dwords past it must fit (a triangle collection program uses all 32 KiB).
        if self.pairs.is_some() && self.s.lds_dwords > HOST_LDS_DWORDS {
            return Err(unsupported(0, "LDS for the console waves' meetings past the host's 32 KiB"));
        }
        if counted {
            // Before anything else, so that wave counts, reads of the first
            // lane and stores know only the lanes that run.
            let original = self.s.entry;
            let width = self.s.threads.expect("compute thread count")[0];
            let limit = self.host_word(RootType::Other(super::super::shader::USER_DISPATCH_THREADS_X), 0, width);
            let Val::I32(group) = self.compute_id("groupId.i32", 94, 0) else {
                unreachable!()
            };
            let Val::I32(thread) = self.thread_id(0) else {
                unreachable!()
            };
            let width = self.s.m.i32(width);
            let first = self.s.m.bin(original, Bin::Mul, group, width);
            let x = self.s.m.bin(original, Bin::Add, first, thread);
            let zero = self.s.m.i32(0);
            let all = self.s.m.cmp(original, pred::EQ, limit, zero);
            let inside = self.s.m.cmp(original, pred::IULT, x, limit);
            let runs = self.s.m.bin(original, Bin::Or, all, inside);
            let (body, done) = (self.s.m.new_block(), self.s.m.new_block());
            self.s.m.terminate(original, Term::CondBr(runs, body, done));
            self.s.m.terminate(done, Term::Ret);
            self.s.entry = body;
        }
        if self.x.native.stage == HwStage::Gs {
            match geometry::max_vertices(p) {
                Ok(0) => return Err(unsupported(0, "a geometry program that emits nothing")),
                Ok(n) if n * self.s.outputs.iter().map(|e| u32::from(e.cols)).sum::<u32>() > geometry::MAX_SCALARS => {
                    return Err(unsupported(0, "a geometry program emitting too many vertices"));
                }
                Ok(_) => {}
                Err(why) => return Err(unsupported(0, why)),
            }
        }
        self.find_coherent();
        self.find_constant_reads();
        let order = crate::ir::reverse_postorder(&p.blocks);
        for (n, &b) in order.iter().enumerate() {
            self.rpo[b] = n;
        }
        for (n, &b) in order.iter().enumerate() {
            self.s.m.owner_now = b;
            self.block[b] = Some(if n == 0 {
                self.s.entry
            } else {
                self.s.m.new_block()
            });
        }
        // Loop headers count iterations (`LOOP_LIMIT`), but those of loops that count to a literal
        // (`counted_loops`).
        let counted = (counted_loops() && super::super::loop_limit() == LOOP_LIMIT).then(|| super::super::counted::Counted::new(p));
        let counted_why = counted.is_some() && crate::asked::diag_set("VICTORY_WAVE_WHY");
        for &b in &order {
            let back = |q: usize| self.block[q].is_some() && self.rpo[b] <= self.rpo[q];
            if p.blocks[b].preds.iter().any(|&q| back(q)) {
                if let Some(passes) = counted.as_ref().and_then(|c| c.passes(b, back)) {
                    COUNTED_APPLIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if counted_why {
                        super::super::wave_why!("COUNTED-LOOP at {:#x}: {passes} passes", p.blocks[b].offset);
                    }
                    continue;
                }
                let blk = self.block[b].expect("reachable");
                let phi = self.s.m.phi(blk, self.s.t.i32);
                self.counters.insert(b, (phi, Vec::new()));
            }
        }
        self.cur = self.s.entry;
        self.find_sections();
        self.inputs()?;
        if let Some(mesh) = self.s.mesh {
            self.mesh_prologue(mesh).map_err(|w| unsupported(0, w))?;
            self.block[order[0]] = Some(self.cur);
        }
        for &b in &order {
            self.cur = self.block[b].expect("reachable");
            self.cur_ir = b;
            self.s.m.owner_now = b;
            if self.counters.contains_key(&b) {
                self.loop_barriers.insert(b, self.s.barriers);
            }
            let preds: Vec<usize> = p.blocks[b]
                .preds
                .iter()
                .copied()
                .filter(|&q| self.block[q].is_some())
                .collect();
            self.exported[b] = !preds.is_empty() && preds.iter().all(|&q| self.exported_out(q));
            for (i, phi) in p.blocks[b].phis.iter().enumerate() {
                let val = match phi.reg {
                    Reg::S(c) if c == EXEC || c == EXEC + 1 => Val::Missing("a lane mask"),
                    _ if self.bad.contains_key(&phi.value) => Val::Missing(self.bad[&phi.value]),
                    Reg::Scc => {
                        let v = self.s.m.phi(self.cur, self.s.t.i1);
                        self.data_phis.push((v, b, i));
                        Val::Bit(v)
                    }
                    _ => {
                        let v = self.s.m.phi(self.cur, self.s.t.i32);
                        self.data_phis.push((v, b, i));
                        Val::I32(v)
                    }
                };
                self.vals.insert(phi.value, val);
            }
            // nothing is known of the LDS accesses before a block's start
            self.lds_seen = (true, true);
            if self.lds_meet.as_ref().is_some_and(|(_, meet)| meet[b].0) {
                self.lds_meeting();
            }
            let mut i = 0;
            while i < p.blocks[b].insts.len() {
                self.inst(b, i)?;
                if let Some(end) = self.sections.get(&b).and_then(|s| s.get(&i)).map(|s| s.end) {
                    self.lds_seen = (true, true);
                    for j in i + 1..end {
                        self.section_inst(b, j, i);
                    }
                    i = end;
                    continue;
                }
                i += 1;
            }
            self.mask_ok = self.mask_data == MaskData::Console;
            if self.lds_meet.as_ref().is_some_and(|(_, meet)| meet[b].1) {
                self.lds_meeting();
            }
            self.tail[b] = Some(self.cur);
            self.exit(b)?;
        }
        if let Some(b) = self.met_in_query_loop {
            return Err(unsupported(p.blocks[b].offset, "a meeting of the host waves inside a ray query's loop"));
        }
        self.fill_phis()?;
        if self.s.geometry.is_some() {
            self.gs_finish().map_err(|why| unsupported(0, why))?;
        }
        // (No load of the title's root SRVs comes after the program's own instructions, and the pass
        // below numbers every value anew: an old handle's number may then name another view.)
        self.s.view_words.clear();
        if is_paired()
            && let Err(why) = super::super::bitcode::paired::run(&mut self.s)
        {
            // (where the pass stopped, as the program's blocks: [`take_paired_blame`])
            for (at, head) in std::mem::take(&mut self.s.blame) {
                let of = |b: usize| self.s.m.owner_of(b);
                if let (Some(at), Some(head)) = (of(at), of(head)) {
                    if at != head {
                        need(at);
                    }
                    push_paired_head(head);
                }
            }
            return Err(unsupported(0, why));
        }
        // Inside a query loop every lane is at a candidate of its own: nothing there may be
        // taken from another lane.
        if let Some((b, _)) = self.s.m.wave_call(&|b| self.query_loops.holds(b)) {
            let at = self.x.p.blocks[b].offset;
            return Err(unsupported(at, "a wave intrinsic in a query loop"));
        }
        let user_data = self.user_reads.values().copied().collect();
        self.s.samplers = self.samplers.len() as u32;
        let root_cbvs = self.s.root_cbvs.iter().map(|r| r.0).collect();
        let root_srvs = self.s.root_srvs.iter().map(|r| r.0).collect();
        let root_uavs = self.s.root_uavs.iter().map(|r| r.0).collect();
        let heap_structures = self.s.heap_structures;
        let table_cbvs = self
            .s
            .table_cbvs
            .iter()
            .map(|&((slot, at), _)| (slot, at, self.constant_ends.get(&(slot, at)).copied().unwrap_or(0)))
            .collect();
        let cmp_samplers = self.s.cmp_samplers;
        let wave_size = self.s.wave_size;
        lds::check_water_init_seen(&self.water_init_seen)?;
        #[cfg(test)]
        let user_rows = self.user_data.map_or_else(Vec::new, |h| self.s.m.cbuffer_rows(h));
        #[cfg(test)]
        let (nonuniform_handles, flags_now) = (self.s.nonuniform_handles, self.s.flags);
        let (dxil, writes_buffers, stores_textures) = self.s.finish_noting();
        super::super::record_barriers(&dxil);
        Ok(Lowered {
            wave_size,
            cmp_samplers,
            root_cbvs,
            root_srvs,
            root_uavs,
            heap_structures,
            table_cbvs,
            #[cfg(test)]
            nonuniform_handles,
            #[cfg(test)]
            wave_ops: flags_now & flags::WAVE_OPS != 0,
            #[cfg(test)]
            early_depth: flags_now & flags::EARLY_DEPTH_STENCIL != 0,
            #[cfg(test)]
            user_rows,
            dxil,
            writes_buffers,
            stores_textures,
            user_data,
            samplers: self.samplers,
        })
    }

    fn exported_out(&self, b: usize) -> bool {
        self.exported[b] || self.has_done_export(b)
    }

    pub(super) fn has_done_export(&self, b: usize) -> bool {
        (0..self.x.p.blocks[b].insts.len())
            .any(|i| self.exports.get(&(b, i)).is_some_and(|e| e.done))
    }

    pub(super) fn inst(&mut self, b: usize, i: usize) -> Result<(), Stop> {
        let inst: &'a Inst = &self.x.p.blocks[b].insts[i];
        let offset = inst.machine.offset;
        let name = inst.name();
        self.s.m.set_origin(name);
        #[cfg(feature = "diagnostics")]
        self.birth_before(inst);
        self.local_ok = name.starts_with("s_bcnt1_i32_")
            || name.starts_with("s_ff1_i32_")
            || name.starts_with("v_mbcnt_");
        self.mask_ok = match self.mask_data {
            MaskData::Console => true,
            MaskData::Host => {
                name.starts_with("s_bcnt1_i32_")
                    || name.starts_with("s_ff1_i32_")
                    || name.starts_with("v_mbcnt_")
                    || matches!(
                        name,
                        "s_cmp_eq_u32" | "s_cmp_lg_u32" | "s_cmp_eq_u64" | "s_cmp_lg_u64"
                    )
            }
            // Mesh: only "do all lanes hold the first lane's value?" (`uniform_test`), which
            // each host wave answers for itself.
            MaskData::None => self.uniform_test(inst),
        };
        if self.pairs.is_some() && self.mask_ok && reads_mask_as_data(self.x.st, inst) {
            self.exchange_first(inst);
        }
        let effect = matches!(inst.fields, Fields::Exp { .. })
            || matches!(inst.fields, Fields::Flat { .. }) && !name.starts_with("global_load_")
            || name.contains("store")
            || name.contains("atomic")
            || name == "s_barrier"
            || matches!(inst.fields, Fields::Ds { .. })
                && !(name.starts_with("ds_read")
                    || name.starts_with("ds_swizzle")
                    || name.contains("permute"));
        if self.split_lds
            && matches!(inst.fields, Fields::Ds { .. })
            && !(name.starts_with("ds_swizzle") || name.contains("permute"))
            && self.lds_meet.as_ref().is_none_or(|(all, _)| all[b])
        {
            // the two host waves of a console wave meet before each LDS access: what the other
            // half wrote is visible, and what it still reads is not overwritten
            //
            // `VICTORY_WAVE_BARRIER_CUT=1` ([`super::super::barrier_cut`]): not where nothing is to be
            // ordered. The halves run one instruction stream, so a meeting that stands after
            // the last access of the kind that conflicts has ordered it already: a read needs
            // one only after a write (or atomic) since the last meeting, a write after any
            // access since it. An access that needs no meeting by [`LdsOrder`] still counts
            // as one made, for those after it. (`lds_seen` is (reads, writes) since the last
            // meeting; a block starts with both set, as nothing is known of its entry.)
            let write = !name.starts_with("ds_read");
            let seen = self.lds_seen;
            if !self.lds_unordered.contains(&(b, i)) {
                let cut = self.barrier_cut && if write { !seen.0 && !seen.1 } else { !seen.1 };
                if cut {
                    super::super::BARRIER_CUT_COUNTS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                } else {
                    if self.barrier_cut {
                        super::super::BARRIER_CUT_COUNTS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    self.meet();
                }
            }
            let seen = self.lds_seen;
            self.lds_seen = if write { (seen.0, true) } else { (true, seen.1) };
        }
        // The structure builder's threads take turns through atomics (a tree
        // built from its leaves up): what one wrote before its atomic is
        // seen by the thread that comes after it. The console's program
        // waits for its writes there, and those waits are not in the code
        // here (after beloooo's 72e748ea, VIctory-Belobug-AMD).
        let ordered = (name.starts_with("buffer_atomic") || name.starts_with("global_atomic"))
            && crate::spill::is_spilled(self.x.native)
            && super::super::builder_fences();
        if ordered {
            self.memory_fence();
        }
        if let Some(s) = super::super::sites::Synthetic::of(&inst.machine) {
            return self.synthetic(inst, b, i, s).map_err(|why| unsupported(offset, why));
        }
        let r = match &inst.fields {
            Fields::Sop { .. } => self.sop(inst),
            Fields::Sopp { .. } if name == "s_barrier" && self.no_barrier.contains(&b) => Ok(()),
            Fields::Sopp { .. } if name == "s_barrier" => {
                // Thread-group sync with a shared-memory fence, and a UAV
                // fence when the program writes UAVs (the waits before an
                // s_barrier make those writes visible on the console).
                let mut mode = if self.writes_uavs { 1 | 2 | 8 } else { 1 | 8 };
                // Without the wait for the group (bit 0) where not every
                // lane arrives, or where the switch says so.
                let waits = match super::super::group_sync() {
                    0 => false,
                    1 => !self.fence_only.contains(&b),
                    _ => true,
                };
                if !waits {
                    mode &= !1;
                } else {
                    // every thread of the group met here: LDS accesses before are seen
                    // after (`VICTORY_WAVE_BARRIER_CUT`)
                    self.lds_seen = (false, false);
                }
                #[cfg(test)]
                TEST_CONSOLE_BARRIER_MODE.set(Some(mode));
                let mode = self.s.m.i32(mode);
                let void = self.s.t.void;
                self.s
                    .op(self.cur, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
                Ok(())
            }
            Fields::Sopp { imm } if name == "s_sendmsg" && self.s.geometry.is_some() => {
                self.gs_message(*imm, b, i)
            }
            Fields::Sopp { .. } => Ok(()),
            Fields::Smem { .. } => self.smem(inst, (b, i)),
            Fields::Valu(_) if name.starts_with("v_interp_") => self.interp(inst, (b, i)),
            Fields::Valu(_) => self.valu(inst, b, i),
            Fields::Vintrp { .. } => self.interp(inst, (b, i)),
            // The ray and node test. A failure is a refusal at once: an
            // instruction without a side effect otherwise only stops the
            // program where its results are needed, and two trace programs
            // came out without their test that way.
            Fields::Image { .. } if name.starts_with("image_bvh") => {
                return self
                    .bvh(inst, b, i)
                    .map_err(|why| unsupported(offset, why));
            }
            Fields::Image { .. } => self.image(inst, b, i),
            Fields::Buffer { .. } => self.buffer(inst, b, i),
            Fields::Exp { .. } => self.export(b, i),
            Fields::Ds { .. } => self.ds(inst, b, i),
            Fields::Flat { .. } if name.starts_with("global_") => self.flat(inst, b, i),
            Fields::Flat { .. } => Err("flat memory"),
        };
        if ordered && r.is_ok() {
            self.memory_fence();
        }
        #[cfg(feature = "diagnostics")]
        if r.is_ok() {
            self.birth_after(inst, b, i);
        }
        match r {
            Ok(()) => Ok(()),
            Err(why) if effect => Err(unsupported(offset, why)),
            Err(why) => {
                for &(_, v) in &inst.writes {
                    self.vals.insert(v, Val::Missing(why));
                }
                // Mask-only SOPs are lowered by the lane guards. A
                // certified uniform SCC used by a mask select must also
                // have its numeric bit available to Atom::Uniform.
                if why == LANE_MASK && name == "s_and_b64"
                    && !self.console_lanes && super::masks::local_mask_select_scc_on()
                    && let Some(scc) = inst.write(Reg::Scc)
                    && let Some(lo) = super::masks::local_mask_select_scc(
                        self.x.p, self.x.native, self.x.st, self.x.res, b, i, scc)
                    && let Some(&bit) = self.lane_bits.get(&lo)
                {
                    self.vals.insert(scc, Val::Bit(bit));
                }
                Ok(())
            }
        }
    }
}
