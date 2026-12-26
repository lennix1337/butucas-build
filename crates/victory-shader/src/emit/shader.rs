//! A DXIL vertex, pixel, compute or mesh shader under construction: the module,
//! the `dx.op` declarations it calls, its signatures and bound resources,
//! and the metadata and container that wrap it up (SM 6.6, validator 1.6).

use super::bitcode::{Attr, Bin, Md, Module, Ty, V};
pub(crate) mod mesh_compute;
use super::container::{self, Binding, Psv, SigElement};

/// Where the shader reads its user data: `b0` in this space.
pub const USER_DATA_SPACE: u32 = 0;
/// Where immediate samplers are bound: `s<n>` in this space.
pub const SAMPLER_SPACE: u32 = 0;
/// Where root CBVs and SRVs are bound: `b<root parameter index>` and
/// `t<root parameter index>` in this space.
pub const ROOT_CBV_SPACE: u32 = 1;
/// Register space of table constant buffers promoted to direct 2-dword root
/// SRVs (`VICTORY_ROOT_CBV=1`): `t0..` in this space map 1-to-1 to
/// `HostShader::table_cbvs`.
pub const TABLE_CBV_SPACE: u32 = 2;

/// The root SRV `t<SLOT_STRIDES>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads buffers through descriptors it picks from the view heap at an
/// index it computes (SM 6.6 dynamic resources): a raw buffer of
/// [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the bytes per
/// element of the buffer view at heap slot `i` (0: none or not a buffer).
/// The console's descriptor holds that stride and its hardware multiplies
/// the element index by it; the program's code does not say it, and the
/// used-resource list only names what tables hold. A shader that has this
/// root SRV also tells the host that the buffer views of the whole heap
/// must be ready when it runs, not only those its tables name.
pub const SLOT_STRIDES: u8 = 255;
/// The same table of strides and format kinds as [`SLOT_STRIDES`], bound for
/// shaders that only inspect views from descriptor tables (`RootType::Table`).
/// Kept distinct from [`SLOT_STRIDES`] so the host binds the table without
/// running the full bindless heap buffer sweep.
pub const SLOT_TABLE_STRIDES: u8 = 252;
/// The bits of a [`SLOT_STRIDES`] dword that hold the stride.
pub const VIEW_STRIDE_BITS: u32 = (1 << 30) - 1;
/// In a [`SLOT_STRIDES`] dword: a typed buffer view of an integer format
/// (`UINT` or `SINT`), whose 16-bit typed accesses (`_d16`) pass bits.
/// (After VIctory 4243a96a.)
pub const VIEW_INTEGER: u32 = 1 << 31;
/// With [`VIEW_INTEGER`]: a signed (`SINT`) format.
pub const VIEW_SIGNED: u32 = 1 << 30;
/// The whole [`SLOT_STRIDES`] dword of a slot that shows neither a buffer view
/// nor a constant buffer view (a texture, a null view, nothing yet). A constant
/// buffer view's dword is 0. A program that picks a slot by a computed index
/// and finds no stride there loads constants from it only where the dword is 0:
/// reading any other descriptor as a constant buffer is undefined on the host
/// (a lost device). The bit is the signed one, which says nothing without
/// [`VIEW_INTEGER`] and is no part of the stride ([`VIEW_STRIDE_BITS`]).
pub const VIEW_NOT_CONSTANT: u32 = VIEW_SIGNED;
/// Dwords of the [`SLOT_STRIDES`] buffer: heap indices are clamped to it.
pub const SLOT_STRIDES_COUNT: u32 = 1 << 21;
/// Where the [`SLOT_STRIDES`] buffer's second table begins (bytes): two
/// dwords per view heap slot, the title address of the buffer view (or
/// ray-tracing structure) there, low 32 bits first; 0 for anything else.
/// Read by a program that takes the address out of a descriptor it picks
/// at a computed index and walks the memory behind it. The host enters
/// addresses only while the title's structure builder is asked for
/// (`VICTORY_BVH_BUILDER=1`): nothing else reads them.
pub const VIEW_ADDRESSES: u32 = SLOT_STRIDES_COUNT * 4;
/// Bytes of the whole [`SLOT_STRIDES`] buffer.
pub const SLOT_STRIDES_BYTES: u32 = VIEW_ADDRESSES + SLOT_STRIDES_COUNT * 8;

/// Title memory by address (`resource::MEMORY`): console code reads and
/// writes through raw 40-bit addresses it takes from root constants,
/// descriptors and other memory (the ray-tracing structure builder and the
/// programs that walk its structures). The host keeps copies of the title
/// memory shaders use; a shader with such an access finds the copy by the
/// address:
///
/// - the root SRV `t<SLOT_MEMORY>` in [`ROOT_CBV_SPACE`] is a directory of
///   [`MEMORY_PAGES`] entries of two dwords, one per 64 KiB of title
///   address space: the number of the host copy holding that page (0: none
///   yet; with [`MEMORY_READ_ONLY`]: stores there are dropped) and the page's
///   byte offset in that copy;
/// - copy `n` is the raw buffer view at view-heap slot `base + n`, `base`
///   the user-data dword of kind [`USER_MEMORY_BASE`]; slot `base` itself
///   reads zeros and drops writes;
/// - the root UAV `u<SLOT_FAULTS>` takes the page numbers of accesses that
///   found no copy ([`MEMORY_FAULTS`] dwords, dword 0 a sink), which the
///   host reads afterwards to make those copies for the frames to come.
pub const SLOT_MEMORY: u8 = 254;
/// See [`SLOT_MEMORY`].
pub const SLOT_FAULTS: u8 = 253;
/// Root UAV `u<SLOT_RT_MARKS>` in [`ROOT_CBV_SPACE`] bound to the store-marks
/// buffer (`marks::address()`) for host-RT replacement shaders (`out/rt`)
/// compiled with per-slot store marks (`VICTORY_RT_HOST=1` + `VICTORY_STORE_MARKS=1`).
pub const SLOT_RT_MARKS: u8 = 251;
/// Root SRV `t<SLOT_ARENA>` in [`ROOT_CBV_SPACE`] bound to the unified
/// reserved arena (`copy == 1`) when `VICTORY_BVH_ONE_ARENA=1` and
/// `VICTORY_BVH_FAST_MEM=1` are active: lets read-only ray-tracing shaders
/// skip descriptor-heap indexing and `nonUniform` waterfalls when every
/// active lane hits `copy == 1`.
pub const SLOT_ARENA: u8 = 251;
/// Entries of the [`SLOT_MEMORY`] directory: title addresses below 128 GiB.
pub const MEMORY_PAGES: u32 = 1 << 21;
/// In a directory entry's first dword: shaders do not store there by address
/// (a title buffer the structure builder has not been given to write, or with
/// `copy == 0` under `VICTORY_BVH_FAST_MEM=1`, a known-invalid/refused page
/// that should read zeros without recording a fault).
pub const MEMORY_READ_ONLY: u32 = 1 << 31;
/// Bit 31 of [`USER_MEMORY_BASE`]: set by the host when [`SLOT_ARENA`] is
/// bound to `copy == 1` (`VICTORY_BVH_ONE_ARENA=1`).
pub const MEMORY_BASE_ARENA: u32 = 1 << 31;
/// Dwords of the [`SLOT_FAULTS`] buffer.
pub const MEMORY_FAULTS: u32 = 4096;
/// `RootType::Other` code of a user-data dword the host computes: the view
/// heap slot of the memory copies' views ([`SLOT_MEMORY`]).
pub const USER_MEMORY_BASE: u32 = 0x100;
/// `RootType::Other` code of a user-data dword the host computes: the low
/// 32 bits of the title address of the buffer view at dword `dword` of the
/// descriptor table of root parameter `slot`; [`USER_VIEW_ADDRESS`] + 1:
/// its bits from 32 up. (Console code reads the address out of a buffer
/// descriptor and uses it as a pointer.)
pub const USER_VIEW_ADDRESS: u32 = 0x101;
/// `RootType::Other` code of a user-data dword the host computes: the
/// bytes (0 to 15) by which the raw view the host binds for the root view
/// of root parameter `slot` begins before the title's address. A raw view
/// begins on 16 bytes of its host buffer; the console's root views begin
/// anywhere (the structure builder's counters sit at addresses ending in
/// 4 and c). The shader adds the dword to every byte offset through that
/// view. Asked for every root UAV.
///
/// With `VICTORY_GEOMETRY_VIEW=1` also for the title's root SRVs
/// (`lower::descriptors` `title_root_srv`): the host binds one view of the
/// whole copy, from its buffer's first byte to the copy's end, and the dword
/// is where the title's address lies in it (at most [`GEOMETRY_VIEW_END`];
/// 0 where it binds a view at the address).
pub const USER_VIEW_BIAS: u32 = 0x103;
/// The most bytes a view of a whole copy covers, and so the largest word its
/// loads add ([`USER_VIEW_BIAS`]): 2^27 dwords, what D3D12 gives a buffer
/// view. A copy that ends further than this keeps a view at the address.
pub const GEOMETRY_VIEW_END: u32 = 1 << 29;
/// What a load's own offset through such a view is held to before the word is
/// added, so that the sum does not wrap: an offset near 2^32 reads zeros past
/// a view at the address, and must not come back to the bytes under it. Past
/// every view's end, on 16 bytes, and with [`GEOMETRY_VIEW_END`] and a load's
/// 16 bytes still below 2^32.
const GEOMETRY_OFFSET_MOST: u32 = 0xC000_0000;
/// `RootType::Other` code of a user-data dword the host computes: the low
/// 32 bits of the title address in the root view of root parameter `slot`;
/// [`USER_ROOT_ADDRESS`] + 1: its bits from 32 up. Programs with a spilled
/// user-data table (the ray-tracing structure builder's) reach what their
/// root views name as title memory by address ([`SLOT_MEMORY`]): a root view
/// has no size, and the host's copy of what it names may end in the middle of
/// it (a structure of megabytes crosses the 4 MiB windows).
pub const USER_ROOT_ADDRESS: u32 = 0x104;
/// `RootType::Other` code of a user-data dword the host sets at a dispatch
/// counted in threads (the console's `DispatchX`): how many of the threads
/// numbered along X run (0: all of every group). The metadata's `dword` is
/// the group's width. Asked for by the structure builder's programs
/// ([`crate::spill::is_spilled`]).
pub const USER_DISPATCH_THREADS_X: u32 = 0x106;
/// `RootType::Other` code of a user-data dword the host computes for a program
/// translated with `VICTORY_STORE_MARKS=1` (`lower/marks.rs`), for the buffer
/// view at dword `dword` of the table of root parameter `slot` (a root view:
/// dword 0): the number, in the host's one numbering of the 64 KiB pieces of
/// copies, of the piece that holds the view's byte 0.
/// [`USER_MARK_ORIGIN`] + 1: the byte of that piece the view's byte 0 is at.
/// A store at byte `o` of the view marks piece `origin + ((skew + o) >> 16)`.
pub const USER_MARK_ORIGIN: u32 = 0x107;
/// `RootType::Other` code of a user-data dword the host computes: the slot of
/// the view heap that holds the raw view of the marks' buffer. A program that
/// has it marks every store it makes to a buffer view (and no program that
/// lacks it does).
pub const USER_MARK_SLOT: u32 = 0x109;
/// `RootType::Other` code of a user-data dword the host computes, only for a program translated
/// with `VICTORY_STORE_MARKS_TYPED=1` that stores through a typed buffer view: the bytes of one
/// element of the view at dword `dword` of the table of root parameter `slot` (the size of its
/// format). A typed store at element `i` is at byte `i * element` of the view, which the
/// program's marks need ([`USER_MARK_ORIGIN`]).
pub const USER_MARK_ELEMENT: u32 = 0x10a;
/// Host-supplied zero added to graphics user-data rows on NVIDIA to avoid
/// stale constant-row reads in mesh pipelines. Distinct from store marks.
pub const USER_ZERO: u32 = 0x10b;

/// `ShaderFlags` bits (metadata) and their `SFI0` feature bits.
pub(crate) mod flags {
    /// ForceEarlyDepthStencil: HLSL's `[earlydepthstencil]` (no `SFI0` bit).
    pub const EARLY_DEPTH_STENCIL: u64 = 1 << 3;
    pub const RAW_BUFFERS: u64 = 1 << 4;
    pub const DOUBLES: u64 = 1 << 2;
    pub const STENCIL_REF: u64 = 1 << 11;
    pub const TYPED_UAV_LOADS: u64 = 1 << 13;
    /// Unordered views in a vertex, geometry or mesh program.
    pub const UAVS_EVERY_STAGE: u64 = 1 << 16;
    pub const ROVS: u64 = 1 << 18;
    pub const WAVE_OPS: u64 = 1 << 19;
    pub const BARYCENTRICS: u64 = 1 << 22;
    pub const INT64: u64 = 1 << 20;
    pub const ATOMIC_TYPED64: u64 = 1 << 27;
    pub const ATOMIC_HEAP64: u64 = 1 << 32;
    pub const RESOURCE_HEAP: u64 = 1 << 30;
    pub const SAMPLER_HEAP: u64 = 1 << 31;
    /// Inline ray queries (`SFI0` bit 20).
    pub const RAYTRACING_TIER_1_1: u64 = 1 << 25;
}

pub(crate) struct Types {
    pub void: Ty,
    pub i1: Ty,
    pub i32: Ty,
    pub f32: Ty,
    pub handle: Ty,
    pub props: Ty,
    pub bind: Ty,
    pub cbuf_ret: Ty,
    pub res_ret: Ty,
}

/// What a mesh shader declares beyond its thread-group size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mesh {
    pub max_vertices: u32,
    pub max_primitives: u32,
    /// 1 lines, 2 triangles.
    pub topology: u8,
}

/// What a geometry shader declares: triangles in, triangle strips out on
/// stream 0, one instance.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Geometry {
    pub max_vertices: u32,
}

/// The null slot every host view heap keeps at its end (0: no limit). Shaders translated while
/// it is set read that slot for any view index at or past it. A read past a heap's end is
/// undefined: a host that caps its heap (NVIDIA at 1 000 000 views; a retail game's heap is
/// larger) hung its GPU (GPU-based validation: "descriptor heap index out of bounds"), and AMD
/// RDNA3 took a page fault and removed the device.
static VIEW_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// See [`VIEW_LIMIT`]: `null_slot` is the last slot of the host's view heap, kept null.
pub fn set_view_heap_limit(null_slot: u32) {
    VIEW_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

/// See [`VIEW_LIMIT`]: the null slot shaders translated now clamp view indices to (0: none).
pub fn view_heap_limit() -> u32 {
    VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Where the host's raw twins of its buffer views start in its view heaps (0: there are none).
///
/// A buffer a shader picks from the heap by an index it computes is read as raw bytes whatever
/// view the title has there, and the index comes from data: a record of a mesh long gone, a list
/// entry nothing wrote. On AMD a raw load through a view that is not raw (typed, structured, a
/// constant buffer's) has no end: it reads whatever lies there, up to 4 GiB on, and loses the
/// device where nothing does; and a texture's descriptor read as a buffer's is a wild address.
/// So the host keeps, for slot `i`, a raw view of the same bytes at this place + `i` (a constant
/// buffer view of a constant buffer in a title slot, a null raw view of everything else), and
/// shaders translated while this is set read picked buffers there, and tables' buffers that they
/// read as raw bytes.
/// A power of two above every slot index.
static RAW_VIEWS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
thread_local! {
    /// For a test's thread alone.
    pub(crate) static RAW_VIEWS_HERE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// See [`RAW_VIEWS`].
pub fn set_raw_views(first: u32) {
    debug_assert!(first == 0 || first.is_power_of_two());
    RAW_VIEWS.store(first, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: [`constants_raw`].
    pub(crate) static CONSTANTS_RAW_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// For a test's thread alone: [`root_cbv`].
    pub(crate) static ROOT_CBV_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `VICTORY_MESH_WAVE32`: on unless `0`. A mesh program of 64 to 128 lanes whose lanes never
/// meet runs on a host of waves of 32 as one wave that takes the lanes 32 at a time
/// ([`Shader::try_fold_mesh_wave32`]). Part of the translation: the shader cache keys on it.
pub fn mesh_wave32() -> bool {
    #[cfg(test)]
    if let Some(on) = MESH_WAVE32_HERE.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::var("VICTORY_MESH_WAVE32").map_or(true, |v| v.trim() != "0"))
}

#[cfg(test)]
thread_local! {
    /// [`mesh_wave32`] for the tests of one thread.
    pub(crate) static MESH_WAVE32_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// How many mesh shaders [`Shader::try_fold_mesh_wave32`] folded on this thread.
    pub(crate) static MESH_FOLDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Step D of `docs/design-list-translation.md` (`VICTORY_ROOT_CBV=1`; off by
/// default): static constant buffers read through descriptor tables are
/// promoted to direct 2-dword root SRVs (`t0..` in [`TABLE_CBV_SPACE`]), so
/// the host binds their 4-byte-aligned GPU addresses directly and skips
/// dynamic table allocation and descriptor copying for tables whose CBVs are
/// all promoted. Part of the translation: the shader cache keys on it.
pub fn root_cbv() -> bool {
    #[cfg(test)]
    if let Some(on) = ROOT_CBV_HERE.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::var("VICTORY_ROOT_CBV").is_ok_and(|v| v.trim() == "1"))
}

/// Renderer port 5 (`VICTORY_PORT_CBV=1`; off by default): constant buffers are read as raw
/// bytes, a table's through the raw twin of its slot ([`raw_views`]), a root one as a root SRV,
/// so the host can give the card the title's bytes where they are (16-byte aligned, which a
/// constant buffer view cannot take) instead of a copy made at every submission. The host's
/// views must follow: the twin of every constant buffer's slot a raw view of its bytes. Part of
/// the translation: the shader cache keys on the switch.
pub fn constants_raw() -> bool {
    #[cfg(test)]
    if let Some(on) = CONSTANTS_RAW_HERE.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::var("VICTORY_PORT_CBV").is_ok_and(|v| v.trim() == "1"))
}

/// See [`RAW_VIEWS`]: where shaders translated now read the buffers they pick (0: in place).
pub fn raw_views() -> u32 {
    #[cfg(test)]
    if let Some(first) = RAW_VIEWS_HERE.get() {
        return first;
    }
    RAW_VIEWS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Where the host's index buffer sits in its view heaps (0: there is none; the default).
///
/// `VICTORY_NATIVE_DRAW`: a table a draw binds is a run of 32-bit entries of one buffer, entry k
/// holding the heap index of slot k's view, and the table's root value is its first entry times
/// 32. Shaders translated while this is set take the number a table address gives (`address >> 5`,
/// an entry number) and read the heap index from the raw buffer at this heap slot, at entry times
/// 4 bytes. Tables of samplers, the bindless heaps and root descriptors are unchanged. Part of the
/// translation: the shader cache keys on it ([`super::host_settings`]); a host sets it before the
/// first translation and never flips it live.
static INDEX_TABLES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
thread_local! {
    /// For a test's thread alone.
    pub(crate) static INDEX_TABLES_HERE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// See [`INDEX_TABLES`]: `slot` is the heap slot of the index buffer's raw SRV.
pub fn set_index_tables(slot: u32) {
    INDEX_TABLES.store(slot, std::sync::atomic::Ordering::Relaxed);
}

/// See [`INDEX_TABLES`]: the heap slot of the index buffer (0: tables are addresses of slots).
pub fn index_tables() -> u32 {
    #[cfg(test)]
    if let Some(slot) = INDEX_TABLES_HERE.get() {
        return slot;
    }
    INDEX_TABLES.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct Shader {
    pub m: Module,
    pub t: Types,
    pub pixel: bool,
    pub inputs: Vec<SigElement>,
    pub outputs: Vec<SigElement>,
    /// A mesh shader's per-primitive outputs.
    pub prims: Vec<SigElement>,
    /// A mesh shader (`threads` is its thread-group size).
    pub mesh: Option<Mesh>,
    /// A geometry shader (the rectangle stage, `rect.rs`); `pixel` is false.
    pub geometry: Option<Geometry>,
    /// Dwords of user data the shader reads (0: no user-data buffer).
    pub user_data: u32,
    /// Immediate samplers, bound as `s0..` in [`SAMPLER_SPACE`].
    pub samplers: u32,
    /// Bit n: immediate sampler n is a comparison sampler.
    pub cmp_samplers: u64,
    /// Root CBVs read, by root parameter index, with their handles.
    pub root_cbvs: Vec<(u8, V)>,
    /// Root SRVs (raw buffers) read, likewise.
    pub root_srvs: Vec<(u8, V)>,
    /// Handles whose raw loads add a word the host computes to their byte
    /// offsets, with that word ([`USER_VIEW_BIAS`], root SRVs with
    /// `VICTORY_GEOMETRY_VIEW=1`); [`Shader::op`] adds it.
    pub view_words: Vec<(V, V)>,
    /// The slots of [`Shader::root_srvs`] that are ray-tracing structures.
    pub rtas: Vec<u8>,
    /// A ray-tracing structure was picked from the view heap ([`Shader::rtas_heap_handle`]).
    pub heap_structures: bool,
    /// Table CBVs promoted to direct root SRVs `t0..` in [`TABLE_CBV_SPACE`]:
    /// `((title_root_slot, table_offset_dwords), handle)`.
    pub table_cbvs: Vec<((u8, u32), V)>,
    /// The index buffer's handle ([`index_tables`]), made once in the entry block.
    pub index_table: Option<V>,
    /// Root UAVs (raw buffers) read or written, likewise.
    pub root_uavs: Vec<(u8, V)>,
    /// A texture was taken, through either view (`annotate`): the layer asks it of a compute form (`mesh_compute`).
    pub takes_textures: bool,
    pub flags: u64,
    /// Group barriers emitted so far (`op` counts them: a loop that holds one cannot let a wave leave early).
    pub barriers: u32,
    /// Heap handles made with a non-uniform index.
    pub nonuniform_handles: u32,
    /// The counters' view and where the next view heap index goes ([`super::mul_count::births`]).
    #[cfg(feature = "diagnostics")]
    pub probe: Option<(V, V)>,
    /// A compute shader with this thread-group size.
    pub threads: Option<[u32; 3]>,
    /// The wave size a compute shader requires (`WaveSize`).
    pub wave_size: Option<u32>,
    /// Thread-group shared memory, in dwords.
    pub lds_dwords: u32,
    lds: Option<V>,
    main: V,
    pub entry: usize,
    /// The paired form's pass (`bitcode::paired`) refused the code at this block (and, with the
    /// flag, only because of the lane branch that starts at the second one).
    pub blame: Vec<(usize, usize)>,
}

impl Shader {
    pub fn new(pixel: bool) -> Self {
        let mut m = Module::default();
        let void = m.void();
        let i1 = m.int(1);
        let i8 = m.int(8);
        let i32 = m.int(32);
        let f32 = m.float();
        let i8p = m.ptr(i8);
        let handle = m.named_struct("dx.types.Handle", vec![i8p]);
        let props = m.named_struct("dx.types.ResourceProperties", vec![i32, i32]);
        let bind = m.named_struct("dx.types.ResBind", vec![i32, i32, i32, i8]);
        let cbuf_ret = m.named_struct("dx.types.CBufRet.i32", vec![i32, i32, i32, i32]);
        let res_ret = m.named_struct("dx.types.ResRet.f32", vec![f32, f32, f32, f32, i32]);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let main = m.function("main", main_ty, None, true);
        let entry = m.new_block();
        Shader {
            m,
            t: Types {
                void,
                i1,
                i32,
                f32,
                handle,
                props,
                bind,
                cbuf_ret,
                res_ret,
            },
            pixel,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh: None,
            geometry: None,
            user_data: 0,
            samplers: 0,
            cmp_samplers: 0,
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            view_words: Vec::new(),
            rtas: Vec::new(),
            heap_structures: false,
            table_cbvs: Vec::new(),
            index_table: None,
            root_uavs: Vec::new(),
            takes_textures: false,
            flags: 0,
            barriers: 0,
            nonuniform_handles: 0,
            #[cfg(feature = "diagnostics")]
            probe: None,
            threads: None,
            wave_size: None,
            lds_dwords: 0,
            lds: None,
            main,
            entry,
            blame: Vec::new(),
        }
    }

    /// The thread-group shared memory: `[lds_dwords x i32]` in address
    /// space 3.
    pub fn lds(&mut self) -> V {
        if let Some(g) = self.lds {
            return g;
        }
        let arr = self.m.array(self.lds_dwords, self.t.i32);
        let g = self.m.global("lds", arr, 3);
        self.lds = Some(g);
        g
    }

    /// Calls `dx.op.<name>` (class and overload) with `opcode` and `args`.
    pub fn op(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        if name == "barrier" {
            self.barriers += 1;
        }
        #[cfg(test)]
        if name == "barrier" {
            super::TEST_BARRIERS.with(|n| n.set(n.get() + 1));
        }
        // Every raw load passes here: the one place where a view of a whole
        // copy gets the title's address back (handle, byte offset, ..).
        let mut moved;
        let mut args = args;
        if name.starts_with("rawBufferLoad")
            && let [handle, at, ..] = *args
            && let Some(word) = self.view_words.iter().find(|w| w.0 == handle).map(|w| w.1)
        {
            let most = self.m.i32(GEOMETRY_OFFSET_MOST);
            let i32t = self.t.i32;
            // (As `dx.op.binary` UMin, see `lower::descriptors`.)
            let at = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[at, most]);
            moved = args.to_vec();
            moved[1] = self.m.bin(block, Bin::Add, at, word);
            args = &moved;
        }
        let mut params = vec![self.t.i32];
        params.extend(args.iter().map(|&a| self.m.type_of(a)));
        let fty = self.m.func_ty(ret, params);
        self.m.ptr(fty);
        let f = self
            .m
            .function(&format!("dx.op.{name}"), fty, Some(attr), false);
        let mut all = vec![self.m.i32(opcode)];
        all.extend(args);
        self.m.call(block, f, all)
    }

    /// The handle of the user-data constant buffer, made in the entry block.
    pub fn user_data_handle(&mut self) -> V {
        let bind = [
            self.m.i32(0),
            self.m.i32(0),
            self.m.i32(USER_DATA_SPACE),
            self.m.i8(2), // CBV
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let block = self.entry;
        let (i, f) = (self.m.i32(0), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        // The size is known in `finish`, which fixes this placeholder.
        self.annotate(block, h, 13, u32::MAX)
    }

    /// The handle of the root CBV of root parameter `slot`, made in the
    /// entry block.
    pub fn root_cbv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_cbvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(2)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 13, 65536);
        self.root_cbvs.push((slot, h));
        h
    }

    /// The handle of the root SRV (a raw buffer) of root parameter `slot`.
    pub fn root_srv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_srvs.push((slot, h));
        h
    }

    /// The handle of a ray-tracing structure bound as root SRV `t<slot>` in
    /// [`ROOT_CBV_SPACE`] (the root parameter's value is the structure's
    /// card address), made in the entry block. The slot must not also be a
    /// raw buffer of [`Shader::root_srv_handle`].
    pub fn rtas_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            assert!(self.rtas.contains(&slot), "root SRV {slot} is a raw buffer and a structure");
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(block, "createHandleFromBinding", Attr::ReadNone, self.t.handle, 217, &[bind, r, f]);
        // (resource kind 16: a ray-tracing structure)
        let h = self.annotate(block, h, 16, 0);
        self.flags |= flags::RAYTRACING_TIER_1_1;
        self.root_srvs.push((slot, h));
        self.rtas.push(slot);
        h
    }

    /// The handle of the ray-tracing structure at view heap slot `index`, which the host shows
    /// its top level at (`nonuniform`: lanes may take different slots).
    pub fn rtas_heap_handle(&mut self, block: usize, index: V, nonuniform: bool) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        self.heap_structures = true;
        // (resource kind 16: a ray-tracing structure)
        self.heap_handle(block, index, false, nonuniform, (16, 0))
    }

    /// The handle of a table CBV `(slot, table_offset_dwords)` promoted to a
    /// direct root SRV `t<reg>` in [`TABLE_CBV_SPACE`] (`VICTORY_ROOT_CBV=1`).
    pub fn table_cbv_handle(&mut self, slot: u8, table_offset_dwords: u32) -> V {
        if let Some(&(_, h)) = self.table_cbvs.iter().find(|r| r.0 == (slot, table_offset_dwords)) {
            return h;
        }
        let reg = self.table_cbvs.len() as u32;
        let r = self.m.i32(reg);
        let bind = [r, r, self.m.i32(TABLE_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.table_cbvs.push(((slot, table_offset_dwords), h));
        h
    }

    /// The handle of the index buffer ([`index_tables`]): a raw buffer picked from the view heap
    /// at a constant slot, made in the entry block so every block sees it.
    pub fn index_table_handle(&mut self) -> V {
        if let Some(h) = self.index_table {
            return h;
        }
        let slot = self.m.i32(index_tables());
        let entry = self.entry;
        let h = self.heap_handle_at(entry, slot, false, false, (11, 0), true);
        self.index_table = Some(h);
        h
    }

    /// The handle of the root UAV (a raw buffer) of root parameter `slot`:
    /// `u<slot>` in [`ROOT_CBV_SPACE`].
    pub fn root_uav_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_uavs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(1)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_uavs.push((slot, h));
        h
    }

    /// The handle of immediate sampler `n` (a comparison sampler when its
    /// bit in `cmp_samplers` is set).
    pub fn sampler_handle(&mut self, block: usize, n: u32) -> V {
        let bind = [
            self.m.i32(n),
            self.m.i32(n),
            self.m.i32(SAMPLER_SPACE),
            self.m.i8(3), // sampler
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let (i, f) = (self.m.i32(n), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        let cmp = if self.cmp_samplers >> n & 1 != 0 {
            0x8000
        } else {
            0
        };
        self.annotate(block, h, 14 | cmp, 0)
    }

    pub fn annotate(&mut self, block: usize, h: V, props0: u32, props1: u32) -> V {
        // (DXIL resource kinds 1 to 9 are textures.)
        self.takes_textures |= (1..=9).contains(&(props0 & 0xff));
        let p = [self.m.i32(props0), self.m.i32(props1)];
        let p = self.m.aggregate(self.t.props, &p);
        self.op(
            block,
            "annotateHandle",
            Attr::ReadNone,
            self.t.handle,
            216,
            &[h, p],
        )
    }

    /// A descriptor heap handle, annotated with `props`; `nonuniform` when
    /// the index may differ between lanes (`NonUniformResourceIndex`).
    pub fn heap_handle(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
    ) -> V {
        self.heap_handle_at(block, index, sampler, nonuniform, props, false)
    }

    /// [`Shader::heap_handle`]; `bounded`: the index is inside the host's heap already
    /// ([`raw_views`]).
    pub fn heap_handle_at(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
        bounded: bool,
    ) -> V {
        // a view index past the host heap (`set_view_heap_limit`) reads its null slot instead
        // (the raw twins of buffer views lie past it: such an index comes bounded)
        let limit = if bounded { 0 } else { VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed) };
        // (as `dx.op.binary` UMin: a compare and select emitted here made the bitcode invalid)
        let index = if !sampler && limit != 0 {
            let null = self.m.i32(limit);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, null]);
            self.m.tag(v, super::bitcode::Tag::Clamp);
            v
        } else if sampler {
            // A sampler heap has at most 2,048 samplers on any host: an
            // index past that (a number read from memory the host has not
            // got yet) stays inside the largest heap there is.
            // shortcut: not the bound heap's own count, which a title
            // heap smaller than 2,048 would need.
            let last = self.m.i32(2047);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, last]);
            self.m.tag(v, super::bitcode::Tag::Clamp);
            v
        } else {
            index
        };
        self.flags |= if sampler {
            flags::SAMPLER_HEAP
        } else {
            flags::RESOURCE_HEAP
        };
        self.nonuniform_handles += u32::from(nonuniform);
        // (`VICTORY_LEGACY_MUL_BIRTH`: a load leaves the index of the view it reads in its site)
        #[cfg(feature = "diagnostics")]
        if !sampler && let Some((view, at)) = self.probe {
            let (void, iu) = (self.t.void, self.m.undef(self.t.i32));
            let (align, mask) = (self.m.i32(4), self.m.i8(1));
            self.op(block, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[view, at, iu, index, iu, iu, iu, mask, align]);
        }
        let (s, n) = (self.m.bool(sampler), self.m.bool(nonuniform));
        let h = self.op(
            block,
            "createHandleFromHeap",
            Attr::ReadNone,
            self.t.handle,
            218,
            &[index, s, n],
        );
        self.annotate(block, h, props.0, props.1)
    }

    /// On waves of 32 (NVIDIA, Intel): a mesh shader of 64, 96 or 128 lanes
    /// whose lanes never meet (no LDS, barriers, quad or wave exchanges but
    /// `waveReadLaneFirst`, no memory writes) runs as one wave of 32 that
    /// takes the lanes 32 at a time ([`super::bitcode::Module::fold_mesh_wave32`]),
    /// each pass the lanes one wave of the group had. A group then holds one
    /// wave, not four. Off with `VICTORY_MESH_WAVE32=0` ([`mesh_wave32`]).
    /// Idea and first form: a sibling project's change to the same
    /// translator (its pull request 5449); the exactness argument is in the
    /// module function's comment.
    pub(crate) fn try_fold_mesh_wave32(&mut self) -> bool {
        if super::lower::host_max_wave() != 32 {
            return false;
        }
        // (the switch is asked of a mesh program only: it is part of the cache key of those that ask)
        let Some(mesh) = self.mesh.filter(|_| mesh_wave32()) else {
            return false;
        };
        if mesh.topology != 2 || self.lds_dwords != 0 || self.lds.is_some() {
            return false;
        }
        if self.wave_size.is_some_and(|w| w != 32) {
            return false;
        }
        let Some([threads, 1, 1]) = self.threads else {
            return false;
        };
        if threads <= 32 || threads % 32 != 0 || threads > 128 {
            return false;
        }
        let passes = threads / 32;
        if self.m.fold_mesh_wave32(passes, self.t.i32) {
            self.threads = Some([32, 1, 1]);
            #[cfg(test)]
            MESH_FOLDS.set(MESH_FOLDS.get() + 1);
            true
        } else {
            false
        }
    }

    /// The finished container.
    pub fn finish(self) -> Vec<u8> {
        self.finish_noting().0
    }

    /// [`Shader::finish`], and [`super::bitcode::Module::writes_buffers`] and
    /// [`super::bitcode::Module::stores_textures`] of what it made.
    pub fn finish_noting(mut self) -> (Vec<u8>, bool, bool) {
        if self.pixel {
            // Reading a per-vertex value with attributeAtVertex needs a
            // constant input, even when the source declaration was smooth.
            // D3D requires all components packed into the same register to
            // share a mode, including the ones the shader never reads.
            for index in 0..self.inputs.len() {
                let unused = &self.inputs[index];
                if unused.kind != 0 || unused.usage != 0 || unused.row.is_none() {
                    continue;
                }
                let mut modes = self.inputs.iter()
                    .filter(|e| e.row == unused.row && e.usage != 0)
                    .map(|e| e.interp);
                if let Some(mode) = modes.next()
                    && (mode == 1 || unused.comp == 9)
                    && modes.all(|other| other == mode)
                {
                    self.inputs[index].interp = mode;
                }
            }
        }
        let ud_size = (self.user_data * 4).next_multiple_of(16);
        self.fix_user_data_size(ud_size);
        // The clean-up, before anything is declared about the code: a
        // feature whose last use it removed must not be declared (the
        // validator compares the flags with what the code uses).
        let hot = super::shader_hot();
        let passes = super::shader_opt()
            & (super::bitcode::opt::MODULE | super::bitcode::opt::CFG | super::bitcode::opt::EXACT)
            | if hot & super::hot::HOIST != 0 { super::bitcode::opt::HOIST } else { 0 }
            | if hot & super::hot::TRAIL != 0 { super::bitcode::opt::TRAIL } else { 0 }
            | if hot & super::hot::RUNS != 0 {
                super::bitcode::opt::RUNS | super::bitcode::opt::SELECTS
            } else {
                0
            }
            | if hot & super::hot::GUARDS != 0 { super::bitcode::opt::GUARDS } else { 0 }
            | if hot & super::hot::VOTES != 0 { super::bitcode::opt::VOTES } else { 0 };
        if passes != 0 {
            self.m.optimise(passes);
        }
        // The legacy multiply's guards the finished module proves away, and the live watch's gates: before the flags,
        // since a gate that never passes takes its block's wave operation with it.
        let rewrite = || super::lower::host_rdna() == 0 && (super::legacy_mul_proven() || super::legacy_mul_trusted());
        self.m.legacy_guards(rewrite, super::legacy_mul_trusted);
        // A light loop a console wave walks together, walked by each lane over its own lights (compute alone, where
        // no helper lane asks a derivative of its neighbour). After the clean-up, on the module as it will be written,
        // and before the flags, which are read from what is left.
        let compute = !self.pixel && self.mesh.is_none() && self.geometry.is_none() && self.threads.is_some();
        if compute && super::bitcode::lane_loops::on() {
            let (done, left) = self.m.lane_light_loops();
            if (done != 0 || !left.is_empty()) && crate::asked::diag_set("VICTORY_WAVE_WHY") {
                let hash = super::SHADER.with_borrow(Clone::clone);
                eprintln!("[{hash}] LANE-LIGHT-LOOPS {done} rewritten, left: {left:?}");
            }
        }
        if passes != 0 {
            let used = self.m.usage();
            for (flag, used) in [
                (flags::ROVS, used.rovs),
                (flags::WAVE_OPS, used.wave_ops),
                (flags::INT64, used.int64),
                (flags::TYPED_UAV_LOADS, used.typed_uav_loads),
                (flags::RESOURCE_HEAP, used.heap_views),
                (flags::SAMPLER_HEAP, used.heap_samplers),
                (flags::ATOMIC_TYPED64 | flags::ATOMIC_HEAP64, used.atomic64),
            ] {
                if !used {
                    self.flags &= !flag;
                }
            }
        }
        // after the clean-up and before the metadata and PSV0, which name the group size
        let folded = self.try_fold_mesh_wave32();
        self.mesh_form(folded);
        let syncs = super::bitcode::paired::sync_barriers(&self.m);
        let repeated = if syncs == 0 { 0 } else { super::bitcode::repeat::repeated_syncs(&self.m) };
        super::note_barriers(syncs, repeated);
        // Unordered views outside pixel and compute programs (memory by
        // address), as DXC counts them: ranges declared below, not views
        // picked from the heap (VIctory a1a2077a).
        let compute = self.threads.is_some() && self.mesh.is_none() && self.geometry.is_none();
        if !self.root_uavs.is_empty() && !self.pixel && !compute {
            self.flags |= flags::UAVS_EVERY_STAGE;
        }
        let mut resources = None;
        let mut bindings = Vec::new();
        let i32c = |s: &mut Self, v: u32| {
            let c = s.m.i32(v);
            s.m.md_value(c)
        };
        if self.user_data > 0
            || self.samplers > 0
            || !self.root_cbvs.is_empty()
            || !self.root_srvs.is_empty()
            || !self.table_cbvs.is_empty()
            || !self.root_uavs.is_empty()
        {
            let empty = self.m.md_str("");
            let mut cbvs = None;
            let mut cbv_list = Vec::new();
            if self.user_data > 0 {
                let arr = self.m.array(self.user_data.next_multiple_of(4), self.t.i32);
                let ty = self.m.named_struct("UserData", vec![arr]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let ops = vec![
                    Some(i32c(&mut self, 0)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, USER_DATA_SPACE)),
                    Some(i32c(&mut self, 0)),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, ud_size)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: USER_DATA_SPACE,
                    register: 0,
                    dxil_kind: 13,
                });
            }
            let blob = self.m.array(16384, self.t.i32);
            let ty = self.m.named_struct("RootCbv", vec![blob]);
            let p = self.m.ptr(ty);
            let u = self.m.undef(p);
            for (slot, _) in self.root_cbvs.clone() {
                let ops = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, ROOT_CBV_SPACE)),
                    Some(i32c(&mut self, u32::from(slot))),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: ROOT_CBV_SPACE,
                    register: u32::from(slot),
                    dxil_kind: 13,
                });
            }
            if !cbv_list.is_empty() {
                cbvs = Some(self.m.md_node(cbv_list));
            }
            let mut srvs = None;
            if !self.root_srvs.is_empty() || !self.table_cbvs.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.ByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let mut list = Vec::new();
                let mut id = 0u32;
                for (slot, _) in self.root_srvs.clone() {
                    let (var, kind) = if self.rtas.contains(&slot) {
                        let ty = self.m.named_struct("struct.RaytracingAccelerationStructure", vec![self.t.i32]);
                        let p = self.m.ptr(ty);
                        (self.m.undef(p), 16)
                    } else {
                        (u, 11)
                    };
                    let ops = vec![
                        Some(i32c(&mut self, id)),
                        Some(self.m.md_value(var)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, kind)),
                        Some(i32c(&mut self, 0)),
                        // (A structure carries DXC's element type tag, u32:
                        // the validator refuses it without.)
                        (kind == 16).then(|| {
                            let tag = vec![Some(i32c(&mut self, 0)), Some(i32c(&mut self, 4))];
                            self.m.md_node(tag)
                        }),
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 4,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: kind,
                    });
                    id += 1;
                }
                for (reg, _) in self.table_cbvs.clone().into_iter().enumerate() {
                    let ops = vec![
                        Some(i32c(&mut self, id)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, TABLE_CBV_SPACE)),
                        Some(i32c(&mut self, reg as u32)),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, 11)),
                        Some(i32c(&mut self, 0)),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 4,
                        space: TABLE_CBV_SPACE,
                        register: reg as u32,
                        dxil_kind: 11,
                    });
                    id += 1;
                }
                srvs = Some(self.m.md_node(list));
            }
            let mut uavs = None;
            if !self.root_uavs.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.RWByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let no = self.m.bool(false);
                let no = self.m.md_value(no);
                let mut list = Vec::new();
                for (n, (slot, _)) in self.root_uavs.clone().into_iter().enumerate() {
                    // Id, variable, name, space, lower bound, range size,
                    // shape (11: raw buffer), globally coherent, counter,
                    // rasterizer ordered, no extra properties.
                    let ops = vec![
                        Some(i32c(&mut self, n as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, 11)),
                        Some(no),
                        Some(no),
                        Some(no),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 7,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: 11,
                    });
                }
                uavs = Some(self.m.md_node(list));
            }
            let mut samplers = None;
            if self.samplers > 0 {
                let ty = self.m.named_struct("struct.SamplerState", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let mut list = Vec::new();
                for n in 0..self.samplers {
                    let kind = (self.cmp_samplers >> n & 1) as u32;
                    let ops = vec![
                        Some(i32c(&mut self, n)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, SAMPLER_SPACE)),
                        Some(i32c(&mut self, n)),
                        Some(i32c(&mut self, 1)),
                        // Sampler kind: 1 comparison.
                        Some(i32c(&mut self, kind)),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 1,
                        space: SAMPLER_SPACE,
                        register: n,
                        dxil_kind: 14,
                    });
                }
                samplers = Some(self.m.md_node(list));
            }
            resources = Some(self.m.md_node(vec![srvs, uavs, cbvs, samplers]));
            // PSV0 lists them as the module does: CBVs, samplers, SRVs, UAVs.
            bindings.sort_by_key(|b| match b.kind {
                2 => 0,
                1 => 1,
                7 => 3,
                _ => 2,
            });
        }
        if let Some(r) = resources {
            self.m.named_md("dx.resources", vec![r]);
        }

        let graphics = self.threads.is_none() || self.mesh.is_some();
        if graphics {
            // shortcut: every output is declared to depend on every input; the
            // exact sets need a dependence pass. Drivers read this state.
            let scalars = |els: &[SigElement]| {
                els.iter()
                    .filter_map(|e| e.row.map(|r| r * 4 + u32::from(e.col + e.cols)))
                    .max()
                    .unwrap_or(0)
            };
            let (ni, no) = (scalars(&self.inputs), scalars(&self.outputs));
            let mut view = vec![ni, no];
            // Mesh shaders have no inputs: then the primitive outputs' count.
            if self.mesh.is_some() {
                view.push(scalars(&self.prims));
            }
            for _ in 0..ni {
                for k in 0..no.div_ceil(32) {
                    let bits = (no - 32 * k).min(32);
                    view.push(if bits == 32 {
                        u32::MAX
                    } else {
                        (1 << bits) - 1
                    });
                }
            }
            // A geometry shader lists four streams: the other three have
            // no outputs.
            if self.geometry.is_some() {
                view.extend([0, 0, 0]);
            }
            let arr = self.m.array(view.len() as u32, self.t.i32);
            let elems: Vec<V> = view.iter().map(|&v| self.m.i32(v)).collect();
            let arr = self.m.aggregate(arr, &elems);
            let arr = self.m.md_value(arr);
            let view_node = self.m.md_node(vec![Some(arr)]);
            self.m.named_md("dx.viewIdState", vec![view_node]);
        }

        let sigs = if graphics {
            let ins = self.signature_md(self.inputs.clone());
            let outs = self.signature_md(self.outputs.clone());
            let prims = self.signature_md(self.prims.clone());
            Some(self.m.md_node(vec![ins, outs, prims]))
        } else {
            None
        };
        // A pixel shader with an SV_StencilRef output (as DXC collects it).
        if self.pixel && self.outputs.iter().any(|o| o.kind == 20) {
            self.flags |= flags::STENCIL_REF;
        }
        // Entry properties: shader flags (tag 0), geometry state (1),
        // thread-group size (4), wave size (11).
        let mut props = Vec::new();
        if self.flags != 0 {
            props.push(i32c(&mut self, 0));
            let i64t = self.m.int(64);
            let f = self.m.int_const(i64t, self.flags as i64);
            props.push(self.m.md_value(f));
        }
        if let Some(g) = self.geometry {
            // Input primitive (3: triangles), maximum vertices, stream
            // mask, output topology (5: triangle strips), instances.
            props.push(i32c(&mut self, 1));
            let state = [3, g.max_vertices, 1, 5, 1].map(|n| Some(i32c(&mut self, n)));
            props.push(self.m.md_node(state.to_vec()));
        }
        if let Some(threads) = self.threads {
            let t = threads.map(|n| Some(i32c(&mut self, n)));
            let t = self.m.md_node(t.to_vec());
            match self.mesh {
                // Mesh state (tag 9): threads, maximum vertices and
                // primitives, topology, payload bytes.
                Some(mesh) => {
                    props.push(i32c(&mut self, 9));
                    let state = [
                        mesh.max_vertices,
                        mesh.max_primitives,
                        mesh.topology.into(),
                        0,
                    ]
                    .map(|n| Some(i32c(&mut self, n)));
                    let mut node = vec![Some(t)];
                    node.extend(state);
                    props.push(self.m.md_node(node));
                }
                None => {
                    props.push(i32c(&mut self, 4));
                    props.push(t);
                }
            }
        }
        if let Some(n) = self.wave_size {
            props.push(i32c(&mut self, 11));
            let n = Some(i32c(&mut self, n));
            props.push(self.m.md_node(vec![n]));
        }
        let props =
            (!props.is_empty()).then(|| self.m.md_node(props.into_iter().map(Some).collect()));
        let main = self.m.md_value(self.main);
        let name = self.m.md_str("main");
        let entry = self
            .m
            .md_node(vec![Some(main), Some(name), sigs, resources, props]);

        let ident = self.m.md_str("victory");
        let ident = self.m.md_node(vec![Some(ident)]);
        self.m.named_md("llvm.ident", vec![ident]);
        let one = i32c(&mut self, 1);
        let six = i32c(&mut self, 6);
        let version = self.m.md_node(vec![Some(one), Some(six)]);
        self.m.named_md("dx.version", vec![version]);
        self.m.named_md("dx.valver", vec![version]);
        // Program kinds: 0 pixel, 1 vertex, 2 geometry, 5 compute, 13 mesh.
        let (name, kind) = match (self.threads, self.pixel) {
            _ if self.mesh.is_some() => ("ms", 13u32),
            _ if self.geometry.is_some() => ("gs", 2),
            (Some(_), _) => ("cs", 5u32),
            (None, true) => ("ps", 0),
            (None, false) => ("vs", 1),
        };
        let name = self.m.md_str(name);
        let sm = self.m.md_node(vec![Some(name), Some(six), Some(six)]);
        self.m.named_md("dx.shaderModel", vec![sm]);
        self.m.named_md("dx.entryPoints", vec![entry]);

        let bitcode = self.m.write();
        super::bitcode::census::note(&self.m, &bitcode);
        let mut dxil = Vec::with_capacity(24 + bitcode.len());
        dxil.extend((kind << 16 | 0x66).to_le_bytes());
        dxil.extend((((24 + bitcode.len()) / 4) as u32).to_le_bytes());
        dxil.extend(b"DXIL");
        dxil.extend(0x106u32.to_le_bytes());
        dxil.extend(16u32.to_le_bytes());
        dxil.extend((bitcode.len() as u32).to_le_bytes());
        dxil.extend(&bitcode);

        let mut features = 0u64;
        if self.flags & flags::DOUBLES != 0 {
            features |= 0x1;
        }
        if self.flags & flags::UAVS_EVERY_STAGE != 0 {
            features |= 0x4;
        }
        if self.flags & flags::STENCIL_REF != 0 {
            features |= 0x200;
        }
        if self.flags & flags::TYPED_UAV_LOADS != 0 {
            features |= 0x800;
        }
        if self.flags & flags::ROVS != 0 {
            features |= 0x1000;
        }
        if self.flags & flags::WAVE_OPS != 0 {
            features |= 0x4000;
        }
        if self.flags & flags::INT64 != 0 {
            features |= 0x8000;
        }
        if self.flags & flags::BARYCENTRICS != 0 {
            features |= 0x2_0000;
        }
        if self.flags & flags::RESOURCE_HEAP != 0 {
            features |= 0x200_0000;
        }
        if self.flags & flags::SAMPLER_HEAP != 0 {
            features |= 0x400_0000;
        }
        if self.flags & flags::ATOMIC_TYPED64 != 0 {
            features |= 0x40_0000;
        }
        if self.flags & flags::ATOMIC_HEAP64 != 0 {
            features |= 0x1000_0000;
        }
        if self.flags & flags::RAYTRACING_TIER_1_1 != 0 {
            features |= 0x10_0000;
        }
        let sfi0 = features.to_le_bytes();
        let isg1 = container::signature(&self.inputs, true);
        let osg1 = container::signature(&self.outputs, false);
        let flag = if self.pixel {
            self.outputs.iter().any(|o| (17..=19).contains(&o.kind))
        } else {
            self.outputs.iter().any(|o| o.kind == 3)
        };
        let psv0 = container::psv(&Psv {
            stage: kind as u8,
            flag: flag && self.threads.is_none(),
            inputs: &self.inputs,
            outputs: &self.outputs,
            prims: &self.prims,
            mesh: self.mesh.map(|m| (m, self.lds_dwords * 4)),
            geometry: self.geometry.map(|g| g.max_vertices),
            bindings: &bindings,
            threads: self.threads.unwrap_or_default(),
            wave_size: self.wave_size,
        });
        let hash = [0u8; 20];
        let psg1 = container::signature(&self.prims, false);
        let mut parts: Vec<(&[u8; 4], &[u8])> =
            vec![(b"SFI0", &sfi0), (b"ISG1", &isg1), (b"OSG1", &osg1)];
        if self.mesh.is_some() {
            parts.push((b"PSG1", &psg1));
        }
        parts.extend([(b"PSV0", &psv0[..]), (b"HASH", &hash), (b"DXIL", &dxil)]);
        let (writes_buffers, stores_textures) = (self.m.writes_buffers(), self.m.stores_textures());
        (container::build(&parts), writes_buffers, stores_textures)
    }

    /// The user-data buffer's annotation carries its size, known only now.
    fn fix_user_data_size(&mut self, size: u32) {
        let old = [self.m.i32(13), self.m.i32(u32::MAX)];
        let old = self.m.aggregate(self.t.props, &old);
        let new = [self.m.i32(13), self.m.i32(size)];
        let new = self.m.aggregate(self.t.props, &new);
        self.m.replace_const(old, new);
    }

    fn signature_md(&mut self, elements: Vec<SigElement>) -> Option<Md> {
        if elements.is_empty() {
            return None;
        }
        let mut list = Vec::new();
        for (id, e) in elements.iter().enumerate() {
            let c32 = |s: &mut Self, v: u32| {
                let c = s.m.i32(v);
                Some(s.m.md_value(c))
            };
            let c8 = |s: &mut Self, v: u8| {
                let c = s.m.i8(v);
                Some(s.m.md_value(c))
            };
            let idx = c32(self, e.index);
            let indices = Some(self.m.md_node(vec![idx]));
            let usage = if e.usage != 0 {
                let (tag, mask) = (c32(self, 3), c32(self, u32::from(e.usage)));
                Some(self.m.md_node(vec![tag, mask]))
            } else {
                None
            };
            let ops = vec![
                c32(self, id as u32),
                Some(self.m.md_str(&e.name)),
                c8(self, e.comp),
                c8(self, e.kind),
                indices,
                c8(self, e.interp),
                c32(self, 1),
                c8(self, e.cols),
                c32(self, e.row.unwrap_or(u32::MAX)),
                c8(self, if e.row.is_some() { e.col } else { u8::MAX }),
                usage,
            ];
            list.push(Some(self.m.md_node(ops)));
        }
        Some(self.m.md_node(list))
    }
}

#[cfg(test)]
mod mesh_fold_tests {
    use super::*;
    use super::super::bitcode::Term;

    #[test]
    fn a_mesh_whose_lanes_never_meet_folds_to_one_wave_of_32() {
        use super::super::lower::TEST_HOST_WAVE;
        struct ResetWave(Option<u32>);
        impl Drop for ResetWave {
            fn drop(&mut self) {
                TEST_HOST_WAVE.set(self.0);
            }
        }
        let _guard = ResetWave(TEST_HOST_WAVE.replace(Some(32)));

        let make_mesh = |out_rows: u32, with_lds: bool, with_barrier: bool, with_quad: bool, with_uav_store: bool| {
            let mut s = Shader::new(false);
            s.threads = Some([128, 1, 1]);
            s.mesh = Some(Mesh {
                max_vertices: 128,
                max_primitives: 128,
                topology: 2,
            });
            for row in 0..out_rows {
                s.outputs.push(SigElement {
                    name: if row == 0 { "SV_Position".into() } else { "TEXCOORD".into() },
                    index: if row == 0 { 0 } else { row - 1 },
                    kind: if row == 0 { 3 } else { 0 },
                    comp: 9,
                    interp: 0,
                    row: Some(row),
                    col: 0,
                    cols: 4,
                    usage: 0xF,
                    half: false,
                    norm: 0,
                });
            }
            if with_lds {
                s.lds_dwords = 16;
                let _ = s.lds();
            }
            let b = s.entry;
            let void = s.t.void;
            let i32t = s.t.i32;
            let c128 = s.m.i32(128);
            s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[c128, c128]);
            let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            if with_barrier {
                let m9 = s.m.i32(9);
                s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[m9]);
            }
            if with_quad {
                let lane0 = s.m.i32(0);
                let _ = s.op(b, "quadReadLaneAt.i32", Attr::NoUnwind, i32t, 122, &[tid, lane0]);
            }
            if with_uav_store {
                let uav = s.root_uav_handle(0);
                let zero = s.m.i32(0);
                let undef = s.m.undef(i32t);
                let mask = s.m.i8(1);
                let align = s.m.i32(4);
                s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, tid, undef, undef, undef, mask, align]);
            }
            let z = s.m.i32(0);
            let zero_f = s.m.f32(0);
            for col in 0..4u8 {
                let col = s.m.i8(col);
                let args = [z, z, col, zero_f, tid];
                s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
            }
            s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[tid, z, z, z]);
            s.m.terminate(b, Term::Ret);
            s
        };
        // Every row the 32 lanes write over their passes: each of the 128 exactly once,
        // as the vertex of its SV_Position and as its primitive.
        let rows_written = |s: &Shader| {
            let mut vertices = Vec::new();
            let mut primitives = Vec::new();
            for lane in 0..32 {
                for (code, row) in s.m.mesh_rows_of_lane(lane) {
                    if code == 171 {
                        vertices.push(row);
                    } else {
                        primitives.push(row);
                    }
                }
            }
            vertices.sort_unstable();
            vertices.dedup();
            primitives.sort_unstable();
            (vertices, primitives)
        };
        let validate = |dxil: Vec<u8>, what: &str| {
            use super::super::validator::Validator;
            if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
                let mut copy = dxil;
                v.validate(&mut copy)
                    .unwrap_or_else(|e| panic!("{what}: DXIL validation failed: {e:?}"));
            }
        };

        // 1. Waves of 64 (AMD): left as it is.
        TEST_HOST_WAVE.set(Some(64));
        let mut s_wave64 = make_mesh(1, false, false, false, false);
        assert!(!s_wave64.try_fold_mesh_wave32());
        assert_eq!(s_wave64.threads, Some([128, 1, 1]));
        TEST_HOST_WAVE.set(Some(32));

        // 2. Waves of 32: folds, whatever its outputs' size.
        for rows in [1, 9, 16] {
            let mut s = make_mesh(rows, false, false, false, false);
            assert!(s.try_fold_mesh_wave32(), "{rows} rows");
            assert_eq!(s.threads, Some([32, 1, 1]));
            let (counts_b0, counts_all, flat_calls, reached) = s.m.mesh_fold_summary();
            assert_eq!((counts_b0, counts_all), (1, 1), "setMeshOutputCounts once, in block 0");
            assert_eq!(flat_calls, 1, "flattenedThreadIdInGroup once, in block 0");
            assert!(reached >= 4, "entry, loop header, body, latch, exit");
            let (vertices, primitives) = rows_written(&s);
            let all: Vec<i64> = (0..128).collect();
            assert_eq!(vertices, all, "{rows} rows: each pass writes its own 32 vertices");
            assert_eq!(primitives, all, "{rows} rows: each primitive exactly once");
            let dxil = s.finish();
            assert!(!dxil.is_empty());
            validate(dxil, "folded");
        }

        // The control: unfolded, one lane writes only its own row.
        let unfolded = make_mesh(1, false, false, false, false);
        let five = vec![(171, 5), (171, 5), (171, 5), (171, 5), (169, 5)];
        assert_eq!(unfolded.m.mesh_rows_of_lane(5), five);
        validate(unfolded.finish(), "unfolded");

        // An early return beside waveReadLaneFirst: refused (the returning lane could start
        // its next pass before the others reconverge). Without waveReadLaneFirst it folds.
        let early_return = |read_first: bool| {
            let mut s = make_mesh(1, false, false, false, false);
            let i32t = s.t.i32;
            let entry = s.entry;
            let tid = s.op(entry, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            if read_first {
                let _ = s.op(entry, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[tid]);
            }
            // entry: if tid < 64 { early: ret } else { rest: ret }
            assert!(matches!(s.m.term(entry), Some(Term::Ret)), "the fixture ends in Ret");
            let rest = s.m.new_block();
            let early = s.m.new_block();
            let k64 = s.m.i32(64);
            let low = s.m.cmp(entry, super::super::bitcode::pred::IULT, tid, k64);
            s.m.terminate(entry, Term::CondBr(low, early, rest));
            s.m.terminate(early, Term::Ret);
            s.m.terminate(rest, Term::Ret);
            s
        };
        let mut refused = early_return(true);
        assert!(!refused.try_fold_mesh_wave32(), "early return + waveReadLaneFirst: no fold");
        assert_eq!(refused.threads, Some([128, 1, 1]));
        // The hang guard's exit is such a return, taken only by a loop cut short: it folds.
        let mut guarded = early_return(true);
        let Some(Term::CondBr(_, exit, _)) = guarded.m.term(guarded.entry) else { unreachable!() };
        guarded.m.aborts.push(exit);
        assert!(guarded.try_fold_mesh_wave32(), "the hang guard's exit beside waveReadLaneFirst folds");
        let mut folds = early_return(false);
        assert!(folds.try_fold_mesh_wave32(), "an early return alone still folds");

        // 3. Never folded: LDS, barrier, quad ops, UAV stores,
        //    stateful RayQuery intrinsics, and WaveSize(64) declarations must all be rejected.
        let mut bad_rayquery = make_mesh(1, false, false, false, false);
        {
            let b = bad_rayquery.entry;
            let i32t = bad_rayquery.t.i32;
            let zero = bad_rayquery.m.i32(0);
            // Insert allocateRayQuery (178, Effect::Writes) before Ret.
            let _ = bad_rayquery.op(b, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[zero]);
        }
        let mut bad_wave64 = make_mesh(1, false, false, false, false);
        bad_wave64.wave_size = Some(64);

        for (label, mut bad) in [
            ("lds", make_mesh(1, true, false, false, false)),
            ("barrier", make_mesh(1, false, true, false, false)),
            ("quad", make_mesh(1, false, false, true, false)),
            ("uav_store", make_mesh(1, false, false, false, true)),
            ("allocateRayQuery", bad_rayquery),
            ("wave_size_64", bad_wave64),
        ] {
            assert!(!bad.try_fold_mesh_wave32(), "{label} mesh must NEVER fold to LS=32");
            assert_eq!(bad.threads, Some([128, 1, 1]), "{label} must preserve threads=[128,1,1]");
        }
    }
}
