//! The synthetic instructions of [`super::super::sites`](crate::emit::sites) as inline DXIL ray queries
//! (`AllocateRayQuery`, `TraceRayInline`, `Proceed`, `CommittedStatus`), and the counting
//! of the sites with a candidate body (diagnostics builds).
//!
//! The query of a site without a candidate body, under the instruction's lane guard:
//!
//! ```text
//! ray valid (no NaN among t min, t max, origin, direction; max(t min, 0) <= t max):
//!     q = AllocateRayQuery(flags); TraceRayInline(q, structure, flags, mask, ray)
//!     while Proceed(q) {}      (triangles only, all opaque: no candidate to look at)
//!     hit = CommittedStatus(q) == triangle
//!     t = CommittedRayT(q)    (when an output gives it)
//! else: a miss
//! ```
//!
//! A site with a candidate body is a loop the program's own control flow makes
//! ([`sites`]' substitution); each synthetic instruction of it does one step, under its
//! lane guard:
//!
//! ```text
//! E (Trace):          q = AllocateRayQuery(flags); traced = guard and ray valid;
//!                     where traced: TraceRayInline(q, ...)
//! P (Proceed):        flag = traced and Proceed(q)        (in every lane)
//! P' (Candidate):     candidate registers and fields from q's candidate getters -> C
//! J (Commit):         where the decision register holds a commit value:
//!                     CommitNonOpaqueTriangleHit(q)        -> P
//! X' (Committed):     outputs and committed fields from q's committed getters, the
//!                     outputs' values at E where it missed -> X
//! ```

use super::super::sites::{self, Kind, Mask, Meaning, RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, SAMPLE_DWORDS, SAMPLE_SITES, SAMPLES_AT, SAMPLES_KEPT, SITE_SAMPLES, Synthetic, Tmin, USER_RTAS};
use super::{Attr, Bin, Cast, Inst, Lower, Reg, Term, V, Why, pred};
use crate::native::RootType;

/// The ray flags a register can set: D3D12's eight flags below the two skips.
const RUN_FLAGS: u32 = 0xFF;
/// `RAY_FLAG_FORCE_OPAQUE` and `RAY_FLAG_FORCE_NON_OPAQUE`.
const FORCE_OPACITY: u32 = 0x3;
/// `RAY_FLAG_CULL_OPAQUE`.
const CULL_OPAQUE: u32 = 0x40;
/// `RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES`.
const SKIP_PROCEDURAL: u32 = 0x200;
/// `RAY_FLAG_SKIP_TRIANGLES`: with it set, adding [`SKIP_PROCEDURAL`] would be both skips at once,
/// which D3D12 does not define.
const SKIP_TRIANGLES: u32 = 0x100;

/// The fixed flags a site's query is allocated and traced with: the site's, and no procedural
/// primitives. Every host structure holds triangles only (`rt::Refusal::Procedural`: a title
/// description with procedural geometry gets no host structure), so the flag changes no result;
/// it tells the compiler and the traversal hardware that no intersection shader can run, which
/// a triangle-only query can then drop from its walk. Source: larp 7e0a7f08. Flags a
/// register gives are added at the trace ([`Lower::trace_settings`]).
fn query_flags(site: &sites::Site) -> u32 {
    let fixed = site.flags.fixed;
    if fixed & SKIP_TRIANGLES == 0 { fixed | SKIP_PROCEDURAL } else { fixed }
}

/// What [`Lower::ray_query`] gives.
struct Traced {
    /// Whether it hit (false in lanes it does not run).
    hit: V,
    /// The committed t (0 where it did not hit), when the site gives it.
    t: Option<V>,
}

/// A site's structure and ray ([`Lower::site_ray`]).
struct Ray {
    handle: V,
    /// The trace's ray flags and instance inclusion mask.
    flags: V,
    mask: V,
    tmax: V,
    origin: [V; 3],
    direction: [V; 3],
    tmin: V,
    /// As dwords: origin, direction, t min, t max.
    ray: [V; 8],
    /// Whether there is a structure to trace: none asked of a table's view.
    there: Option<V>,
}

/// Whether an output's value is the query's status or t alone ([`Lower::ray_query`]).
fn simple(m: Meaning) -> bool {
    matches!(m, Meaning::Hit | Meaning::Instance | Meaning::Zero | Meaning::Count | Meaning::GaveUp | Meaning::Keep | Meaning::CommittedTOrEntry)
}

/// The query of a site with a candidate body, from its trace at E to its committed hit at
/// X' ([`Kind::Trace`]).
pub(super) struct OpenQuery {
    rq: V,
    /// Whether the lane traced (in E's guard, with a valid ray).
    traced: V,
    /// The ray as traced, as dwords: origin, direction, t min, t max.
    ray: [V; 8],
    /// The bound of the candidates the loop looks at, where the walk caps its passes, and
    /// whether the candidate itself counts toward it ([`sites::Cap::Reg`]).
    cap: Option<(V, bool)>,
    /// The loop's count of the candidates it ran the body for, once its head is made.
    passes: Option<V>,
    /// Whether the cap ended the loop: a candidate it did not run the body for.
    stopped: Option<V>,
}

impl<'a> Lower<'a> {
    /// A synthetic instruction of [`sites`].
    pub(super) fn synthetic(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic) -> Result<(), Why> {
        let site = sites::site(s.site).ok_or("a ray-query site not in the table")?;
        match s.kind {
            Kind::Init => {
                let zero = self.s.m.i32(0);
                for reg in s.spares() {
                    self.write_placed(inst, reg, zero, None);
                }
                Ok(())
            }
            // (a site without a body that reads more of the hit than its status and t takes
            // the committed record a loop's exit takes)
            Kind::Query if s.committed_fields().is_empty() && site.outputs.iter().all(|o| simple(o.1)) => {
                let guard = self.guard(b, i)?;
                let q = self.ray_query(inst, s, site, guard)?;
                for &(reg, meaning) in site.outputs {
                    let v = self.output(inst, reg, meaning, q.hit, q.t)?;
                    self.write_placed(inst, Reg::V(reg), v, guard);
                }
                Ok(())
            }
            Kind::Query => self.ray_query_record(inst, b, i, s, site),
            Kind::Trace => self.ray_trace(inst, b, i, s, site),
            Kind::Proceed => self.ray_proceed(inst, s),
            Kind::Candidate => self.ray_candidate(inst, b, i, s, site),
            Kind::Commit => self.ray_commit(inst, b, i, s, site),
            Kind::Committed => self.ray_committed(inst, b, i, s, site),
        }
    }

    /// The value of output `reg` with this meaning after the query: `hit` and the committed
    /// t (when the site gives it), the register's value at E read from `inst`.
    fn output(&mut self, inst: &Inst, reg: u8, meaning: Meaning, hit: V, t: Option<V>) -> Result<V, Why> {
        let (one, zero) = (self.s.m.i32(1), self.s.m.i32(0));
        Ok(match meaning {
            Meaning::Hit | Meaning::Instance => self.s.m.select(self.cur, hit, one, zero),
            // (no loop here: no pass counted, no cap reached)
            Meaning::Zero | Meaning::Count | Meaning::GaveUp => zero,
            Meaning::Keep => {
                let entry = inst.read(Reg::V(reg)).ok_or("an unread kept output")?;
                self.i32_of(entry)?
            }
            Meaning::CommittedTOrEntry => {
                let entry = inst.read(Reg::V(reg)).ok_or("an unread committed-t output")?;
                let entry = self.i32_of(entry)?;
                let t = t.ok_or("a committed-t output without the query's t")?;
                let t = self.as_int(t);
                self.s.m.select(self.cur, hit, t, entry)
            }
            _ => return Err("an output a query without a candidate body cannot give"),
        })
    }

    /// The query of site `s` in the lanes `guard` lets through ([`Traced`]). Ends in a block
    /// of its own (`self.cur`).
    fn ray_query(&mut self, inst: &Inst, s: Synthetic, site: &sites::Site, guard: Option<V>) -> Result<Traced, Why> {
        let Ray { handle, flags, mask, tmax, origin, direction, tmin, ray: _, there } = self.site_ray(inst, s, site)?;
        let (i1, i32t, f32t, void) = (self.s.t.i1, self.s.t.i32, self.s.t.f32, self.s.t.void);
        let fls = self.s.m.bool(false);
        let no_t = self.s.m.f32(0);
        let gate = self.begin_guarded(guard);
        let c = self.cur;
        let (valid, tmin) = self.ray_valid(tmin, site.tmin, tmax, origin, direction);
        let valid = self.and_there(valid, there);
        let (trace, walk, done, join) =
            (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(valid, trace, join));
        let fixed = self.s.m.i32(query_flags(site));
        let rq = self.s.op(trace, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[fixed]);
        let mut args = vec![rq, handle, flags, mask];
        args.extend(origin);
        args.push(tmin);
        args.extend(direction);
        args.push(tmax);
        self.s.op(trace, "rayQuery_TraceRayInline", Attr::NoUnwind, void, 179, &args);
        self.s.m.terminate(trace, Term::Br(walk));
        // Every candidate is an opaque triangle: nothing to decide between the steps.
        let more = self.s.op(walk, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, 180, &[rq]);
        self.s.m.terminate(walk, Term::CondBr(more, walk, done));
        let status = self.s.op(done, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 184, &[rq]);
        // (COMMITTED_TRIANGLE_HIT)
        let one = self.s.m.i32(1);
        let hit = self.s.m.cmp(done, pred::EQ, status, one);
        // (CommittedRayT)
        let t = site.needs_t().then(|| self.s.op(done, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[rq]));
        self.s.m.terminate(done, Term::Br(join));
        self.cur = join;
        let phi = self.s.m.phi(join, i1);
        self.s.m.set_phi(phi, vec![(hit, done), (fls, c)]);
        let mut values = vec![(phi, fls)];
        if let Some(t) = t {
            let phi_t = self.s.m.phi(join, f32t);
            self.s.m.set_phi(phi_t, vec![(t, done), (no_t, c)]);
            values.push((phi_t, no_t));
        }
        let out = self.end_guarded(gate, &values);
        Ok(Traced { hit: out[0], t: t.map(|_| out[1]) })
    }

    /// The query of a site without a candidate body that reads the committed hit's fields
    /// or more of the hit than its status and t: the trace, the walk, and the committed
    /// record ([`Self::committed_record`]), written as at a loop's exit.
    fn ray_query_record(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let guard = self.guard(b, i)?;
        let Ray { handle, flags, mask, tmax, origin, direction, tmin, ray: _, there } = self.site_ray(inst, s, site)?;
        let (i1, i32t, void) = (self.s.t.i1, self.s.t.i32, self.s.t.void);
        let c = self.cur;
        let fixed = self.s.m.i32(query_flags(site));
        let rq = self.s.op(c, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[fixed]);
        let (valid, tmin) = self.ray_valid(tmin, site.tmin, tmax, origin, direction);
        let valid = self.and_there(valid, there);
        let traced = match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, valid),
            None => valid,
        };
        let (trace, walk, done) = (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(traced, trace, done));
        let mut args = vec![rq, handle, flags, mask];
        args.extend(origin);
        args.push(tmin);
        args.extend(direction);
        args.push(tmax);
        self.s.op(trace, "rayQuery_TraceRayInline", Attr::NoUnwind, void, 179, &args);
        self.s.m.terminate(trace, Term::Br(walk));
        let more = self.s.op(walk, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, 180, &[rq]);
        self.s.m.terminate(walk, Term::CondBr(more, walk, done));
        self.cur = done;
        self.committed_outputs(inst, s, site, guard, traced, rq, None)
    }

    /// The structure site `s` traces against and its ray, as `inst` (at E) reads them.
    fn site_ray(&mut self, inst: &Inst, s: Synthetic, site: &sites::Site) -> Result<Ray, Why> {
        let (handle, there) = match site.view {
            // The structure the site's view names: the host's, bound at `t<SLOT_RTAS + k>`; the
            // user-data dword tells the host which view that is.
            sites::View::Table(load) => {
                let k = self.rtas_slot(s.site)?;
                let (slot, dword) = self.rtas_view(load)?;
                self.host_word(RootType::Other(USER_RTAS + k), slot, dword);
                (self.s.rtas_handle(SLOT_RTAS + k as u8), None)
            }
            // The host's top level at the title's slot in the view heap.
            sites::View::Heap(load) => self.heap_structure(load)?,
        };
        let mut bits = Vec::with_capacity(8);
        for &r in &site.ray {
            let v = inst.read(Reg::V(r)).ok_or("an unread ray register")?;
            bits.push(self.i32_of(v)?);
        }
        let tmin_bits = match site.tmin {
            Tmin::Const(f) => self.s.m.i32(f.to_bits()),
            Tmin::Reg { reg, .. } => {
                let v = inst.read(Reg::V(reg)).ok_or("an unread t min register")?;
                self.i32_of(v)?
            }
        };
        bits.push(tmin_bits);
        let (flags, mask) = self.trace_settings(inst, site)?;
        let x: Vec<V> = bits.iter().map(|&b| self.as_float(b)).collect();
        Ok(Ray {
            handle,
            flags,
            mask,
            tmax: x[0],
            origin: [x[1], x[2], x[3]],
            direction: [x[4], x[5], x[6]],
            tmin: x[7],
            // (as samples keep it: origin, direction, t min, t max)
            ray: [bits[1], bits[2], bits[3], bits[4], bits[5], bits[6], bits[7], bits[0]],
            there,
        })
    }

    /// The ray flags and instance inclusion mask of the site's trace: the fixed flags, and
    /// with them the low byte of the register the walk takes them from; the mask a constant
    /// or a register's low byte.
    fn trace_settings(&mut self, inst: &Inst, site: &sites::Site) -> Result<(V, V), Why> {
        let fixed = self.s.m.i32(query_flags(site));
        let flags = match site.flags.reg {
            Some(reg) => {
                let mut v = self.low_byte(inst, reg)?;
                if site.flags.commits_all {
                    v = self.forced_unless_culled(v);
                }
                self.s.m.bin(self.cur, Bin::Or, v, fixed)
            }
            None => fixed,
        };
        let mask = match site.mask {
            Mask::Const(m) => self.s.m.i32(m),
            Mask::Reg(reg) => self.low_byte(inst, reg)?,
        };
        Ok((flags, mask))
    }

    /// The run-time flags `v` of a walk that commits every triangle its culls keep
    /// ([`sites::Flags::commits_all`]): without its cull of opaque triangles and its forced
    /// opacity, and forcing opacity where it does not cull the non-opaque ones (bit 7).
    fn forced_unless_culled(&mut self, v: V) -> V {
        let kept = self.s.m.i32(RUN_FLAGS & !(CULL_OPAQUE | FORCE_OPACITY));
        let kept = self.s.m.bin(self.cur, Bin::And, v, kept);
        let seven = self.s.m.i32(7);
        let culls = self.s.m.bin(self.cur, Bin::LShr, kept, seven);
        let one = self.s.m.i32(1);
        let force = self.s.m.bin(self.cur, Bin::Xor, culls, one);
        self.s.m.bin(self.cur, Bin::Or, kept, force)
    }

    /// The low byte of `reg` as `inst` reads it.
    fn low_byte(&mut self, inst: &Inst, reg: Reg) -> Result<V, Why> {
        let v = inst.read(reg).ok_or("an unread setting register")?;
        let v = self.i32_of(v)?;
        let low = self.s.m.i32(RUN_FLAGS);
        Ok(self.s.m.bin(self.cur, Bin::And, v, low))
    }

    /// `valid`, and there a structure to trace ([`Ray::there`]).
    fn and_there(&mut self, valid: V, there: Option<V>) -> V {
        match there {
            Some(there) => self.s.m.bin(self.cur, Bin::And, valid, there),
            None => valid,
        }
    }

    /// DXR requires a nonnegative TMin. Keep the original NaN check before
    /// clamping, and test the clamped value against TMax.
    fn ray_valid(&mut self, tmin: V, source: Tmin, tmax: V, origin: [V; 3], direction: [V; 3]) -> (V, V) {
        let c = self.cur;
        let mut valid = self.s.m.bool(true);
        let tmin = if matches!(source, Tmin::Const(f) if f >= 0.0 && !f.is_sign_negative()) {
            tmin
        } else {
            valid = self.s.m.cmp(c, pred::ORD, tmin, tmin);
            let zero = self.s.m.f32(0);
            let positive = self.s.m.cmp(c, pred::OGT, tmin, zero);
            self.s.m.select(c, positive, tmin, zero)
        };
        let ordered_interval = self.s.m.cmp(c, pred::OLE, tmin, tmax);
        valid = self.s.m.bin(c, Bin::And, valid, ordered_interval);
        for &v in origin.iter().chain(&direction) {
            let finite = self.is_finite_f32(c, v);
            valid = self.s.m.bin(c, Bin::And, valid, finite);
        }
        (valid, tmin)
    }

    /// Whether an f32 value is finite (neither NaN nor +/-Inf), tested on its
    /// bits so fast-math cannot fold it away (ported from larpcity/larp#1482).
    fn is_finite_f32(&mut self, c: usize, f: V) -> V {
        let bits = self.s.m.cast(c, Cast::Bitcast, f, self.s.t.i32);
        let mask = self.s.m.i32(0x7FFF_FFFF);
        let abs = self.s.m.bin(c, Bin::And, bits, mask);
        let inf = self.s.m.i32(0x7F80_0000);
        self.s.m.cmp(c, pred::IULT, abs, inf)
    }

    /// The structure slot of site `n`: the place of its view among the distinct places (a
    /// table and a dword in it) the program's sites load theirs from, in their order. Loads of
    /// one place share a slot.
    pub(super) fn rtas_slot(&mut self, n: u32) -> Result<u32, Why> {
        let (loads, at) = sites::program_loads(n).ok_or("a ray-query site not in the table")?;
        let mut places: Vec<(u8, u32)> = Vec::new();
        for (k, &load) in loads.iter().enumerate().take(at + 1) {
            let place = self.rtas_view(load)?;
            let found = places.iter().position(|&q| q == place);
            if k == at {
                let slot = found.unwrap_or(places.len());
                return if slot < usize::from(RTAS_VIEWS) { Ok(slot as u32) } else { Err("more structure views in a program than structure slots") };
            }
            if found.is_none() {
                places.push(place);
            }
        }
        Err("a ray-query site not in the table")
    }

    /// The root parameter slot and table dword of the structure view the scalar load at
    /// `offset` reads (as `Self::view_address` takes it).
    fn rtas_view(&mut self, offset: usize) -> Result<(u8, u32), Why> {
        let at = self
            .x
            .p
            .blocks
            .iter()
            .enumerate()
            .find_map(|(b, block)| block.insts.iter().position(|i| i.machine.offset == offset).map(|i| (b, i)))
            .ok_or("a ray-query site's structure view load is gone")?;
        let a = self.scalar.get(&at).copied().ok_or("an untracked structure view load")?;
        let rp = *self.x.native.layout.get(a.param).ok_or("a structure view not in a table")?;
        if rp.root != RootType::Table || a.dynamic.is_some() || a.offset % 32 != 0 {
            return Err("a structure view not at a fixed place of a table");
        }
        Ok((rp.slot, a.offset / 4))
    }

    /// A site with a candidate body, at E: allocates its query and traces the ray in the
    /// lanes of the guard whose ray is valid; diagnostics builds count them.
    fn ray_trace(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let guard = self.guard(b, i)?;
        let Ray { handle, flags, mask, tmax, origin, direction, tmin, mut ray, there } = self.site_ray(inst, s, site)?;
        let (i32t, void) = (self.s.t.i32, self.s.t.void);
        let c = self.cur;
        let fixed = self.s.m.i32(query_flags(site));
        let rq = self.s.op(c, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[fixed]);
        let (valid, tmin) = self.ray_valid(tmin, site.tmin, tmax, origin, direction);
        let valid = self.and_there(valid, there);
        ray[6] = self.as_int(tmin);
        let traced = match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, valid),
            None => valid,
        };
        let (trace, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(traced, trace, join));
        let mut args = vec![rq, handle, flags, mask];
        args.extend(origin);
        args.push(tmin);
        args.extend(direction);
        args.push(tmax);
        self.s.op(trace, "rayQuery_TraceRayInline", Attr::NoUnwind, void, 179, &args);
        if sites::counted_site(s.site) {
            self.body_count(trace, s, 0);
        }
        self.s.m.terminate(trace, Term::Br(join));
        self.cur = join;
        // (the walk's cap counts its node visits, each candidate at least one of them: the
        // loop's passes reach it no sooner)
        let cap = match site.cap {
            sites::Cap::None => None,
            sites::Cap::Const(k) => Some((self.s.m.i32(k), false)),
            sites::Cap::Reg { reg, early } => {
                let v = inst.read(reg).ok_or("an unread cap register")?;
                Some((self.i32_of(v)?, early))
            }
        };
        self.ray_queries.insert(s.site, OpenQuery { rq, traced, ray, cap, passes: None, stopped: None });
        Ok(())
    }

    /// The query of a site with a candidate body (its [`Kind::Trace`] came first: E
    /// dominates the loop).
    fn open_query(&self, s: Synthetic) -> Result<(V, V, [V; 8]), Why> {
        let q = self.ray_queries.get(&s.site).ok_or("a ray query used before its trace")?;
        Ok((q.rq, q.traced, q.ray))
    }

    /// At the loop head: the proceed flag, 1 where the query has a candidate (in the lanes
    /// that traced), else 0, in every lane; diagnostics builds count the candidates.
    fn ray_proceed(&mut self, inst: &Inst, s: Synthetic) -> Result<(), Why> {
        let (rq, traced, _) = self.open_query(s)?;
        let (i1, i32t) = (self.s.t.i1, self.s.t.i32);
        let c = self.cur;
        let (step, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(traced, step, join));
        let mut more = self.s.op(step, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, 180, &[rq]);
        // Past the walk's cap no further candidate's code runs: the lane leaves with the hit
        // it has committed, as the walk does.
        let passes = self.counters.get(&self.cur_ir).map(|c| c.0);
        if let Some(q) = self.ray_queries.get_mut(&s.site) {
            q.passes = passes;
        }
        let mut stopped = None;
        if let Some(((cap, early), passes)) = self.ray_queries.get(&s.site).and_then(|q| q.cap).zip(passes) {
            let count = if early {
                let one = self.s.m.i32(1);
                self.s.m.bin(step, Bin::Add, passes, one)
            } else {
                passes
            };
            let below = self.s.m.cmp(step, pred::IULT, count, cap);
            let yes = self.s.m.bool(true);
            let over = self.s.m.bin(step, Bin::Xor, below, yes);
            stopped = Some(self.s.m.bin(step, Bin::And, more, over));
            more = self.s.m.bin(step, Bin::And, more, below);
        }
        let fls = self.s.m.bool(false);
        let mut into = vec![(fls, c), (more, step)];
        if sites::counted_site(s.site) {
            let count = self.s.m.new_block();
            self.s.m.terminate(step, Term::CondBr(more, count, join));
            self.body_count(count, s, 1);
            self.s.m.terminate(count, Term::Br(join));
            into.push((more, count));
        } else {
            self.s.m.terminate(step, Term::Br(join));
        }
        self.cur = join;
        // (the flag's phi beside the proceed flag's: the same ways in)
        let stopped = stopped.map(|v| {
            let ways: Vec<(V, usize)> = into.iter().map(|&(_, from)| (if from == c { fls } else { v }, from)).collect();
            (self.s.m.phi(join, i1), ways)
        });
        let phi = self.s.m.phi(join, i1);
        self.s.m.set_phi(phi, into);
        if let Some((flag, ways)) = stopped {
            self.s.m.set_phi(flag, ways);
            if let Some(q) = self.ray_queries.get_mut(&s.site) {
                q.stopped = Some(flag);
            }
        }
        let flag = self.s.m.cast(join, Cast::ZExt, phi, i32t);
        self.write_placed(inst, s.proceed(), flag, None);
        Ok(())
    }

    /// The field registers' values from the query's getters (`committed`: the committed
    /// hit's, else the candidate's), in [`sites::Field::slot`] order, in block `c`.
    fn query_fields(&mut self, c: usize, rq: V, committed: bool) -> Vec<V> {
        let i32t = self.s.t.i32;
        // (Candidate / Committed InstanceID, InstanceContributionToHitGroupIndex,
        // InstanceIndex, GeometryIndex, PrimitiveIndex)
        let ops: [(u32, u32); 5] = [(202, 208), (214, 215), (201, 207), (203, 209), (204, 210)];
        let mut out = Vec::with_capacity(ops.len());
        for (slot, &(candidate, commit)) in ops.iter().enumerate() {
            let op = if committed { commit } else { candidate };
            let mut v = self.s.op(c, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, op, &[rq]);
            if slot == 3 {
                // (the geometry's word holds its index from bit 8)
                let eight = self.s.m.i32(8);
                v = self.s.m.bin(c, Bin::Shl, v, eight);
            }
            out.push(v);
        }
        out
    }

    /// `VICTORY_RT_COMMITTED_GUARD`: the completed query read only for lanes that traced, and the
    /// instance, geometry, primitive, barycentric and front-face getters only behind a committed
    /// triangle hit (D3D12 allows only the status and RayT on a miss; selecting the result of an
    /// invalid read afterwards is too late). In `entry` (the program's current block) the lanes in
    /// `run` go on to the status test; the others, and the traced misses, take the defaults: false
    /// or 0 everywhere, except that a traced miss keeps its RayT. Returns the joining block and, in
    /// order: hit, RayT, front face, geometry (diagnostics), the barycentrics (two, when
    /// `needs_bary`) and the five field registers ([`Self::query_fields`] order).
    /// (After vodka-rdna 18c57226 and PR 2060, via the VODKA 0.8.1 tree.)
    fn committed_record(&mut self, entry: usize, run: V, rq: V, needs_bary: bool) -> (usize, Vec<V>) {
        let (test, read, join) = (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(entry, Term::CondBr(run, test, join));
        let (i1, i32t, f32t) = (self.s.t.i1, self.s.t.i32, self.s.t.f32);
        let status = self.s.op(test, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 184, &[rq]);
        let one = self.s.m.i32(1); // COMMITTED_TRIANGLE_HIT
        let hit = self.s.m.cmp(test, pred::EQ, status, one);
        let t = self.s.op(test, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[rq]);
        self.s.m.terminate(test, Term::CondBr(hit, read, join));
        let front = self.s.op(read, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1, 192, &[rq]);
        let geometry = self.s.op(read, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 209, &[rq]);
        let (fls, zero, no_t) = (self.s.m.bool(false), self.s.m.i32(0), self.s.m.f32(0));
        // (value on a triangle hit, on a traced miss, in an untraced lane)
        let mut values = vec![(hit, fls, fls), (t, t, no_t), (front, fls, fls), (geometry, zero, zero)];
        if needs_bary {
            values.extend(self.query_barycentrics(read, rq, true).map(|v| (v, no_t, no_t)));
        }
        values.extend(self.query_fields(read, rq, true).into_iter().map(|v| (v, zero, zero)));
        self.s.m.terminate(read, Term::Br(join));
        let mut out = Vec::with_capacity(values.len());
        for (v, miss, default) in values {
            let ty = self.s.m.type_of(v);
            let phi = self.s.m.phi(join, ty);
            self.s.m.set_phi(phi, vec![(v, read), (miss, test), (default, entry)]);
            out.push(phi);
        }
        (join, out)
    }

    /// The triangle's barycentrics (`committed`: the committed hit's), in block `c`.
    fn query_barycentrics(&mut self, c: usize, rq: V, committed: bool) -> [V; 2] {
        let f32t = self.s.t.f32;
        let op = if committed { 194 } else { 193 };
        let (i, j) = (self.s.m.i8(0), self.s.m.i8(1));
        let bi = self.s.op(c, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, op, &[rq, i]);
        let bj = self.s.op(c, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, op, &[rq, j]);
        [bi, bj]
    }

    /// The hit kind of a triangle hit: 0xFE front face, 0xFF back face.
    fn hit_kind(&mut self, c: usize, front: V) -> V {
        let (f, k) = (self.s.m.i32(0xFE), self.s.m.i32(0xFF));
        self.s.m.select(c, front, f, k)
    }

    /// At P', under the guard: the candidate registers and the candidate's field registers.
    fn ray_candidate(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let body = site.body.as_ref().ok_or("a candidate at a site without a body")?;
        let (rq, _, _) = self.open_query(s)?;
        let (i1, f32t) = (self.s.t.i1, self.s.t.f32);
        let guard = self.guard(b, i)?;
        let gate = self.begin_guarded(guard);
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let t = self.s.op(c, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 199, &[rq]);
        let front = self.s.op(c, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1, 191, &[rq]);
        let bary = body
            .candidates
            .iter()
            .any(|o| matches!(o.1, Meaning::BaryI | Meaning::BaryJ))
            .then(|| self.query_barycentrics(c, rq, false));
        let mut regs = Vec::new();
        let mut values = Vec::new();
        for &(reg, meaning) in body.candidates {
            let v = match meaning {
                Meaning::T => self.as_int(t),
                Meaning::HitKind => self.hit_kind(c, front),
                Meaning::Facing(front_positive) => {
                    let one = if front_positive { 1.0f32 } else { -1.0 };
                    let (yes, no) = (self.s.m.i32(one.to_bits()), self.s.m.i32((-one).to_bits()));
                    self.s.m.select(c, front, yes, no)
                }
                Meaning::Hit | Meaning::Instance => self.s.m.i32(1),
                Meaning::BaryI | Meaning::BaryJ => {
                    let [bi, bj] = bary.ok_or("barycentrics not read")?;
                    self.as_int(if meaning == Meaning::BaryI { bi } else { bj })
                }
                Meaning::Zero => zero,
                Meaning::Keep => {
                    let entry = inst.read(reg).ok_or("an unread kept candidate")?;
                    self.i32_of(entry)?
                }
                Meaning::Count | Meaning::GaveUp | Meaning::CommittedTOrEntry | Meaning::CommittedT | Meaning::Flag => {
                    return Err("a candidate register the query cannot give");
                }
            };
            regs.push(reg);
            values.push((v, zero));
        }
        for (reg, v) in s.candidate_fields().into_iter().zip(self.query_fields(c, rq, false)) {
            regs.push(reg);
            values.push((v, zero));
        }
        let out = self.end_guarded(gate, &values);
        for (reg, v) in regs.into_iter().zip(out) {
            self.write_placed(inst, reg, v, guard);
        }
        Ok(())
    }

    /// At J: `CommitNonOpaqueTriangleHit` where the decision register holds the commit
    /// value, under J's guard; diagnostics builds count the commits.
    fn ray_commit(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let body = site.body.as_ref().ok_or("a commit at a site without a body")?;
        let (rq, _, _) = self.open_query(s)?;
        let void = self.s.t.void;
        let guard = self.guard(b, i)?;
        let d = inst.read(Reg::V(body.decision)).ok_or("an unread decision register")?;
        let d = self.i32_of(d)?;
        let c = self.cur;
        let (p, value) = match body.commit {
            sites::Commit::Eq(k) => (pred::EQ, k),
            sites::Commit::Ne(k) => (pred::NE, k),
        };
        let want = self.s.m.i32(value);
        let yes = self.s.m.cmp(c, p, d, want);
        let yes = match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, yes),
            None => yes,
        };
        let (commit, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(yes, commit, join));
        self.s.op(commit, "rayQuery_CommitNonOpaqueTriangleHit", Attr::NoUnwind, void, 182, &[rq]);
        if sites::counted_site(s.site) {
            self.body_count(commit, s, 2);
        }
        self.s.m.terminate(commit, Term::Br(join));
        self.cur = join;
        Ok(())
    }

    /// At X', under the guard: the outputs and the committed field registers from the
    /// committed hit, in lanes that traced; a miss elsewhere. Diagnostics builds count the
    /// hits and keep samples of them.
    fn ray_committed(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let (rq, traced, ray) = self.open_query(s)?;
        let guard = self.guard(b, i)?;
        self.committed_outputs(inst, s, site, guard, traced, rq, Some(ray))
    }

    /// The outputs and committed fields of site `s` from its finished query `rq`, in the
    /// lanes of `guard` that `traced`; a miss elsewhere. `ray` for the samples of a loop's
    /// hits.
    #[allow(clippy::too_many_arguments)]
    fn committed_outputs(
        &mut self,
        inst: &Inst,
        s: Synthetic,
        site: &sites::Site,
        guard: Option<V>,
        traced: V,
        rq: V,
        ray: Option<[V; 8]>,
    ) -> Result<(), Why> {
        let (i1, i32t, f32t) = (self.s.t.i1, self.s.t.i32, self.s.t.f32);
        let c = self.cur;
        let run = match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, traced),
            None => traced,
        };
        let needs_bary = site.outputs.iter().any(|o| matches!(o.1, Meaning::BaryI | Meaning::BaryJ));
        let (hit, t, front, geometry, bary, fields, j, one, zero);
        if sites::committed_guard() {
            // `VICTORY_RT_COMMITTED_GUARD` (on): the committed-hit getters are read only behind the
            // status test (see `committed_record`), the same values as the form below, without
            // the invalid reads on a traced miss.
            let (join, out) = self.committed_record(c, run, rq, needs_bary);
            self.cur = join;
            j = join;
            (one, zero) = (self.s.m.i32(1), self.s.m.i32(0));
            let n = 2 * usize::from(needs_bary);
            (hit, t, front, geometry) = (out[0], self.as_int(out[1]), out[2], out[3]);
            bary = out[4..4 + n].iter().map(|&v| self.as_int(v)).collect::<Vec<V>>();
            fields = out[4 + n..].to_vec();
        } else {
            let gate = self.begin_guarded(Some(run));
            let d = self.cur;
            let status = self.s.op(d, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 184, &[rq]);
            // (COMMITTED_TRIANGLE_HIT)
            let one_in = self.s.m.i32(1);
            let hit_in = self.s.m.cmp(d, pred::EQ, status, one_in);
            let t_in = self.s.op(d, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[rq]);
            let front_in = self.s.op(d, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1, 192, &[rq]);
            let bary_in = needs_bary.then(|| self.query_barycentrics(d, rq, true));
            let fields_in = self.query_fields(d, rq, true);
            // (for the samples: the geometry index itself)
            let geometry_in = self.s.op(d, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 209, &[rq]);
            let (fls, zero_in, no_t) = (self.s.m.bool(false), self.s.m.i32(0), self.s.m.f32(0));
            let mut values = vec![(hit_in, fls), (t_in, no_t), (front_in, fls), (geometry_in, zero_in)];
            values.extend(bary_in.iter().flatten().map(|&v| (v, no_t)));
            values.extend(fields_in.iter().map(|&v| (v, zero_in)));
            let out = self.end_guarded(gate, &values);
            j = self.cur;
            (one, zero) = (one_in, zero_in);
            (hit, t, front, geometry) = (out[0], self.as_int(out[1]), out[2], out[3]);
            bary = out[4..4 + 2 * usize::from(needs_bary)].iter().map(|&v| self.as_int(v)).collect::<Vec<V>>();
            fields = out[4 + 2 * usize::from(needs_bary)..].iter().map(|&v| self.s.m.select(j, hit, v, zero)).collect::<Vec<V>>();
        }
        // (the hit's data that is no getter's alone: `rayquery_hostdata.rs`)
        let needs = s.host_needs();
        let (mut j, mut fields) = (j, fields);
        if needs != Default::default() {
            self.cur = j;
            fields.extend(self.hit_data(s, needs, hit, rq)?);
            j = self.cur;
        }
        let kind = self.hit_kind(j, front);
        let (mut regs, mut vals) = (Vec::new(), Vec::new());
        for &(reg, meaning) in site.outputs {
            let at_e = |l: &mut Self| -> Result<V, Why> {
                let v = inst.read(Reg::V(reg)).ok_or("an unread output register")?;
                l.i32_of(v)
            };
            let v = match meaning {
                Meaning::Hit | Meaning::Instance => self.s.m.select(j, hit, one, zero),
                Meaning::Zero => zero,
                Meaning::Count => self.walk_count(j, s).unwrap_or(zero),
                Meaning::GaveUp => match self.ray_queries.get(&s.site).and_then(|q| q.stopped) {
                    Some(stopped) => {
                        let all = self.s.m.i32(u32::MAX);
                        self.s.m.select(j, stopped, all, zero)
                    }
                    None => zero,
                },
                Meaning::Keep => at_e(self)?,
                Meaning::CommittedTOrEntry => {
                    let e = at_e(self)?;
                    self.s.m.select(j, hit, t, e)
                }
                Meaning::HitKind => {
                    let e = at_e(self)?;
                    self.s.m.select(j, hit, kind, e)
                }
                Meaning::BaryI | Meaning::BaryJ => {
                    let e = at_e(self)?;
                    let v = bary[usize::from(meaning == Meaning::BaryJ)];
                    self.s.m.select(j, hit, v, e)
                }
                Meaning::T | Meaning::CommittedT | Meaning::Flag | Meaning::Facing(_) => return Err("an output the committed hit cannot give"),
            };
            regs.push(Reg::V(reg));
            vals.push(v);
        }
        // (a group without committed loads has no field registers)
        let committed = s.committed_fields();
        vals.extend(fields.iter().copied().take(committed.len()));
        regs.extend(committed);
        if let Some(ray) = ray.filter(|_| sites::counted_site(s.site)) {
            let (count, after) = (self.s.m.new_block(), self.s.m.new_block());
            self.s.m.terminate(j, Term::CondBr(hit, count, after));
            self.body_count(count, s, 3);
            self.s.m.terminate(count, Term::Br(after));
            self.cur = after;
            if s.site < SAMPLE_SITES {
                let front = self.s.m.cast(after, Cast::ZExt, front, i32t);
                let [index, id, primitive] = [fields[2], fields[0], fields[4]];
                let geometry = self.s.m.select(after, hit, geometry, zero);
                let none = self.s.m.i32(0);
                let record: Vec<V> =
                    ray.iter().copied().chain([t, index, id, geometry, primitive, front, none, none]).collect();
                self.body_sample(s, hit, &record);
            }
        }
        for (reg, v) in regs.into_iter().zip(vals) {
            self.write_placed(inst, reg, v, guard);
        }
        Ok(())
    }

    /// The walk's count after it, in block `c`: the candidates the loop ran the code for, and
    /// where the cap ended a walk that leaves before it tests a node, the pass that was
    /// counted and left, so that the title's `cap <= count` says it gave up.
    fn walk_count(&mut self, c: usize, s: Synthetic) -> Option<V> {
        let q = self.ray_queries.get(&s.site)?;
        let (passes, early, stopped) = (q.passes?, q.cap.is_some_and(|c| c.1), q.stopped);
        Some(match stopped.filter(|_| early) {
            Some(stopped) => {
                let one = self.s.m.i32(1);
                let left = self.s.m.bin(c, Bin::Add, passes, one);
                self.s.m.select(c, stopped, left, passes)
            }
            None => passes,
        })
    }

    /// Adds 1 to cell `cell` of site `s`'s counts, in block `block`.
    fn body_count(&mut self, block: usize, s: Synthetic, cell: u32) {
        let i32t = self.s.t.i32;
        let h = self.s.root_uav_handle(SLOT_RT_COUNTS);
        let (zero, one) = (self.s.m.i32(0), self.s.m.i32(1));
        let byte = self.s.m.i32((s.site * 4 + cell) * 4);
        let iu = self.s.m.undef(i32t);
        self.s.op(block, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[h, zero, byte, iu, iu, one]);
    }

    /// A site with a candidate body, at X': where it hit, the lane's sample ([`SAMPLES_AT`])
    /// if it is among the first: `record` (the ray, the committed hit's t, instance index,
    /// instance ID, geometry, primitive and front face, two dwords 0).
    fn body_sample(&mut self, s: Synthetic, hit: V, record: &[V]) {
        let (i32t, void) = (self.s.t.i32, self.s.t.void);
        let c = self.cur;
        let area = SAMPLES_AT + s.site * SITE_SAMPLES;
        let (take, store, join) = (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(hit, take, join));
        let h = self.s.root_uav_handle(SLOT_RT_COUNTS);
        let (iu, zero, one, four) = (self.s.m.undef(i32t), self.s.m.i32(0), self.s.m.i32(1), self.s.m.i32(4));
        let counter = self.s.m.i32(area * 4);
        let n = self.s.op(take, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[h, zero, counter, iu, iu, one]);
        let limit = self.s.m.i32(SAMPLES_KEPT);
        let room = self.s.m.cmp(take, pred::IULT, n, limit);
        self.s.m.terminate(take, Term::CondBr(room, store, join));
        let stride = self.s.m.i32(SAMPLE_DWORDS);
        let first = self.s.m.i32(area + 1);
        let at = self.s.m.bin(store, Bin::Mul, n, stride);
        let at = self.s.m.bin(store, Bin::Add, first, at);
        let at = self.s.m.bin(store, Bin::Mul, at, four);
        let (mask, align) = (self.s.m.i8(0xF), self.s.m.i32(4));
        for (q, quad) in record.chunks(4).enumerate() {
            let off = self.s.m.i32(16 * q as u32);
            let byte = self.s.m.bin(store, Bin::Add, at, off);
            let mut args = vec![h, byte, iu];
            args.extend(quad);
            args.extend([mask, align]);
            self.s.op(store, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &args);
        }
        self.s.m.terminate(store, Term::Br(join));
        self.cur = join;
    }
}
