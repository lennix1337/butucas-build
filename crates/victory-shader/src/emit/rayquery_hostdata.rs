//! What a host ray query takes from the host beside its ray and its getters: a structure
//! picked from the view heap, and the committed hit's data of `sites::hostdata`
//! (ObjectToWorld, and the vertex positions out of the host's copies of its bottom levels'
//! triangles).

use super::super::sites::hostdata::Needs;
use super::super::sites::{SLOT_INSTANCES, SLOT_POOL, Synthetic};
use super::{Attr, Bin, Lower, Term, V, Why, pred};
use crate::native::RootType;

/// An instance array's dword, or a copy's address, where there is none.
const NONE: u32 = u32::MAX;

impl Lower<'_> {
    /// The structure picked from the view heap by the scalar load at `offset`: its handle,
    /// and whether its slot lies inside the host's view heap (a trace of anything else is
    /// not made). The host shows its top levels at the title's slots (`rt/shown.rs`).
    pub(super) fn heap_structure(&mut self, offset: usize) -> Result<(V, Option<V>), Why> {
        let at = self.load_site(offset)?;
        let a = self.scalar.get(&at).copied().ok_or("an untracked structure view load")?;
        if self.x.native.layout.get(a.param).map(|p| p.root) != Some(RootType::ResourceHeap) {
            return Err("a structure picked from something else than the view heap");
        }
        let index = self.heap_index(at, 0, false)?;
        let limit = super::super::shader::view_heap_limit();
        let inside = (limit != 0).then(|| {
            let limit = self.s.m.i32(limit);
            self.s.m.cmp(self.cur, pred::IULT, index, limit)
        });
        // (the wave's one slot, but where a waterfall loop's load takes each lane's own)
        let per_lane = self.x.res.waterfall.loads.contains(&at);
        Ok((self.s.rtas_heap_handle(self.cur, index, per_lane), inside))
    }

    /// The block and index of the instruction at `offset`.
    pub(super) fn load_site(&self, offset: usize) -> Result<(usize, usize), Why> {
        self.x
            .p
            .blocks
            .iter()
            .enumerate()
            .find_map(|(b, block)| block.insts.iter().position(|i| i.machine.offset == offset).map(|i| (b, i)))
            .ok_or("a ray-query site's structure view load is gone")
    }

    /// The values of the registers of `needs` for the committed hit of query `rq`, in the
    /// order `sites::hostdata` lays them out: whether the lane has its triangle's copy, the
    /// three positions, the matrix. 0 where `hit` is false. The committed getters and the
    /// host's buffers are read behind `hit`; the copy is followed only where the instance
    /// array names one that holds the hit's geometry and primitive. Ends in a block of its own.
    pub(super) fn hit_data(&mut self, s: Synthetic, needs: Needs, hit: V, rq: V) -> Result<Vec<V>, Why> {
        let entry = self.cur;
        let (read, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(entry, Term::CondBr(hit, read, join));
        self.cur = read;
        let zero = self.s.m.i32(0);
        // (of each block that comes to `join`: the values it brings)
        let mut into: Vec<(usize, Vec<V>)> = Vec::new();
        let count = usize::from(needs.regs());
        into.push((entry, vec![zero; count]));
        let matrix = if needs.matrix { self.committed_matrix(rq) } else { Vec::new() };
        if needs.positions {
            // (the instance array of the structure slot the trace takes; a heap's structure has none)
            let k = self.rtas_slot(s.site).map_err(|_| "the vertex positions of a structure picked from the heap")?;
            let none = [vec![zero; 10], matrix.clone()].concat();
            let i32t = self.s.t.i32;
            // (CommittedInstanceIndex, CommittedGeometryIndex, CommittedPrimitiveIndex)
            let [instance, geometry, primitive] =
                [207, 209, 210].map(|op| self.s.op(self.cur, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, op, &[rq]));
            let array = self.s.root_uav_handle(SLOT_INSTANCES + k as u8);
            let pool = self.s.root_uav_handle(SLOT_POOL);
            let (four, eight, one) = (self.s.m.i32(4), self.s.m.i32(8), self.s.m.i32(1));
            let at = self.s.m.bin(self.cur, Bin::Mul, instance, four);
            let copy = self.pool_load(array, at, 1)[0];
            let empty = self.s.m.i32(NONE);
            let named = self.s.m.cmp(self.cur, pred::NE, copy, empty);
            self.go_on(named, join, &none, &mut into);
            // the copy: its geometries G, each's first triangle, the triangles, then 36 bytes
            // a triangle
            let geometries = self.pool_load(pool, copy, 1)[0];
            let holds = self.s.m.cmp(self.cur, pred::IULT, geometry, geometries);
            self.go_on(holds, join, &none, &mut into);
            let c = self.cur;
            let word = self.s.m.bin(c, Bin::Mul, geometry, four);
            let word = self.s.m.bin(c, Bin::Add, copy, word);
            let word = self.s.m.bin(c, Bin::Add, word, four);
            let firsts = self.pool_load(pool, word, 2);
            let c = self.cur;
            let in_geometry = self.s.m.bin(c, Bin::Sub, firsts[1], firsts[0]);
            let holds = self.s.m.cmp(c, pred::IULT, primitive, in_geometry);
            self.go_on(holds, join, &none, &mut into);
            let c = self.cur;
            // copy + 4 (G + 2) + 36 (first + primitive)
            let head = self.s.m.bin(c, Bin::Mul, geometries, four);
            let head = self.s.m.bin(c, Bin::Add, head, eight);
            let head = self.s.m.bin(c, Bin::Add, copy, head);
            let triangle = self.s.m.bin(c, Bin::Add, firsts[0], primitive);
            let thirty_six = self.s.m.i32(36);
            let triangle = self.s.m.bin(c, Bin::Mul, triangle, thirty_six);
            let base = self.s.m.bin(c, Bin::Add, head, triangle);
            let mut values = vec![one];
            for vertex in 0..3 {
                let step = self.s.m.i32(12 * vertex);
                let at = self.s.m.bin(self.cur, Bin::Add, base, step);
                values.extend(self.pool_load(pool, at, 3));
            }
            values.extend(matrix);
            into.push((self.cur, values));
        } else {
            into.push((self.cur, matrix));
        }
        self.s.m.terminate(self.cur, Term::Br(join));
        self.cur = join;
        let i32t = self.s.t.i32;
        Ok((0..count)
            .map(|n| {
                let phi = self.s.m.phi(join, i32t);
                self.s.m.set_phi(phi, into.iter().map(|(from, values)| (values[n], *from)).collect());
                phi
            })
            .collect())
    }

    /// Ends the current block: to a new one where `yes` (which becomes the current), else to
    /// `join` with `else_values`.
    fn go_on(&mut self, yes: V, join: usize, else_values: &[V], into: &mut Vec<(usize, Vec<V>)>) {
        let next = self.s.m.new_block();
        self.s.m.terminate(self.cur, Term::CondBr(yes, next, join));
        into.push((self.cur, else_values.to_vec()));
        self.cur = next;
    }

    /// `dwords` (1 to 4) from byte `at` of the raw buffer `handle`, in the current block.
    fn pool_load(&mut self, handle: V, at: V, dwords: u32) -> Vec<V> {
        let iu = self.s.m.undef(self.s.t.i32);
        let mask = self.s.m.i8((1u8 << dwords) - 1);
        let align = self.s.m.i32(4);
        let loaded = self.s.op(self.cur, "rawBufferLoad.f32", Attr::ReadOnly, self.s.t.res_ret, 139, &[handle, at, iu, mask, align]);
        (0..dwords)
            .map(|k| {
                let f = self.s.m.extract(self.cur, loaded, k);
                self.as_int(f)
            })
            .collect()
    }

    /// CommittedObjectToWorld3x4, row by row, as dwords.
    fn committed_matrix(&mut self, rq: V) -> Vec<V> {
        let f32t = self.s.t.f32;
        let mut out = Vec::with_capacity(12);
        for row in 0..3 {
            for column in 0..4 {
                let (row, column) = (self.s.m.i32(row), self.s.m.i8(column));
                let v = self.s.op(self.cur, "rayQuery_StateMatrix.f32", Attr::ReadOnly, f32t, 188, &[rq, row, column]);
                out.push(self.as_int(v));
            }
        }
        out
    }
}
