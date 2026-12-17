//! Store marks (`VICTORY_STORE_MARKS=1`): a program that stores to buffer views says which 64 KiB
//! pieces of the host's copies of title memory it wrote, so that the compare on the card (which
//! hashes every piece a flight may have written) can leave the others out.
//!
//! What a marked program does: after each store or atomic to a buffer view it writes a dword of 1
//! to the marks' buffer, at the number of the piece the store lies in
//! (`origin + ((skew + byte) >> 16)`, the host gives `origin` and `skew` per view when it binds).
//! A store that lies in two pieces marks both. A store out of its view is dropped by the card and
//! its mark may land on another piece, which only costs that piece a compare.
//!
//! When a program is marked: only if every store it can make is one of those, through a view whose
//! place in the host's copies the host can tell (a root view, or a table entry at a fixed place).
//! A program with any other store form (by address, typed or format stores, scalar stores, views
//! picked by a computed index or joined from several descriptors, a spilled user-data table, code
//! that does not decode) is translated as without the switch, byte for byte, and has no
//! [`USER_MARK_SLOT`] user-data dword: that is how the host knows it is not marked, and keeps its
//! flights declared for the compare as before.

use std::cell::Cell;

use super::{Lower, V};
use crate::emit::bitcode::{Attr, Bin, Term, pred};
use crate::emit::shader::{Shader, USER_MARK_ELEMENT, USER_MARK_ORIGIN, USER_MARK_SLOT, flags};
use crate::native::{HwStage, NativeProgram, ResourceType, RootType};
use crate::resource::Source;

/// Whether programs are translated with marks (`VICTORY_STORE_MARKS=1`; off by default, read
/// once). The shader cache keys on it while it is on.
pub fn asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STORE_MARKS").is_some_and(|v| v == "1"))
}

/// `VICTORY_STORE_MARKS_TYPED=1`: see `emit::store_marks_typed`.
pub fn typed_asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| asked() && std::env::var_os("VICTORY_STORE_MARKS_TYPED").is_some_and(|v| v == "1"))
}

/// Opt-in only, with a distinct shader cache key.
pub fn coalesce_asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| asked() && std::env::var_os("VICTORY_STORE_MARKS_WAVE_COALESCE").is_some_and(|v| v == "1"))
}

/// A physical wave may contain only a subset of the guest lanes. This
/// operation needs precisely that subset, not the guest wave's numbering.
/// All participating lanes write literal 1 through the same private,
/// host-bound marks handle. No reader clears it until the ordered compare.
/// If all byte addresses agree, one active lane writes the same union of
/// marks. Otherwise retain every original store. Rejoin before the next
/// guest operation. Never move a store across a guest guard or barrier.
fn emit_mark_store(s: &mut Shader, c: usize, args: [V; 9], coalesce: bool) -> usize {
    let byte = args[1];
    let (body, join) = if coalesce {
        s.flags |= flags::WAVE_OPS;
        let i1t = s.t.i1;
        let same = s.op(c, "waveActiveAllEqual.i32", Attr::NoUnwind, i1t, 115, &[byte]);
        let first = s.op(c, "waveIsFirstLane", Attr::NoUnwind, i1t, 110, &[]);
        let yes = s.m.bool(true);
        let store = s.m.select(c, same, first, yes);
        let (body, join) = (s.m.new_block(), s.m.new_block());
        s.m.terminate(c, Term::CondBr(store, body, join));
        (body, Some(join))
    } else {
        (c, None)
    };
    s.op(body, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &args);
    if let Some(join) = join {
        s.m.terminate(body, Term::Br(join));
        join
    } else {
        body
    }
}

thread_local! {
    /// This thread is translating with marks.
    static ON: Cell<bool> = const { Cell::new(false) };
    /// A store of the program being translated has no mark: the program is not marked. Why, the
    /// first reason found (the census of what is left unmarked, `last_why`).
    static INCOMPLETE: Cell<Option<&'static str>> = const { Cell::new(None) };
    /// Why the last program this thread translated with marks is not marked (`None`: it is).
    static LAST_WHY: Cell<Option<&'static str>> = const { Cell::new(None) };
    /// Every class of store found in the program being translated that has no mark, and the same
    /// for the last program translated.
    static ALL: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
    static LAST_ALL: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Every class of unmarked store of the program this thread translated last with marks, for the
/// census (`last_why` names the first).
pub fn last_all() -> Vec<&'static str> {
    LAST_ALL.with(|a| a.borrow().clone())
}

/// Why the program this thread translated last with marks (`with`) came out unmarked, a short
/// class name; `None` if it is marked. For the census (`VICTORY_STORE_MARKS_CENSUS`, the offline
/// translate tool): it changes nothing in the translation.
pub fn last_why() -> Option<&'static str> {
    LAST_WHY.get()
}

// Only the externally visible census is transactional across the outer
// recovery retry. Each attempt still runs the existing with()/fallback.
pub(in crate::emit) fn snapshot_last() -> (Option<&'static str>, Vec<&'static str>) {
    (last_why(), last_all())
}

pub(in crate::emit) fn restore_last((why, all): (Option<&'static str>, Vec<&'static str>)) {
    LAST_WHY.set(why);
    LAST_ALL.with(|a| *a.borrow_mut() = all);
}

fn on() -> bool {
    ON.get()
}

/// Runs `translate` with marks on, and says whether every store the program can make has its
/// mark.
pub(in crate::emit) fn with<R>(translate: impl FnOnce() -> R) -> (R, bool) {
    let before = (ON.replace(true), INCOMPLETE.replace(None));
    ALL.with(|a| a.borrow_mut().clear());
    let result = translate();
    let why = INCOMPLETE.replace(before.1);
    LAST_WHY.set(why);
    LAST_ALL.with(|l| ALL.with(|a| std::mem::swap(&mut *l.borrow_mut(), &mut *a.borrow_mut())));
    ON.set(before.0);
    (result, why.is_none())
}

fn incomplete(why: &'static str) {
    ALL.with(|a| {
        let mut a = a.borrow_mut();
        if !a.contains(&why) {
            a.push(why);
        }
    });
    if INCOMPLETE.get().is_none() {
        INCOMPLETE.set(Some(why));
    }
}

/// `None` if no instruction of `native` can store to a buffer but through a buffer instruction that
/// [`Lower::mark_written`] covers; else the class of the first that can.
fn uncovered_code(native: &NativeProgram) -> Vec<&'static str> {
    use crate::gfx10::{Encoding, decode};
    if crate::spill::is_spilled(native) {
        return vec!["spilled user data"];
    }
    let Ok(code) = decode(&native.code) else {
        return vec!["code does not decode"];
    };
    let mut why: Vec<&'static str> = Vec::new();
    code.iter().for_each(|i| {
        // A whitelist: an encoding is allowed only where this file knows what it can write.
        let alu = matches!(
            i.encoding,
            Encoding::Sop1 | Encoding::Sop2 | Encoding::Sopk | Encoding::Sopc | Encoding::Sopp | Encoding::Vop1 | Encoding::Vop2 | Encoding::Vopc | Encoding::Vop3 | Encoding::Vop3p | Encoding::Vintrp | Encoding::Exp
        );
        let Some(name) = i.name() else {
            // (An instruction outside the table: it may be any.)
            if !(alu && i.encoding != Encoding::Exp) {
                why.push("instruction outside the table");
            }
            return;
        };
        let writes = name.contains("store") || name.contains("atomic");
        let bad: Option<&'static str> = match i.encoding {
            // Buffer stores of dwords and below, and buffer atomics: marked by the lowering.
            Encoding::Mubuf => {
                // (A typed store of a buffer view: marked by the element size the host gives, with
                // `VICTORY_STORE_MARKS_TYPED=1`.)
                let typed = typed_asked() && name.starts_with("buffer_store_format_") && !name.contains("lds");
                let ok = !writes || typed || (name.starts_with("buffer_store_") && !name.contains("format") && !name.contains("lds")) || name.starts_with("buffer_atomic_");
                (!ok).then_some(if name.contains("format") { "typed (format) buffer store" } else { "buffer store to lds" })
            }
            // Typed buffer stores, scalar stores and flat, global and scratch stores or atomics
            // reach memory the marks do not name.
            Encoding::Mtbuf => writes.then_some("typed (mtbuf) buffer store"),
            Encoding::Smem => writes.then_some("scalar memory store"),
            Encoding::Flat => writes.then_some("flat store"),
            Encoding::Global => writes.then_some("global store (by address)"),
            Encoding::Scratch => writes.then_some("scratch store"),
            // LDS only; the forms that reach the global data share (counters, append, ordered
            // count, wave sync) are not marked.
            Encoding::Ds => (name.contains("gds") || name.contains("gws") || name.contains("append") || name.contains("consume") || name.contains("ordered")).then_some("global data share"),
            // Image stores and atomics write textures: an image descriptor is a texture's, and
            // no compared copy is a texture (copies are of buffers, `Shadow`); a typed buffer
            // goes through the Mtbuf and Mubuf forms above.
            Encoding::Mimg => None,
            Encoding::Sop1 => matches!(name, "s_setpc_b64" | "s_swappc_b64").then_some("indirect jump"),
            _ => (!alu).then_some("encoding outside the whitelist"),
        };
        if let Some(w) = bad
            && !why.contains(&w)
        {
            why.push(w);
        }
    });
    why
}

/// Called when the lowering of a program begins: a program with a store this file does not cover
/// is not marked.
pub(super) fn begin(native: &NativeProgram) {
    if on() {
        for why in uncovered_code(native) {
            incomplete(why);
        }
    }
}

impl Lower<'_> {
    /// The place the host finds a view by (`slot`, `dword`) for the buffer descriptor `src`, if it
    /// can tell it: a table entry at a fixed place of a table, or a root view.
    fn mark_binding(&self, src: &Source) -> Option<(u8, u32)> {
        let layout = &self.x.native.layout;
        match src {
            Source::Loaded { .. } => {
                let (param, byte) = self.entry(src)?;
                let rp = *layout.get(param)?;
                let used = self.used_kind(src)?;
                (rp.root == RootType::Table && byte % 32 == 0 && used.kind == ResourceType::Uav && used.dwords == 4)
                    .then_some((rp.slot, byte / 4))
            }
            Source::Built { address, .. } => {
                let rp = *layout.get(address.param)?;
                let used = self.x.native.used.iter().find(|u| u.user_data == rp.user_data)?;
                (rp.root == RootType::Descriptor && used.kind == ResourceType::Uav).then_some((rp.slot, 0))
            }
            _ => None,
        }
    }

    /// The two words ([`USER_MARK_ORIGIN`], and `+ 1`) of the view `src` for the store being made. For
    /// a view the program picks between by control flow (a phi) or by a condition (a select of two),
    /// the words of each choice are joined the way the descriptor is (`descriptor_phi`, `handle`):
    /// the store marks through the view it stores through. `None`: some choice has no place the host
    /// can tell, or the join cannot be made as the descriptor's was.
    fn mark_words(&mut self, src: &Source, depth: u32) -> Option<(V, V)> {
        match src {
            Source::Phi { block, args } if depth > 0 => {
                let p = self.x.p;
                let (mut origins, mut skews) = (Vec::new(), Vec::new());
                for (&q, arg) in p.blocks[*block].preds.iter().zip(args) {
                    if self.block[q].is_none() {
                        continue;
                    }
                    let tail = self.tail[q]?;
                    let at = self.edges.get(&(q, *block)).copied().unwrap_or(tail);
                    // (The words are read in the entry block: they are there at every edge.)
                    let (o, s) = self.mark_words(arg, depth - 1)?;
                    origins.push((o, at));
                    skews.push((s, at));
                }
                let join = self.block[*block]?;
                let i32t = self.s.t.i32;
                let (po, ps) = (self.s.m.phi(join, i32t), self.s.m.phi(join, i32t));
                self.s.m.set_phi(po, origins);
                self.s.m.set_phi(ps, skews);
                Some((po, ps))
            }
            Source::Select { scc, args } => {
                let [a @ Source::Loaded { .. }, b @ Source::Loaded { .. }] = &args[..] else {
                    return None;
                };
                let cond = match self.get(*scc).ok()? {
                    super::Val::Bit(x) => x,
                    _ => return None,
                };
                let (oa, sa) = self.mark_words(a, 0)?;
                let (ob, sb) = self.mark_words(b, 0)?;
                let c = self.cur;
                Some((self.s.m.select(c, cond, oa, ob), self.s.m.select(c, cond, sa, sb)))
            }
            _ => {
                let (slot, dword) = self.mark_binding(src)?;
                Some((
                    self.host_word(RootType::Other(USER_MARK_ORIGIN), slot, dword),
                    self.host_word(RootType::Other(USER_MARK_ORIGIN + 1), slot, dword),
                ))
            }
        }
    }

    /// Why [`Self::mark_binding`] finds no place for `src` (for the census of what is left
    /// unmarked).
    fn binding_why(&self, src: &Source) -> &'static str {
        let layout = &self.x.native.layout;
        match src {
            Source::Loaded { .. } => {
                let Some((param, byte)) = self.entry(src) else {
                    return "store through a view loaded from a place that is not a fixed table entry";
                };
                let Some(rp) = layout.get(param) else {
                    return "store through a view of a parameter outside the layout";
                };
                if rp.root != RootType::Table {
                    return "store through a loaded view of a root parameter that is not a table";
                }
                let Some(used) = self.used_kind(src) else {
                    return "store through a table view the used-resource list does not name";
                };
                if used.kind != ResourceType::Uav {
                    return "store through a table view used as other than unordered access";
                }
                if used.dwords != 4 {
                    return "store through a table view whose descriptor is not 4 dwords";
                }
                if byte % 32 != 0 {
                    return "store through a table view not at a multiple of 32 bytes";
                }
                "store through a table view (unclassed)"
            }
            Source::Built { .. } => "store through a view built from an address that is not a root view",
            Source::Phi { .. } => "store through a view chosen by control flow (phi)",
            Source::Select { .. } => "store through a view chosen by a scalar condition (select)",
            Source::Lanes { .. } => "store through a view picked per lane by a lane mask",
            Source::LanePhi { .. } => "store through a view that differs per lane by control flow",
            Source::Fetched { .. } => "store through a view fetched per lane from memory (a computed index)",
            Source::Constant(_) => "store through a constant descriptor",
        }
    }

    /// Only a fixed view and a provably defined offset can use the physical
    /// vote. An undef address must not contaminate a vote and suppress another
    /// lane's valid mark. No phi/selected descriptor, unknown load, arbitrary
    /// shift, floating conversion or paired-wave translation is admitted.
    fn mark_coalesces(&self, src: &Source, offset: Option<V>) -> bool {
        coalesce_asked()
            && self.x.native.stage == HwStage::Cs
            && !self.x.native.wave64
            && super::host_nvidia()
            && super::host_max_wave() == 32
            && !super::PAIRED.get()
            && self.mark_binding(src).is_some()
            && offset.is_none_or(|v| self.s.m.defined_mark_offset(v))
    }

    /// A store or atomic of `bytes` bytes at byte `at` of the view `src` is made: marks the
    /// pieces it lies in (in the block being made, inside the store's guard). Without marks on,
    /// nothing.
    pub(super) fn mark_written(&mut self, src: &Source, at: V, bytes: u32) {
        if !on() {
            return;
        }
        let coalesce = self.mark_coalesces(src, Some(at));
        let Some((origin, skew)) = self.mark_words(src, 8) else {
            incomplete(self.binding_why(src));
            return;
        };
        let view = self.host_word(RootType::Other(USER_MARK_SLOT), 0, 0);
        let c = self.cur;
        let handle = self.s.heap_handle(c, view, false, false, (11 | 0x1000, 0));
        let iu = self.s.m.undef(self.s.t.i32);
        let one = self.s.m.i32(1);
        let (k16, k4) = (self.s.m.i32(16), self.s.m.i32(2));
        // The first byte's piece, and the last byte's when the store has more than a byte and
        // that is another piece (a branch, taken by the few stores that cross one).
        let piece_of = |l: &mut Self, end: V| {
            let c = l.cur;
            let in_piece = l.s.m.bin(c, Bin::Add, skew, end);
            let piece = l.s.m.bin(c, Bin::LShr, in_piece, k16);
            l.s.m.bin(c, Bin::Add, origin, piece)
        };
        let first = piece_of(self, at);
        let last = (bytes > 1).then(|| {
            let c = self.cur;
            let k = self.s.m.i32(bytes - 1);
            let end = self.s.m.bin(c, Bin::Add, at, k);
            piece_of(self, end)
        });
        let store = |l: &mut Self, number: V| {
            let c = l.cur;
            let byte = l.s.m.bin(c, Bin::Shl, number, k4);
            let mask = l.s.m.i8(1);
            let align = l.s.m.i32(4);
            let args = [handle, byte, iu, one, iu, iu, iu, mask, align];
            l.cur = emit_mark_store(&mut l.s, c, args, coalesce);
        };
        store(self, first);
        if let Some(last) = last {
            let c = self.cur;
            let crosses = self.s.m.cmp(c, pred::NE, first, last);
            let at = self.begin_guarded(Some(crosses));
            store(self, last);
            self.end_guarded(at, &[]);
        }
    }

    /// A typed store (`buffer_store_format_*`, all channels of one element) at element `index`
    /// (`None`: 0) of the view `src` is made: marks the pieces the element lies in. The element's
    /// size is the host's word ([`USER_MARK_ELEMENT`]); only through a table entry at a fixed place
    /// (a root view is never typed). Without `VICTORY_STORE_MARKS_TYPED=1` the program is unmarked.
    pub(super) fn mark_written_typed(&mut self, src: &Source, index: Option<V>) {
        if !on() {
            return;
        }
        if !typed_asked() {
            incomplete("typed buffer store the lowering cannot mark");
            return;
        }
        let Some((slot, dword)) = self.mark_binding(src).filter(|_| matches!(src, Source::Loaded { .. })) else {
            incomplete(if matches!(src, Source::Loaded { .. }) { self.binding_why(src) } else { "typed store through a root view" });
            return;
        };
        let coalesce = self.mark_coalesces(src, index);
        let origin = self.host_word(RootType::Other(USER_MARK_ORIGIN), slot, dword);
        let skew = self.host_word(RootType::Other(USER_MARK_ORIGIN + 1), slot, dword);
        let element = self.host_word(RootType::Other(USER_MARK_ELEMENT), slot, dword);
        let view = self.host_word(RootType::Other(USER_MARK_SLOT), 0, 0);
        let c = self.cur;
        let handle = self.s.heap_handle(c, view, false, false, (11 | 0x1000, 0));
        let iu = self.s.m.undef(self.s.t.i32);
        let one = self.s.m.i32(1);
        let (k16, k4) = (self.s.m.i32(16), self.s.m.i32(2));
        // The element's first byte, and its last (a branch, taken by the few elements that cross
        // a piece).
        let first_byte = match index {
            Some(i) => self.s.m.bin(c, Bin::Mul, i, element),
            None => self.s.m.i32(0),
        };
        let piece_of = |l: &mut Self, end: V| {
            let c = l.cur;
            let in_piece = l.s.m.bin(c, Bin::Add, skew, end);
            let piece = l.s.m.bin(c, Bin::LShr, in_piece, k16);
            l.s.m.bin(c, Bin::Add, origin, piece)
        };
        let first = piece_of(self, first_byte);
        let last = {
            let c = self.cur;
            let end = self.s.m.bin(c, Bin::Add, first_byte, element);
            let k1 = self.s.m.i32(1);
            let end = self.s.m.bin(c, Bin::Sub, end, k1);
            piece_of(self, end)
        };
        let store = |l: &mut Self, number: V| {
            let c = l.cur;
            let byte = l.s.m.bin(c, Bin::Shl, number, k4);
            let mask = l.s.m.i8(1);
            let align = l.s.m.i32(4);
            let args = [handle, byte, iu, one, iu, iu, iu, mask, align];
            l.cur = emit_mark_store(&mut l.s, c, args, coalesce);
        };
        store(self, first);
        let c = self.cur;
        let crosses = self.s.m.cmp(c, pred::NE, first, last);
        let at = self.begin_guarded(Some(crosses));
        store(self, last);
        self.end_guarded(at, &[]);
    }

    /// The byte of a view a store reaches, for [`Self::mark_written`]: `off`, past `index`
    /// elements of `stride` bytes (a stride of 1: the index is the byte). Nothing is made without
    /// marks.
    pub(super) fn mark_offset(&mut self, index: Option<V>, off: V, stride: u32) -> V {
        let Some(index) = index.filter(|_| on()) else {
            return off;
        };
        let c = self.cur;
        let scaled = if stride > 1 {
            let k = self.s.m.i32(stride);
            self.s.m.bin(c, Bin::Mul, index, k)
        } else {
            index
        };
        self.s.m.bin(c, Bin::Add, scaled, off)
    }
}

#[cfg(test)]
mod coalesce_tests {
    use super::*;

    #[test]
    fn private_mark_vote_preserves_union_for_every_active_subset() {
        // Three possible piece numbers per lane and all active masks,
        // including a separately diverged crossing-piece write.
        for mut shape in 0..3usize.pow(5) {
            let mut pieces = [0u32; 5];
            for p in &mut pieces {
                *p = (shape % 3) as u32;
                shape /= 3;
            }
            for active in 0..32u32 {
                let lanes: Vec<_> = (0..5).filter(|i| active & (1 << i) != 0).collect();
                let original: std::collections::BTreeSet<_> = lanes.iter().map(|&i| pieces[i]).collect();
                let first = lanes.first().copied();
                let equal = original.len() <= 1;
                let kept: Vec<_> = lanes.iter().copied().filter(|&i| !equal || Some(i) == first).collect();
                let actual: std::collections::BTreeSet<_> = kept.iter().map(|&i| pieces[i]).collect();
                assert_eq!(original, actual);
                if !lanes.is_empty() && equal {
                    assert_eq!(kept.len(), 1);
                }
            }
        }
    }

    #[test]
    fn mark_offset_proof_refuses_undef_unknown_calls_and_overshifts() {
        let mut s = Shader::new(false);
        let c = s.entry;
        let i32t = s.t.i32;
        let id = s.op(c, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let four = s.m.i32(4);
        let offset = s.m.bin(c, Bin::Mul, id, four);
        assert!(s.m.defined_mark_offset(offset));
        let undef = s.m.undef(i32t);
        let bad = s.m.bin(c, Bin::Add, offset, undef);
        assert!(!s.m.defined_mark_offset(bad));
        let k32 = s.m.i32(32);
        let shift = s.m.bin(c, Bin::Shl, id, k32);
        assert!(!s.m.defined_mark_offset(shift));
        let dynamic_shift = s.m.bin(c, Bin::Shl, four, id);
        assert!(!s.m.defined_mark_offset(dynamic_shift));
        let other = s.op(c, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[id]);
        assert!(!s.m.defined_mark_offset(other));
    }

    #[cfg(windows)]
    #[test]
    fn mark_vote_dxil_validates_both_arms() {
        for coalesce in [false, true] {
            let mut s = Shader::new(false);
            s.threads = Some([32, 1, 1]);
            let c = s.entry;
            let id = s.op(c, "flattenedThreadIdInGroup.i32", Attr::ReadNone, s.t.i32, 96, &[]);
            let four = s.m.i32(4);
            let byte = s.m.bin(c, Bin::And, id, four);
            let handle = s.root_uav_handle(0);
            let iu = s.m.undef(s.t.i32);
            let one = s.m.i32(1);
            let mask = s.m.i8(1);
            let align = s.m.i32(4);
            let done = emit_mark_store(&mut s, c, [handle, byte, iu, one, iu, iu, iu, mask, align], coalesce);
            s.m.terminate(done, Term::Ret);
            let mut container = s.finish();
            use crate::emit::validator::Validator;
            if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
                v.validate(&mut container).expect("mark vote DXIL validation failed");
            }
        }
    }
}
