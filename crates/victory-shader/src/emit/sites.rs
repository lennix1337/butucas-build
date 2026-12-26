//! Host ray queries in place of the console compiler's inlined structure walks.
//!
//! The title's trace programs are D3D12 inline ray tracing compiled for the console: each
//! query is a walk of the console's own structure format, inlined into the program. The
//! programs listed here by hash have such a walk replaced, at decode time, by synthetic instructions that the lowering turns into a host ray query on a host
//! structure the layer builds. Everything else of the program is
//! translated as before; a program not listed, or one whose code does not pass every check
//! below, is translated with its walks.
//!
//! A site, in the program's console code (byte offsets):
//! - **E**, the block the walk's loop is entered at from outside it, and **X**, the block
//!   the walk leaves to; **W**, the blocks reachable from E without passing X, is the walk.
//! - the node test in W the walk starts at (`image_bvh64_intersect_ray`, or in the 32-bit
//!   form `image_bvh_intersect_ray` on the top level, with a second one on the bottom level),
//!   whose operands name the ray's registers: t max, origin, direction (the walk changes
//!   them inside W; at E they hold the ray the query was given);
//! - the scalar load of the structure view (an SRV of a ray-tracing structure in a
//!   descriptor table) the walk starts from, and the loads outside W of the structure's
//!   root pointer (header +48), which become the constant 1: a non-empty root, whose
//!   emptiness the host query decides instead;
//! - the query's flags, instance mask and t min (a constant, or a register the walk's
//!   triangle test reads), read from the walk's code;
//! - the registers the code after X reads of what W wrote, each with its meaning;
//! - the loads after X of fields of the committed hit's instance and triangle,
//!   through the node pointers the walk leaves, each with its field;
//! - where the walk runs title code for each non-opaque candidate (a candidate body):
//!   the body's first instruction C and the instruction J where the walk takes over
//!   again, the register whose value decides a commit and the value (or the value it must
//!   not have) that commits, the candidate registers the body reads with their meanings, and
//!   the body's loads of the candidate's fields;
//! - the other site of a pair: two sites whose committed hits one block after both reads.
//!
//! Checked against the code before anything is replaced ([`plan`]), each by name in the
//! reason a program is left as it was: one entry and one exit; the node tests in W are
//! exactly the listed ones, the first names the listed ray registers and takes its nodes'
//! addresses from the listed view; W stores nothing and exports nothing (LDS writes aside:
//! the walk's stack) and holds no LDS atomic but the exchange that pops that stack; EXEC at
//! X is EXEC at E; every value W defines that is read after it is in a listed register, and
//! a node pointer it leaves is read only by the committed-status test and as the address of
//! listed loads (a zero test of it may pick a lane mask); every memory access outside W whose address comes from a structure view or
//! a node pointer is a listed load, and a field load's bits the query does not give are
//! dropped by each use. A body is entered only at C and left only to J, holds no node test,
//! LDS access or cross-lane operation but first-lane reads (each lane's own there,
//! [`bodies`]), writes no output, and reads of what the walk defines only the candidate
//! registers; the walk after J takes the candidate's node
//! pointer exactly where the decision register holds the listed commit value.
//!
//! A site without a body becomes one query at E. A site with a body
//! becomes a per-lane `Proceed` loop around the body, which stays as it is: E traces the
//! ray, the loop head steps the query, the edge into C gives the candidate registers and
//! fields, J commits where the decision says so, and the edge out to X gives the committed
//! hit's outputs and fields; each listed field load becomes a copy of its field's register.
//!
//! Diagnostics builds substitute as release builds do; a site with a body there also counts
//! its lanes, candidates, commits and hits into the counters the host reads back
//! ([`SLOT_RT_COUNTS`]), and keeps samples of the hits.
//!
//! The table holds offsets in the program's code and small constants read from it. Those
//! are facts of the title, not of this code: they lie in [`TABLE_FILE`], an approved input of
//! `compat/` embedded in the executable ([`victory_core::title`]), and are read once, at run
//! time.
//!
//! `VICTORY_RT_HOST=1` turns the substitution on ([`enabled`]). Without it, or without the
//! file, no program is listed and nothing is translated or keyed otherwise.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::gfx10::{Encoding, Fields, Instruction, Operand};
use crate::ir::{Block, EXEC, Exit, Inst, Program, Reg, Value};
use crate::structure::{Atom, Bool, Bools, Structured};
use crate::ShaderError;

pub(crate) mod bodies;
mod coverage;
pub use coverage::walks_structures;
pub(crate) mod hostdata;
mod held;
#[cfg(test)]
mod lane_tests;
mod parse;
pub(crate) mod recognise;
mod views;

/// Whether the sites with a candidate body count their lanes, candidates, commits and hits
/// and keep samples of the hits ([`SLOT_RT_COUNTS`]; diagnostics builds).
pub fn counted() -> bool {
    cfg!(feature = "diagnostics")
}


/// What a register holds: after X, of the committed hit; at a candidate body's first
/// instruction, of the candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Meaning {
    /// The walk's committed node pointer, 0 when it enters the walk and a triangle's pointer
    /// after a commit (never 0, its type bit 2 clear): the query gives 1 on a hit, 0 on a
    /// miss. Read only by the committed-status test ([`status_test`]), which gives the same
    /// for both, and, where the site lists field loads, as an operand of address arithmetic
    /// that ends in listed loads ([`memory_check`]). A candidate's triangle pointer: 1.
    Hit,
    /// The instance's pointer: as [`Meaning::Hit`].
    Instance,
    /// The walk's iteration count, 0 when it enters the walk: 0 (the query has no cap). A
    /// candidate's: the instance's front-counter-clockwise bit, which a body XORs into a
    /// hit kind it is given before that bit ([`Meaning::HitKind`]): 0, since the query's
    /// front face already holds the instance's winding.
    Zero,
    /// The walk's t max, which each commit shortens to the committed t: the committed t on
    /// a hit, else the register's value at E.
    CommittedTOrEntry,
    /// A candidate's t.
    T,
    /// D3D12's hit kind, 0xFE for a front face and 0xFF for a back face (the console computes
    /// it from the denominator's sign and the instance's counter-clockwise flag, which the
    /// host's front face holds). Committed: the register's value at E on a miss. A
    /// candidate's may be the kind from the denominator's sign alone, where the body XORs
    /// the instance's flag in itself from a register that then has [`Meaning::Zero`].
    HitKind,
    /// The barycentrics, the console's I and J over the denominator: bary.x, bary.y.
    /// Committed: the register's value at E on a miss.
    BaryI,
    BaryJ,
    /// The walk's own count of its passes, read after it: the candidates its query's loop
    /// ran the title's code for, which the walk's cap bounds (a site without a body: 0).
    /// The console counts node visits, at least as many; the title's code asks only whether
    /// the count reached the cap, which the two answer alike unless a ray has that many
    /// candidates. Where the cap ended a walk that leaves before it tests a node, the pass
    /// counted and left is in it too ([`Cap::Reg`]).
    Count,
    /// The walk's flag of having stopped at its cap: all ones where the query's loop did.
    GaveUp,
    /// A candidate's: a float whose sign says the face, 1 or -1, for a body that makes the
    /// hit kind itself; positive on a front face where the field is true.
    Facing(bool),
    /// A register the walk uses for itself that the analysis of lanes cannot prove unread
    /// after it: the value it had at E.
    Keep,
    /// A candidate's: the committed t so far.
    #[allow(dead_code, reason = "part of the data model; no walk read so far gives it")]
    CommittedT,
    /// A walk's yes-or-no, 0 or 1.
    #[allow(dead_code, reason = "part of the data model; no walk read so far gives it")]
    Flag,
}

impl Meaning {
    /// Whether the query reads the register's value at E (the value it keeps on a miss).
    fn reads_entry(self) -> bool {
        matches!(self, Meaning::CommittedTOrEntry | Meaning::HitKind | Meaning::BaryI | Meaning::BaryJ | Meaning::Keep)
    }

    /// A node pointer: read only by the status test and address arithmetic.
    fn pointer(self) -> bool {
        matches!(self, Meaning::Hit | Meaning::Instance)
    }
}

/// A field of the console's structure a listed load reads, and what the query
/// gives for it: of the candidate inside a body, of the committed hit after X.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Field {
    /// Instance +48: InstanceID in bits 0-23. The mask in bits 24-31 has no ray-query
    /// getter: those bits are 0, and every use of the load must clear them.
    InstanceId,
    /// Instance +52: the contribution to the hit group index in bits 0-23. The instance
    /// flags in bits 24-31 likewise.
    Contribution,
    /// Instance +56 or +60: only a base for further listed loads; 0.
    Base,
    /// Instance +112: InstanceIndex.
    InstanceIndex,
    /// Triangle +48: GeometryIndex << 8. Bit 0 (the geometry's opaque flag on the console)
    /// is 0, and every use must clear it.
    Geometry,
    /// Triangle +52 or +56, chosen by the node pointer's kind (`& 7`): PrimitiveIndex (the
    /// query's hit is one triangle, whichever of a node's two the console's pointer named).
    Primitive,
    /// A row (0 to 2) of the instance's object-to-world 3x4 matrix, instance +0, +16 or +32
    /// ([`hostdata`]).
    ObjectToWorld(u8),
    /// The structure header's frame word, +60 ([`hostdata::HEADER_FRAME`]).
    HeaderFrame,
    /// A triangle node's word that orders its vertices, +60 ([`hostdata::ORDER_WORD`]).
    OrderByte,
    /// Position of vertex 0 to 2 of the hit triangle ([`hostdata`]).
    VertexPosition(u8),
}

/// Field registers per query ([`Field::slot`]).
pub(crate) const FIELD_REGS: u8 = 5;

impl Field {
    /// Its register among a query's field registers; `None`: a constant.
    pub(crate) fn slot(self) -> Option<u8> {
        match self {
            Field::InstanceId => Some(0),
            Field::Contribution => Some(1),
            Field::InstanceIndex => Some(2),
            Field::Geometry => Some(3),
            Field::Primitive => Some(4),
            Field::Base | Field::ObjectToWorld(_) | Field::HeaderFrame | Field::OrderByte | Field::VertexPosition(_) => None,
        }
    }

    /// Whether its load becomes something other than one register or a small constant
    /// ([`hostdata::replace_load`]): given for the committed hit alone.
    fn host(self) -> bool {
        matches!(self, Field::ObjectToWorld(_) | Field::HeaderFrame | Field::OrderByte | Field::VertexPosition(_))
    }

    /// The bits the query does not give, which no use of the load may keep.
    fn unknown(self) -> u32 {
        match self {
            Field::InstanceId | Field::Contribution => 0xFF00_0000,
            Field::Geometry => 1,
            _ => 0,
        }
    }
}

/// A candidate body: the title code the walk runs for a non-opaque candidate,
/// kept as it is inside a per-lane `Proceed` loop. Offsets are of instructions; a block is
/// split where one falls inside it.
#[derive(Debug, Clone)]
pub(crate) struct Body {
    /// The body's first instruction.
    pub c: usize,
    /// The instruction where the walk takes over again: the select that copies the
    /// candidate into the committed registers where the decision register holds the commit
    /// value. It and the walk after it go; a `CommitNonOpaqueTriangleHit` takes its place.
    pub j: usize,
    /// The decision register (a VGPR) and the values of it that commit.
    pub decision: u8,
    pub commit: Commit,
    /// The candidate registers the body reads (VGPRs, or SGPRs where the console read
    /// them by the first lane), with their meanings.
    pub candidates: &'static [(Reg, Meaning)],
    /// The loads through the candidate pointers inside the body.
    pub loads: &'static [(usize, Field)],
}

/// Which values of a body's decision register commit the candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Commit {
    /// This value.
    Eq(u32),
    /// Any value but this one.
    Ne(u32),
}

/// The query's t min.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Tmin {
    Const(f32),
    /// A VGPR the walk does not write, which the walk's triangle test (the instruction at
    /// `test`, in W) compares t against: its value at E.
    Reg { reg: u8, test: usize },
}

/// The query's ray flags: the bits the walk's code fixes, and, where the walk reads them
/// from a register, that register's low byte with them (the run's D3D12 flags). `fixed`
/// never holds an opacity bit the register can set too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Flags {
    pub fixed: u32,
    pub reg: Option<Reg>,
    /// The walk commits every triangle its culls keep, opaque or not, and runs no code for
    /// any: where the register does not cull the non-opaque ones, the trace forces opacity
    /// (D3D12 does not let one trace do both). The register's cull of opaque triangles is
    /// not the walk's.
    pub commits_all: bool,
}

/// The query's instance inclusion mask: a constant, or the low byte of a register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mask {
    Const(u32),
    Reg(Reg),
}

/// The most candidates the walk runs the title's code for, by the bound of its count of
/// passes. Kept with the site; the query does not take it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cap {
    None,
    Const(u32),
    /// A candidate's code runs while the candidates before it (`early`: with it) are fewer
    /// than the register. `early` is a walk that compares its count, this pass already in
    /// it, before it tests a node: it leaves one pass sooner than one that compares after.
    Reg { reg: Reg, early: bool },
}

/// Where the walk's structure view comes from: the `s_load_dwordx4` at this offset, from
/// a fixed place of a descriptor table or from the view heap (a place picked as the
/// program runs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    Table(usize),
    Heap(usize),
}

impl View {
    pub(crate) fn load(self) -> usize {
        match self {
            View::Table(at) | View::Heap(at) => at,
        }
    }
}

/// One query site of a program.
#[derive(Debug, Clone)]
pub(crate) struct Site {
    pub entry: usize,
    pub exit: usize,
    /// The node test inside W the walk starts at (the top level's in the 32-bit form).
    pub test: usize,
    /// The 32-bit form: the bottom level's node test inside W. `None`: the 64-bit form, one
    /// node test for both levels.
    pub bottom: Option<usize>,
    /// The ray as the node test names it: t max, origin x y z, direction x y z (VGPRs).
    pub ray: [u8; 7],
    /// The structure view.
    pub view: View,
    /// The loads of the structure's root pointer outside W.
    pub roots: &'static [usize],
    pub flags: Flags,
    pub mask: Mask,
    pub tmin: Tmin,
    pub cap: Cap,
    pub outputs: &'static [(u8, Meaning)],
    /// The loads of committed fields after X. For a group, those after several of its
    /// sites are listed with one of them.
    pub loads: &'static [(usize, Field)],
    pub body: Option<Body>,
    /// The sites whose committed pointers reach one committed load, named by the lowest of
    /// their places in the program (a site alone: its own). A group writes one set of
    /// committed field registers, each site under its own lanes.
    pub group: usize,
}

impl Site {
    /// Whether `r` is one of the listed outputs.
    fn output(&self, r: Reg) -> bool {
        self.meaning(r).is_some()
    }

    fn meaning(&self, r: Reg) -> Option<Meaning> {
        match r {
            Reg::V(v) => self.outputs.iter().find(|o| o.0 == v).map(|o| o.1),
            _ => None,
        }
    }

    /// Whether the edge into the body writes `r` anew: a candidate register but not one kept,
    /// which the body reads as the code before the walk and the walk's commits left it.
    fn writes_for_body(&self, r: Reg) -> bool {
        self.body.as_ref().is_some_and(|body| body.candidates.iter().any(|c| c.0 == r && c.1 != Meaning::Keep))
    }

    /// Whether `r` is one of the body's candidate registers.
    fn candidate(&self, r: Reg) -> bool {
        self.body.as_ref().is_some_and(|body| body.candidates.iter().any(|c| c.0 == r))
    }

    /// The registers the query's settings are read from as the program runs: t min, the
    /// flags, the mask.
    fn settings(&self) -> impl Iterator<Item = Reg> {
        let tmin = match self.tmin {
            Tmin::Reg { reg, .. } => Some(Reg::V(reg)),
            Tmin::Const(_) => None,
        };
        let mask = match self.mask {
            Mask::Reg(r) => Some(r),
            Mask::Const(_) => None,
        };
        let cap = match self.cap {
            Cap::Reg { reg, .. } if self.body.is_some() => Some(reg),
            _ => None,
        };
        tmin.into_iter().chain(self.flags.reg).chain(mask).chain(cap)
    }

    /// The registers the query's trace reads besides EXEC: the ray and the settings.
    fn ray_inputs(&self) -> Vec<Reg> {
        let ray = self.ray.iter().map(|&r| Reg::V(r));
        dedup(ray.chain(self.settings()).collect())
    }

    /// The outputs whose value at E the query keeps on a miss.
    fn entry_outputs(&self) -> Vec<Reg> {
        self.outputs.iter().filter(|o| o.1.reads_entry()).map(|o| Reg::V(o.0)).collect()
    }

    /// Whether the query's committed t is an output.
    pub(crate) fn needs_t(&self) -> bool {
        self.outputs.iter().any(|o| o.1 == Meaning::CommittedTOrEntry)
    }

    /// The registers the query reads besides EXEC: the ray, the settings, and the
    /// outputs whose value at E it gives on a miss.
    fn inputs(&self) -> Vec<Reg> {
        dedup(self.ray_inputs().into_iter().chain(self.entry_outputs()).collect())
    }
}

/// `regs` without repeats, in order.
fn dedup(regs: Vec<Reg>) -> Vec<Reg> {
    let mut out: Vec<Reg> = Vec::with_capacity(regs.len());
    for r in regs {
        if !out.contains(&r) {
            out.push(r);
        }
    }
    out
}

struct Entry {
    hash: u64,
    /// As listed: no cap, and a walk's count and cap flag given as 0.
    sites: &'static [Site],
    /// [`Entry::complete`], once the program was translated.
    completed: crate::asked::Memo<Result<&'static [Site], String>>,
}

impl Entry {
    /// The sites the program is lowered with: complete once it was translated.
    fn lowered(&self) -> &'static [Site] {
        self.completed.made().and_then(|done| done.as_ref().ok().copied()).unwrap_or(self.sites)
    }

    /// The listed sites with what the table does not record and each walk's own code says
    /// (`read`, the recogniser's sites of the same program): its cap, and its count and cap
    /// flag in the place of the 0 listed for them.
    fn complete(&self, read: impl FnOnce() -> Result<&'static [Site], String>) -> Result<&'static [Site], String> {
        self.completed
            .get(|| {
                let read = read()?;
                let sites = self.sites.iter().map(|site| {
                    let walk = read.iter().find(|w| w.entry == site.entry).ok_or_else(|| format!("no walk read at {:#x}", site.entry))?;
                    let counted = |reg: u8| walk.outputs.iter().find(|o| o.0 == reg && matches!(o.1, Meaning::Count | Meaning::GaveUp));
                    let outputs = site.outputs.iter().map(|&(reg, listed)| {
                        (reg, counted(reg).filter(|_| listed == Meaning::Zero).map_or(listed, |o| o.1))
                    });
                    Ok(Site { cap: walk.cap, outputs: outputs.collect::<Vec<_>>().leak(), ..site.clone() })
                });
                Ok(sites.collect::<Result<Vec<_>, String>>()?.leak())
            })
            .clone()
    }
}

/// The table's file ([`victory_core::title::file`]): one `[[program]]` per program (`hash`, as logs name
/// it, a string), its `[[program.site]]` tables with the fields of [`Site`] and, for a site
/// with a candidate body, `[program.site.body]` with those of [`Body`].
pub const TABLE_FILE: &str = "rt_sites.toml";

/// `VICTORY_RT_HOST=1`: the listed structure walks become host ray queries. Off by default,
/// read once; part of the cache key of each listed program ([`key`]). On only once the
/// host has said it binds what such a program declares ([`host_binds`]).
pub fn enabled() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    HOST_BINDS.load(Ordering::Acquire)
        && *ON.get(|| crate::asked::is_one("VICTORY_RT_HOST"))
}

/// `VICTORY_RT_COMMITTED_GUARD` (on; `=0` is the form before): the committed-hit getters of a host
/// query (instance, geometry, primitive, barycentrics, front face) are read only in lanes whose query
/// committed a triangle hit. D3D12 allows only status and RayT on a miss; the older form read them in
/// every lane that traced and selected the result afterwards. Part of the key of each listed program
/// ([`key`]), and so of none that is not.
pub(crate) fn committed_guard() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::var("VICTORY_RT_COMMITTED_GUARD").ok().as_deref().map(str::trim) != Some("0"))
}

/// Which programs the recogniser ([`recognise`]) reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auto {
    /// None: the table's programs alone.
    Off,
    /// Those the table does not list.
    Listed,
    /// Every program; the table is left alone (to compare the two).
    Only,
}

/// `VICTORY_RT_AUTO`: unset, only the programs of the table are substituted, as before the
/// recogniser. `1` also substitutes every other program whose walks the recogniser reads from
/// its code ([`recognise`]); `only` reads every program by the recogniser. Needs
/// [`enabled`]. Read once; part of the cache key of each program with a walk ([`key`]).
pub fn auto() -> Auto {
    static AUTO: crate::asked::Memo<Auto> = crate::asked::Memo::new();
    *AUTO.get(|| match crate::asked::var("VICTORY_RT_AUTO").ok().as_deref().map(str::trim) {
        Some("1") => Auto::Listed,
        Some("only") => Auto::Only,
        _ => Auto::Off,
    })
}

thread_local! {
    /// Set by [`without_recognition`].
    static UNRECOGNISED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with the recogniser off on this thread: the host translates and keys so a
/// program it replaces (`VICTORY_RT_PACK`), whose translation only gives the interface the
/// replacement is checked against.
pub fn without_recognition<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            UNRECOGNISED.set(self.0);
        }
    }
    let _restore = Restore(UNRECOGNISED.replace(true));
    f()
}

/// [`auto`], on this thread, while the host takes queries at all ([`enabled`]).
fn recognising() -> Auto {
    if UNRECOGNISED.get() || !enabled() { Auto::Off } else { auto() }
}

static HOST_BINDS: AtomicBool = AtomicBool::new(false);

/// Takes [`host_binds`] back: for a preload that translated the walking programs to see what
/// they become and then leaves host ray tracing off. No translation runs beside this call.
pub fn host_unbinds() {
    HOST_BINDS.store(false, Ordering::Release);
}

/// The host calls this before its first translation or cache lookup, when it can bind the
/// structures ([`SLOT_RTAS`], [`USER_RTAS`]) and, in diagnostics builds, the counts
/// ([`SLOT_RT_COUNTS`]). Until then no program is substituted, whatever the switch says: a
/// substituted program without its structure bound would fail its pipeline or lose the card.
pub fn host_binds() {
    HOST_BINDS.store(true, Ordering::Release);
}

/// The table, empty while the switch is off or the file is not read whole.
fn table() -> &'static [Entry] {
    // (the switch is part of the question about the program, [`answer`]: on its own it would be in
    // every program's key once the host binds)
    if crate::asked::covered(enabled) { read_table() } else { &[] }
}

/// The programs the table lists, the substitution on or not: what the host asks before it decides
/// whether to take the title's ray tracing over at all.
pub fn table_programs() -> Vec<u64> {
    read_table().iter().map(|e| e.hash).collect()
}

/// The table file, read once.
fn read_table() -> &'static [Entry] {
    static TABLE: crate::asked::Memo<Vec<Entry>> = crate::asked::Memo::new();
    // (what a translation takes of the table is its program's sites: [`answer`], asked in [`substituted`])
    crate::asked::covered(|| TABLE.get(|| {
        let Some(text) = crate::asked::table_file(TABLE_FILE) else {
            eprintln!("RT-HOST: no {TABLE_FILE}; every walk is translated");
            return Vec::new();
        };
        parse::table(&String::from_utf8_lossy(&text)).and_then(within).unwrap_or_else(|why| {
            eprintln!("RT-HOST: {TABLE_FILE} not read ({why}); every walk is translated");
            Vec::new()
        })
    }))
}

/// The table if it fits what the host counts by program and by site.
fn within(entries: Vec<Entry>) -> Result<Vec<Entry>, String> {
    let sites: usize = entries.iter().map(|e| e.sites.len()).sum();
    if entries.len() > PROGRAMS || sites > RT_COUNTS as usize / 4 {
        return Err(format!("{} programs and {sites} sites: more than the counts hold", entries.len()));
    }
    Ok(entries)
}

/// Programs the table may list (the host sizes its per-program counts by it).
pub const PROGRAMS: usize = 16;

/// Host structure views a program may query: the root SRVs [`SLOT_RTAS`]`..+RTAS_VIEWS`.
pub const RTAS_VIEWS: u8 = 4;
/// The root SRV `t<SLOT_RTAS + k>` in `ROOT_CBV_SPACE`: the host top-level structure for the
/// structure view `k` of the program (`k` the place of a site's view load among the
/// distinct view loads of the program's sites, [`view_slot`]: sites that trace one view
/// share its slot), the one whose table slot and dword the user-data dword of kind
/// [`USER_RTAS`]` + k` names (the shader does not read the dword).
pub const SLOT_RTAS: u8 = 244;
/// The root UAV `u<SLOT_POOL>`: the host's pool of triangle positions, read by a program whose
/// walk's hit it reads vertices of (`victory-gpu`'s `rt/pool.rs` `Range`).
pub const SLOT_POOL: u8 = 254;
/// The root UAV `u<SLOT_INSTANCES + k>`: the instance array of the top level bound at
/// `t<SLOT_RTAS + k>`, one dword an instance, its copy in the pool.
pub const SLOT_INSTANCES: u8 = SLOT_RTAS;
/// The root UAV `u<SLOT_RT_COUNTS>`: four dwords per site at the site's ordinal in the table
/// times 4 ([`counter_site`]), where a site with a candidate body (diagnostics builds)
/// counts the lanes that traced, the candidates, the commits and the lanes that left with a
/// hit ([`has_body`]). A site without one counts nothing.
pub const SLOT_RT_COUNTS: u8 = 252;
/// Dwords of the [`SLOT_RT_COUNTS`] buffer.
pub const RT_COUNTS: u32 = 4 * 64;
/// The samples of the committed hits, in the [`SLOT_RT_COUNTS`] buffer from this dword
/// (after the counters and the instance pass's misses): for each of the first
/// [`SAMPLE_SITES`] sites by ordinal, [`SITE_SAMPLES`] dwords: the count of lanes that left
/// a site with a candidate body with a hit, then up to [`SAMPLES_KEPT`] records of
/// [`SAMPLE_DWORDS`], the first such lanes since the host last read and cleared the count. A
/// record: origin x y z, direction x y z, t min, t max, then of the committed hit t,
/// instance index, instance ID, geometry index, primitive index, front face (1 or 0), then
/// two dwords 0 (a record is stored in fours).
pub const SAMPLES_AT: u32 = RT_COUNTS + 4;
pub const SAMPLE_SITES: u32 = 16;
pub const SAMPLE_DWORDS: u32 = 16;
pub const SAMPLES_KEPT: u32 = 16;
pub const SITE_SAMPLES: u32 = 1 + SAMPLES_KEPT * SAMPLE_DWORDS;
/// Dwords of the samples.
pub const SAMPLES: u32 = SAMPLE_SITES * SITE_SAMPLES;
/// `RootType::Other` code: see [`SLOT_RTAS`].
pub const USER_RTAS: u32 = 0x110;

/// Of the site with ordinal `n` (its counters' place), for the host's report: the program's
/// hash, the site's place among the program's sites, the program's number of sites, and the
/// site's entry offset.
pub fn counter_site(n: usize) -> Option<(u64, usize, usize, usize)> {
    table()
        .iter()
        .flat_map(|e| e.sites.iter().enumerate().map(move |(k, s)| (e.hash, k, e.sites.len(), s.entry)))
        .nth(n)
}

/// Whether the site with ordinal `n` has a candidate body: only such a site has counters and
/// samples in [`SLOT_RT_COUNTS`].
pub fn has_body(n: usize) -> bool {
    site(n as u32).is_some_and(|s| s.body.is_some())
}

/// Sites in the table, all programs.
pub fn sites_listed() -> usize {
    table().iter().map(|e| e.sites.len()).sum()
}

/// Whether the program with this hash (as logs name it) has sites in the table.
pub fn listed(hash: u64) -> bool {
    table().iter().any(|e| e.hash == hash)
}

/// Whether the program with this hash has a site with a candidate body: its translation
/// counts in diagnostics builds ([`counted`]).
pub fn has_bodies(hash: u64) -> bool {
    table().iter().any(|e| e.hash == hash && e.sites.iter().any(|s| s.body.is_some()))
}

/// The number of the program with this hash: its place in the table (below [`PROGRAMS`]),
/// or [`PROGRAMS`] plus its place among the programs recognised in this process.
pub fn program(hash: u64) -> Option<usize> {
    table()
        .iter()
        .position(|e| e.hash == hash)
        .or_else(|| registry().iter().position(|r| r.hash == hash).map(|k| PROGRAMS + k))
}

/// The hash of the program at place `k` in the table.
pub fn program_hash(k: usize) -> Option<u64> {
    table().get(k).map(|e| e.hash)
}

/// A program the recogniser's sites were put in, in this process ([`recognise`]).
struct Recognised {
    hash: u64,
    /// The ordinal of its first site.
    first: u32,
    sites: &'static [Site],
}

/// Ordinals of recognised sites start here, above every ordinal of the table: those
/// have no counters and no samples ([`counted_site`]).
const RECOGNISED_AT: u32 = RT_COUNTS / 4;

fn registry() -> std::sync::MutexGuard<'static, Vec<Recognised>> {
    static REGISTRY: Mutex<Vec<Recognised>> = Mutex::new(Vec::new());
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the site with ordinal `n` counts its lanes: a site of the table, in diagnostics
/// builds (an ordinal that depends on the order of translation cannot be in cached code).
pub(crate) fn counted_site(n: u32) -> bool {
    counted() && n < RECOGNISED_AT
}

/// The sites of the program that holds ordinal `n`, and the ordinal of its first.
fn program_of(n: u32) -> Option<(u32, &'static [Site])> {
    if n >= RECOGNISED_AT {
        return registry().iter().find(|r| n >= r.first && n - r.first < r.sites.len() as u32).map(|r| (r.first, r.sites));
    }
    let mut first = 0;
    for e in table() {
        let len = e.sites.len() as u32;
        if n < first + len {
            return Some((first, e.lowered()));
        }
        first += len;
    }
    None
}

/// The site with ordinal `n`.
pub(crate) fn site(n: u32) -> Option<&'static Site> {
    let (first, sites) = program_of(n)?;
    sites.get((n - first) as usize)
}

/// The view loads from tables of the program that holds ordinal `n`, a site's each, and the
/// place of that site among them; none for a site whose structure is picked from the heap.
pub(crate) fn program_loads(n: u32) -> Option<(Vec<usize>, usize)> {
    let (first, sites) = program_of(n)?;
    let table = |s: &&Site| matches!(s.view, View::Table(_));
    let at = (n - first) as usize;
    sites.get(at).filter(table)?;
    Some((sites.iter().filter(table).map(|s| s.view.load()).collect(), sites[..at].iter().filter(table).count()))
}

/// The structure view of the site with ordinal `n`: the place of its view load among the
/// distinct view loads of its program's sites, in their order ([`SLOT_RTAS`]).
pub fn view_slot(n: u32) -> Option<u32> {
    let (first, sites) = program_of(n)?;
    let view = sites.get((n - first) as usize)?.view;
    // (a structure picked from the view heap takes no slot: `rayquery.rs` makes its handle there)
    program_views(sites).iter().position(|&v| v == view).map(|k| k as u32)
}

/// The distinct views of a program's sites, in their order.
fn program_views(sites: &[Site]) -> Vec<View> {
    let mut views: Vec<View> = Vec::new();
    for s in sites {
        if matches!(s.view, View::Table(_)) && !views.contains(&s.view) {
            views.push(s.view);
        }
    }
    views
}

/// Whether root SRV `slot` is one of the host structures ([`SLOT_RTAS`]).
pub fn is_rtas_slot(slot: u8) -> bool {
    (SLOT_RTAS..SLOT_RTAS + RTAS_VIEWS).contains(&slot)
}

/// The ordinal of the first site of the program with this hash.
fn first_ordinal(hash: u64) -> u32 {
    table().iter().take_while(|e| e.hash != hash).map(|e| e.sites.len() as u32).sum()
}

/// The hash the program in `container` is known by: the first 16 hex digits of its BLAKE3.
pub fn hash(container: &[u8]) -> u64 {
    let h = blake3::hash(container);
    let mut first = [0; 8];
    first.copy_from_slice(&h.as_bytes()[..8]);
    u64::from_be_bytes(first)
}

/// What the shader cache adds to the key of the translation of `container`: nothing unless it
/// is listed (and the switch is on); else every field of its sites as read, and in diagnostics
/// builds the ordinal of its first site, which places its counters and samples in the
/// translation ([`SLOT_RT_COUNTS`]). An edit of the table retranslates the programs it
/// changes and no others.
pub fn key(container: &[u8]) -> Vec<u8> {
    // (the per-program rules of the title's facts, `title_rules`, are named here too: this is the one
    // place the shader cache asks for what applies to a single program)
    let mut key = rt_key(container);
    key.extend(super::title_rules::key(container));
    key
}

fn rt_key(container: &[u8]) -> Vec<u8> {
    let hash = hash(container);
    // (no hashing twice, and none asked while the switch is off)
    let listed = answer(hash);
    if !listed.is_empty() {
        return listed;
    }
    let how = walks_answer();
    if !how.is_empty() && has_node_test(container) { how } else { Vec::new() }
}

/// What the table and its switches say of the program of `hash`: empty unless it is listed.
pub(crate) fn answer(hash: u64) -> Vec<u8> {
    if recognising() == Auto::Only {
        return Vec::new();
    }
    let Some(entry) = table().iter().find(|e| e.hash == hash) else {
        return Vec::new();
    };
    let ordinal = counted().then(|| first_ordinal(hash));
    let guard = if committed_guard() { "" } else { " unguarded" };
    format!("rt-host {ordinal:?} {:?}{guard}", entry.sites).into_bytes()
}

/// How a program whose walks the table does not list is translated: empty while they stay walks. (The recogniser's
/// code is in the translator's fingerprint already.)
pub(crate) fn walks_answer() -> Vec<u8> {
    if recognising() == Auto::Off {
        return Vec::new();
    }
    let guard = if committed_guard() { "" } else { " unguarded" };
    format!("rt-auto{guard}").into_bytes()
}

/// Whether the code of `container`'s programs holds a word that starts a node test
/// (`image_bvh[64]_intersect_ray`: the MIMG encoding with opcode 0xE6 or 0xE7). The code is
/// unpacked, not decoded: the container may hold it packed.
fn has_node_test(container: &[u8]) -> bool {
    let Ok(c) = crate::Container::parse(container) else { return false };
    let Ok(programs) = crate::native::container_programs(container, &c) else { return false };
    programs.iter().any(|p| {
        p.code.as_chunks::<4>().0.iter().any(|w| {
            let w = u32::from_le_bytes(*w);
            w & 0xFC00_0000 == 0xF000_0000 && matches!((w >> 18 & 0x7F) | (w & 1) << 7, 0xE6 | 0xE7)
        })
    })
}

/// What a synthetic instruction does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The query, at E: writes the outputs (lanes in EXEC).
    Query,
    /// At the program's start (where its sites use spare registers): all of them 0 in
    /// every lane.
    Init,
    /// A site with a candidate body, at E: allocates the query and traces the ray in the
    /// lanes in EXEC whose ray is valid; writes nothing.
    Trace,
    /// At the loop head P: the proceed flag ([`PROCEED`]) 1 where the query has a
    /// candidate (only in lanes that traced), else 0, in every lane.
    Proceed,
    /// At P', the edge into the body: the candidate registers and the candidate's field
    /// registers ([`CANDIDATE_FIELDS`]).
    Candidate,
    /// At J: `CommitNonOpaqueTriangleHit` where the decision register holds the commit
    /// value, under J's guard.
    Commit,
    /// At X', the edge out of the loop to X: the committed outputs and the committed
    /// field registers (from [`Synthetic::fields`]).
    Committed,
}

/// The `v_nop` word and the mark after it: an instruction of ours, never decoded from code.
const VNOP: u32 = 0x7E00_0000;
const MARK: u32 = 0x5254_4851;

/// Among the spare registers all sites of a program share (walks never nest): the proceed
/// flag, then the candidate's field registers ([`Field::slot`] order). Each group of sites
/// then has its own set for the committed hit's fields.
pub(crate) const PROCEED: u8 = 0;
pub(crate) const CANDIDATE_FIELDS: u8 = 1;
pub(crate) const SHARED_SPARES: u8 = CANDIDATE_FIELDS + FIELD_REGS;

/// A synthetic instruction ([`Kind`]) of site `site` (ordinal), with the first of the
/// shared spare registers and the first of the committed field registers it writes (its
/// group's; 0 where the group has none). [`Kind::Init`]'s `fields` is instead how many
/// spare registers there are.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Synthetic {
    pub kind: Kind,
    pub site: u32,
    pub spare: u8,
    pub fields: u8,
}

const KINDS: [Kind; 7] = [
    Kind::Query,
    Kind::Init,
    Kind::Trace,
    Kind::Proceed,
    Kind::Candidate,
    Kind::Commit,
    Kind::Committed,
];

impl Synthetic {
    /// The synthetic instruction `inst` is, if it is one.
    pub(crate) fn of(inst: &Instruction) -> Option<Synthetic> {
        let w = &inst.words;
        if w.len() != 6 || w[0] != VNOP || w[1] != MARK {
            return None;
        }
        let kind = *KINDS.get(w[2] as usize)?;
        Some(Synthetic { kind, site: w[3], spare: w[4] as u8, fields: w[5] as u8 })
    }

    fn machine(self, offset: usize) -> Instruction {
        let kind = KINDS.iter().position(|&k| k == self.kind).expect("listed") as u32;
        Instruction::new(offset, Encoding::Vop1, 0, &[VNOP, MARK, kind, self.site, u32::from(self.spare), u32::from(self.fields)])
    }

    /// The proceed flag of a site with a candidate body.
    pub(crate) fn proceed(self) -> Reg {
        Reg::V(self.spare + PROCEED)
    }

    /// The candidate's field registers.
    pub(crate) fn candidate_fields(self) -> Vec<Reg> {
        (0..FIELD_REGS).map(|k| Reg::V(self.spare + CANDIDATE_FIELDS + k)).collect()
    }

    /// The committed hit's field registers.
    pub(crate) fn committed_fields(self) -> Vec<Reg> {
        // (spare registers lie above the program's own: none starts at 0)
        if self.fields == 0 {
            return Vec::new();
        }
        (0..FIELD_REGS + self.host_needs().regs()).map(|k| Reg::V(self.fields + k)).collect()
    }

    /// What the site's group reads of the committed hit beyond its field registers.
    pub(crate) fn host_needs(self) -> hostdata::Needs {
        program_of(self.site)
            .and_then(|(first, sites)| sites.get((self.site - first) as usize).map(|s| hostdata::Needs::of(sites, s.group)))
            .unwrap_or_default()
    }

    /// [`Kind::Init`]'s spare registers.
    pub(crate) fn spares(self) -> Vec<Reg> {
        (0..self.fields).map(|k| Reg::V(self.spare + k)).collect()
    }

    /// Registers read and written (the IR's effects; a VGPR written is read too, for the
    /// lanes that keep it).
    pub(crate) fn effects(self, lanes: u8) -> (Vec<Reg>, Vec<Reg>) {
        let Some(site) = site(self.site) else { return (Vec::new(), Vec::new()) };
        let outputs: Vec<Reg> = site.outputs.iter().map(|o| Reg::V(o.0)).collect();
        let candidates: Vec<Reg> = site
            .body
            .iter()
            .flat_map(|b| b.candidates.iter().map(|c| c.0))
            .chain(self.candidate_fields())
            .collect();
        let committed: Vec<Reg> = outputs.iter().copied().chain(self.committed_fields()).collect();
        let reads_and = |w: &[Reg]| -> Vec<Reg> { self.operand_reads(lanes).into_iter().chain(w.iter().copied()).collect() };
        let (reads, writes) = match self.kind {
            // (a site without a body writes its committed hit at once)
            Kind::Query => (reads_and(&committed), committed),
            // (at the program's start, in every lane: nothing to keep)
            Kind::Init => (Vec::new(), self.spares()),
            Kind::Trace | Kind::Commit => (self.operand_reads(lanes), Vec::new()),
            Kind::Proceed => (reads_and(&[self.proceed()]), vec![self.proceed()]),
            Kind::Candidate => (reads_and(&candidates), candidates),
            Kind::Committed => (reads_and(&committed), committed),
        };
        (dedup(reads), writes)
    }

    /// [`crate::ir::operand_reads`]: its reads without the old value of a register it
    /// only writes.
    pub(crate) fn operand_reads(self, lanes: u8) -> Vec<Reg> {
        let Some(site) = site(self.site) else { return Vec::new() };
        let exec = (0..lanes).map(|i| Reg::S(EXEC + i));
        match self.kind {
            Kind::Query => dedup(site.inputs().into_iter().chain(exec).collect()),
            Kind::Init => Vec::new(),
            Kind::Trace => dedup(site.ray_inputs().into_iter().chain(exec).collect()),
            Kind::Proceed | Kind::Candidate => exec.collect(),
            Kind::Commit => {
                let decision = site.body.as_ref().map(|b| Reg::V(b.decision));
                dedup(decision.into_iter().chain(exec).collect())
            }
            Kind::Committed => dedup(site.entry_outputs().into_iter().chain(exec).collect()),
        }
    }

    fn inst(self, offset: usize, wave64: bool) -> Inst {
        let machine = self.machine(offset);
        let fields = machine.fields(wave64);
        let (reads, writes) = self.effects(1 + u8::from(wave64));
        Inst {
            machine,
            fields,
            reads: reads.into_iter().map(|r| (r, crate::ir::NONE)).collect(),
            writes: writes.into_iter().map(|r| (r, crate::ir::NONE)).collect(),
        }
    }
}

/// One site as [`plan`] verified it.
#[derive(Debug)]
struct Planned {
    ordinal: u32,
    site: &'static Site,
    /// The first of the program's shared spare registers.
    spare: u8,
    /// The first committed field register it writes (its group's), 0 for none.
    fields: u8,
    /// Its E and X blocks and its body, in the program as decoded.
    e: usize,
    x: usize,
    body: Option<Range>,
    /// The scalar register that keeps VCC from E to X' ([`vcc_keeper`]).
    vcc: Option<u8>,
    /// What its group reads beyond the field registers, and the position tests of the loads
    /// listed with it ([`hostdata`]).
    needs: hostdata::Needs,
    gates: Vec<usize>,
}

impl Planned {
    fn synthetic(&self, kind: Kind) -> Synthetic {
        Synthetic { kind, site: self.ordinal, spare: self.spare, fields: self.fields }
    }
}

/// What [`plan`] verified: the sites to substitute.
#[derive(Debug)]
pub(crate) struct Plan {
    sites: Vec<Planned>,
    /// Spare registers used, from the sites' `spare`.
    spares: u8,
}

impl Plan {
    /// Sites substituted.
    pub(crate) fn len(&self) -> usize {
        self.sites.len()
    }

    /// How the sites are substituted, for the log line.
    fn mode(&self) -> &'static str {
        if counted() && self.sites.iter().any(|s| s.site.body.is_some()) {
            "in place of the walks (with candidate bodies; counted)"
        } else {
            "in place of the walks"
        }
    }
}

/// The sites of the program with this hash, checked against `p` (the program as decoded,
/// without substitution, whose resources `native` describes): `None` when the program is not
/// listed; otherwise the plan, or the name of the first check that failed.
#[cfg(test)]
pub(crate) fn plan(hash: u64, native: &crate::NativeProgram, p: &Program) -> Option<Result<Plan, String>> {
    let entry = table().iter().find(|e| e.hash == hash)?;
    Some(checked(entry.sites, first_ordinal(hash), native, p))
}

/// [`check_all`] with the sites' searches keeping what they found impossible.
fn checked(sites: &'static [Site], first: u32, native: &crate::NativeProgram, p: &Program) -> Result<Plan, String> {
    crate::structure::with_free_memo(|| check_all(sites, first, native, p))
}

/// A body's instructions in the program as built: from C (block, index) up to J, which is
/// not one of them.
#[derive(Debug, Clone)]
struct Range {
    c: (usize, usize),
    j: (usize, usize),
    /// The blocks holding body instructions (C's and J's among them).
    blocks: Vec<bool>,
}

impl Range {
    fn contains(&self, b: usize, i: usize) -> bool {
        self.blocks[b] && (b != self.c.0 || i >= self.c.1) && (b != self.j.0 || i < self.j.1)
    }

    /// Whether the phis of block `b` are the body's: C's block is entered from the walk.
    fn phis(&self, b: usize) -> bool {
        self.blocks[b] && b != self.c.0
    }
}

/// A site in the program as built: its E and X blocks, and its body's instructions.
struct End<'a> {
    e: usize,
    x: usize,
    site: &'a Site,
    body: Option<Range>,
    /// The substitution keeps VCC around the loop ([`vcc_keeper`]).
    vcc_kept: bool,
}

fn check_all(all: &'static [Site], first: u32, native: &crate::NativeProgram, p: &Program) -> Result<Plan, String> {
    // Spare VGPRs: above every register the program names. One set for the loops of all
    // sites (walks never nest: they share no block), then one for the committed hit of
    // each group of sites that reads it.
    let spare = p.vgprs.max(highest_vgpr(p).map_or(0, |v| u16::from(v) + 1)).max(1);
    let mut next = spare;
    if all.iter().any(|s| s.body.is_some()) {
        next += u16::from(SHARED_SPARES);
    }
    let mut sets: BTreeMap<usize, u16> = BTreeMap::new();
    for s in all.iter().filter(|s| s.body.is_some() || !s.loads.is_empty()) {
        sets.entry(s.group).or_insert_with(|| {
            let regs = u16::from(FIELD_REGS + hostdata::Needs::of(all, s.group).regs());
            next += regs;
            next - regs
        });
    }
    if next > 255 {
        return Err("no spare VGPR for the queries".into());
    }
    let st = crate::structure::structure(p).map_err(|e| format!("structurisation: {e}"))?;
    // The resources as the program translates with its walks (its per-lane loops proven
    // there are lowered as one pass). Untracked, none is taken as proven.
    let mut res = crate::resource::track(p, &native.layout, native.stage, Some(&st)).ok();
    let mut sites: Vec<Planned> = Vec::new();
    let mut walks: Vec<Vec<bool>> = Vec::new();
    let mut ranges: Vec<Option<Range>> = Vec::new();
    for (k, site) in all.iter().enumerate() {
        let at = |why: String| format!("site {k} (E {:#x}): {why}", site.entry);
        let w = check_site(site, p).map_err(at)?;
        meanings_check(site).map_err(at)?;
        let range = match &site.body {
            Some(body) => Some(check_body(site, body, p, &w).map_err(at)?),
            None => None,
        };
        let vcc = match &range {
            Some(r) => vcc_keeper(p, &w, r).map_err(at)?,
            None => None,
        };
        walks.push(w);
        ranges.push(range.clone());
        let (e, x) = (block_at(p, site.entry).unwrap_or(0), block_at(p, site.exit).unwrap_or(0));
        sites.push(Planned {
            ordinal: first + k as u32,
            site,
            spare: spare as u8,
            fields: sets.get(&site.group).map_or(0, |&f| f as u8),
            e,
            x,
            body: range,
            vcc,
            needs: hostdata::Needs::of(all, site.group),
            gates: recognise::hostdata::position_gates(p, site.loads).map_err(at)?,
        });
    }
    // The instance array beside a structure slot says where each instance's positions are
    // copied; a structure picked from the view heap has no slot, so none is bound for it.
    if let Some(s) = sites.iter().find(|s| s.needs.positions && matches!(s.site.view, View::Heap(_))) {
        let at = s.site.view.load();
        return Err(format!("the vertex positions of the structure loaded at {at:#x}, picked from the heap, are not given"));
    }
    // Two sites must not share blocks.
    for a in 0..walks.len() {
        for b in a + 1..walks.len() {
            if walks[a].iter().zip(&walks[b]).any(|(x, y)| *x && *y) {
                return Err(format!("sites {a} and {b}: the walks overlap"));
            }
        }
    }
    let ends: Vec<End> = all
        .iter()
        .zip(&ranges)
        .zip(&sites)
        .map(|((site, body), planned)| End {
            e: block_at(p, site.entry).unwrap_or(0),
            x: block_at(p, site.exit).unwrap_or(0),
            site,
            body: body.clone(),
            vcc_kept: planned.vcc.is_some(),
        })
        .collect();
    // EXEC at X as the query leaves it.
    for (k, (w, end)) in walks.iter().zip(&ends).enumerate() {
        if !exec_kept(p, w, end.e, end.x) {
            return Err(format!(
                "site {k} (E {:#x}): EXEC at X: X does not set it and the walk may leave it other than at E",
                end.site.entry
            ));
        }
    }
    if views::places(p, res.as_ref(), all) > usize::from(RTAS_VIEWS) {
        return Err(format!("more structure views than the {RTAS_VIEWS} structure slots"));
    }
    if let Some(res) = &mut res {
        for range in ranges.iter().flatten() {
            bodies::own_first_lanes(res, range_insts(p, range));
        }
    }
    let mut lanes = Lanes::new(p, &st, res.as_ref())?;
    lanes.set_walks(&walks);
    let mut checked = lane_checks(all, p, &mut lanes, &walks, &ends, &ranges);
    if checked.is_err() && !lanes.b.overflowed() {
        // (asked again with the guards under flag compares named closer: `held.rs`)
        lanes.narrow_by_constants();
        let again = lane_checks(all, p, &mut lanes, &walks, &ends, &ranges);
        checked = again.or(checked);
    }
    // (a condition built after the table of nodes filled up is wrong, and may have let a
    // check pass or fail)
    if lanes.b.overflowed() {
        return Err(TOO_LARGE.into());
    }
    checked?;
    Ok(Plan { sites, spares: (next - spare) as u8 })
}

/// The checks made on the lane conditions of `lanes`: check 4, the reads of the node pointers
/// a walk leaves, and [`memory_check`].
fn lane_checks(
    all: &[Site],
    p: &Program,
    lanes: &mut Lanes,
    walks: &[Vec<bool>],
    ends: &[End],
    ranges: &[Option<Range>],
) -> Result<(), String> {
    // 4. What a walk defines (in a site with a body: its part outside the body) and a lane
    // may read after its X, with every walk a query: only its listed outputs; and what such
    // a walk defines and its body reads: only the candidate registers.
    // EXEC at X is the query's (checked above).
    // The code kept outside the walks runs on the substituted program, where the walks'
    // conditions no longer exist: its guards must not name them ([`Lanes::set_walks`] takes
    // them out of its reach).
    for b in 0..p.blocks.len() {
        if lanes.walk_of[b].is_some() || lanes.index[b] == usize::MAX {
            continue;
        }
        for i in 0..p.blocks[b].insts.len() {
            if let Some(g) = lanes.guards[b][i]
                && lanes.forget_walks(g) != g
            {
                return Err(format!(
                    "the code at {:#x} outside the walks runs under a condition a walk makes",
                    p.blocks[b].insts[i].machine.offset
                ));
            }
        }
    }
    let (live, at_c) = lane_live_in(p, lanes, ends, &|_, _| false)?;
    for (k, (w, end)) in walks.iter().zip(ends).enumerate() {
        let defined = walk_defs(p, w, end.body.as_ref(), end.vcc_kept);
        let x = x_reach(lanes, k, end.x);
        let read = live[end.x].iter().find(|(r, reads)| {
            !is_exec(p, **r) && defined.contains(r) && !end.site.output(**r) && may_read(lanes, x, reads)
        });
        if let Some((r, _)) = read {
            return Err(format!(
                "site {k} (E {:#x}): live out: {r:?}, which the walk defines, may be read after X and is not listed",
                end.site.entry
            ));
        }
        if let Some(range) = &end.body {
            let into = |r: &Reg, reads: &Reads| {
                !is_exec(p, *r)
                    && defined.contains(r)
                    && !end.site.candidate(*r)
                    // (a read of other lanes' registers is filed under no block: one after
                    // X reaches C through the loop head, and is the body's only where an
                    // instruction of the body makes it)
                    && reads.keys().any(|&b| {
                        if b == ANYWHERE {
                            range_insts(p, range).any(|i| other_lanes(i, &lanes.own) && i.read(*r).is_some())
                        } else {
                            range.blocks[b]
                        }
                    })
            };
            if let Some(r) = at_c[k].iter().find(|(r, reads)| into(r, reads)).map(|(r, _)| r) {
                return Err(format!(
                    "site {k} (E {:#x}): live into the body: {r:?}, which the walk defines, is read in the body and is not a candidate register",
                    end.site.entry
                ));
            }
        }
    }
    // A node pointer a walk leaves is read after X only by the committed-status test
    // and, in a program that lists field loads, by address arithmetic ([`memory_check`]
    // follows where that goes).
    let fields = all.iter().any(|s| !s.loads.is_empty() || s.body.is_some());
    let pointers: HashSet<Reg> = all
        .iter()
        .flat_map(|s| s.outputs.iter().filter(|o| o.1.pointer()).map(|o| Reg::V(o.0)))
        .collect();
    let skip = |inst: &Inst, r: Reg| {
        pointers.contains(&r)
            && (status_test(inst, r) || fields && data_sources(inst).is_some_and(|d| d.contains(&r)))
    };
    let other = lane_live_in(p, lanes, ends, &skip)?.0;
    for (k, end) in ends.iter().enumerate() {
        let site = end.site;
        let hit: Vec<Reg> = site.outputs.iter().filter(|o| o.1 == Meaning::Hit).map(|o| Reg::V(o.0)).collect();
        if hit.len() != 1 {
            return Err(format!("site {k} (E {:#x}): not exactly one hit output", site.entry));
        }
        if site.outputs.iter().filter(|o| o.1 == Meaning::CommittedTOrEntry).count() > 1 {
            return Err(format!("site {k} (E {:#x}): more than one committed-t output", site.entry));
        }
        let x = x_reach(lanes, k, end.x);
        for &(reg, meaning) in site.outputs.iter().filter(|o| o.1.pointer()) {
            if other[end.x].get(&Reg::V(reg)).is_some_and(|reads| may_read(lanes, x, reads)) {
                let what = if meaning == Meaning::Hit { "hit" } else { "instance" };
                return Err(format!(
                    "site {k} (E {:#x}): {what} output {:?} may be read after X other than by the committed-status test",
                    site.entry,
                    Reg::V(reg)
                ));
            }
        }
    }
    memory_check(all, p, lanes, walks, ranges).map_err(|why| format!("structure memory: {why}"))
}

/// `RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH`.
const ACCEPT_FIRST: u32 = 0x4;

/// The meanings and fields a site may give. A site without a body has no candidate: no
/// candidate meanings. A body's candidate registers hold no committed t, and exactly one
/// is the candidate's triangle pointer. What the lowering does not give yet is refused.
/// Each register has one meaning: no output twice, no candidate register twice, none both
/// (an output takes its value at E where the query misses, and the edge into the body
/// writes the candidate registers), and the decision register is no output (the body
/// writes it). It may be a candidate register: the body computes the decision from its
/// candidates, and J reads the value the body leaves at J ([`commit_check`]), whatever the
/// register held at C.
fn meanings_check(site: &Site) -> Result<(), String> {
    use Meaning::*;
    if let Some(o) = site.outputs.iter().find(|o| matches!(o.1, T | CommittedT | Flag | Facing(_))) {
        return Err(format!("meanings: {:?} where this site cannot give it", o.1));
    }
    if let Some((at, field)) = site.body.iter().flat_map(|b| b.loads.iter()).copied().find(|l| l.1.host()) {
        return Err(format!("meanings: a candidate's {field:?}, loaded at {at:#x}, is not given by the lowering"));
    }
    let twice_v = |list: &[(u8, Meaning)]| list.iter().enumerate().any(|(i, a)| list[..i].iter().any(|b| b.0 == a.0));
    if twice_v(site.outputs) {
        return Err("meanings: an output listed twice".into());
    }
    if let Some(body) = &site.body {
        if let Some(c) = body.candidates.iter().find(|c| matches!(c.1, CommittedTOrEntry | CommittedT | Flag)) {
            return Err(format!("meanings: a candidate's {:?} is not given by the lowering", c.1));
        }
        // (a committed value at a candidate is the one at E only where no commit came before)
        if body.candidates.iter().any(|c| c.1 == Keep) && site.flags.fixed & ACCEPT_FIRST == 0 {
            return Err("meanings: a candidate's kept register in a walk that goes on".into());
        }
        if body.candidates.iter().enumerate().any(|(i, a)| body.candidates[..i].iter().any(|b| b.0 == a.0)) {
            return Err("meanings: a candidate register listed twice".into());
        }
        // (a 0 the query writes at X' reads nothing, so the body may use the register, as it
        // may the walk's scratch, which the code after X takes as it is left; a kept
        // candidate writes what the register holds)
        if let Some(c) = body.candidates.iter().find(|c| c.1 != Keep && !matches!(site.meaning(c.0), None | Some(Zero | Keep))) {
            return Err(format!("meanings: {:?} is both an output and a candidate register", c.0));
        }
        if site.output(Reg::V(body.decision)) {
            return Err("meanings: the decision register is an output".into());
        }
        if body.candidates.iter().filter(|c| c.1 == Hit).count() != 1 {
            return Err("meanings: not exactly one candidate triangle pointer".into());
        }
    }
    Ok(())
}

/// The instruction at `offset`, if exactly one has it: (block, index).
fn unique_inst(p: &Program, offset: usize) -> Option<(usize, usize)> {
    let mut at = p
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(b, block)| block.insts.iter().enumerate().map(move |(i, inst)| (b, i, inst)))
        .filter(|(_, _, inst)| inst.machine.offset == offset)
        .map(|(b, i, _)| (b, i));
    let first = at.next()?;
    at.next().is_none().then_some(first)
}

/// The instructions from C (`c`) up to J (`j`) in the walk `w` entered at `entry`: entered
/// only at C, left only to J.
fn body_range(p: &Program, w: &[bool], c: usize, j: usize, entry: usize) -> Result<Range, String> {
    // (a block's first instruction may be one the IR drops, `s_nop`: then the block's start)
    let at = |o: usize| unique_inst(p, o).or_else(|| block_at(p, o).map(|b| (b, 0)));
    let c = at(c).ok_or("body: no single instruction or block at C")?;
    let j = at(j).ok_or("body: no single instruction or block at J")?;
    if !w[c.0] || !w[j.0] {
        return Err("body: C or J outside the walk".into());
    }
    if block_at(p, entry).is_some_and(|e| e == c.0 || e == j.0) {
        return Err("body: C or J in E's block".into());
    }
    let mut blocks = vec![false; p.blocks.len()];
    blocks[c.0] = true;
    if c.0 == j.0 {
        if j.1 <= c.1 {
            return Err("body: J before C in one block".into());
        }
    } else {
        let mut work: Vec<usize> = p.blocks[c.0].exit.successors();
        while let Some(b) = work.pop() {
            if b == c.0 {
                return Err("body: a way back to C inside the body".into());
            }
            if !blocks[b] {
                blocks[b] = true;
                if b != j.0 {
                    work.extend(p.blocks[b].exit.successors());
                }
            }
        }
        if !blocks[j.0] {
            return Err("body: J is not reached from C".into());
        }
        for (b, block) in p.blocks.iter().enumerate().filter(|(b, _)| blocks[*b]) {
            if !w[b] {
                return Err("body: it leaves the walk".into());
            }
            if b != c.0 && block.preds.iter().any(|&q| !blocks[q]) {
                return Err("body: entered other than at C".into());
            }
        }
    }
    Ok(Range { c, j, blocks })
}

/// The checks of a body: from C to J it is entered only at C and left only to J,
/// inside the walk; it holds no node test and no LDS access; it writes its decision
/// register and no output register. Its instructions.
fn check_body(site: &Site, body: &Body, p: &Program, w: &[bool]) -> Result<Range, String> {
    let range = body_range(p, w, body.c, body.j, site.entry)?;
    let r = &range;
    let insts = || {
        p.blocks.iter().enumerate().flat_map(move |(b, block)| {
            block.insts.iter().enumerate().filter(move |(i, _)| r.contains(b, *i)).map(|(_, inst)| inst)
        })
    };
    for inst in insts() {
        if inst.name().starts_with("image_bvh") {
            return Err(format!("body: a node test at {:#x}", inst.machine.offset));
        }
        if matches!(inst.fields, Fields::Ds { .. }) {
            return Err(format!("body: an LDS access at {:#x}", inst.machine.offset));
        }
        // (on the host the lanes in a body need not share a candidate, as the console's
        // did)
        // (a first-lane read is the lane's own there, [`bodies`]; a scalar load through a
        // node pointer is a listed one, [`memory_check`])
        if inst.name() != "v_readfirstlane_b32" && across_lanes(inst) {
            return Err(format!("body: a cross-lane operation at {:#x} ({})", inst.machine.offset, inst.name()));
        }
        if let Some(&(r, _)) = inst.writes.iter().find(|w| site.output(w.0)) {
            return Err(format!("body: it writes the output {r:?} at {:#x}", inst.machine.offset));
        }
    }
    if !insts().any(|i| i.write(Reg::V(body.decision)).is_some()) {
        return Err("body: it does not write its decision register".into());
    }
    commit_check(body, p, &range)?;
    Ok(range)
}

/// Whether `inst` makes a lane's value from other lanes': a cross-lane read (DPP, lane reads
/// and writes, permutes, a lane count), a lane mask turned into a number, a sample whose
/// level of detail comes from neighbouring lanes.
fn across_lanes(inst: &Inst) -> bool {
    let name = inst.name();
    match &inst.fields {
        Fields::Valu(v) => {
            v.dpp.is_some()
                || ["v_readlane", "v_readfirstlane", "v_writelane", "v_permlane", "v_mbcnt"].iter().any(|p| name.starts_with(p))
        }
        Fields::Sop { .. } => {
            ["s_bcnt", "s_ff0", "s_ff1", "s_flbit", "s_quadmask", "s_wqm", "s_bitreplicate"].iter().any(|p| name.starts_with(p))
        }
        Fields::Image { .. } => {
            let tokens: Vec<&str> = name.split('_').collect();
            (name.starts_with("image_sample") || name.starts_with("image_gather4"))
                && !tokens.iter().any(|t| matches!(*t, "l" | "lz" | "d" | "cd"))
        }
        _ => false,
    }
}

/// J: the walk after J takes the candidate's triangle pointer (its candidate
/// register of meaning [`Meaning::Hit`]) by a select whose lane mask is a compare of the
/// decision register's value at J with a constant, under J's EXEC; which side of the select
/// the candidate is on and the compare's kind give the values that commit, which must be the
/// table's. The candidate's pointer is the one the edge into the body gives: neither the body
/// nor the walk from J to the select writes it.
fn commit_check(body: &Body, p: &Program, range: &Range) -> Result<(), String> {
    let Some(&(Reg::V(cand), _)) = body.candidates.iter().find(|c| c.1 == Meaning::Hit) else {
        return Err("commit: no candidate triangle pointer in a VGPR".into());
    };
    let (jb, ji) = range.j;
    let insts = &p.blocks[jb].insts;
    let mut select = None;
    for (k, inst) in insts.iter().enumerate().skip(ji) {
        if inst.name() == "v_cndmask_b32"
            && let Fields::Valu(v) = &inst.fields
            && v.src[..2].contains(&Operand::Vector { reg: cand, dwords: 1 })
        {
            select = Some((k, inst, v));
            break;
        }
        if inst.write(Reg::V(cand)).is_some() || inst.write(Reg::S(EXEC)).is_some() {
            return Err(format!("commit: J's block writes the candidate pointer or EXEC at {:#x} before its select", inst.machine.offset));
        }
    }
    let Some((k, select, v)) = select else {
        return Err("commit: no select of the candidate's triangle pointer in J's block from J on".into());
    };
    let plain = |v: &crate::gfx10::Valu| v.abs == 0 && v.neg == 0 && v.opsel == 0 && !v.clamp && v.omod == 0 && v.sdwa.is_none() && v.dpp.is_none();
    let this = Operand::Vector { reg: cand, dwords: 1 };
    if !plain(v) || v.src[0] == v.src[1] {
        return Err(format!("commit: the select at {:#x} is not a plain choice of the candidate's pointer", select.machine.offset));
    }
    // (true: the candidate where the mask is set)
    let on_set = v.src[1] == this;
    let mask = match v.src.get(2) {
        Some(&Operand::Scalar { code, .. }) => Reg::S(code),
        _ => Reg::S(crate::ir::VCC),
    };
    let m = select.read(mask).ok_or("commit: the select's mask is not read")?;
    let Some((cb, ci, cmp)) = p
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(b, block)| block.insts.iter().enumerate().map(move |(i, inst)| (b, i, inst)))
        .find(|(_, _, inst)| inst.writes.iter().any(|w| w.1 == m))
    else {
        return Err(format!("commit: the mask of the select at {:#x} is not an instruction's", select.machine.offset));
    };
    let Fields::Valu(cv) = &cmp.fields else {
        return Err("commit: the select's mask is not a compare".into());
    };
    let eq = match cmp.name() {
        "v_cmp_eq_u32" | "v_cmp_eq_i32" => true,
        "v_cmp_ne_u32" | "v_cmp_ne_i32" => false,
        _ => return Err(format!("commit: the select's mask comes from {} at {:#x}, not an equality compare", cmp.name(), cmp.machine.offset)),
    };
    let d = Operand::Vector { reg: body.decision, dwords: 1 };
    let value = match &cv.src[..] {
        [a, c] | [c, a] if *a == d && plain(cv) => constant(c),
        _ => None,
    };
    let Some(value) = value else {
        return Err(format!("commit: the compare at {:#x} is not of the decision register with a constant", cmp.machine.offset));
    };
    // The decision register's value the compare reads is the one at J.
    let read = cmp.read(Reg::V(body.decision)).ok_or("commit: the compare does not read the decision register")?;
    let at_j = if (cb, ci) == range.j {
        true
    } else if cb == jb && ci > ji && ci < k {
        !insts[ji..ci].iter().any(|i| i.write(Reg::V(body.decision)).is_some())
    } else {
        range.contains(cb, ci) && body_value_at_j(p, range, Reg::V(body.decision)) == Some(read)
    };
    if !at_j {
        return Err(format!("commit: the compare at {:#x} does not read the decision register's value at J", cmp.machine.offset));
    }
    // (the candidate's pointer as the edge into the body gives it)
    if range_insts(p, range).any(|i| i.write(Reg::V(cand)).is_some()) {
        return Err("commit: the body writes the candidate's triangle pointer".into());
    }
    let commit = if eq == on_set { Commit::Eq(value) } else { Commit::Ne(value) };
    if commit != body.commit {
        return Err(format!("commit: the walk commits where the decision register is {commit:?}, the table says {:?}", body.commit));
    }
    Ok(())
}

/// The body's instructions.
fn range_insts<'a>(p: &'a Program, range: &'a Range) -> impl Iterator<Item = &'a Inst> + 'a {
    p.blocks.iter().enumerate().flat_map(move |(b, block)| {
        block.insts.iter().enumerate().filter(move |(i, _)| range.contains(b, *i)).map(|(_, inst)| inst)
    })
}

/// Whether `r` is EXEC: one of its two dwords in a wave64 program.
fn is_exec(p: &Program, r: Reg) -> bool {
    r == Reg::S(EXEC) || p.wave64 && r == Reg::S(EXEC + 1)
}

/// The registers a walk's blocks `w` define (phis and instruction writes). Where the site has
/// a body: those its part outside the body writes, and VCC, which the substituted loop's test
/// writes, unless the substitution keeps VCC around the loop (`vcc_kept`, [`vcc_keeper`]); not
/// the phis, which join what the body left with what came into E (a
/// register only the body writes holds what the body left).
fn walk_defs(p: &Program, w: &[bool], body: Option<&Range>, vcc_kept: bool) -> HashSet<Reg> {
    let mut defined = HashSet::new();
    for (b, block) in p.blocks.iter().enumerate().filter(|(b, _)| w[*b]) {
        if body.is_none() {
            defined.extend(block.phis.iter().map(|ph| ph.reg));
        }
        for (i, inst) in block.insts.iter().enumerate() {
            if body.is_none_or(|r| !r.contains(b, i)) {
                defined.extend(inst.writes.iter().map(|w| w.0));
            }
        }
    }
    if body.is_some() && !vcc_kept {
        defined.extend((0..1 + u8::from(p.wave64)).map(|i| Reg::S(crate::ir::VCC + i)));
    }
    defined
}

/// For a site with a body whose walk, body included, never writes VCC: the scalar register K
/// that keeps VCC from E to X' around the substituted loop, whose test writes VCC
/// ([`body_loop`]); `None` where the walk writes VCC itself, and the loop's write is one more
/// write of a register the walk defines. K is the lowest SGPR (for wave64 the lowest even
/// pair) that the walk outside the body writes and the body neither reads nor writes.
/// This is sound: on the console VCC at X is VCC at E, and with the moves it is again; K is
/// a register the walk defines, so the live-out check already refuses any read of it after
/// X, and the body, which neither reads nor writes it, does not see or change it.
fn vcc_keeper(p: &Program, w: &[bool], range: &Range) -> Result<Option<u8>, String> {
    let n = 1 + u8::from(p.wave64);
    let vcc: Vec<Reg> = (0..n).map(|i| Reg::S(crate::ir::VCC + i)).collect();
    let walk = || {
        p.blocks
            .iter()
            .enumerate()
            .filter(|(b, _)| w[*b])
            .flat_map(|(b, block)| block.insts.iter().enumerate().map(move |(i, inst)| (b, i, inst)))
    };
    if walk().any(|(_, _, inst)| vcc.iter().any(|&r| inst.write(r).is_some())) {
        return Ok(None);
    }
    if range_insts(p, range).any(|inst| vcc.iter().any(|&r| inst.read(r).is_some())) {
        return Err("VCC: the body reads VCC, which the substituted loop's test writes".into());
    }
    let written = |r: Reg| walk().any(|(b, i, inst)| !range.contains(b, i) && inst.write(r).is_some());
    let in_body = |r: Reg| range_insts(p, range).any(|inst| inst.read(r).is_some() || inst.write(r).is_some());
    (0..crate::ir::VCC)
        .step_by(usize::from(n))
        .find(|&k| (k..k + n).all(|r| written(Reg::S(r)) && !in_body(Reg::S(r))))
        .map(Some)
        .ok_or_else(|| "VCC: no scalar register the walk defines and the body leaves alone to keep VCC around the loop".into())
}

/// The highest VGPR any instruction names.
fn highest_vgpr(p: &Program) -> Option<u8> {
    p.blocks
        .iter()
        .flat_map(|b| b.insts.iter())
        .flat_map(|i| i.reads.iter().chain(&i.writes))
        .filter_map(|(r, _)| match r {
            Reg::V(v) => Some(*v),
            _ => None,
        })
        .max()
}

/// The one block at `offset` (copies of blocks share an offset: then none).
fn block_at(p: &Program, offset: usize) -> Option<usize> {
    let mut at = p.blocks.iter().enumerate().filter(|(_, b)| b.offset == offset).map(|(i, _)| i);
    let first = at.next()?;
    at.next().is_none().then_some(first)
}

/// The instruction at `offset`, with its block.
fn inst_at(p: &Program, offset: usize) -> Option<(usize, &Inst)> {
    p.blocks
        .iter()
        .enumerate()
        .find_map(|(b, block)| block.insts.iter().find(|i| i.machine.offset == offset).map(|i| (b, i)))
}

/// The registers of an operand (scalars and VGPRs only).
fn regs_of(op: &Operand) -> Vec<Reg> {
    match *op {
        Operand::Scalar { code, dwords } => (0..dwords).map(|k| Reg::S(code + k)).collect(),
        Operand::Vector { reg, dwords } => (0..dwords).map(|k| Reg::V(reg + k)).collect(),
        _ => Vec::new(),
    }
}

/// Whether `name` writes 16 bits of its destination and keeps the rest.
fn partial(name: &str) -> bool {
    if name.starts_with("v_pk_") || name.starts_with("v_cvt_pk") {
        return false;
    }
    if name.contains("mixlo") || name.contains("mixhi") {
        return true;
    }
    // the first type in the name is the result's (`v_cvt_f32_f16`: 32 bits)
    name.split('_')
        .find(|t| t.len() > 1 && t[1..].chars().all(|c| c.is_ascii_digit()) && matches!(&t[..1], "f" | "i" | "u" | "b"))
        .is_some_and(|t| t.ends_with("16") || t.ends_with('8'))
}

/// The VGPRs whose old value `inst` reads in the lanes it writes, as the lowering reads it:
/// an accumulator (`v_fmac_f32`, `v_mac_*`, `v_dot*c`), `v_writelane_b32` (the other lanes
/// keep theirs), and a write of part of a register (a 16-bit result, an SDWA destination
/// that keeps the other bits, a `_d16` load). [`crate::ir::operand_reads`] leaves them out.
fn old_reads(inst: &Inst) -> Vec<Reg> {
    let name = inst.name();
    let keeps = match &inst.fields {
        Fields::Valu(v) => {
            name.contains("mac_")
                || name.starts_with("v_dot") && name.contains("c_")
                || name == "v_writelane_b32"
                || match v.sdwa {
                    Some(s) => s.dst_sel < 6 && s.dst_unused == 2,
                    None => partial(name),
                }
        }
        _ => (name.contains("load") || name.contains("read")) && (name.ends_with("_d16") || name.ends_with("_d16_hi")),
    };
    if !keeps {
        return Vec::new();
    }
    inst.writes.iter().map(|w| w.0).filter(|r| matches!(r, Reg::V(_))).collect()
}

/// The registers `inst` reads as operands, with the old values of [`old_reads`].
fn reads_of(p: &Program, inst: &Inst) -> Vec<Reg> {
    let mut regs = crate::ir::operand_reads(p, inst);
    for r in old_reads(inst) {
        if !regs.contains(&r) {
            regs.push(r);
        }
    }
    regs
}

/// Checks 1 to 3, the ray and t min registers; the walk's blocks.
fn check_site(site: &Site, p: &Program) -> Result<Vec<bool>, String> {
    let e = block_at(p, site.entry).ok_or_else(|| "entry: no single block at E".to_string())?;
    let x = block_at(p, site.exit).ok_or_else(|| "exit: no single block at X".to_string())?;
    // W: reachable from E without passing X.
    let mut w = vec![false; p.blocks.len()];
    let mut work = vec![e];
    w[e] = true;
    let mut reaches_x = false;
    while let Some(b) = work.pop() {
        for s in p.blocks[b].exit.successors() {
            if s == x {
                reaches_x = true;
                continue;
            }
            if !w[s] {
                w[s] = true;
                work.push(s);
            }
        }
    }
    if !reaches_x {
        return Err("exit: X is not reached from E".into());
    }
    // 1. One entry, one exit. A block no path from the program's entry reaches has no edges
    // (an `s_nop` after a branch, falling into a loop head).
    let mut reached = vec![false; p.blocks.len()];
    for b in crate::ir::reverse_postorder(&p.blocks) {
        reached[b] = true;
    }
    if !reached[e] {
        return Err("entry: E is not reached from the program's entry".into());
    }
    for (b, block) in p.blocks.iter().enumerate().filter(|(b, _)| w[*b]) {
        if b != e && block.preds.iter().any(|&q| !w[q] && reached[q]) {
            return Err("one entry: an edge from outside enters the walk past E".into());
        }
        if block.exit.successors().iter().any(|&s| !w[s] && s != x) {
            return Err("one exit: an edge leaves the walk elsewhere than to X".into());
        }
    }
    let outside: Vec<usize> = p.blocks[e].preds.iter().copied().filter(|&q| !w[q] && reached[q]).collect();
    if outside.is_empty() {
        return Err("entry: E is not entered from outside the walk".into());
    }
    let walk = || p.blocks.iter().enumerate().filter(|(b, _)| w[*b]).flat_map(|(_, b)| b.insts.iter());
    // 2. The node tests: the listed ones, in the listed form.
    let tests: Vec<&Inst> = walk().filter(|i| i.name().starts_with("image_bvh")).collect();
    let (name, node_dwords) = match site.bottom {
        None => ("image_bvh64_intersect_ray", 2),
        Some(_) => ("image_bvh_intersect_ray", 1),
    };
    let listed: Vec<usize> = std::iter::once(site.test).chain(site.bottom).collect();
    if tests.len() != listed.len()
        || listed.iter().any(|&o| !tests.iter().any(|t| t.machine.offset == o && t.name() == name))
    {
        return Err(format!("node tests: not exactly the listed ones in the walk, as {name}"));
    }
    let test = tests.iter().find(|t| t.machine.offset == site.test).expect("found above");
    let Fields::Image { addr, .. } = &test.fields else {
        return Err("node tests: not an image instruction".into());
    };
    let regs: Vec<u8> = addr
        .iter()
        .flat_map(regs_of)
        .filter_map(|r| match r {
            Reg::V(v) => Some(v),
            _ => None,
        })
        .collect();
    if regs.len() != node_dwords + 10 || regs[node_dwords..node_dwords + 7] != site.ray {
        return Err("ray: the node test names other registers than the listed ones".into());
    }
    // Settings from registers: ones the walk does not write; t min's read by the listed
    // test in W.
    if let Some(r) = site.settings().find(|&r| walk().any(|i| i.write(r).is_some())) {
        return Err(format!("t min, flags or mask: the walk writes the register {r:?}"));
    }
    if let Tmin::Reg { reg, test } = site.tmin
        && !walk().any(|i| i.machine.offset == test && i.read(Reg::V(reg)).is_some())
    {
        return Err("t min: the listed triangle test is not in the walk or does not read it".into());
    }
    if let Cap::Reg { reg: r, .. } = site.cap
        && walk().any(|i| i.write(r).is_some())
    {
        return Err(format!("cap: the walk writes its register {r:?}"));
    }
    // 3. No store, atomic or export in the walk; LDS writes are its stack, and the exchange
    // that pops it (the top taken, the empty mark put) is the only LDS atomic allowed.
    for inst in walk() {
        let name = inst.name();
        let memory = matches!(
            inst.fields,
            Fields::Smem { .. } | Fields::Flat { .. } | Fields::Buffer { .. } | Fields::Image { .. }
        );
        if matches!(inst.fields, Fields::Exp { .. })
            || memory && (name.contains("store") || name.contains("atomic"))
            || name == "s_sendmsg"
        {
            return Err("side effects: the walk stores, exports or sends".into());
        }
        if let Fields::Ds { gds, .. } = inst.fields {
            let plain = ["ds_read", "ds_write", "ds_swizzle", "ds_permute", "ds_bpermute"]
                .iter()
                .any(|p| name.starts_with(p));
            if gds || !(plain || name == "ds_wrxchg_rtn_b32") {
                return Err(format!("side effects: the walk holds an LDS atomic ({name})"));
            }
        }
    }
    Ok(w)
}

/// Whether EXEC at X is EXEC at E, as the query leaves it: X's first instruction sets EXEC
/// from a register without reading it (check 4 then covers that register), or every edge
/// from the walk into X carries EXEC as it was at E. The latter by a must-analysis over W of
/// the registers that hold E's EXEC: a copy carries it, a save of EXEC carries its old value,
/// an AND or OR of two such registers is it again; any other write ends it. A wave64
/// program's masks are register pairs, named by their first register.
fn exec_kept(p: &Program, w: &[bool], e: usize, x: usize) -> bool {
    let exec = Reg::S(EXEC);
    let wide = u8::from(p.wave64);
    let (mov, and, or) =
        if p.wave64 { ("s_mov_b64", "s_and_b64", "s_or_b64") } else { ("s_mov_b32", "s_and_b32", "s_or_b32") };
    if let Some(first) = p.blocks[x].insts.first()
        && first.name() == mov
        && first.write(exec).is_some()
        && first.read(exec).is_none()
    {
        return true;
    }
    let transfer = |held: &mut BTreeSet<Reg>, inst: &Inst| {
        let name = inst.name();
        let before = held.clone();
        let mask = |regs: Vec<Reg>| (regs.len() == usize::from(1 + wide)).then(|| regs[0]);
        let src: Vec<Option<Reg>> = match &inst.fields {
            Fields::Sop { src, .. } => src.iter().map(|o| mask(regs_of(o))).collect(),
            _ => Vec::new(),
        };
        let single = |k: usize| src.get(k).copied().flatten();
        let dst = match &inst.fields {
            Fields::Sop { dst: Some(d), .. } => mask(regs_of(d)),
            _ => None,
        };
        let carried = if name == mov {
            single(0).is_some_and(|s| before.contains(&s))
        } else if name == and || name == or {
            single(0).is_some_and(|s| before.contains(&s)) && single(1).is_some_and(|s| before.contains(&s))
        } else {
            name.contains("saveexec") && before.contains(&exec)
        };
        for (r, _) in &inst.writes {
            held.remove(r);
            // (a write of a pair's second register ends it too)
            if wide != 0 && let Reg::S(c @ 1..) = *r {
                held.remove(&Reg::S(c - 1));
            }
        }
        if carried && let Some(d) = dst {
            held.insert(d);
        }
    };
    let order = crate::ir::reverse_postorder(&p.blocks);
    // `None`: not reached yet (every register).
    let mut out: Vec<Option<BTreeSet<Reg>>> = vec![None; p.blocks.len()];
    let mut changed = true;
    while changed {
        changed = false;
        for &b in order.iter().filter(|&&b| w[b]) {
            let mut held: Option<BTreeSet<Reg>> = (b == e).then(|| BTreeSet::from([exec]));
            for &q in p.blocks[b].preds.iter().filter(|&&q| w[q]) {
                if let Some(o) = &out[q] {
                    held = Some(match held {
                        None => o.clone(),
                        Some(h) => h.intersection(o).copied().collect(),
                    });
                }
            }
            let Some(mut held) = held else { continue };
            for inst in &p.blocks[b].insts {
                transfer(&mut held, inst);
            }
            if out[b].as_ref() != Some(&held) {
                out[b] = Some(held);
                changed = true;
            }
        }
    }
    p.blocks[x]
        .preds
        .iter()
        .filter(|&&q| w[q])
        .all(|&q| out[q].as_ref().is_some_and(|o| o.contains(&exec)))
}

/// Whether `inst` reads `r` only as the committed-status test reads a node pointer: a
/// compare of it with 0 for equality, or its bit 2 (`r & 4`), which is 0 for a committed
/// pointer (a triangle's) and for the query's 1 alike. Either gives the same for the walk's
/// pointer and the query's value.
fn status_test(inst: &Inst, r: Reg) -> bool {
    let Reg::V(reg) = r else { return false };
    let Fields::Valu(v) = &inst.fields else { return false };
    if v.abs != 0 || v.neg != 0 || v.opsel != 0 || v.clamp || v.omod != 0 || v.sdwa.is_some() || v.dpp.is_some() {
        return false;
    }
    // (inline constants: code 128 + n is n)
    let constant = match inst.name() {
        "v_cmp_eq_u32" | "v_cmp_ne_u32" | "v_cmpx_eq_u32" | "v_cmpx_ne_u32" | "v_cmp_eq_i32" | "v_cmp_ne_i32"
        | "v_cmpx_eq_i32" | "v_cmpx_ne_i32" => 128,
        "v_and_b32" => 132,
        _ => return false,
    };
    let this = Operand::Vector { reg, dwords: 1 };
    let c = Operand::Const(constant);
    v.src[..] == [c, this] || v.src[..] == [this, c]
}

/// Why a check gave up: a condition outgrew the table of [`Bools`], after which every
/// condition built is wrong.
const TOO_LARGE: &str = "lane conditions too large";

/// The block of a read by an instruction that reads other lanes' registers ([`lane_live_in`]
/// follows one lane, and such a read sees another lane's value wherever that lane
/// is): no write on the reading lane's way ends it, and it always counts.
const ANYWHERE: usize = usize::MAX;

/// The reads that may see a register's value: per block holding such reads, the lanes in
/// which one of them still sees it ([`ANYWHERE`] for reads of other lanes' registers).
type Reads = BTreeMap<usize, Bool>;

/// Live registers with the reads that may see them.
type Live = BTreeMap<Reg, Reads>;

/// The program's lane conditions as the lowering emits it, on a copy of
/// the structuriser's booleans in which the checks build their own.
///
/// A condition names lanes by the structuriser's atoms, each a lane's bit of a mask that is a
/// function of one SSA value. Outside loops an atom has one value per lane, so conditions
/// about one lane at different places can be met together. A value defined in a loop has one
/// value per pass: a condition carried from one pass to another (over a back edge), or
/// between a pass and code outside the loop that does not see that pass (backwards to the
/// code before the loop, forwards to the code after it), forgets its atoms born in the loop.
/// It then holds for any value of them, so it takes in every lane it took in before: that
/// errs toward "live" and "derived", never away from them.
struct Lanes<'a> {
    p: &'a Program,
    b: Bools,
    /// Reverse-postorder index of each block (`usize::MAX`: not reached).
    index: Vec<usize>,
    /// Per block, in predecessor order (the order of its phis' arguments): the predecessor,
    /// and whether over its taken edge (the first successor).
    incoming: Vec<Vec<(usize, bool)>>,
    /// Per loop header: its loop's blocks, by reverse-postorder index.
    loops: HashMap<usize, Vec<bool>>,
    /// Per block: the headers of the loops holding it.
    within: Vec<Vec<usize>>,
    /// Per block: its mask joins, each its variable and what each predecessor brings.
    joins: Vec<Vec<(Bool, Vec<Bool>)>>,
    guards: Vec<Vec<Option<Bool>>>,
    reach: Vec<Bool>,
    /// Per block closed by a branch on a lane condition: when a lane takes it.
    when: Vec<Option<Bool>>,
    /// The block defining each value.
    defs: HashMap<Value, usize>,
    /// The first-lane reads of the proven per-lane resource loops: each lane's own value
    /// (`lower.rs`).
    own: HashSet<Value>,
    /// The lane's bit of each lane mask ([`Structured::masks`], lowered as the guards are).
    masks: HashMap<Value, Bool>,
    /// Per edge into a counted loop: the registers whose values there the loop discards
    /// (`recognise/filled.rs`).
    discarded: HashMap<(usize, usize), Vec<Reg>>,
    /// Per block: the site whose walk holds it.
    walk_of: Vec<Option<usize>>,
    /// Per site: its walk's blocks, by reverse-postorder index.
    walk_sets: Vec<Vec<bool>>,
}

impl<'a> Lanes<'a> {
    /// The conditions of `st`, the structurised `p`, with the compares of the per-lane
    /// resource loops that resource tracking proved (`res`) true in every lane: so
    /// `lower.rs` `valu` emits them, and each lane that enters such a loop runs its body once
    /// and leaves (its retry mask is empty).
    fn new(p: &'a Program, st: &Structured, res: Option<&crate::resource::Resources>) -> Result<Self, String> {
        let mut b = st.bools.clone();
        let mut proven = Vec::new();
        let mut own = HashSet::new();
        if let Some(res) = res {
            own.extend(res.waterfall.reads.iter().copied());
            for &(blk, i) in &res.waterfall.compares {
                let inst = &p.blocks[blk].insts[i];
                // (the lane atom of a compare names the low dword of the mask it writes)
                let mask = if inst.name().starts_with("v_cmpx") {
                    inst.write(Reg::S(EXEC))
                } else {
                    inst.writes.iter().find(|w| matches!(w.0, Reg::S(_))).map(|w| w.1)
                };
                if let Some(var) = mask.and_then(|v| b.var(Atom::Lane(v))) {
                    proven.push(var);
                }
            }
        }
        let mut proven = b.assumption(&proven);
        let mut lowered = |b: &mut Bools, x: Bool| b.taken(x, &mut proven);
        let guards = st
            .guards
            .iter()
            .map(|block| block.iter().map(|g| g.map(|g| lowered(&mut b, g))).collect())
            .collect();
        let reach = st.reach.iter().map(|&r| lowered(&mut b, r)).collect();
        let when = st
            .exits
            .iter()
            .map(|e| match *e {
                crate::structure::LaneExit::Branch { when, .. } => Some(lowered(&mut b, when)),
                _ => None,
            })
            .collect();
        let n = p.blocks.len();
        let mut defs = HashMap::new();
        for (blk, block) in p.blocks.iter().enumerate() {
            defs.extend(block.phis.iter().map(|ph| (ph.value, blk)));
            defs.extend(block.insts.iter().flat_map(|i| i.writes.iter()).map(|w| (w.1, blk)));
        }
        // (in the order of the joins' values: the same conditions from run to run)
        let mut masks: Vec<(&Value, &Vec<Bool>)> = st.phi_masks.iter().collect();
        masks.sort_unstable_by_key(|m| *m.0);
        let mut joins = vec![Vec::new(); n];
        for (id, brought) in masks {
            if let (Some(&blk), Some(var)) = (defs.get(id), b.var(Atom::Phi(*id))) {
                let brought = brought.iter().map(|&m| lowered(&mut b, m)).collect();
                joins[blk].push((var, brought));
            }
        }
        let order = crate::ir::reverse_postorder(&p.blocks);
        let mut index = vec![usize::MAX; n];
        for (i, &blk) in order.iter().enumerate() {
            index[blk] = i;
        }
        let mut incoming = vec![Vec::new(); n];
        for (q, block) in p.blocks.iter().enumerate() {
            for (k, s) in block.exit.successors().into_iter().enumerate() {
                incoming[s].push((q, k == 0));
            }
        }
        // Natural loops: each back edge's header with the blocks that reach the edge's
        // source without passing the header (the graph is reducible: `structure`).
        let mut loops: HashMap<usize, Vec<bool>> = HashMap::new();
        for &q in &order {
            for s in p.blocks[q].exit.successors() {
                if index[s] > index[q] {
                    continue;
                }
                let set = loops.entry(s).or_insert_with(|| vec![false; order.len()]);
                set[index[s]] = true;
                let mut work = vec![q];
                while let Some(x) = work.pop() {
                    if index[x] == usize::MAX || std::mem::replace(&mut set[index[x]], true) {
                        continue;
                    }
                    work.extend(p.blocks[x].preds.iter().copied());
                }
            }
        }
        let within = (0..n)
            .map(|blk| {
                let mut hs: Vec<usize> =
                    loops.iter().filter(|(_, set)| index[blk] != usize::MAX && set[index[blk]]).map(|(&h, _)| h).collect();
                hs.sort_unstable();
                hs
            })
            .collect();
        // (in the order of the values: the same conditions from run to run)
        let mut by_value: Vec<(&Value, &Bool)> = st.masks.iter().collect();
        by_value.sort_unstable_by_key(|m| *m.0);
        let masks: HashMap<Value, Bool> = by_value.into_iter().map(|(&v, &m)| (v, lowered(&mut b, m))).collect();
        if b.overflowed() {
            return Err("lane conditions too large".into());
        }
        Ok(Lanes {
            p,
            b,
            index,
            incoming,
            loops,
            within,
            joins,
            guards,
            reach,
            when,
            masks,
            defs,
            own,
            discarded: recognise::filled::discarded(p),
            walk_of: vec![None; n],
            walk_sets: Vec::new(),
        })
    }

    /// The lane's bit of EXEC where the walk `w` is entered at block `e` from outside it,
    /// which is EXEC at the query: `None` where it is not one mask.
    fn entry_exec(&self, w: &[bool], e: usize) -> Option<Bool> {
        let block = &self.p.blocks[e];
        let exec = Reg::S(EXEC);
        let value = match block.phis.iter().find(|ph| ph.reg == exec) {
            Some(ph) => {
                let mut from = block
                    .preds
                    .iter()
                    .zip(&ph.args)
                    .filter(|(q, _)| !w[**q] && self.index[**q] != usize::MAX)
                    .map(|(_, a)| *a);
                let first = from.next()?;
                from.all(|a| a == first).then_some(first)?
            }
            // (no phi: the same on every way in, as whichever instruction reads it first
            // shows, if none wrote it before)
            None => block
                .insts
                .iter()
                .take_while(|i| i.write(exec).is_none())
                .find_map(|i| i.read(exec))?,
        };
        self.masks.get(&value).copied()
    }

    /// Whether `v` can be a value a walk's code made: itself or through joins.
    fn walk_value(&self, p: &Program, v: Value) -> bool {
        let mut work = vec![v];
        let mut seen = HashSet::new();
        while let Some(v) = work.pop() {
            let Some(&b) = self.defs.get(&v).filter(|_| seen.insert(v)) else { continue };
            if self.walk_of[b].is_some() {
                return true;
            }
            if let Some(phi) = p.blocks[b].phis.iter().find(|ph| ph.value == v) {
                work.extend(phi.args.iter().copied());
            }
        }
        false
    }

    /// The sites' walks (each the blocks of one).
    fn set_walks(&mut self, walks: &[Vec<bool>]) {
        let reached = self.index.iter().filter(|&&i| i != usize::MAX).count();
        self.walk_sets = walks
            .iter()
            .map(|w| {
                let mut set = vec![false; reached];
                for (blk, _) in w.iter().enumerate().filter(|(_, x)| **x) {
                    if self.index[blk] != usize::MAX {
                        set[self.index[blk]] = true;
                    }
                }
                set
            })
            .collect();
        for (k, w) in walks.iter().enumerate() {
            for (blk, _) in w.iter().enumerate().filter(|(_, x)| **x) {
                self.walk_of[blk] = Some(k);
            }
        }
        // Which lanes reach code kept outside the walks is said of the program as it is, in
        // part by the walks' conditions, which the substitution takes away: what is left
        // holds for any value of them (a block's reach only ever says which lanes may run it).
        for blk in 0..self.reach.len() {
            if self.walk_of[blk].is_none() {
                self.reach[blk] = self.forget_walks(self.reach[blk]);
            }
        }
    }

    /// `c` with the atoms born in any walk forgotten.
    fn forget_walks(&mut self, c: Bool) -> Bool {
        if c == Bool::FALSE || c == Bool::TRUE {
            return c;
        }
        let walks = &self.walk_sets;
        self.b.forget_where(c, &|i| walks.iter().any(|w| w.get(i).copied().unwrap_or(false)))
    }

    fn or(&mut self, a: Bool, c: Bool) -> Bool {
        self.b.or(a, c)
    }

    fn and(&mut self, a: Bool, c: Bool) -> Bool {
        self.b.and(a, c)
    }

    fn not(&mut self, a: Bool) -> Bool {
        self.b.not(a)
    }

    /// The lanes outside the EXEC block `b` is entered with: those its first vector
    /// instruction's guard lets by.
    fn idle(&mut self, p: &Program, b: usize) -> Bool {
        let first = p.blocks[b].insts.iter().position(|i| matches!(i.fields, Fields::Valu(_)));
        match first.and_then(|i| self.guards[b][i]) {
            Some(g) => self.b.not(g),
            None => Bool::FALSE,
        }
    }

    /// What holds in a lane that leaves block `q` over its taken edge (`taken`) or the other.
    fn edge(&mut self, q: usize, taken: bool) -> Bool {
        match (self.when[q], self.p.blocks[q].exit) {
            (Some(w), Exit::Branch { taken: t, not_taken: nt }) if t != nt => {
                if taken {
                    w
                } else {
                    self.b.not(w)
                }
            }
            _ => Bool::TRUE,
        }
    }

    /// `c` with the atoms born in the loops of `headers` forgotten.
    fn forget_loops(&mut self, c: Bool, headers: &[usize]) -> Bool {
        if headers.is_empty() || c == Bool::FALSE || c == Bool::TRUE {
            return c;
        }
        let loops = &self.loops;
        let inside = |h: &usize, i: usize| loops.get(h).is_some_and(|set| set.get(i).copied().unwrap_or(false));
        self.b.forget_where(c, &|i| headers.iter().any(|h| inside(h, i)))
    }

    /// `c` with the atoms born in site `k`'s walk, and in the loops of `headers`, forgotten.
    fn forget_walk(&mut self, c: Bool, k: usize, headers: &[usize]) -> Bool {
        if c == Bool::FALSE || c == Bool::TRUE {
            return c;
        }
        let (loops, walk) = (&self.loops, &self.walk_sets[k]);
        let inside = |h: &usize, i: usize| loops.get(h).is_some_and(|set| set.get(i).copied().unwrap_or(false));
        self.b.forget_where(c, &|i| walk.get(i).copied().unwrap_or(false) || headers.iter().any(|h| inside(h, i)))
    }

    /// The headers of the loops holding `from` or `also` and not `to`.
    fn left(&self, from: usize, also: Option<usize>, to: usize) -> Vec<usize> {
        let mut hs: Vec<usize> = self.within[from].iter().chain(also.map_or(&[][..], |d| &self.within[d][..])).copied().collect();
        hs.retain(|h| !self.within[to].contains(h));
        hs.sort_unstable();
        hs.dedup();
        hs
    }

    /// Backwards over the edge into block `s` from its `n`-th predecessor: of the lanes at
    /// that predecessor's end, those that go to `s` and for which `c` then holds at `s`.
    fn carry_back(&mut self, c: Bool, s: usize, n: usize) -> Bool {
        if c == Bool::FALSE {
            return c;
        }
        let (q, taken) = self.incoming[s][n];
        let c = if self.index[s] <= self.index[q] {
            // back to the previous pass
            self.forget_loops(c, &[s])
        } else {
            // A mask joined at `s` is, in a lane that comes from `q`, the one `q` brings.
            let mut c = c;
            for k in 0..self.joins[s].len() {
                let (var, f) = (self.joins[s][k].0, self.joins[s][k].1[n]);
                c = self.b.compose(c, var, f);
            }
            // into a loop's first pass from before it
            if self.loops.contains_key(&s) { self.forget_loops(c, &[s]) } else { c }
        };
        let e = self.edge(q, taken);
        self.b.and(c, e)
    }

    /// Forwards over the same edge: of the lanes at the predecessor's end in which `c` holds
    /// (about a value defined in block `d`), those that arrive at `s` over it.
    fn carry_fwd(&mut self, c: Bool, s: usize, n: usize, d: Option<usize>) -> Bool {
        if c == Bool::FALSE {
            return c;
        }
        let (q, taken) = self.incoming[s][n];
        // Out of a walk, which the query replaces: what the walk's code says is gone.
        if let Some(k) = self.walk_of[q].filter(|&k| self.walk_of[s] != Some(k)) {
            let out = self.left(q, d, s);
            return self.forget_walk(c, k, &out);
        }
        let e = self.edge(q, taken);
        let c = self.b.and(c, e);
        let reach = self.reach[q];
        let c = self.b.and(c, reach);
        if self.index[s] <= self.index[q] {
            // into the next pass
            return self.forget_loops(c, &[s]);
        }
        let out = self.left(q, d, s);
        let mut c = self.forget_loops(c, &out);
        for k in 0..self.joins[s].len() {
            let (var, f) = (self.joins[s][k].0, self.joins[s][k].1[n]);
            let differ = self.b.xor(var, f);
            let same = self.b.not(differ);
            c = self.b.and(c, same);
        }
        c
    }

    /// `c`, which says in which lanes value `v` is so, where block `u` reads `v`: out of the
    /// loops holding its definition and not `u`.
    fn at_use(&mut self, c: Bool, v: Value, u: usize) -> Bool {
        match self.defs.get(&v) {
            Some(&d) if c != Bool::FALSE => {
                let out = self.left(d, None, u);
                self.forget_loops(c, &out)
            }
            _ => c,
        }
    }

    /// Whether some lane can run instruction `i` of block `blk` with `c` holding.
    fn runs(&mut self, blk: usize, i: usize, c: Bool) -> bool {
        if c == Bool::FALSE {
            return false;
        }
        let mut all = vec![(self.reach[blk], true), (c, true)];
        all.extend(self.guards[blk][i].map(|g| (g, true)));
        self.b.meet(&all)
    }

    /// The lanes in which what `inst` writes to `r` (block `blk`, index `i`) carries what
    /// `of` follows, where its new value carries it in `new`: a vector write under a guard is
    /// a choice per lane, the new value in the guard's lanes and the old one in the others;
    /// a write that keeps part of the old value or adds into it ([`old_reads`]) carries the
    /// old value in every lane. Only lanes that reach the block hold what it writes.
    fn written(&mut self, of: &HashMap<Value, Bool>, inst: &Inst, blk: usize, i: usize, r: Reg, new: Bool) -> Bool {
        let old = |s: &mut Self| match inst.read(r).and_then(|v| of.get(&v).map(|&c| (v, c))) {
            Some((v, c)) => s.at_use(c, v, blk),
            None => Bool::FALSE,
        };
        let c = match self.guards[blk][i] {
            _ if old_reads(inst).contains(&r) => {
                let old = old(self);
                self.b.or(new, old)
            }
            Some(g) if matches!(r, Reg::V(_)) => {
                let old = old(self);
                let ran = self.b.and(g, new);
                let ng = self.b.not(g);
                let kept = self.b.and(ng, old);
                self.b.or(ran, kept)
            }
            _ => new,
        };
        let reach = self.reach[blk];
        self.b.and(c, reach)
    }

    /// The lanes in which the registers `data` that `inst` (in block `blk`) reads carry what
    /// `of` follows. An instruction that reads other lanes' registers carries it in every
    /// lane if any lane's does.
    fn sources(&mut self, of: &HashMap<Value, Bool>, inst: &Inst, blk: usize, data: &[Reg]) -> Bool {
        let mut c = Bool::FALSE;
        for &(r, v) in &inst.reads {
            if let Some(&x) = of.get(&v).filter(|_| data.contains(&r)) {
                let x = self.at_use(x, v, blk);
                c = self.b.or(c, x);
            }
        }
        if c != Bool::FALSE && other_lanes(inst, &self.own) { Bool::TRUE } else { c }
    }

    /// The registers among `operands` through which `inst` (in block `blk`) reads a value
    /// `of` gives, each with the lanes in which it does: the lanes `of` gives where `inst`
    /// reads its own lane's register, every lane where it reads other lanes' (a read
    /// across lanes is a read in any lane).
    fn used(&mut self, of: &HashMap<Value, Bool>, inst: &Inst, blk: usize, operands: &[Reg]) -> Vec<(Reg, Bool)> {
        let anywhere = other_lanes(inst, &self.own);
        let mut out = Vec::new();
        for &(r, v) in inst.reads.iter().filter(|(r, _)| operands.contains(r)) {
            if let Some(&c) = of.get(&v).filter(|&&c| c != Bool::FALSE) {
                out.push((r, if anywhere { Bool::TRUE } else { self.at_use(c, v, blk) }));
            }
        }
        out
    }

    /// The lanes in which phi `ph` of block `blk` carries what `of` follows.
    fn phi(&mut self, of: &HashMap<Value, Bool>, blk: usize, ph: &crate::ir::Phi) -> Bool {
        let mut c = Bool::FALSE;
        for (n, a) in ph.args.iter().enumerate() {
            if let Some(&x) = of.get(a) {
                let d = self.defs.get(a).copied();
                let mut x = self.carry_fwd(x, blk, n, d);
                // (a value a counted loop discards is derived from in no lane that runs it)
                let q = self.p.blocks[blk].preds[n];
                if self.discarded.get(&(q, blk)).is_some_and(|regs| regs.contains(&ph.reg)) {
                    let idle = self.idle(self.p, blk);
                    x = self.b.and(x, idle);
                }
                c = self.b.or(c, x);
            }
        }
        c
    }
}

/// Whether `inst` reads other lanes' registers: a cross-lane read (`v_readlane`, a first-lane
/// read other than a proven per-lane resource loop's, which the lowering makes the lane's
/// own), DPP, a lane permute.
fn other_lanes(inst: &Inst, own: &HashSet<Value>) -> bool {
    let name = inst.name();
    match &inst.fields {
        Fields::Valu(v) => {
            v.dpp.is_some()
                || name.starts_with("v_readlane")
                || name.starts_with("v_permlane")
                || name.starts_with("v_readfirstlane") && !inst.writes.iter().any(|w| own.contains(&w.1))
        }
        Fields::Ds { .. } => matches!(name, "ds_swizzle_b32" | "ds_permute_b32" | "ds_bpermute_b32"),
        _ => false,
    }
}

/// `of` with the lanes `c` added to value `v`'s; whether that changed it.
fn raise(lanes: &mut Lanes, of: &mut HashMap<Value, Bool>, v: Value, c: Bool) -> bool {
    if c == Bool::FALSE {
        return false;
    }
    let old = of.get(&v).copied().unwrap_or(Bool::FALSE);
    let new = lanes.or(old, c);
    if new == old {
        return false;
    }
    of.insert(v, new);
    true
}

/// `r` read in block `at` in the lanes `c`, added to `live`.
fn add_read(lanes: &mut Lanes, live: &mut Live, r: Reg, at: usize, c: Bool) {
    if c == Bool::FALSE {
        return;
    }
    let e = live.entry(r).or_default().entry(at).or_insert(Bool::FALSE);
    *e = lanes.or(*e, c);
}

/// Registers live into each block as one lane runs the program with each walk (`walks`, with
/// its E, X, site and body in `ends`) a query: E reads the query's inputs and EXEC and goes to
/// the loop head P; P goes to X', which writes the outputs and goes to X, and where the site
/// has a body, to P', which writes the candidate registers and goes to the body's first
/// instruction C; the body's instruction before J goes back to P, and J reads the decision
/// register. Each read that keeps a register live carries the lanes in
/// which it still sees the value (at first the read's guard); a vector write under a guard
/// takes the guard's lanes out of them, and the read goes when none is left; any other write
/// ends it. Carried backwards over an edge, a read keeps the lanes that take the edge
/// ([`Lanes::carry_back`]). A read for which `skip` holds does not count. Each live register
/// comes with its reads ([`may_read`] judges them). Also, per site, what is live at its
/// body's C.
fn lane_live_in(
    p: &Program,
    lanes: &mut Lanes,
    ends: &[End],
    skip: &dyn Fn(&Inst, Reg) -> bool,
) -> Result<(Vec<Live>, Vec<Live>), String> {
    let successors = |lanes: &mut Lanes, live: &[Live], b: usize| -> Result<Live, String> {
        let edges = match p.blocks[b].exit {
            Exit::Jump(t) => vec![(t, true)],
            Exit::Branch { taken, not_taken } => vec![(taken, true), (not_taken, false)],
            Exit::End => Vec::new(),
            Exit::Indirect => return Err("live out: an indirect branch".into()),
        };
        let mut now = Live::new();
        for (s, taken) in edges {
            let n = lanes.incoming[s].iter().position(|&e| e == (b, taken)).expect("an edge is an incoming edge");
            let discarded = lanes.discarded.get(&(b, s)).cloned().unwrap_or_default();
            for (r, reads) in &live[s] {
                for (&at, &c) in reads {
                    let c = if at == ANYWHERE {
                        Bool::TRUE
                    } else if discarded.contains(r) {
                        // (in the lanes that run the loop, the value on this edge is seen by nothing)
                        let c = lanes.carry_back(c, s, n);
                        let idle = lanes.idle(p, s);
                        lanes.and(c, idle)
                    } else {
                        lanes.carry_back(c, s, n)
                    };
                    add_read(lanes, &mut now, *r, at, c);
                }
            }
        }
        Ok(now)
    };
    let guarded: Vec<bool> = ends.iter().map(|end| entry_guarded(p, &lanes.guards, end.e)).collect();
    // Where a query may leave its outputs unwritten: the lanes outside EXEC at its E.
    let outside: Vec<Bool> = ends
        .iter()
        .enumerate()
        .map(|(k, end)| {
            let exec = lanes.walk_of.iter().map(|&w| w == Some(k)).collect::<Vec<_>>();
            lanes.entry_exec(&exec, end.e).map_or(Bool::TRUE, |m| lanes.not(m))
        })
        .collect();
    // Live at the loop head P of site `k`, as E (from before the loop) and J (over its back
    // edge) see it: what X' and P' leave live, with what the walk's atoms said forgotten.
    let head = |lanes: &mut Lanes, live: &[Live], at_c: &[Live], k: usize| -> Live {
        let end = &ends[k];
        let mut now = live[end.x].clone();
        if !guarded[k] {
            now.retain(|r, _| !end.site.output(*r));
        } else {
            // (the query writes its outputs in EXEC: a read in those lanes ends there)
            for (_, reads) in now.iter_mut().filter(|(r, _)| end.site.output(**r)) {
                for (&at, c) in reads.iter_mut() {
                    if at != ANYWHERE {
                        *c = lanes.and(*c, outside[k]);
                    }
                }
                reads.retain(|_, c| *c != Bool::FALSE);
            }
            now.retain(|_, reads| !reads.is_empty());
        }
        if end.body.is_some() {
            // A candidate register the body reads is what the edge into C wrote on this very
            // pass, in every lane that runs the body: such a read never needs a value from
            // before, whatever guards E (under wave-wide branches lanes outside EXEC reach E
            // too, and they never enter the body).
            for (r, reads) in at_c[k].iter().filter(|(r, _)| !end.site.writes_for_body(**r)) {
                for (&at, &c) in reads {
                    add_read(lanes, &mut now, *r, at, c);
                }
            }
        }
        for reads in now.values_mut() {
            for (&at, c) in reads.iter_mut() {
                if at != ANYWHERE {
                    *c = lanes.forget_walk(*c, k, &[]);
                }
            }
        }
        now
    };
    let mut live: Vec<Live> = vec![Default::default(); p.blocks.len()];
    let mut at_c: Vec<Live> = vec![Default::default(); ends.len()];
    // Most of what the fixed point builds it leaves behind: with many walks the table of
    // conditions would fill with that. What `live` and `at_c` do not use is let go of now
    // and then; every handle made before here stays.
    let mark = lanes.b.len();
    let mut kept = mark;
    let mut changed = true;
    while changed {
        // (past an overflow the conditions are wrong and the loop need not end)
        if lanes.b.overflowed() {
            return Err(TOO_LARGE.into());
        }
        changed = false;
        for b in (0..p.blocks.len()).rev() {
            if lanes.b.crowded(kept) {
                let conditions = live.iter_mut().chain(at_c.iter_mut()).flat_map(|l| l.values_mut().flat_map(|r| r.values_mut()));
                lanes.b.release(mark, conditions);
                kept = lanes.b.len();
            }
            if let Some(k) = ends.iter().position(|end| end.e == b) {
                let mut now = head(lanes, &live, &at_c, k);
                for r in ends[k].site.inputs().into_iter().chain([Reg::S(EXEC)]) {
                    add_read(lanes, &mut now, r, b, Bool::TRUE);
                }
                if now != live[b] {
                    live[b] = now;
                    changed = true;
                }
                continue;
            }
            if let Some((k, range)) =
                ends.iter().enumerate().find_map(|(k, end)| end.body.as_ref().filter(|r| r.blocks[b]).map(|r| (k, r)))
            {
                let from = if b == range.c.0 { range.c.1 } else { 0 };
                let (to, mut now) = if b == range.j.0 {
                    let mut after = head(lanes, &live, &at_c, k);
                    let decision = ends[k].site.body.as_ref().map_or(0, |body| body.decision);
                    add_read(lanes, &mut after, Reg::V(decision), b, Bool::TRUE);
                    (range.j.1, after)
                } else {
                    (p.blocks[b].insts.len(), successors(lanes, &live, b)?)
                };
                backward(p, lanes, b, from..to, &mut now, skip);
                let into = if b == range.c.0 { &mut at_c[k] } else { &mut live[b] };
                if now != *into {
                    *into = now;
                    changed = true;
                }
                continue;
            }
            if lanes.walk_of[b].is_some() {
                continue;
            }
            let mut now = successors(lanes, &live, b)?;
            backward(p, lanes, b, 0..p.blocks[b].insts.len(), &mut now, skip);
            if now != live[b] {
                live[b] = now;
                changed = true;
            }
        }
    }
    Ok((live, at_c))
}

/// [`lane_live_in`] over the instructions `range` of block `b`, from `now` (live after them)
/// to live before them.
fn backward(
    p: &Program,
    lanes: &mut Lanes,
    b: usize,
    range: std::ops::Range<usize>,
    now: &mut Live,
    skip: &dyn Fn(&Inst, Reg) -> bool,
) {
    let block = &p.blocks[b];
    for k in range.rev() {
        let inst = &block.insts[k];
        let guard = lanes.guards[b][k];
        for (r, _) in &inst.writes {
            let Some(reads) = now.get_mut(r) else { continue };
            match guard {
                // Under a guard, only the guard's lanes have the old value ended.
                Some(g) if matches!(r, Reg::V(_)) => {
                    let ng = lanes.not(g);
                    for (&at, c) in reads.iter_mut() {
                        if at != ANYWHERE {
                            *c = lanes.and(*c, ng);
                        }
                    }
                    reads.retain(|_, c| *c != Bool::FALSE);
                }
                _ => reads.retain(|&at, _| at == ANYWHERE),
            }
            if reads.is_empty() {
                now.remove(r);
            }
        }
        let anywhere = other_lanes(inst, &lanes.own);
        let seen_by = guard.unwrap_or(Bool::TRUE);
        for r in reads_of(p, inst) {
            if skip(inst, r) {
                continue;
            }
            if anywhere && matches!(r, Reg::V(_)) {
                // (the first lane in EXEC has what was written under the same EXEC before it)
                if inst.name() == "v_readfirstlane_b32" && written_under(&block.insts[..k], r, inst.read(Reg::S(EXEC))) {
                    continue;
                }
                // (and takes no lane's value outside EXEC, where EXEC is one mask)
                if inst.name() == "v_readfirstlane_b32"
                    && let Some(&exec) = inst.read(Reg::S(EXEC)).and_then(|v| lanes.masks.get(&v))
                {
                    let seen = lanes.and(seen_by, exec);
                    add_read(lanes, now, r, b, seen);
                    continue;
                }
                // (a lane read of the first lane of a mask inside the EXEC the register
                // was written under: it reads that write)
                if inst.name() == "v_readlane_b32" && reads_written_lane(p, lanes, &block.insts[..k], inst, r) {
                    continue;
                }
                // A read of other lanes' registers takes the value the program made for it:
                // what a lane it picks holds besides is nothing to the program. Only a value
                // that is itself a walk's (from its code, or joined with it) is read there.
                // (Else the walk's temporaries, whose registers the code after it takes
                // again, would be read by the first-lane and wave-sum code of a wave64
                // program in every lane, whatever wrote them since.)
                if inst.read(r).is_some_and(|v| lanes.walk_value(p, v)) {
                    add_read(lanes, now, r, ANYWHERE, Bool::TRUE);
                }
            } else if matches!(r, Reg::V(_))
                && inst.name().starts_with("v_cmp")
                && let Some(&exec) = inst.read(Reg::S(EXEC)).and_then(|v| lanes.masks.get(&v))
            {
                // A vector compare gives 0 to every lane outside EXEC, whatever its
                // operands hold there.
                let seen = lanes.and(seen_by, exec);
                add_read(lanes, now, r, b, seen);
            } else {
                add_read(lanes, now, r, b, seen_by);
            }
        }
    }
}

/// Whether the `v_readlane` `inst` reads `r` in a lane the last write of it in `before`,
/// the instructions of its block up to it, wrote: a move under EXEC, and a lane that is the
/// first one (`s_ff1`) of that EXEC or of it and-ed with another mask.
fn reads_written_lane(p: &Program, lanes: &Lanes, before: &[Inst], inst: &Inst, r: Reg) -> bool {
    let exec = Reg::S(EXEC);
    let writer = |v: Value| p.blocks[*lanes.defs.get(&v)?].insts.iter().find(|i| i.writes.iter().any(|w| w.1 == v));
    let value = |i: &Inst, op: Option<&Operand>| op.and_then(|op| regs_of(op).first().and_then(|&reg| i.read(reg)));
    let Some(ran) = before.iter().rev().find(|i| i.write(r).is_some()).filter(|w| w.name() == "v_mov_b32").and_then(|w| w.read(exec)) else {
        return false;
    };
    let Fields::Valu(v) = &inst.fields else { return false };
    let Some(first) = value(inst, v.src.get(1)).and_then(writer).filter(|i| i.name().starts_with("s_ff1_i32")) else {
        return false;
    };
    let mask = first.reads.iter().find(|r| r.0 != Reg::Scc).map(|r| r.1);
    mask.is_some_and(|m| m == ran || writer(m).is_some_and(|and| and.name().starts_with("s_and_b") && and.read(exec) == Some(ran)))
}

/// Whether the last of `before`, the instructions of a block up to a read, that writes `r` ran
/// under the EXEC value `exec`.
fn written_under(before: &[Inst], r: Reg, exec: Option<Value>) -> bool {
    exec.is_some() && before.iter().rev().find(|i| i.write(r).is_some()).is_some_and(|w| w.read(Reg::S(EXEC)) == exec)
}

/// Whether one of `reads` may see a value a lane holds when it enters X: some lane can enter
/// X (`x_reach`: what holds there, with what the walk and the loops around X say forgotten)
/// and the read's block with what is left of the read's condition holding.
fn may_read(lanes: &mut Lanes, x_reach: Bool, reads: &Reads) -> bool {
    reads.iter().any(|(&at, &c)| {
        at == ANYWHERE || {
            let r = lanes.reach[at];
            lanes.b.meet(&[(x_reach, true), (r, true), (c, true)])
        }
    })
}

/// What holds in every lane entering site `k`'s X (block `x`), for [`may_read`].
fn x_reach(lanes: &mut Lanes, k: usize, x: usize) -> Bool {
    let r = lanes.reach[x];
    let around = lanes.within[x].clone();
    lanes.forget_walk(r, k, &around)
}

/// Whether a lane may reach block `e` outside EXEC (the query would then keep its outputs'
/// old values in that lane): the guard of E's first vector instruction, if no instruction
/// before it writes EXEC; otherwise taken as guarded.
fn entry_guarded(p: &Program, guards: &[Vec<Option<Bool>>], e: usize) -> bool {
    for (k, inst) in p.blocks[e].insts.iter().enumerate() {
        if inst.write(Reg::S(EXEC)).is_some() || guards[e][k].is_some() {
            return true;
        }
        if !matches!(inst.fields, Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. }) {
            return false;
        }
    }
    true
}

/// The registers whose values an ALU instruction's results carry as data, which the
/// derivation of [`Kept::derive`] follows: its sources, except a compare's (its result is a lane
/// mask) and a select's condition. `None`: not an ALU instruction.
fn data_sources(inst: &Inst) -> Option<Vec<Reg>> {
    let name = inst.name();
    let src: &[Operand] = match &inst.fields {
        Fields::Valu(_) if name.starts_with("v_cmp") => return Some(Vec::new()),
        Fields::Valu(v) if name == "v_cndmask_b32" => &v.src[..v.src.len().min(2)],
        Fields::Valu(v) => &v.src,
        Fields::Sop { .. } if name.starts_with("s_cmp") || name.starts_with("s_bitcmp") => return Some(Vec::new()),
        Fields::Sop { src, .. } => src,
        _ => return None,
    };
    Some(src.iter().flat_map(regs_of).collect())
}

/// One step of following `tainted` forward through `block` (phis, then ALU results per
/// [`data_sources`]); whether anything was added.
fn follow(block: &Block, tainted: &mut HashSet<Value>) -> bool {
    let mut changed = false;
    for ph in &block.phis {
        if !tainted.contains(&ph.value) && ph.args.iter().any(|a| tainted.contains(a)) {
            tainted.insert(ph.value);
            changed = true;
        }
    }
    for inst in &block.insts {
        let Some(data) = data_sources(inst) else { continue };
        if inst.reads.iter().any(|(r, v)| data.contains(r) && tainted.contains(v)) {
            for w in &inst.writes {
                changed |= tainted.insert(w.1);
            }
        }
    }
    changed
}

/// The values the view load at `offset` writes (its descriptor's four dwords).
fn view_words(p: &Program, offset: usize) -> Result<HashSet<Value>, String> {
    let (_, view) = inst_at(p, offset).ok_or_else(|| format!("no instruction at the view load {offset:#x}"))?;
    if view.name() != "s_load_dwordx4" {
        return Err(format!("the view load at {offset:#x} is not s_load_dwordx4"));
    }
    Ok(view.writes.iter().map(|w| w.1).collect())
}

/// A listed load: of a structure's root, or of a field of the committed hit
/// (after X) or of the candidate (inside a body).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Listed {
    Root,
    Committed(Field),
    Candidate(Field),
}

impl Listed {
    fn field(self) -> Option<Field> {
        match self {
            Listed::Root => None,
            Listed::Committed(f) | Listed::Candidate(f) => Some(f),
        }
    }
}

/// The listed loads of a program's sites: (offset, site, what).
fn listed_loads(sites: &[Site]) -> Vec<(usize, usize, Listed)> {
    let mut out = Vec::new();
    for (k, site) in sites.iter().enumerate() {
        out.extend(site.roots.iter().map(|&o| (o, k, Listed::Root)));
        out.extend(site.loads.iter().map(|&(o, f)| (o, k, Listed::Committed(f))));
        if let Some(body) = &site.body {
            out.extend(body.loads.iter().map(|&(o, f)| (o, k, Listed::Candidate(f))));
        }
    }
    out
}

/// The value of an integer constant operand.
fn constant(op: &Operand) -> Option<u32> {
    match *op {
        Operand::Const(c @ 128..=192) => Some(u32::from(c - 128)),
        Operand::Const(c @ 193..=208) => Some((192 - i32::from(c)) as u32),
        Operand::Literal(x) => Some(x),
        _ => None,
    }
}

/// The code a substitution keeps, for following values through it: everything outside the
/// walks, and the bodies; each walk taken as its query.
struct Kept<'a> {
    p: &'a Program,
    sites: &'a [Site],
    walks: &'a [Vec<bool>],
    ranges: &'a [Option<Range>],
    order: Vec<usize>,
}

impl Kept<'_> {
    fn inst(&self, b: usize, i: usize) -> bool {
        !self.walks.iter().any(|w| w[b]) || self.ranges.iter().flatten().any(|r| r.contains(b, i))
    }

    fn phis(&self, b: usize) -> bool {
        !self.walks.iter().any(|w| w[b]) || self.ranges.iter().flatten().any(|r| r.phis(b))
    }

    /// The kept instructions, with block and index.
    fn insts(&self) -> impl Iterator<Item = (usize, usize, &Inst)> + '_ {
        self.order.iter().flat_map(move |&b| {
            self.p.blocks[b].insts.iter().enumerate().filter(move |(i, _)| self.inst(b, *i)).map(move |(i, inst)| (b, i, inst))
        })
    }

    /// The values a walk, taken as its query, passes on: each value entering E (from outside
    /// the walk) in a register the query does not write reaches every write of that register
    /// in the walk, and so does, where the site has a body, the value the body leaves in it at
    /// J (the query's loop takes it round to the next pass and to X). A candidate register is
    /// not passed on: the query writes it before each pass of the body, which reads the
    /// candidate there, and check 4 finds that nothing reads it after X. With each value, the
    /// lanes in which a value it passes on carries what `of` follows.
    fn through(&self, lanes: &mut Lanes, of: &HashMap<Value, Bool>) -> Vec<(Value, Bool)> {
        let mut out = Vec::new();
        for (k, (site, w)) in self.sites.iter().zip(self.walks).enumerate() {
            let Some(e) = block_at(self.p, site.entry) else { continue };
            let block = &self.p.blocks[e];
            for ph in &block.phis {
                if !site.meaning(ph.reg).is_none_or(Meaning::reads_entry) || site.candidate(ph.reg) {
                    continue;
                }
                let mut c = Bool::FALSE;
                for (n, (q, a)) in block.preds.iter().zip(&ph.args).enumerate() {
                    if let Some(&x) = of.get(a).filter(|_| !w[*q]) {
                        let d = lanes.defs.get(a).copied();
                        let x = lanes.carry_fwd(x, e, n, d);
                        c = lanes.or(c, x);
                    }
                }
                // (round the query's loop from J: what the body's pass said is gone)
                if let Some(range) = &self.ranges[k]
                    && let Some(v) = body_value_at_j(self.p, range, ph.reg)
                    && let Some(&x) = of.get(&v)
                {
                    let x = lanes.forget_walk(x, k, &[]);
                    c = lanes.or(c, x);
                }
                if c == Bool::FALSE {
                    continue;
                }
                // (the walk's own values: a body's are its code's, which is kept)
                for (b, wb) in self.p.blocks.iter().enumerate().filter(|(b, _)| w[*b]) {
                    if !self.phis(b) {
                        out.extend(wb.phis.iter().filter(|q| q.reg == ph.reg).map(|q| (q.value, c)));
                    }
                    let walk = wb.insts.iter().enumerate().filter(|(i, _)| !self.inst(b, *i));
                    out.extend(walk.filter_map(|(_, i)| i.write(ph.reg)).map(|v| (v, c)));
                }
            }
        }
        out
    }

    /// The lanes in which each value of the kept code derives from `seeds`,
    /// followed forward until nothing changes: through phis (over each edge, the lanes
    /// that take it), the data operands of ALU instructions ([`data_sources`]), the old value
    /// of a vector register written under a guard (in the lanes outside the guard,
    /// [`Lanes::written`]) and the walks ([`Self::through`]). Each condition errs toward
    /// "derived": it is the union of what every way to the value gives.
    fn derive(&self, lanes: &mut Lanes, seeds: &HashSet<Value>) -> HashMap<Value, Bool> {
        let mut of: HashMap<Value, Bool> = seeds.iter().map(|&v| (v, Bool::TRUE)).collect();
        let mut changed = true;
        // (past an overflow the conditions are wrong and the loop need not end: the caller
        // fails on it)
        while changed && !lanes.b.overflowed() {
            changed = false;
            for &b in &self.order {
                let block = &self.p.blocks[b];
                if self.phis(b) {
                    for ph in &block.phis {
                        let c = lanes.phi(&of, b, ph);
                        changed |= raise(lanes, &mut of, ph.value, c);
                    }
                }
                for (i, inst) in block.insts.iter().enumerate().filter(|(i, _)| self.inst(b, *i)) {
                    let new = match data_sources(inst) {
                        Some(data) => lanes.sources(&of, inst, b, &data),
                        None => Bool::FALSE,
                    };
                    for &(r, w) in &inst.writes {
                        let c = lanes.written(&of, inst, b, i, r, new);
                        changed |= raise(lanes, &mut of, w, c);
                    }
                }
            }
            for (v, c) in self.through(lanes, &of) {
                changed |= raise(lanes, &mut of, v, c);
            }
        }
        of
    }

    /// Whether `inst` (block `b`, index `i`) reads as an operand a value `of` gives (a
    /// load's old destination value is not its address; its address register may be its
    /// destination), where some lane can run it so: in the lanes `of` gives, or in any lane
    /// for an instruction that reads other lanes' registers.
    fn reads(&self, lanes: &mut Lanes, of: &HashMap<Value, Bool>, b: usize, i: usize) -> bool {
        let inst = &self.p.blocks[b].insts[i];
        let operands = crate::ir::operand_reads(self.p, inst);
        let c = lanes.used(of, inst, b, &operands).iter().fold(Bool::FALSE, |u, &(_, c)| lanes.or(u, c));
        lanes.runs(b, i, c)
    }
}

/// The value register `r` holds at a body's J where the body wrote it on the way from C
/// (the value of a write or of a phi of the body's); `None` where it holds what entered C.
/// (A block without a phi of `r` has the same value of it from each predecessor.)
fn body_value_at_j(p: &Program, range: &Range, r: Reg) -> Option<Value> {
    let (mut b, mut end) = range.j;
    for _ in 0..p.blocks.len() {
        let from = if b == range.c.0 { range.c.1 } else { 0 };
        if let Some(v) = p.blocks[b].insts[from..end.max(from)].iter().rev().find_map(|i| i.write(r)) {
            return Some(v);
        }
        if !range.phis(b) {
            return None;
        }
        if let Some(ph) = p.blocks[b].phis.iter().find(|ph| ph.reg == r) {
            return Some(ph.value);
        }
        b = *p.blocks[b].preds.first()?;
        end = p.blocks[b].insts.len();
    }
    None
}

/// The values the part of a walk outside its body writes to the registers `regs`.
fn walk_values(p: &Program, w: &[bool], body: Option<&Range>, regs: &[Reg]) -> HashSet<Value> {
    let mut out = HashSet::new();
    let ours = |r: Reg| regs.contains(&r);
    for (b, block) in p.blocks.iter().enumerate().filter(|(b, _)| w[*b]) {
        if body.is_none_or(|r| !r.phis(b)) {
            out.extend(block.phis.iter().filter(|ph| ours(ph.reg)).map(|ph| ph.value));
        }
        for (_, inst) in block.insts.iter().enumerate().filter(|(i, _)| body.is_none_or(|r| !r.contains(b, *i))) {
            out.extend(inst.writes.iter().filter(|w| ours(w.0)).map(|w| w.1));
        }
    }
    out
}

/// Whether `inst` reads one of `values` as an operand (a load's old destination value is
/// not its address; its address register may be its destination).
fn reads_any(p: &Program, inst: &Inst, values: &HashSet<Value>) -> bool {
    let operands = crate::ir::operand_reads(p, inst);
    inst.reads.iter().any(|&(r, v)| values.contains(&v) && operands.contains(&r))
}

/// The checks of the structure's memory:
/// - each site's walk starts from its listed view: in the 64-bit form the node test's node
///   address, in the 32-bit form its descriptor's base, derives from the view load's words;
/// - every memory access in the code kept (outside the walks, and the bodies) whose
///   address derives from a structure view, a node pointer a walk leaves, a candidate's node
///   pointer or a loaded base is a listed load: a root load, a `global_load_dword` or
///   `s_load_dword` outside the walks whose address comes from its own site's view; a
///   committed field load, a `global_load_dword` outside the walks whose address comes from
///   the committed pointers of its site or pair; a candidate field load, a
///   `global_load_dword` in its site's body whose address comes from the candidate's
///   pointers;
/// - a node pointer's value is read only by the committed-status test (the pointer itself,
///   not a value made from it), by address arithmetic, and by compares whose results only
///   choose between values (the condition of a select): what derives from it ends in
///   listed loads' addresses;
/// - a field load whose value has bits the query does not give ([`Field::unknown`]) is used
///   only by an AND with a constant, a right shift by a constant or a bit-field extract of
///   constants that drops them.
///
/// Derives: through phis and the data operands of ALU instructions (a compare's result and
/// a select's condition carry nothing), and a walk, taken as its query, passes on what
/// enters E in a register it does not give as an output.
fn memory_check(
    sites: &[Site],
    p: &Program,
    lanes: &mut Lanes,
    walks: &[Vec<bool>],
    ranges: &[Option<Range>],
) -> Result<(), String> {
    let inside = |b: usize| walks.iter().any(|w| w[b]);
    let order = crate::ir::reverse_postorder(&p.blocks);
    let kept = Kept { p, sites, walks, ranges, order: order.clone() };
    // The view each walk starts from.
    let mut views: Vec<HashSet<Value>> = Vec::new();
    for site in sites {
        let words = view_words(p, site.view.load())?;
        let mut from = words.clone();
        while order.iter().fold(false, |c, &b| follow(&p.blocks[b], &mut from) | c) {}
        let (_, test) = inst_at(p, site.test).expect("checked in check_site");
        let feeds = match (&test.fields, site.bottom) {
            (Fields::Image { addr, .. }, None) => {
                addr.iter().flat_map(regs_of).take(2).any(|r| test.read(r).is_some_and(|v| from.contains(&v)))
            }
            (Fields::Image { rsrc, .. }, Some(_)) => {
                regs_of(rsrc).first().is_some_and(|&r| test.read(r).is_some_and(|v| from.contains(&v)))
            }
            _ => false,
        };
        if !feeds {
            return Err(format!(
                "the node test at {:#x} does not take its nodes from the view loaded at {:#x}",
                site.test,
                site.view.load()
            ));
        }
        views.push(words);
    }
    // The listed loads, each where and what it must be.
    let mut at: HashMap<usize, (usize, Listed, usize, usize)> = HashMap::new();
    for (o, k, what) in listed_loads(sites) {
        let (b, i) = unique_inst(p, o).ok_or_else(|| format!("no single instruction at the listed load {o:#x}"))?;
        let load = &p.blocks[b].insts[i];
        // (a matrix row or a position is loaded whole: `hostdata.rs`)
        let host = what.field().is_some_and(Field::host);
        let ok = match what {
            Listed::Root => !inside(b) && matches!(load.name(), "global_load_dword" | "s_load_dword"),
            Listed::Committed(_) => {
                !inside(b) && (load.name() == "global_load_dword" || host && load.name().starts_with("global_load_dwordx"))
            }
            Listed::Candidate(_) => {
                ranges[k].as_ref().is_some_and(|r| r.contains(b, i)) && load.name() == "global_load_dword"
            }
        };
        if !ok {
            return Err(match what {
                Listed::Root => format!("the root load at {o:#x} is not a global_load_dword or s_load_dword outside the walk"),
                Listed::Committed(_) => format!("the field load at {o:#x} is not a global_load_dword outside the walks"),
                Listed::Candidate(_) => format!("the candidate's field load at {o:#x} is not a global_load_dword in its body"),
            });
        }
        if what != Listed::Root && !(matches!(load.writes[..], [(Reg::V(_), _)]) || host && load.writes.iter().all(|w| matches!(w.0, Reg::V(_)))) {
            return Err(format!("the field load at {o:#x} writes other than one VGPR"));
        }
        if at.insert(o, (k, what, b, i)).is_some() {
            return Err(format!("the load at {o:#x} is listed twice"));
        }
    }
    let loaded = |pick: &dyn Fn(usize, Listed) -> bool| -> HashSet<Value> {
        at.values().filter(|&&(k, what, _, _)| pick(k, what)).map(|&(_, _, b, i)| p.blocks[b].insts[i].writes[0].1).collect()
    };
    // The node pointers: those the walk's part outside the body leaves in the committed
    // outputs, and in the candidate registers.
    let committed: Vec<HashSet<Value>> = sites
        .iter()
        .enumerate()
        .map(|(k, s)| {
            let regs: Vec<Reg> = s.outputs.iter().filter(|o| o.1.pointer()).map(|o| Reg::V(o.0)).collect();
            walk_values(p, &walks[k], ranges[k].as_ref(), &regs)
        })
        .collect();
    let candidate: Vec<HashSet<Value>> = sites
        .iter()
        .enumerate()
        .map(|(k, s)| {
            let regs: Vec<Reg> =
                s.body.iter().flat_map(|b| b.candidates.iter()).filter(|c| c.1.pointer()).map(|c| c.0).collect();
            walk_values(p, &walks[k], ranges[k].as_ref(), &regs)
        })
        .collect();
    let bases = loaded(&|_, what| what.field() == Some(Field::Base));
    // Every access through an address from the structures is listed: every one some lane
    // can run with its address so derived.
    let mut seeds: HashSet<Value> = views.iter().flatten().copied().collect();
    seeds.extend(committed.iter().flatten());
    seeds.extend(candidate.iter().flatten());
    seeds.extend(bases.iter());
    let tainted = kept.derive(lanes, &seeds);
    if lanes.b.overflowed() {
        return Err(TOO_LARGE.into());
    }
    let insts: Vec<(usize, usize)> = kept.insts().map(|(b, i, _)| (b, i)).collect();
    for (b, i) in insts {
        let inst = &p.blocks[b].insts[i];
        if !kept.reads(lanes, &tainted, b, i) {
            continue;
        }
        let memory = matches!(
            inst.fields,
            Fields::Smem { .. } | Fields::Flat { .. } | Fields::Buffer { .. } | Fields::Image { .. } | Fields::Ds { .. }
        );
        if memory && !at.contains_key(&inst.machine.offset) {
            return Err(format!(
                "an unlisted access at {:#x} ({}) through an address from a structure view or a node pointer",
                inst.machine.offset,
                inst.name()
            ));
        }
        if matches!(inst.fields, Fields::Exp { .. }) {
            return Err(format!("an export at {:#x} of a structure address", inst.machine.offset));
        }
    }
    // Each listed load's address from its own site: a root from its view (followed outside
    // the walks), a field from its site's (or pair's) pointers and the bases loaded through
    // them.
    let group = |k: usize| -> Vec<usize> { (0..sites.len()).filter(|&s| sites[s].group == sites[k].group).collect() };
    for (&o, &(k, what, b, i)) in &at {
        let (from, whose) = match what {
            Listed::Root => (views[k].clone(), "view"),
            Listed::Committed(_) => {
                let g = group(k);
                let mut from: HashSet<Value> = g.iter().flat_map(|&s| committed[s].iter().copied()).collect();
                from.extend(loaded(&|s, w| g.contains(&s) && w == Listed::Committed(Field::Base)));
                (from, "committed pointers")
            }
            Listed::Candidate(_) => {
                let mut from = candidate[k].clone();
                from.extend(loaded(&|s, w| s == k && w == Listed::Candidate(Field::Base)));
                (from, "candidate's pointers")
            }
        };
        let derived = if what == Listed::Root {
            let mut from = from;
            while order.iter().filter(|&&b| !inside(b)).fold(false, |c, &b| follow(&p.blocks[b], &mut from) | c) {}
            reads_any(p, &p.blocks[b].insts[i], &from)
        } else {
            let from = kept.derive(lanes, &from);
            kept.reads(lanes, &from, b, i)
        };
        if !derived {
            return Err(match what {
                Listed::Root => format!("the root load at {o:#x} does not take its address from its site's view"),
                _ => format!("the load at {o:#x} does not take its address from its site's {whose}"),
            });
        }
    }
    // (the code's test that a hit is a triangle, before a position load: replaced by the
    // lane's "has a copy", `hostdata.rs`)
    let loads: Vec<(usize, Field)> = sites.iter().flat_map(|s| s.loads.iter().copied()).collect();
    let gates: HashSet<usize> = recognise::hostdata::position_gates(p, &loads)?.into_iter().collect();
    pointer_uses(p, &kept, lanes, &at, &committed, &candidate, &bases, &gates)?;
    unknown_bits(p, &kept, lanes, &at)
}

/// Float arithmetic. What it reads is no address to the console's compiler: a register it
/// reads that an address was built in earlier holds, in every lane that runs it, the float
/// written there since, which the analysis of lanes cannot tell where the lanes are picked by
/// a flag in another register.
fn float_arithmetic(inst: &Inst) -> bool {
    let name = inst.name();
    ["v_add_", "v_sub_", "v_subrev_", "v_mul_", "v_mul_legacy_", "v_mac_", "v_fmac_", "v_mad_", "v_fma_"]
        .iter()
        .any(|p| name.strip_prefix(p) == Some("f32"))
}

/// Whether every reader of the value `inst` writes drops the bits `unknown` of it: an and
/// with a constant that has none of them. A join that brings the value elsewhere counts as a
/// reader that keeps them.
fn masked_by_readers(p: &Program, inst: &Inst, unknown: u32) -> bool {
    let [(_, value)] = inst.writes[..] else { return false };
    unknown == 0
        || !p.blocks.iter().any(|b| b.phis.iter().any(|ph| ph.args.contains(&value)))
            && p.blocks.iter().flat_map(|b| b.insts.iter()).all(|reader| {
                reader.reads.iter().all(|&(r, v)| {
                    v != value
                        || match &reader.fields {
                            // (the old value of the register it writes is no operand)
                            _ if reader.writes.iter().any(|w| w.0 == r)
                                && !crate::ir::operand_reads(p, reader).contains(&r) => true,
                            Fields::Valu(valu) if reader.name() == "v_and_b32" && valu.sdwa.is_none() => {
                                valu.src.iter().filter_map(constant).any(|k| k & unknown == 0)
                            }
                            _ => false,
                        }
                })
            })
}

/// The uses of the node pointers' values (committed and candidate) and of the bases loaded
/// through them ([`memory_check`]). What derives from them is followed by [`Kept::derive`],
/// each value with the lanes in which it does; a use counts only if
/// some lane can run it with that condition holding.
#[allow(clippy::too_many_arguments)]
fn pointer_uses(
    p: &Program,
    kept: &Kept,
    lanes: &mut Lanes,
    at: &HashMap<usize, (usize, Listed, usize, usize)>,
    committed: &[HashSet<Value>],
    candidate: &[HashSet<Value>],
    bases: &HashSet<Value>,
    gates: &HashSet<usize>,
) -> Result<(), String> {
    // Values made from a pointer; those that are not the pointer itself (a copy, or a join
    // with values not made from one); compare results that only choose. Each with its lanes.
    let mut made: HashMap<Value, Bool> =
        committed.iter().chain(candidate).flatten().chain(bases).map(|&v| (v, Bool::TRUE)).collect();
    let mut inexact: HashMap<Value, Bool> = bases.iter().map(|&v| (v, Bool::TRUE)).collect();
    let mut chooser: HashMap<Value, Bool> = HashMap::new();
    let compare = |inst: &Inst| inst.name().starts_with("v_cmp") || inst.name().starts_with("s_cmp") || inst.name().starts_with("s_bitcmp");
    let select_condition = |inst: &Inst, r: Reg| {
        matches!(inst.name(), "v_cndmask_b32" | "s_cselect_b32") && data_sources(inst).is_some_and(|d| !d.contains(&r))
    };
    let union = |lanes: &mut Lanes, all: &[(Reg, Bool)]| all.iter().fold(Bool::FALSE, |u, &(_, c)| lanes.or(u, c));
    let mut changed = true;
    while changed && !lanes.b.overflowed() {
        changed = false;
        for &b in &kept.order {
            let block = &p.blocks[b];
            if kept.phis(b) {
                for ph in &block.phis {
                    let c = lanes.phi(&made, b, ph);
                    changed |= raise(lanes, &mut made, ph.value, c);
                    let c = lanes.phi(&inexact, b, ph);
                    changed |= raise(lanes, &mut inexact, ph.value, c);
                    // (a mask joined from a chooser's lanes chooses in them)
                    let c = lanes.phi(&chooser, b, ph);
                    changed |= raise(lanes, &mut chooser, ph.value, c);
                }
            }
            for (i, inst) in block.insts.iter().enumerate().filter(|(i, _)| kept.inst(b, *i)) {
                let operands = reads_of(p, inst);
                let read = lanes.used(&made, inst, b, &operands);
                let conditions: Vec<(Reg, Bool)> =
                    lanes.used(&chooser, inst, b, &operands).into_iter().filter(|&(r, _)| select_condition(inst, r)).collect();
                let chosen = union(lanes, &conditions);
                let (mut new_made, mut new_inexact) = (Bool::FALSE, Bool::FALSE);
                if gates.contains(&inst.machine.offset) {
                    // (not the program's once substituted: it makes nothing of the pointer)
                } else if !read.is_empty() && compare(inst) && !read.iter().all(|&(r, _)| status_test(inst, r)) {
                    // (a compare's lane bit, where it runs)
                    let c = union(lanes, &read);
                    let c = match lanes.guards[b][i] {
                        Some(g) => lanes.and(g, c),
                        None => c,
                    };
                    for w in &inst.writes {
                        changed |= raise(lanes, &mut chooser, w.1, c);
                    }
                } else if !float_arithmetic(inst)
                    && read.iter().any(|&(r, _)| !status_test(inst, r))
                    && data_sources(inst).is_some_and(|d| read.iter().any(|(r, _)| d.contains(r)))
                    // (a zero test of a pointer as a lane mask, EXEC or none, is no pointer)
                    || chosen != Bool::FALSE && !exec_or_none(inst)
                {
                    // (a copy of the pointer itself is the pointer)
                    let copy = inst.name() == "v_mov_b32"
                        && matches!(inst.fields, Fields::Valu(ref v) if v.sdwa.is_none() && v.dpp.is_none());
                    let all = union(lanes, &read);
                    new_made = lanes.or(all, chosen);
                    let not_itself = if copy {
                        let from = lanes.used(&inexact, inst, b, &operands);
                        union(lanes, &from)
                    } else {
                        all
                    };
                    new_inexact = lanes.or(not_itself, chosen);
                }
                // (a guarded write keeps the old value in the other lanes, made or not)
                for &(r, w) in &inst.writes {
                    let c = lanes.written(&made, inst, b, i, r, new_made);
                    changed |= raise(lanes, &mut made, w, c);
                    let c = lanes.written(&inexact, inst, b, i, r, new_inexact);
                    changed |= raise(lanes, &mut inexact, w, c);
                }
            }
        }
        for (v, c) in kept.through(lanes, &made) {
            changed |= raise(lanes, &mut made, v, c);
        }
        for (v, c) in kept.through(lanes, &inexact) {
            changed |= raise(lanes, &mut inexact, v, c);
        }
        for (v, c) in kept.through(lanes, &chooser) {
            changed |= raise(lanes, &mut chooser, v, c);
        }
    }
    if lanes.b.overflowed() {
        return Err(TOO_LARGE.into());
    }
    let insts: Vec<(usize, usize)> = kept.insts().map(|(b, i, _)| (b, i)).collect();
    for (b, i) in insts {
        let inst = &p.blocks[b].insts[i];
        let operands = reads_of(p, inst);
        let o = inst.machine.offset;
        for (r, c) in lanes.used(&chooser, inst, b, &operands) {
            if !select_condition(inst, r) && lanes.runs(b, i, c) {
                return Err(format!(
                    "a compare of a node pointer's value chooses other than between values: {r:?} at {o:#x} ({})",
                    inst.name()
                ));
            }
        }
        for (r, c) in lanes.used(&made, inst, b, &operands) {
            if !lanes.runs(b, i, c) {
                continue;
            }
            let ok = if float_arithmetic(inst) {
                true
            } else if status_test(inst, r) {
                let c = lanes.used(&inexact, inst, b, &[r]).first().map_or(Bool::FALSE, |u| u.1);
                !lanes.runs(b, i, c)
            } else {
                compare(inst)
                    // (the carry of an address's low dword into its high one)
                    || r == Reg::Scc && inst.name() == "s_addc_u32"
                    || data_sources(inst).is_some_and(|d| d.contains(&r))
                    || at.get(&o).is_some_and(|&(_, what, _, _)| what != Listed::Root)
            };
            if !ok {
                return Err(format!(
                    "a node pointer's value is used other than by the status test or as a listed load's address: {r:?} at {o:#x} ({})",
                    inst.name()
                ));
            }
        }
    }
    Ok(())
}

/// Whether `inst` is `s_cselect_b32 m, exec_lo, 0`: a scalar test made a lane mask.
fn exec_or_none(inst: &Inst) -> bool {
    matches!(&inst.fields, Fields::Sop { src, .. }
        if inst.name() == "s_cselect_b32" && src.as_slice() == [Operand::Scalar { code: EXEC, dwords: 1 }, Operand::Const(128)])
}

/// Whether `inst` is a plain addition and `unknown` the top bits of a dword: carries only
/// move up, so the sum is exact below them and unknown from them on, as the operand was.
fn carries_up(inst: &Inst, unknown: u32) -> bool {
    inst.name() == "v_add_nc_u32"
        && unknown == u32::MAX << unknown.trailing_zeros()
        && matches!(&inst.fields, Fields::Valu(v) if v.abs == 0 && v.neg == 0 && !v.clamp && v.sdwa.is_none() && v.dpp.is_none())
}

/// [`memory_check`]'s last item: no use of a field load keeps bits the query does not give.
///
/// The loaded value is followed as it is, with the lanes in which each value holds it (the
/// load's own value where the load runs): into phis and, in the lanes outside its guard,
/// through a vector write under a guard (the old value kept), and through the walks
/// ([`Kept::through`]); not through any instruction that computes from it, each of which is
/// a use. A use counts where some lane can run it with the value there.
fn unknown_bits(
    p: &Program,
    kept: &Kept,
    lanes: &mut Lanes,
    at: &HashMap<usize, (usize, Listed, usize, usize)>,
) -> Result<(), String> {
    let mut loads: Vec<(usize, Listed, usize, usize)> = at.iter().map(|(&o, &(_, what, b, i))| (o, what, b, i)).collect();
    loads.sort_unstable_by_key(|l| l.0);
    let insts: Vec<(usize, usize)> = kept.insts().map(|(b, i, _)| (b, i)).collect();
    for (o, what, b, i) in loads {
        let Some(field) = what.field() else { continue };
        let unknown = field.unknown();
        if unknown == 0 {
            continue;
        }
        // (the load's own value holds the field where it runs; elsewhere its old value)
        let mut holds: HashMap<Value, Bool> = HashMap::new();
        let mut changed = true;
        while changed && !lanes.b.overflowed() {
            changed = false;
            for &blk in &kept.order {
                let block = &p.blocks[blk];
                if kept.phis(blk) {
                    for ph in &block.phis {
                        let c = lanes.phi(&holds, blk, ph);
                        changed |= raise(lanes, &mut holds, ph.value, c);
                    }
                }
                for (k, inst) in block.insts.iter().enumerate().filter(|(k, _)| kept.inst(blk, *k)) {
                    let new = if (blk, k) == (b, i) {
                        Bool::TRUE
                    } else if carries_up(inst, unknown) {
                        let operands = reads_of(p, inst);
                        lanes.used(&holds, inst, blk, &operands).iter().fold(Bool::FALSE, |u, &(_, c)| lanes.or(u, c))
                    } else {
                        Bool::FALSE
                    };
                    for &(r, w) in &inst.writes {
                        let c = lanes.written(&holds, inst, blk, k, r, new);
                        changed |= raise(lanes, &mut holds, w, c);
                    }
                }
            }
            for (v, c) in kept.through(lanes, &holds) {
                changed |= raise(lanes, &mut holds, v, c);
            }
        }
        if lanes.b.overflowed() {
            return Err(TOO_LARGE.into());
        }
        for &(blk, k) in &insts {
            let inst = &p.blocks[blk].insts[k];
            let operands = reads_of(p, inst);
            let mut read = Vec::new();
            for (r, c) in lanes.used(&holds, inst, blk, &operands) {
                if lanes.runs(blk, k, c) {
                    read.push(r);
                }
            }
            // (the sum holds the field on, with the same bits unknown: followed above)
            if carries_up(inst, unknown) {
                continue;
            }
            for r in read {
                let Fields::Valu(valu) = &inst.fields else {
                    return Err(format!("the field load at {o:#x} ({field:?}) is read at {:#x} other than by an ALU instruction", inst.machine.offset));
                };
                let this = |op: &Operand| regs_of(op).first() == Some(&r);
                let plain = valu.abs == 0 && valu.neg == 0 && valu.opsel == 0 && valu.sdwa.is_none() && valu.dpp.is_none();
                let k = |n: usize| valu.src.get(n).and_then(constant);
                let drops = plain
                    && match (inst.name(), &valu.src[..]) {
                        ("v_and_b32", [a, c]) if this(a) => constant(c).is_some_and(|c| c & unknown == 0),
                        ("v_and_b32", [c, a]) if this(a) => constant(c).is_some_and(|c| c & unknown == 0),
                        // (a shift may bring unknown bits down where every reader of it masks them off)
                        ("v_lshrrev_b32", [_, a]) if this(a) => {
                            k(0).is_some_and(|s| s < 32 && masked_by_readers(p, inst, unknown >> s))
                        }
                        ("v_bfe_u32", [a, _, _]) if this(a) => match (k(1), k(2)) {
                            (Some(off), Some(width)) if off < 32 && width < 32 => (unknown >> off) & ((1u32 << width) - 1) == 0,
                            _ => false,
                        },
                        _ => false,
                    };
                if !drops {
                    return Err(format!(
                        "the field load at {o:#x} ({field:?}): its use at {:#x} ({}) may keep bits the query does not give",
                        inst.machine.offset,
                        inst.name()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// `p` with the substitution [`plan`] verified on it, in SSA form anew.
pub(crate) fn apply(plan: &Plan, p: &Program) -> Result<Program, ShaderError> {
    crate::ir::rebuilt(p, |blocks| edit(plan, blocks, p.wave64, p.vgprs))
}

/// [`apply`] on the blocks without phis (registers named, values renamed afterwards).
fn edit(plan: &Plan, blocks: &mut Vec<Block>, wave64: bool, vgprs: u16) -> Result<(), &'static str> {
    let find = |blocks: &[Block], offset: usize| blocks.iter().position(|b| b.offset == offset);
    for planned in &plan.sites {
        let site = planned.site;
        let e = find(blocks, site.entry).ok_or("E")?;
        let x = find(blocks, site.exit).ok_or("X")?;
        for &r in site.roots {
            replace_load(blocks, r, Source::Const(1), wave64, vgprs)?;
        }
        for &(o, field) in site.loads {
            if field.host() {
                hostdata::replace_load(blocks, o, field, planned.fields, planned.needs, wave64, vgprs)?;
            } else {
                let from = field.slot().map_or(Source::Const(0), |k| Source::Reg(planned.fields + k));
                replace_load(blocks, o, from, wave64, vgprs)?;
            }
        }
        for &o in &planned.gates {
            hostdata::replace_gate(blocks, o, planned.fields, wave64, vgprs)?;
        }
        if let Some(range) = &planned.body {
            body_loop(planned, range, blocks, wave64, vgprs)?;
        } else {
            let q = planned.synthetic(Kind::Query);
            blocks[e].insts = vec![q.inst(site.entry, wave64)];
            blocks[e].exit = Exit::Jump(x);
        }
    }
    init(plan, blocks, wave64);
    drop_unreachable(blocks);
    Ok(())
}

/// The spare registers 0 at the program's start, where the sites use any.
fn init(plan: &Plan, blocks: &mut [Block], wave64: bool) {
    let Some(first) = plan.sites.first().filter(|_| plan.spares != 0) else { return };
    let i = Synthetic { fields: plan.spares, ..first.synthetic(Kind::Init) };
    let start = blocks[0].offset;
    blocks[0].insts.insert(0, i.inst(start, wave64));
}

/// What a listed load becomes.
#[derive(Clone, Copy)]
enum Source {
    Const(u8),
    Reg(u8),
}

/// The listed load at `offset` (in every block holding it) replaced by a copy of `from`
/// into its destination: `v_mov_b32` or `s_mov_b32`.
fn replace_load(blocks: &mut [Block], offset: usize, from: Source, wave64: bool, vgprs: u16) -> Result<(), &'static str> {
    let mut found = false;
    for block in blocks.iter_mut() {
        for inst in block.insts.iter_mut().filter(|i| i.machine.offset == offset) {
            found = true;
            let src = match from {
                // (inline constants 0 to 64 are codes 128 to 192)
                Source::Const(k) if k <= 64 => 128 + u32::from(k),
                Source::Reg(v) => 256 + u32::from(v),
                Source::Const(_) => return Err("listed load replacement"),
            };
            let machine = match (inst.writes.first().map(|w| w.0), from) {
                // v_mov_b32 v<dst>, src
                (Some(Reg::V(dst)), _) => Instruction::new(offset, Encoding::Vop1, 1, &[0x7E00_0000 | u32::from(dst) << 17 | 1 << 9 | src]),
                // s_mov_b32 s<dst>, constant
                (Some(Reg::S(dst)), Source::Const(_)) if dst < 106 => Instruction::new(offset, Encoding::Sop1, 3, &[0xBE80_0000 | u32::from(dst) << 16 | 3 << 8 | src]),
                _ => return Err("listed load destination"),
            };
            *inst = crate::ir::inst_of(machine, wave64, vgprs)
                .map_err(|_| "listed load replacement")?
                .ok_or("listed load replacement")?;
        }
    }
    if found { Ok(()) } else { Err("listed load") }
}

/// An instruction we encode, checked to decode as `name`.
fn encoded(words: &[u32], encoding: Encoding, opcode: u16, name: &str, offset: usize, wave64: bool, vgprs: u16) -> Result<Inst, &'static str> {
    let machine = Instruction::new(offset, encoding, opcode, words);
    let inst = crate::ir::inst_of(machine, wave64, vgprs).map_err(|_| "an instruction the substitution encodes")?.ok_or("an instruction the substitution encodes")?;
    if inst.name() != name {
        return Err("an instruction the substitution encodes decodes otherwise");
    }
    Ok(inst)
}

/// The substitution of a site with a candidate body: E traces the ray and goes to
/// the loop head P; P steps the query and, where it has a candidate, goes to P' (the
/// candidate's registers) and the body from C; the body goes from J to the commit and back
/// to P; where the query is done, P goes to X' (the committed hit's registers) and X. The
/// listed field loads become copies of the field registers.
fn body_loop(planned: &Planned, range: &Range, blocks: &mut Vec<Block>, wave64: bool, vgprs: u16) -> Result<(), &'static str> {
    let site = planned.site;
    let body = site.body.as_ref().ok_or("body")?;
    let (e, x) = (planned.e, planned.x);
    let s = planned.synthetic(Kind::Candidate);
    for &(o, field) in body.loads {
        let from = field.slot().map_or(Source::Const(0), |k| Source::Reg(s.spare + CANDIDATE_FIELDS + k));
        replace_load(blocks, o, from, wave64, vgprs)?;
    }
    let n = blocks.len();
    let (head, cand, commit, out) = (n, n + 1, n + 2, n + 3);
    let block = |offset: usize, insts: Vec<Inst>, exit: Exit| Block { offset, preds: Vec::new(), phis: Vec::new(), insts, exit };
    // The body from C to J.
    let (c, j) = (range.c, range.j);
    let into = if c.1 == 0 {
        c.0
    } else {
        let end = if c.0 == j.0 { j.1 } else { blocks[c.0].insts.len() };
        let tail = blocks[c.0].insts[c.1..end].to_vec();
        let exit = if c.0 == j.0 { Exit::Jump(commit) } else { blocks[c.0].exit };
        blocks.push(block(body.c, tail, exit));
        n + 4
    };
    if c.1 == 0 || c.0 != j.0 {
        blocks[j.0].insts.truncate(j.1);
        blocks[j.0].exit = Exit::Jump(commit);
    }
    // E, P, P', the commit and X'; where the walk never writes VCC, K keeps it from E to X'
    // (s_mov_b32 / s_mov_b64 s<K>, vcc at E, and back at X').
    let (op, name) = if wave64 { (4, "s_mov_b64") } else { (3, "s_mov_b32") };
    let vcc = u32::from(crate::ir::VCC);
    let mov = |dst: u32, src: u32, offset: usize| {
        encoded(&[0xBE80_0000 | dst << 16 | op << 8 | src], Encoding::Sop1, op as u16, name, offset, wave64, vgprs)
    };
    let (save, restore) = match planned.vcc {
        Some(k) => (vec![mov(u32::from(k), vcc, site.entry)?], vec![mov(vcc, u32::from(k), site.exit)?]),
        None => (Vec::new(), Vec::new()),
    };
    blocks[e].insts = vec![planned.synthetic(Kind::Trace).inst(site.entry, wave64)];
    blocks[e].insts.extend(save);
    blocks[e].exit = Exit::Jump(head);
    let flag = u32::from(planned.synthetic(Kind::Proceed).spare + PROCEED);
    // v_cmp_ne_u32_e32 vcc, 0, v<flag>; s_cbranch_vccz (to X')
    let test = encoded(&[0x7C00_0000 | 0xC5 << 17 | flag << 9 | 128], Encoding::Vopc, 0xC5, "v_cmp_ne_u32", site.entry, wave64, vgprs)?;
    let branch = encoded(&[0xBF80_0000 | 6 << 16], Encoding::Sopp, 6, "s_cbranch_vccz", site.entry, wave64, vgprs)?;
    let proceed = planned.synthetic(Kind::Proceed).inst(site.entry, wave64);
    let mut added = vec![
        block(site.entry, vec![proceed, test, branch], Exit::Branch { taken: out, not_taken: cand }),
        block(body.c, vec![s.inst(body.c, wave64)], Exit::Jump(into)),
        block(body.j, vec![planned.synthetic(Kind::Commit).inst(body.j, wave64)], Exit::Jump(head)),
        block(site.exit, [vec![planned.synthetic(Kind::Committed).inst(site.exit, wave64)], restore].concat(), Exit::Jump(x)),
    ];
    // (C's tail, if C was inside its block, after them)
    let tail: Vec<Block> = blocks.drain(n..).collect();
    blocks.append(&mut added);
    blocks.extend(tail);
    Ok(())
}

/// Removes the blocks no longer reached from the entry, keeping the others in order.
fn drop_unreachable(blocks: &mut Vec<Block>) {
    let mut seen = vec![false; blocks.len()];
    let mut work = vec![0];
    seen[0] = true;
    while let Some(b) = work.pop() {
        for s in blocks[b].exit.successors() {
            if !seen[s] {
                seen[s] = true;
                work.push(s);
            }
        }
    }
    let mut new = vec![usize::MAX; blocks.len()];
    let mut n = 0;
    for (b, &s) in seen.iter().enumerate() {
        if s {
            new[b] = n;
            n += 1;
        }
    }
    let old = std::mem::take(blocks);
    for (b, mut block) in old.into_iter().enumerate() {
        if !seen[b] {
            continue;
        }
        block.exit = match block.exit {
            Exit::Jump(t) => Exit::Jump(new[t]),
            Exit::Branch { taken, not_taken } => Exit::Branch { taken: new[taken], not_taken: new[not_taken] },
            other => other,
        };
        blocks.push(block);
    }
}

/// `p`, the program in `container`, with its walks substituted when it is listed, or when
/// the recogniser reads them ([`auto`]), and every check passes; the outcome is logged by
/// program.
pub(crate) fn substituted(container: &[u8], native: &crate::NativeProgram, p: &Program) -> Option<Program> {
    let hash = hash(container);
    // (asked of every program, table or none: a table or a switch that comes later changes the listed ones)
    crate::asked::rt_sites(hash);
    let walks = p.blocks.iter().any(|b| b.insts.iter().any(|i| i.name().starts_with("image_bvh")));
    if walks {
        // (and of every program with a walk, how one that is not listed is read)
        crate::asked::walks();
    }
    let auto = crate::asked::covered(recognising);
    let listed = table().iter().find(|e| e.hash == hash && auto != Auto::Only);
    let (first, sites) = match listed {
        // (a listed program the recogniser does not read is not substituted: its walks'
        // caps would be unknown)
        Some(entry) => match entry.complete(|| recognised(hash, native, p).map(|(_, read)| read)) {
            Ok(sites) => (first_ordinal(hash), sites),
            Err(why) => {
                note(hash, &format!("translated with its walks: {why}"));
                return None;
            }
        },
        None if walks && auto != Auto::Off => match recognised(hash, native, p) {
            Ok(found) => found,
            Err(why) => {
                note(hash, &format!("translated with its walks: {why}"));
                return None;
            }
        },
        None => return None,
    };
    let plan = match checked(sites, first, native, p) {
        Ok(plan) => plan,
        Err(why) => {
            note(hash, &format!("translated with its walks: {why}"));
            return None;
        }
    };
    if first >= RECOGNISED_AT {
        let mut known = registry();
        if !known.iter().any(|r| r.first == first) {
            known.push(Recognised { hash, first, sites });
        }
    }
    match apply(&plan, p) {
        Ok(q) if !loops_kept(native, p, &q) => {
            note(hash, "translated with its walks: a per-lane resource loop proven on the program is not proven with the queries");
            None
        }
        Ok(q) => {
            let kept = sites.iter().flat_map(|s| s.outputs).filter(|o| o.1 == Meaning::Keep).count();
            let kept = if kept == 0 { String::new() } else { format!("; {kept} scratch registers of the walks keep their value from before") };
            note(hash, &format!("{} sites as host ray queries, {}{kept}", plan.len(), plan.mode()));
            Some(q)
        }
        Err(e) => {
            note(hash, &format!("translated with its walks: the substitution: {e}"));
            None
        }
    }
}

/// The sites the recogniser reads in `p`, a program with a walk, with the ordinal of the first, or why it does not.
/// Read once a program; a program translated again still records what the reading asked.
type Found = Result<(u32, &'static [Site]), String>;

fn recognised(hash: u64, native: &crate::NativeProgram, p: &Program) -> Found {
    static FOUND: Mutex<Option<HashMap<u64, std::sync::Arc<crate::asked::Memo<Found>>>>> = Mutex::new(None);
    static NEXT: AtomicU32 = AtomicU32::new(RECOGNISED_AT);
    let found = FOUND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default()
        .entry(hash)
        .or_insert_with(|| std::sync::Arc::new(crate::asked::Memo::new()))
        .clone();
    found
        .get(|| {
            recognise::recognise(native, p).map(|sites| {
                let sites: &'static [Site] = sites.leak();
                (NEXT.fetch_add(sites.len() as u32, Ordering::Relaxed), sites)
            })
        })
        .clone()
}

/// Whether every per-lane resource loop whose compare resource tracking proves on `p`, as
/// [`plan`] took it, is proven on `q`, `p` with its sites substituted,
/// which is the program the lowering emits. Copies of a block share their instructions'
/// offsets and need not be proven alike, so every instruction of `q` at the offset of a
/// compare proven on `p` must be proven on `q`. Both proofs run with free memo, as `q`'s
/// lowering does: under wave-wide branches a block's reach holds many conditions, and the
/// plain search gives up on loops it can prove.
fn loops_kept(native: &crate::NativeProgram, p: &Program, q: &Program) -> bool {
    let proven = |p: &Program| -> Option<BTreeSet<(usize, usize)>> {
        let st = crate::structure::structure(p).ok()?;
        let res = crate::structure::with_free_memo(|| crate::resource::track(p, &native.layout, native.stage, Some(&st))).ok()?;
        Some(res.waterfall.compares.iter().copied().collect())
    };
    let Some(before) = proven(p) else { return true };
    let offsets: BTreeSet<usize> = before.iter().map(|&(b, i)| p.blocks[b].insts[i].machine.offset).collect();
    let Some(after) = proven(q) else { return offsets.is_empty() };
    q.blocks.iter().enumerate().all(|(b, block)| {
        block
            .insts
            .iter()
            .enumerate()
            .all(|(i, inst)| !offsets.contains(&inst.machine.offset) || after.contains(&(b, i)))
    })
}

/// One line about program `hash` in the log.
pub(crate) fn note(hash: u64, what: &str) {
    eprintln!("RT-HOST {hash:016x}: {what}");
}

