//! Copies between our memory and the title's that fail instead of faulting.
//!
//! Title memory may be unmapped, remapped or made read-only by the title's
//! other threads while we copy it, so copies went through the kernel
//! (`ReadProcessMemory`, `NtWriteVirtualMemory`), which reports a missing
//! page instead of faulting: some 35,000 calls a frame, each of which locks
//! the pages it copies, 39 ms of kernel time on the submitting thread alone.
//!
//! [`copy`] is one `rep movsb`. A fault in it is taken by the handler of
//! [`crate::watch`] (`on_write`, the first in the process), which opens a
//! block we guard ourselves and lets the copy go on, and otherwise sends it
//! to its failing exit. `VICTORY_SAFE_COPY=0`: through the kernel, as before.

use std::sync::OnceLock;

std::arch::global_asm!(
    ".globl victory_safe_copy",
    ".globl victory_safe_copy_at",
    ".globl victory_safe_copy_after",
    ".globl victory_safe_copy_failed",
    // rcx destination, rdx source, r8 bytes; eax: whether all were copied.
    // A leaf that leaves the stack alone (the two registers it must give
    // back are kept in volatile ones), so a stack walk through it works.
    "victory_safe_copy:",
    "mov r10, rsi",
    "mov r11, rdi",
    "mov rdi, rcx",
    "mov rsi, rdx",
    "mov rcx, r8",
    "victory_safe_copy_at:",
    "rep movsb",
    "victory_safe_copy_after:",
    "mov eax, 1",
    "mov rsi, r10",
    "mov rdi, r11",
    "ret",
    "victory_safe_copy_failed:",
    "xor eax, eax",
    "mov rsi, r10",
    "mov rdi, r11",
    "ret",
    ".globl victory_safe_copy_wide",
    ".globl victory_safe_copy_wide_at",
    ".globl victory_safe_copy_wide_after",
    ".globl victory_safe_copy_wide_failed",
    // rcx destination, rdx source, r8 bytes (at least 128, the two ranges
    // not overlapping); eax: whether all were copied. The same leaf as above
    // with 32-byte loads and stores, the stores aligned, a source line
    // prefetched 512 bytes ahead (a prefetch of a page that is not there
    // does not fault), and the last 128 bytes copied by a block of their own
    // over the end of the loop's: no loop for the tail. Only volatile
    // registers, so the failing exit has nothing to give back but the upper
    // halves of the vector registers.
    "victory_safe_copy_wide:",
    "lea r9, [rcx + r8]",
    "lea r10, [rdx + r8]",
    "victory_safe_copy_wide_at:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "mov eax, ecx",
    "and eax, 31",
    "mov r11d, 32",
    "sub r11, rax",
    "add rcx, r11",
    "add rdx, r11",
    "lea rax, [r9 - 128]",
    "cmp rcx, rax",
    "ja 3f",
    "2:",
    "prefetcht0 byte ptr [rdx + 512]",
    "prefetcht0 byte ptr [rdx + 576]",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovdqu ymm2, ymmword ptr [rdx + 64]",
    "vmovdqu ymm3, ymmword ptr [rdx + 96]",
    "vmovdqa ymmword ptr [rcx], ymm0",
    "vmovdqa ymmword ptr [rcx + 32], ymm1",
    "vmovdqa ymmword ptr [rcx + 64], ymm2",
    "vmovdqa ymmword ptr [rcx + 96], ymm3",
    "add rcx, 128",
    "add rdx, 128",
    "cmp rcx, rax",
    "jbe 2b",
    "3:",
    "vmovdqu ymm0, ymmword ptr [r10 - 128]",
    "vmovdqu ymm1, ymmword ptr [r10 - 96]",
    "vmovdqu ymm2, ymmword ptr [r10 - 64]",
    "vmovdqu ymm3, ymmword ptr [r10 - 32]",
    "vmovdqu ymmword ptr [r9 - 128], ymm0",
    "vmovdqu ymmword ptr [r9 - 96], ymm1",
    "vmovdqu ymmword ptr [r9 - 64], ymm2",
    "vmovdqu ymmword ptr [r9 - 32], ymm3",
    "victory_safe_copy_wide_after:",
    "vzeroupper",
    "mov eax, 1",
    "ret",
    "victory_safe_copy_wide_failed:",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl victory_safe_put",
    ".globl victory_safe_put_at",
    ".globl victory_safe_put_after",
    ".globl victory_safe_put_failed",
    // rcx destination, rdx what was there, r8 what is to be there, r9 blocks
    // of eight dwords: stores the dwords in which the two differ, and no
    // other byte. eax: whether all could be stored.
    "victory_safe_put:",
    "test r9, r9",
    "jz 4f",
    "vpcmpeqd ymm3, ymm3, ymm3",
    "2:",
    "vmovdqu ymm1, ymmword ptr [r8]",
    "vpcmpeqd ymm2, ymm1, ymmword ptr [rdx]",
    "vmovmskps eax, ymm2",
    "cmp eax, 255",
    "je 3f",
    "vpxor ymm2, ymm2, ymm3",
    "victory_safe_put_at:",
    "vpmaskmovd ymmword ptr [rcx], ymm2, ymm1",
    "victory_safe_put_after:",
    "nop",
    "3:",
    "add rcx, 32",
    "add rdx, 32",
    "add r8, 32",
    "dec r9",
    "jnz 2b",
    "vzeroupper",
    "4:",
    "mov eax, 1",
    "ret",
    "victory_safe_put_failed:",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl victory_safe_merge",
    ".globl victory_safe_merge_at",
    ".globl victory_safe_merge_after",
    ".globl victory_safe_merge_failed",
    // rcx title memory, rdx what the card holds, r8 what it held when last
    // looked at, r9 blocks of 32 bytes, fifth where the two counts go. Where
    // a byte of the second differs from the third, it goes into title memory
    // (as whole dwords, and only dwords that then differ from what is there)
    // and into the third; each block of title memory is read just before it
    // is written. rax: the blocks left when a page of title memory could not
    // be read or written (0: all done). The counts: blocks in which the
    // second and third differed, dwords stored in title memory.
    "victory_safe_merge:",
    "xor r10d, r10d",
    "xor r11d, r11d",
    "test r9, r9",
    "jz 6f",
    "vpcmpeqd ymm5, ymm5, ymm5",
    "2:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vpcmpeqb ymm1, ymm0, ymmword ptr [r8]",
    "vpmovmskb eax, ymm1",
    "cmp eax, -1",
    "je 5f",
    "victory_safe_merge_at:",
    "vmovdqu ymm2, ymmword ptr [rcx]",
    "vpblendvb ymm3, ymm0, ymm2, ymm1",
    "vpcmpeqd ymm4, ymm3, ymm2",
    "vmovmskps eax, ymm4",
    "xor eax, 255",
    "jz 4f",
    "cmp eax, 255",
    "je 3f",
    "vpxor ymm4, ymm4, ymm5",
    "vpmaskmovd ymmword ptr [rcx], ymm4, ymm3",
    "jmp 7f",
    "3:",
    "vmovdqu ymmword ptr [rcx], ymm3",
    "victory_safe_merge_after:",
    "7:",
    "popcnt eax, eax",
    "add r11, rax",
    "4:",
    "inc r10",
    "vmovdqu ymmword ptr [r8], ymm0",
    "5:",
    "add rcx, 32",
    "add rdx, 32",
    "add r8, 32",
    "dec r9",
    "jnz 2b",
    "6:",
    "victory_safe_merge_failed:",
    "vzeroupper",
    "mov rax, qword ptr [rsp + 40]",
    "mov qword ptr [rax], r10",
    "mov qword ptr [rax + 8], r11",
    "mov rax, r9",
    "ret",
    ".globl victory_safe_merge_newer",
    ".globl victory_safe_merge_newer_at",
    ".globl victory_safe_merge_newer_after",
    ".globl victory_safe_merge_newer_failed",
    // Fused LAND_NEWER merge over 32-byte aligned blocks:
    // rcx title memory, rdx card bytes, r8 held bytes, r9 blocks of 32 bytes,
    // [rsp+40] counts [blocks_written, dwords_written, dwords_kept].
    // For each dword where card != held: if title == held, writes card to title
    // and held; if title != held (conflict), keeps both title and held and
    // counts the dword in counts[2]. Blocks where card == held skip title
    // completely.
    "victory_safe_merge_newer:",
    "xor r10d, r10d",
    "xor r11d, r11d",
    "test r9, r9",
    "jz 6f",
    "2:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm5, ymmword ptr [r8]",
    "vpcmpeqd ymm1, ymm0, ymm5",
    "vmovmskps eax, ymm1",
    "xor eax, 255",
    "jz 5f",
    "victory_safe_merge_newer_at:",
    "vmovdqu ymm2, ymmword ptr [rcx]",
    "vpcmpeqd ymm3, ymm2, ymm5",
    "vpandn ymm4, ymm1, ymm3",
    // Where the title holds the card's dword already, nothing is stored there and `held` takes it: left behind, the
    // next new dword of the card's would read as a write of the title's and never land.
    "vpcmpeqd ymm2, ymm2, ymm0",
    "vpandn ymm2, ymm1, ymm2",
    "vpor ymm2, ymm2, ymm4",
    "vmovmskps eax, ymm4",
    "test eax, eax",
    "jz 4f",
    "cmp eax, 255",
    "je 3f",
    "vpmaskmovd ymmword ptr [rcx], ymm4, ymm0",
    "jmp 7f",
    "3:",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "victory_safe_merge_newer_after:",
    "7:",
    "inc r10",
    "popcnt eax, eax",
    "add r11, rax",
    "4:",
    "vmovmskps eax, ymm2",
    "test eax, eax",
    "jz 8f",
    "vpblendvb ymm5, ymm5, ymm0, ymm2",
    "vmovdqu ymmword ptr [r8], ymm5",
    "popcnt eax, eax",
    "shl rax, 32",
    "sub r11, rax",
    "8:",
    "vmovmskps eax, ymm1",
    "xor eax, 255",
    "popcnt eax, eax",
    "shl rax, 32",
    "add r11, rax",
    "5:",
    "add rcx, 32",
    "add rdx, 32",
    "add r8, 32",
    "dec r9",
    "jnz 2b",
    "6:",
    "victory_safe_merge_newer_failed:",
    "vzeroupper",
    "mov rax, qword ptr [rsp + 40]",
    "mov qword ptr [rax], r10",
    "mov r10d, r11d",
    "mov qword ptr [rax + 8], r10",
    "shr r11, 32",
    "mov qword ptr [rax + 16], r11",
    "mov rax, r9",
    "ret",
    ".globl victory_safe_changed",
    ".globl victory_safe_changed_at",
    ".globl victory_safe_changed_after",
    ".globl victory_safe_changed_failed",
    // rcx title memory, rdx what was last seen there, r8 records of 32
    // bytes, r9 a bit per record (zeroed by the caller): each record of
    // title memory is read once; where it differs from the one last seen it
    // goes over that one, and then its bit is set. eax: whether all could
    // be read (where one could not, those before it are done).
    "victory_safe_changed:",
    "xor r10d, r10d",
    "test r8, r8",
    "jz 3f",
    "2:",
    "victory_safe_changed_at:",
    "vmovdqu ymm0, ymmword ptr [rcx]",
    "victory_safe_changed_after:",
    "vpcmpeqb ymm1, ymm0, ymmword ptr [rdx]",
    "vpmovmskb eax, ymm1",
    "cmp eax, -1",
    "je 4f",
    "vmovdqu ymmword ptr [rdx], ymm0",
    "bts qword ptr [r9], r10",
    "4:",
    "add rcx, 32",
    "add rdx, 32",
    "inc r10",
    "cmp r10, r8",
    "jb 2b",
    "3:",
    "vzeroupper",
    "mov eax, 1",
    "ret",
    "victory_safe_changed_failed:",
    "vzeroupper",
    "xor eax, eax",
    "ret",
);

unsafe extern "system" {
    fn victory_safe_copy(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn victory_safe_copy_at();
    fn victory_safe_copy_after();
    fn victory_safe_copy_failed();
    fn victory_safe_copy_wide(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn victory_safe_copy_wide_at();
    fn victory_safe_copy_wide_after();
    fn victory_safe_copy_wide_failed();
    fn victory_safe_put(dst: *mut u8, was: *const u8, now: *const u8, blocks: usize) -> u32;
    fn victory_safe_put_at();
    fn victory_safe_put_after();
    fn victory_safe_put_failed();
    fn victory_safe_merge(title: *mut u8, now: *const u8, held: *mut u8, blocks: usize, counts: *mut [u64; 2]) -> usize;
    fn victory_safe_merge_at();
    fn victory_safe_merge_after();
    fn victory_safe_merge_failed();
    fn victory_safe_merge_newer(title: *mut u8, now: *const u8, held: *mut u8, blocks: usize, counts: *mut [u64; 3]) -> usize;
    fn victory_safe_merge_newer_at();
    fn victory_safe_merge_newer_after();
    fn victory_safe_merge_newer_failed();
    fn victory_safe_changed(title: *const u8, seen: *mut u8, records: usize, bits: *mut u64) -> u32;
    fn victory_safe_changed_at();
    fn victory_safe_changed_after();
    fn victory_safe_changed_failed();
}

/// The records of 32 bytes at `title` (`records` of them) that differ from
/// those in `seen`: each is read once, goes over the one in `seen`, and gets
/// its bit in `bits` (record n: bit n % 64 of word n / 64). False if a page
/// of title memory could not be read: then the records before it are done,
/// and the others are as they were.
///
/// # Safety
/// `seen` holds `records * 32` bytes of ours that nothing else reads or
/// writes meanwhile, and `bits` at least `records.div_ceil(64)` words, all
/// 0; `title` is as [`copy`]'s source. [`on`] must have been asked.
pub(crate) unsafe fn changed(title: *const u8, seen: *mut u8, records: usize, bits: &mut [u64]) -> bool {
    assert!(bits.len() >= records.div_ceil(64));
    // SAFETY: a fault reading title memory leaves through the failing exit
    // ([`failing_exit`]); the rest is the caller's.
    unsafe { victory_safe_changed(title, seen, records, bits.as_mut_ptr()) != 0 }
}

/// What [`merge`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Merged {
    /// Blocks of 32 bytes in which the card's bytes were new.
    pub(crate) new: u64,
    /// Dwords stored in title memory.
    pub(crate) dwords: u64,
    /// Whether title memory could be read and written wherever it had to be.
    pub(crate) there: bool,
}

/// What shaders wrote goes into title memory: every byte of `now` that
/// differs from the one in `held` goes to `title` and into `held`, every
/// other byte of both stays as it is. Title memory is read 32 bytes at a
/// time, each just before what changes of them is stored, and only the
/// dwords that change are stored (at ends that are no dword's, bytes): the
/// title's own threads may be writing those beside them.
///
/// Where title memory cannot be read or written, the rest of `held` takes
/// `now` if `take` says so (the caller has the card's bytes nowhere else),
/// else it stays.
///
/// # Safety
/// `now` and `held` are `len` bytes of ours, not overlapping, that nothing
/// else writes (but for `now` the card: it is read once); `title` is as
/// [`copy`]'s. The stretch lies in one page of 4 KiB of title memory. [`on`]
/// must have been asked.
pub(crate) unsafe fn merge(title: *mut u8, now: *const u8, held: *mut u8, len: usize, take: bool) -> Merged {
    let mut out = Merged { there: true, ..Merged::default() };
    let mut at = 0;
    while at < len {
        let address = title.addr() + at;
        let left = len - at;
        if !address.is_multiple_of(4) || left < 4 {
            // A dword only partly in the stretch: its bytes one by one.
            // SAFETY: inside the stretch.
            unsafe {
                let byte = now.add(at).read_volatile();
                let mut there = 0u8;
                if byte != held.add(at).read() {
                    out.new += 1;
                    let mut ok = copy(&mut there, title.add(at), 1);
                    if ok && there != byte {
                        ok = copy(title.add(at), &byte, 1);
                        out.dwords += u64::from(ok);
                    }
                    out.there &= ok;
                    if ok || take {
                        held.add(at).write(byte);
                    }
                }
            }
            at += 1;
            continue;
        }
        let into = address % 32;
        let mut counts = [0u64; 2];
        if into != 0 || left < 32 {
            // Part of a block: in a block of its own, equal beside the part.
            let n = (32 - into).min(left) & !3;
            let (mut new, mut old) = ([0u8; 32], [0u8; 32]);
            // SAFETY: inside the stretch; the block of title memory around
            // it lies in the same page, and nothing of it outside the part
            // is stored (the two arrays are equal there).
            unsafe {
                std::ptr::copy_nonoverlapping(now.add(at), new.as_mut_ptr().add(into), n);
                std::ptr::copy_nonoverlapping(held.add(at), old.as_mut_ptr().add(into), n);
                let stuck = victory_safe_merge(title.wrapping_add(at).wrapping_sub(into), new.as_ptr(), old.as_mut_ptr(), 1, &mut counts);
                out.there &= stuck == 0;
                let from = if stuck != 0 && take { new.as_ptr() } else { old.as_ptr() };
                std::ptr::copy_nonoverlapping(from.add(into), held.add(at), n);
            }
            at += n;
        } else {
            let blocks = left / 32;
            // SAFETY: whole blocks of the stretch.
            let stuck = unsafe { victory_safe_merge(title.add(at), now.add(at), held.add(at), blocks, &mut counts) };
            if stuck != 0 {
                out.there = false;
                if take {
                    let from = at + (blocks - stuck) * 32;
                    // SAFETY: the blocks that were not done.
                    unsafe { std::ptr::copy_nonoverlapping(now.add(from), held.add(from), stuck * 32) };
                }
            }
            at += blocks * 32;
        }
        out.new += counts[0];
        out.dwords += counts[1];
    }
    out
}

/// The aligned whole-block path of `merge`, also returning the exact byte
/// prefix traversed before a fault. The assembly advances its remaining
/// block count only after either finding equal card/held bytes or completing
/// the title operation and updating held. The faulting block is NOT in the
/// prefix (even if a faulting store partially changed title memory).
///
/// # Safety
/// As `merge`: owned, disjoint inputs, safe-copy installed. Title and length
/// must be 32-byte aligned, so no block crosses a kernel page (the aligned
/// routine can also span several pages, without partial head/tail blocks).
/// For cursor
/// reuse, the card bytes must be immutable and held exclusively owned until
/// all retries finish. This routine does not certify any title memory state.
pub(crate) unsafe fn merge_aligned_progress(title: *mut u8, now: *const u8, held: *mut u8, len: usize, take: bool) -> (Merged, usize) {
    debug_assert!(title.addr().is_multiple_of(32) && len.is_multiple_of(32));
    let blocks = len / 32;
    let mut counts = [0u64; 2];
    // SAFETY: caller owns the aligned whole blocks; the same fault-recovery
    // entry and exit as the legacy merge are used.
    let stuck = unsafe { victory_safe_merge(title, now, held, blocks, &mut counts) };
    let completed = (blocks - stuck) * 32;
    if stuck != 0 && take {
        // SAFETY: exactly the same unfinished suffix the legacy path takes.
        unsafe { std::ptr::copy_nonoverlapping(now.add(completed), held.add(completed), stuck * 32) };
    }
    (Merged { new: counts[0], dwords: counts[1], there: stuck == 0 }, completed)
}

/// Fused single-pass `LAND_NEWER` merge over 32-byte aligned whole blocks.
///
/// For each dword where `now != held`: if `title == held`, writes `now` to
/// `title` and `held`; if `title == now`, `held` alone takes it (the title has
/// it already); else (a concurrent title write) keeps both `title` and `held`
/// unchanged and counts it in the returned `kept` dword total. Blocks where
/// `now == held` never read `title`.
///
/// # Safety
/// As `merge_aligned_progress`: owned, disjoint, 32-byte aligned inputs,
/// `len` a multiple of 32, and safe-copy installed.
pub(crate) unsafe fn merge_newer(title: *mut u8, now: *const u8, held: *mut u8, len: usize, take: bool) -> (Merged, u64) {
    debug_assert!(title.addr().is_multiple_of(32) && len.is_multiple_of(32));
    let blocks = len / 32;
    let mut counts = [0u64; 3];
    // SAFETY: caller owns the aligned whole blocks; faults on `title` exit
    // through `victory_safe_merge_newer_failed`.
    let stuck = unsafe { victory_safe_merge_newer(title, now, held, blocks, &mut counts) };
    if stuck != 0 && take {
        let completed = (blocks - stuck) * 32;
        // SAFETY: the unfinished suffix of `now` and `held`.
        unsafe { std::ptr::copy_nonoverlapping(now.add(completed), held.add(completed), stuck * 32) };
    }
    (Merged { new: counts[0], dwords: counts[1], there: stuck == 0 }, counts[2])
}

/// Whether the `len` bytes at `a` and `b` differ.
///
/// # Safety
/// Both are `len` bytes that can be read; the card may be writing them.
pub(crate) unsafe fn differ(a: *const u8, b: *const u8, len: usize) -> bool {
    use std::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_or_si256, _mm256_setzero_si256, _mm256_testz_si256, _mm256_xor_si256};
    /// # Safety
    /// [`differ`]'s; the processor has AVX2 (as the code above assumes).
    #[target_feature(enable = "avx2")]
    unsafe fn blocks(a: *const u8, b: *const u8, n: usize) -> bool {
        let mut at = 0;
        while at < n {
            let mut any = _mm256_setzero_si256();
            for k in at..n.min(at + 4) {
                // SAFETY: block `k`, inside both.
                let (x, y) = unsafe {
                    (_mm256_loadu_si256(a.add(k * 32).cast::<__m256i>()), _mm256_loadu_si256(b.add(k * 32).cast::<__m256i>()))
                };
                any = _mm256_or_si256(any, _mm256_xor_si256(x, y));
            }
            if _mm256_testz_si256(any, any) == 0 {
                return true;
            }
            at += 4;
        }
        false
    }
    // SAFETY: the caller's.
    if unsafe { blocks(a, b, len / 32) } {
        return true;
    }
    // SAFETY: the bytes behind the blocks.
    (len / 32 * 32..len).any(|i| unsafe { a.add(i).read_volatile() != b.add(i).read_volatile() })
}

/// The smallest enclosing range of 128-byte groups containing every
/// difference between two immutable 4 KiB page slices. Like `differ`, stop
/// the forward scan at the first differing group; also look from the end.
/// No title-memory access: these are the completed fetch and its held bytes.
///
/// # Safety
/// Both pointers cover 4096 bytes; inputs stay unchanged for this comparison.
/// As for `differ`, the CPU supports AVX2.
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn immutable_page_edges(a: *const u8, b: *const u8) -> Option<(usize, usize)> {
    use std::arch::x86_64::*;
    #[target_feature(enable = "avx2")]
    unsafe fn differs(a: *const u8, b: *const u8, group: usize) -> bool {
        let mut any = _mm256_setzero_si256();
        for k in 0..4 {
            let at = group * 128 + k * 32;
            // SAFETY: every group is inside the two 4 KiB inputs.
            let (x, y) = unsafe {
                (_mm256_loadu_si256(a.add(at).cast()), _mm256_loadu_si256(b.add(at).cast()))
            };
            any = _mm256_or_si256(any, _mm256_xor_si256(x, y));
        }
        _mm256_testz_si256(any, any) == 0
    }
    // SAFETY: all group indices are in both pages, with AVX2 enabled.
    let first = (0..32).find(|&i| unsafe { differs(a, b, i) })?;
    // SAFETY: all group indices are in both pages, with AVX2 enabled.
    let last = ((first + 1)..32).rev().find(|&i| unsafe { differs(a, b, i) }).unwrap_or(first);
    Some((first * 128, (last + 1) * 128))
}

/// Puts `now` at `dst` where it differs from `was`, whole dwords (as `dst`
/// is aligned) and not a byte beside them: other threads may be writing
/// those. At the ends, single bytes of a dword only partly in the stretch.
/// False if a page could not be written; then some may have been.
///
/// # Safety
/// As [`copy`]'s.
pub(crate) unsafe fn put_changed(dst: *mut u8, was: &[u8], now: &[u8]) -> bool {
    assert_eq!(was.len(), now.len());
    let n = now.len();
    let head = dst.addr().wrapping_neg() & 3;
    let head = head.min(n);
    let blocks = (n - head) / 32;
    let tail = head + blocks * 32;
    let mut all = true;
    if blocks > 0 {
        // SAFETY: the two slices hold the blocks; the destination's faults
        // leave through the failing exit.
        all &= unsafe { victory_safe_put(dst.add(head), was[head..].as_ptr(), now[head..].as_ptr(), blocks) != 0 };
    }
    let single = |from: usize, to: usize| {
        let mut all = true;
        let mut i = from;
        while i < to {
            // A whole aligned dword, or the bytes there are of one.
            let len = (4 - (dst.addr() + i) % 4).min(to - i);
            if was[i..i + len] != now[i..i + len] {
                // SAFETY: inside the stretch.
                all &= unsafe { copy(dst.add(i), now[i..].as_ptr(), len) };
            }
            i += len;
        }
        all
    };
    all &= single(0, head);
    all &= single(tail, n);
    all
}

/// Whether copies are made here and not by the kernel.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_SAFE_COPY").is_none_or(|v| v != "0");
        if on {
            crate::watch::install();
        }
        on
    })
}

/// Copies `len` bytes. False if a page of the source cannot be read or one
/// of the destination cannot be written; then some of the bytes may have
/// been copied.
///
/// # Safety
/// Of the two ranges, what is not title memory must be valid, and no Rust
/// reference may cover the destination. [`on`] must have been asked.
pub(crate) unsafe fn copy(dst: *mut u8, src: *const u8, len: usize) -> bool {
    // SAFETY: the caller's.
    unsafe { copy_with(dst, src, len, wide()) }
}

/// Copies of at least this many bytes may go by the wide routine
/// ([`wide`]). Measured on this PC (single thread, source cold in memory,
/// pieces scattered): below 16 KiB `rep movsb` is as fast or faster into
/// cached memory, from 16 KiB the wide loop leads by 5 to 22 %.
const WIDE_MIN: usize = 16 << 10;

/// Whether copies of [`WIDE_MIN`] bytes and more are made by 32-byte vector
/// loads and stores and not by `rep movsb` (`VICTORY_COPY_AVX=1`; off by
/// default; read at every copy, so `VICTORY_AB=<s>,VICTORY_COPY_AVX` flips it
/// live). The same bytes land at the same places either way; only the order
/// in which they are written differs, and no reader looks at a copy while it
/// is being made (the rules in AGENTS.md: the title writes what the card
/// reads until the submission, and the copy is not looked at before).
pub(crate) fn wide() -> bool {
    crate::toggled_off!("VICTORY_COPY_AVX")
}

/// [`copy`], by the wide routine (`wide`) or by `rep movsb`. Ranges that
/// overlap are always copied by `rep movsb`, which goes forward byte by byte.
///
/// # Safety
/// As [`copy`]'s.
pub(crate) unsafe fn copy_with(dst: *mut u8, src: *const u8, len: usize, wide: bool) -> bool {
    if wide && len >= WIDE_MIN && dst.addr().abs_diff(src.addr()) >= len {
        // SAFETY: a fault on either side leaves through the failing exit
        // ([`failing_exit`]); the ranges do not overlap; the rest is the
        // caller's.
        return unsafe { victory_safe_copy_wide(dst, src, len) != 0 };
    }
    // SAFETY: a fault on either side leaves through the failing exit
    // ([`failing_exit`]); the rest is the caller's.
    unsafe { victory_safe_copy(dst, src, len) != 0 }
}

/// For the fault handler: where a fault at instruction `at` is to go on, if
/// it is [`copy`]'s.
pub(crate) fn failing_exit(at: usize) -> Option<usize> {
    let (from, to) = (victory_safe_copy_at as *const () as usize, victory_safe_copy_after as *const () as usize);
    if (from..to).contains(&at) {
        return Some(victory_safe_copy_failed as *const () as usize);
    }
    let (from, to) = (victory_safe_copy_wide_at as *const () as usize, victory_safe_copy_wide_after as *const () as usize);
    if (from..to).contains(&at) {
        return Some(victory_safe_copy_wide_failed as *const () as usize);
    }
    let (from, to) = (victory_safe_put_at as *const () as usize, victory_safe_put_after as *const () as usize);
    if (from..to).contains(&at) {
        return Some(victory_safe_put_failed as *const () as usize);
    }
    let (from, to) = (victory_safe_changed_at as *const () as usize, victory_safe_changed_after as *const () as usize);
    if (from..to).contains(&at) {
        return Some(victory_safe_changed_failed as *const () as usize);
    }
    let (from, to) = (victory_safe_merge_at as *const () as usize, victory_safe_merge_after as *const () as usize);
    if (from..to).contains(&at) {
        return Some(victory_safe_merge_failed as *const () as usize);
    }
    let (from, to) = (victory_safe_merge_newer_at as *const () as usize, victory_safe_merge_newer_after as *const () as usize);
    (from..to).contains(&at).then_some(victory_safe_merge_newer_failed as *const () as usize)
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualProtect,
    };

    struct Pages(*mut u8, usize);

    impl Pages {
        fn new(len: usize) -> Pages {
            // SAFETY: plain allocation.
            let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            assert!(!at.is_null());
            Pages(at.cast(), len)
        }
        fn fill(&self) {
            for i in 0..self.1 {
                // SAFETY: inside the allocation.
                unsafe { self.0.add(i).write((i * 31 + 7) as u8) };
            }
        }
    }

    impl Drop for Pages {
        fn drop(&mut self) {
            // SAFETY: our allocation.
            unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn copies_every_length_and_alignment() {
        assert!(on());
        let (a, b) = (Pages::new(1 << 16), Pages::new(1 << 16));
        a.fill();
        for len in [0usize, 1, 3, 4, 8, 31, 64, 255, 4095, 4096, 4097, 60_000] {
            for (da, sa) in [(0usize, 0usize), (1, 0), (0, 3), (5, 2)] {
                // SAFETY: inside the two allocations.
                unsafe {
                    std::ptr::write_bytes(b.0, 0xEE, b.1);
                    assert!(copy(b.0.add(da), a.0.add(sa), len));
                    let (to, from) = (std::slice::from_raw_parts(b.0, b.1), std::slice::from_raw_parts(a.0, a.1));
                    assert_eq!(to[da..da + len], from[sa..sa + len]);
                    assert!(to[..da].iter().chain(&to[da + len..]).all(|&x| x == 0xEE));
                }
            }
        }
    }

    /// The wide routine ([`victory_safe_copy_wide`]): the same bytes at the
    /// same places for every length from 128 and every alignment of both
    /// sides, and not a byte beside them; and a page missing at any place of
    /// either side fails it without a crash. (Silent corruption is the risk of
    /// a hand-written loop, so this one is tested.)
    #[test]
    fn the_wide_copy_is_the_same_bytes_and_fails_the_same() {
        assert!(on());
        let (a, b) = (Pages::new(1 << 16), Pages::new(1 << 16));
        a.fill();
        for len in [128usize, 129, 159, 160, 191, 255, 256, 257, 511, 4095, 4096, 4097, 16_384, 16_385, 20_000] {
            for (da, sa) in [(0usize, 0usize), (1, 0), (0, 3), (5, 2), (31, 17), (32, 63), (63, 1)] {
                // SAFETY: inside the two allocations.
                unsafe {
                    std::ptr::write_bytes(b.0, 0xEE, b.1);
                    assert!(victory_safe_copy_wide(b.0.add(da), a.0.add(sa), len) != 0);
                    let (to, from) = (std::slice::from_raw_parts(b.0, b.1), std::slice::from_raw_parts(a.0, a.1));
                    assert_eq!(to[da..da + len], from[sa..sa + len], "{len} {da} {sa}");
                    assert!(to[..da].iter().chain(&to[da + len..]).all(|&x| x == 0xEE), "{len} {da} {sa}");
                }
            }
        }
        // Overlapping ranges go the byte-wise way.
        // SAFETY: inside the allocation.
        unsafe {
            let from = std::slice::from_raw_parts(a.0, 4096).to_vec();
            assert!(copy_with(a.0.add(64), a.0, 20_000, true));
            assert_eq!(std::slice::from_raw_parts(a.0.add(64), 64), &from[..64]);
        }
        a.fill();
        // A source or destination page that is missing, at the first byte,
        // in the middle and at the last.
        let mut old = 0;
        for (len, hole) in [(8192usize, 4096usize), (20_000, 8192), (16_384, 0), (16_384, 12_288)] {
            // SAFETY: pages of our allocations.
            unsafe {
                VirtualProtect(a.0.add(hole).cast(), 4096, PAGE_NOACCESS, &mut old);
                assert!(victory_safe_copy_wide(b.0, a.0, len.min(12_288)) == u32::from(hole >= len.min(12_288)), "src {len} {hole}");
                VirtualProtect(a.0.add(hole).cast(), 4096, PAGE_READWRITE, &mut old);
                VirtualProtect(b.0.add(4096).cast(), 4096, PAGE_READONLY, &mut old);
                assert!(victory_safe_copy_wide(b.0, a.0.add(20_000), 8192) == 0, "dst {len} {hole}");
                assert!(victory_safe_copy_wide(b.0.add(8192), a.0.add(20_000), 4096) != 0);
                VirtualProtect(b.0.add(4096).cast(), 4096, PAGE_READWRITE, &mut old);
            }
        }
        // Many faults, on several threads at once.
        let at = a.0 as usize;
        // SAFETY: a decommitted page.
        unsafe { VirtualFree(a.0.add(8192).cast(), 4096, MEM_DECOMMIT) };
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(move || {
                    let mut to = [0u8; 512];
                    for _ in 0..500 {
                        // SAFETY: our own buffer and a decommitted page.
                        assert!(unsafe { victory_safe_copy_wide(to.as_mut_ptr(), (at + 8192 - 100) as *const u8, 512) } == 0);
                    }
                });
            }
        });
    }

    /// The records that differ get their bits and go over those last seen;
    /// a page that is not there fails, with the records before it done.
    #[test]
    fn changed_records_are_found_and_taken() {
        assert!(on());
        let pages = Pages::new(3 << 12);
        pages.fill();
        let records: usize = (3 << 12) / 32;
        // SAFETY: inside the allocation.
        let title = unsafe { std::slice::from_raw_parts(pages.0, pages.1) }.to_vec();
        let mut seen = title.clone();
        let mut differ = Vec::new();
        for n in [0usize, 1, 63, 64, 65, 200, 383] {
            seen[n * 32 + n % 32] ^= 0x11;
            differ.push(n);
        }
        let mut bits = vec![0u64; records.div_ceil(64)];
        // SAFETY: inside the allocation; `seen` and `bits` are ours.
        assert!(unsafe { changed(pages.0, seen.as_mut_ptr(), records, &mut bits) });
        let found: Vec<usize> = (0..records).filter(|n| bits[n / 64] >> (n % 64) & 1 != 0).collect();
        assert_eq!(found, differ);
        assert_eq!(seen, title);
        bits.fill(0);
        // SAFETY: as above.
        assert!(unsafe { changed(pages.0, seen.as_mut_ptr(), records, &mut bits) });
        assert!(bits.iter().all(|&b| b == 0));
        // The second page is not there: records 0 and 200 (on the third) differ.
        for n in [0usize, 200] {
            seen[n * 32] ^= 0x22;
        }
        // SAFETY: a page of our allocation.
        unsafe { VirtualFree(pages.0.add(4096).cast(), 4096, MEM_DECOMMIT) };
        let mut bits = vec![0u64; records.div_ceil(64)];
        // SAFETY: as above; the page that is not there fails the call.
        assert!(!unsafe { changed(pages.0, seen.as_mut_ptr(), records, &mut bits) });
        let found: Vec<usize> = (0..records).filter(|n| bits[n / 64] >> (n % 64) & 1 != 0).collect();
        assert_eq!(found, [0]);
        assert_eq!(seen[..32], title[..32]);
        assert_ne!(seen[200 * 32..201 * 32], title[200 * 32..201 * 32]);
    }

    /// The dwords that changed are stored, and no byte of any other, at
    /// every alignment and length; a page that is not there fails.
    #[test]
    fn only_changed_dwords_are_put() {
        assert!(on());
        let pages = Pages::new(3 << 12);
        for at in [0usize, 1, 2, 3, 4, 13, 4090] {
            for len in [0usize, 1, 3, 4, 5, 31, 32, 33, 64, 100, 1000, 4096] {
                let was: Vec<u8> = (0..len).map(|i| (i * 13 + 1) as u8).collect();
                for step in [1usize, 5, 17, 64, 10_000] {
                    let mut now = was.clone();
                    for i in (0..len).step_by(step) {
                        now[i] ^= 0x5A;
                    }
                    // Other threads changed everything meanwhile.
                    // SAFETY: inside the allocation.
                    unsafe {
                        std::ptr::write_bytes(pages.0, 0xC3, pages.1);
                        assert!(put_changed(pages.0.add(at), &was, &now));
                        let there = std::slice::from_raw_parts(pages.0, pages.1);
                        let base = pages.0.addr();
                        for (k, &byte) in there.iter().enumerate() {
                            let expect = if (at..at + len).contains(&k) {
                                let dword = (base + k) / 4;
                                let changed = (0..len).any(|i| now[i] != was[i] && (base + at + i) / 4 == dword);
                                if changed { now[k - at] } else { 0xC3 }
                            } else {
                                0xC3
                            };
                            if byte != expect {
                                panic!("at {at} len {len} step {step} byte {k}: {byte:#x}, not {expect:#x}");
                            }
                            if k > at + len + 64 {
                                break;
                            }
                        }
                    }
                }
            }
        }
        // SAFETY: pages of our allocation.
        unsafe {
            VirtualFree(pages.0.add(4096).cast(), 4096, MEM_DECOMMIT);
            let (was, now) = (vec![0u8; 8192], vec![1u8; 8192]);
            assert!(!put_changed(pages.0, &was, &now));
            // Nothing differs on the page that is not there: nothing fails.
            let mut now = was.clone();
            now[0] = 1;
            assert!(put_changed(pages.0, &was, &now));
        }
    }

    /// [`merge`] against what it is to do, byte by byte, for every kind of
    /// start, end and change: the bytes the card changed arrive in title
    /// memory and in what it held, no dword without one is stored.
    #[test]
    fn a_merge_puts_what_the_card_changed_and_nothing_else() {
        assert!(on());
        let pages = Pages::new(1 << 12);
        let mut seed = 1u32;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for round in 0..4000u32 {
            let at = random() as usize % 100;
            let len = random() as usize % 300;
            let (from, to) = (at, (at + len).min(400));
            let n = to - from;
            let base: Vec<u8> = (0..512).map(|_| random() as u8).collect();
            let was: Vec<u8> = base[from..to].to_vec();
            let mut held = was.clone();
            let mut now = was.clone();
            let mut title = base.clone();
            // The card's writes: dwords and single bytes; the title's: some
            // in the same dwords, some the same values.
            for _ in 0..random() % 12 {
                if n > 0 {
                    let i = random() as usize % n;
                    now[i] = random() as u8;
                }
                let i = random() as usize % 512;
                title[i] = if (from..to).contains(&i) && round % 3 == 0 { now[i - from] } else { random() as u8 };
            }
            if round % 7 == 0 {
                now.iter_mut().for_each(|b| *b = b.wrapping_add(1));
            }
            // SAFETY: inside the allocation and the vectors.
            let done = unsafe {
                std::ptr::copy_nonoverlapping(title.as_ptr(), pages.0, 512);
                merge(pages.0.add(from), now.as_ptr(), held.as_mut_ptr(), n, round % 2 == 0)
            };
            assert!(done.there);
            // SAFETY: inside the allocation.
            let there = unsafe { std::slice::from_raw_parts(pages.0, 512) };
            for i in 0..512 {
                let wrote = (from..to).contains(&i) && now[i - from] != was[i - from];
                let expect = if wrote { now[i - from] } else { title[i] };
                assert_eq!(there[i], expect, "round {round} byte {i} of {from}..{to}");
            }
            assert_eq!(held, now, "round {round}");
            assert_eq!(done.new == 0, was == now);
            // Found merged already.
            // SAFETY: as above.
            let again = unsafe { merge(pages.0.add(from), now.as_ptr(), held.as_mut_ptr(), n, false) };
            assert_eq!(again, Merged { new: 0, dwords: 0, there: true });
        }
    }

    /// Title memory that is not there: what the card wrote stays to be
    /// looked at again, or is taken, as asked; a page that only cannot be
    /// written counts the same.
    #[test]
    fn a_merge_into_missing_memory_fails() {
        assert!(on());
        let pages = Pages::new(1 << 13);
        let mut old = 0;
        for (missing, take) in [(true, false), (true, true), (false, false), (false, true)] {
            for (at, len) in [(0usize, 4096usize), (4, 64), (7, 1), (40, 100)] {
                let was = vec![1u8; len];
                let mut now = was.clone();
                now[len - 1] = 9;
                let mut held = was.clone();
                // SAFETY: our allocation.
                let done = unsafe {
                    if missing {
                        VirtualFree(pages.0.cast(), 4096, MEM_DECOMMIT);
                    } else {
                        VirtualProtect(pages.0.cast(), 4096, PAGE_READONLY, &mut old);
                    }
                    let done = merge(pages.0.add(at), now.as_ptr(), held.as_mut_ptr(), len, take);
                    VirtualAlloc(pages.0.cast(), 4096, MEM_COMMIT, PAGE_READWRITE);
                    VirtualProtect(pages.0.cast(), 4096, PAGE_READWRITE, &mut old);
                    done
                };
                assert!(!done.there);
                assert_eq!(held, if take { now.clone() } else { was.clone() }, "{missing} {take} {at} {len}");
                // Nothing to put: nothing fails.
                let mut held = now.clone();
                // SAFETY: as above; the addresses are no one's.
                let done = unsafe { merge(std::ptr::without_provenance_mut(0x1000 + at), now.as_ptr(), held.as_mut_ptr(), len, take) };
                assert!(done.there && done.new == 0);
            }
        }
    }

    #[test]
    fn aligned_retry_prefix_matches_legacy_after_real_faults() {
        assert!(on());
        for protection in [PAGE_NOACCESS, PAGE_READONLY] {
            for recover in [false, true] {
                let reference = Pages::new(4096);
                let candidate = Pages::new(4096);
                let mut now = [0u8; 4096];
                now[2048..2080].fill(9);
                now[4092..].fill(7);
                let (mut held_a, mut held_b) = ([0u8; 4096], [0u8; 4096]);
                // SAFETY: the test owns both pages and the independent
                // immutable source/held arrays. The recovery handler is on.
                unsafe {
                    let mut old = 0;
                    for p in [&reference, &candidate] {
                        assert_ne!(VirtualProtect(p.0.cast(), 4096, protection, &mut old), 0);
                    }
                    let a = merge(reference.0, now.as_ptr(), held_a.as_mut_ptr(), 4096, false);
                    let (b, prefix) = merge_aligned_progress(candidate.0, now.as_ptr(), held_b.as_mut_ptr(), 4096, false);
                    assert_eq!(a, b);
                    assert!(!b.there);
                    assert_eq!(prefix, 2048);
                    assert_eq!(held_a, held_b);

                    if recover {
                        for p in [&reference, &candidate] {
                            assert_ne!(VirtualProtect(p.0.cast(), 4096, PAGE_READWRITE, &mut old), 0);
                        }
                        // A different CPU thread writes into the prefix
                        // after the failed attempt, before retry. Neither
                        // retry is entitled to replace that newer data.
                        let bases = [reference.0 as usize, candidate.0 as usize];
                        std::thread::scope(|scope| {
                            scope.spawn(move || {
                                for base in bases {
                                    (base as *mut u32).write(0x1234_5678);
                                }
                            }).join().unwrap();
                        });
                    }
                    let a = merge(reference.0, now.as_ptr(), held_a.as_mut_ptr(), 4096, true);
                    let (b, next) = merge_aligned_progress(candidate.0.add(prefix), now.as_ptr().add(prefix), held_b.as_mut_ptr().add(prefix), 4096 - prefix, true);
                    assert_eq!(a, b);
                    assert_eq!(next, if recover { 4096 - prefix } else { 0 });
                    assert_eq!(held_a, held_b);
                    assert_eq!(held_b, now);
                    for p in [&reference, &candidate] {
                        assert_ne!(VirtualProtect(p.0.cast(), 4096, PAGE_READWRITE, &mut old), 0);
                    }
                    assert_eq!(std::slice::from_raw_parts(reference.0, 4096), std::slice::from_raw_parts(candidate.0, 4096));
                    if recover {
                        assert_eq!(candidate.0.cast::<u32>().read(), 0x1234_5678);
                    }
                }
            }
        }
    }

    #[test]
    fn aligned_progress_retains_successful_writes_before_failed_block() {
        assert!(on());
        let pages = Pages::new(8192);
        let mut now = [0u8; 8192];
        now[4092..4100].fill(7);
        let mut held = [0u8; 8192];
        let mut old = 0;
        // SAFETY: both full pages belong to the fixture. The aligned helper
        // never crosses a page within a 32-byte block. Page 2 fails a write.
        unsafe {
            assert_ne!(VirtualProtect(pages.0.add(4096).cast(), 4096, PAGE_READONLY, &mut old), 0);
            let (first, prefix) = merge_aligned_progress(pages.0, now.as_ptr(), held.as_mut_ptr(), 8192, false);
            assert!(!first.there);
            assert_eq!(first.dwords, 1);
            assert_eq!(first.new, 1);
            assert_eq!(prefix, 4096);
            assert_eq!(&held[..4096], &now[..4096]);
            assert_eq!(held[4096], 0);
            // A title write over the already-landed dword must stay. The
            // retry starts exactly at the failed block, not past it.
            pages.0.add(4092).cast::<u32>().write(0x8877_6655);
            assert_ne!(VirtualProtect(pages.0.add(4096).cast(), 4096, PAGE_READWRITE, &mut old), 0);
            let (retry, bytes) = merge_aligned_progress(pages.0.add(prefix), now.as_ptr().add(prefix), held.as_mut_ptr().add(prefix), 8192 - prefix, true);
            assert!(retry.there);
            assert_eq!(retry.dwords, 1);
            assert_eq!(retry.new, 1);
            assert_eq!(bytes, 4096);
            assert_eq!(held, now);
            assert_eq!(pages.0.add(4092).cast::<u32>().read(), 0x8877_6655);
            assert_eq!(pages.0.add(4096).cast::<u32>().read(), 0x0707_0707);
        }
    }

    /// [`merge`] beside threads that write other dwords of the same memory:
    /// none of their writes is lost or undone.
    #[test]
    fn merges_undo_no_write_of_other_threads() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        assert!(on());
        let pages = Pages::new(1 << 12);
        let base = pages.0 as usize;
        // SAFETY: committed, aligned memory, only touched as atomics or by
        // the merge's stores of whole dwords.
        let dword = |i: usize| unsafe { &*((base + i * 4) as *const AtomicU32) };
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let writers: Vec<_> = (0..2usize)
                .map(|w| {
                    let stop = &stop;
                    s.spawn(move || {
                        let mut value = 1u32;
                        while !stop.load(Ordering::Relaxed) {
                            for i in (w..1024).step_by(4) {
                                // This thread's own dword: nobody else's value.
                                assert_eq!(dword(i).load(Ordering::Relaxed), value - 1, "dword {i}");
                                dword(i).store(value, Ordering::Relaxed);
                            }
                            value += 1;
                        }
                    })
                })
                .collect();
            // The card's dwords: every fourth, from the third on.
            let mut held = vec![0u8; 4096];
            for round in 1..3000u32 {
                let mut now = held.clone();
                for i in (2..1024).step_by(4) {
                    if i * 7 % 5 != round as usize % 5 {
                        now[i * 4..i * 4 + 4].copy_from_slice(&(round + i as u32).to_le_bytes());
                    }
                }
                // SAFETY: the allocation, whole.
                let done = unsafe { merge(base as *mut u8, now.as_ptr(), held.as_mut_ptr(), 4096, false) };
                assert!(done.there);
                for i in (2..1024).step_by(4) {
                    let expect = u32::from_le_bytes(now[i * 4..i * 4 + 4].try_into().unwrap());
                    assert_eq!(dword(i).load(Ordering::Relaxed), expect);
                }
                for i in (3..1024).step_by(4) {
                    assert_eq!(dword(i).load(Ordering::Relaxed), 0);
                }
            }
            stop.store(true, Ordering::Relaxed);
            for w in writers {
                w.join().expect("no write was undone");
            }
        });
    }

    #[test]
    fn differences_are_seen_wherever_they_are() {
        for len in [0usize, 1, 31, 32, 33, 127, 128, 129, 200] {
            let a = vec![7u8; len];
            // SAFETY: the vectors' bytes.
            assert!(!unsafe { differ(a.as_ptr(), a.clone().as_ptr(), len) });
            for at in 0..len {
                let mut b = a.clone();
                b[at] = 8;
                // SAFETY: as above.
                assert!(unsafe { differ(a.as_ptr(), b.as_ptr(), len) }, "{len} {at}");
            }
        }
    }

    #[test]
    fn immutable_page_edges_contain_every_difference() {
        let held = [0u8; 4096];
        let mut now = held;
        // SAFETY: two complete, stable arrays.
        assert_eq!(unsafe { immutable_page_edges(now.as_ptr(), held.as_ptr()) }, None);
        for i in 0..4096 {
            now[i] = 1;
            assert_eq!(unsafe { immutable_page_edges(now.as_ptr(), held.as_ptr()) },
                Some((i / 128 * 128, (i / 128 + 1) * 128)));
            now[i] = 0;
        }
        now[127] = 1;
        now[3968] = 2;
        assert_eq!(unsafe { immutable_page_edges(now.as_ptr(), held.as_ptr()) }, Some((0, 4096)));
    }

    #[test]
    fn immutable_page_edges_preserve_fault_and_take() {
        assert!(on());
        for protection in [PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE] {
            for recover in [false, true] {
                let reference = Pages::new(4096);
                let candidate = Pages::new(4096);
                let mut now = [0u8; 4096];
                now[1025..1050].fill(9);
                now[2040..2052].fill(7);
                let (mut held_a, mut held_b) = ([0u8; 4096], [0u8; 4096]);
                // SAFETY: owned page-aligned allocations, immutable source,
                // and independent held arrays.
                unsafe {
                    let (lo, hi) = immutable_page_edges(now.as_ptr(), held_b.as_ptr()).unwrap();
                    assert_eq!((lo, hi), (1024, 2176));
                    let mut old = 0;
                    for p in [&reference, &candidate] {
                        assert_ne!(VirtualProtect(p.0.cast(), 4096, protection, &mut old), 0);
                    }
                    let a = merge(reference.0, now.as_ptr(), held_a.as_mut_ptr(), 4096, false);
                    let b = merge(candidate.0.add(lo), now.as_ptr().add(lo), held_b.as_mut_ptr().add(lo), hi - lo, false);
                    assert_eq!(a, b);
                    assert_eq!(held_a, held_b);
                    if recover {
                        for p in [&reference, &candidate] {
                            assert_ne!(VirtualProtect(p.0.cast(), 4096, PAGE_READWRITE, &mut old), 0);
                            // A title write outside the interval must stay.
                            p.0.cast::<u32>().write(0x1122_3344);
                        }
                    }
                    let a = merge(reference.0, now.as_ptr(), held_a.as_mut_ptr(), 4096, true);
                    let b = merge(candidate.0.add(lo), now.as_ptr().add(lo), held_b.as_mut_ptr().add(lo), hi - lo, true);
                    assert_eq!(a, b);
                    assert_eq!(held_a, held_b);
                    assert_eq!(held_b, now);
                    for p in [&reference, &candidate] {
                        assert_ne!(VirtualProtect(p.0.cast(), 4096, PAGE_READWRITE, &mut old), 0);
                    }
                    assert_eq!(std::slice::from_raw_parts(reference.0, 4096), std::slice::from_raw_parts(candidate.0, 4096));
                }
            }
        }
    }

    /// What the copies cost (ignored: a measurement): 64 KiB pieces of
    /// scattered memory into a buffer the card reads, by the kernel and here.
    #[test]
    #[ignore]
    fn copy_costs() {
        use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        assert!(on());
        let Some(host) = crate::host::host() else { return };
        const N: usize = 128 << 20;
        let from = Pages::new(N);
        from.fill();
        let (_buffer, shared) = host.shared_buffer(N as u64).expect("a shared buffer");
        let plain = Pages::new(N);
        plain.fill();
        for (what, to) in [("a buffer the card reads", shared), ("plain memory", plain.0)] {
            for piece in [256usize, 4 << 10, 64 << 10] {
                let count = (N / piece).min(4096);
                // A different, scattered piece each time.
                let at = |i: usize| (i * 7919 % (N / piece)) * piece;
                let time = |f: &dyn Fn(usize) -> bool| {
                    let mut best = f64::MAX;
                    for _ in 0..5 {
                        let t = std::time::Instant::now();
                        for i in 0..count {
                            assert!(f(at(i)));
                        }
                        best = best.min(t.elapsed().as_secs_f64());
                    }
                    (best * 1e6 / count as f64, count as f64 * piece as f64 / best / 1e9)
                };
                // SAFETY: inside the buffers.
                let kernel = time(&|o| unsafe {
                    let mut done = 0;
                    ReadProcessMemory(GetCurrentProcess(), from.0.add(o).cast(), to.add(o).cast(), piece, &mut done) != 0
                });
                // SAFETY: as above.
                let here = time(&|o| unsafe { copy(to.add(o), from.0.add(o), piece) });
                // SAFETY: as above.
                let std_copy = time(&|o| unsafe {
                    std::ptr::copy_nonoverlapping(from.0.add(o), to.add(o), piece);
                    true
                });
                println!(
                    "{piece:>6} bytes into {what}: kernel {:.2} us ({:.1} GB/s), rep movsb {:.2} us ({:.1} GB/s), memcpy {:.2} us ({:.1} GB/s)",
                    kernel.0, kernel.1, here.0, here.1, std_copy.0, std_copy.1
                );
            }
        }
    }

    /// What the wide routine gains over `rep movsb` (ignored: a measurement),
    /// the real routines: scattered pieces of a source larger than the cache
    /// into cached memory and into write-combined memory (as the memory the
    /// card's bar maps is), on one thread and on four. Run alone on the PC
    /// (`cargo test -p victory-gpu --profile quick --lib wide_copy_costs --
    /// --ignored --nocapture`).
    #[test]
    #[ignore]
    fn wide_copy_costs() {
        use windows_sys::Win32::System::Memory::VirtualAlloc;
        assert!(on());
        const PAGE_WRITECOMBINE: u32 = 0x400;
        const SRC: usize = 1 << 30;
        const DST: usize = 256 << 20;
        let src = Pages::new(SRC);
        for i in (0..SRC).step_by(4096) {
            // SAFETY: inside the allocation.
            unsafe { src.0.add(i).write(i as u8) };
        }
        let alloc = |flags: u32| {
            // SAFETY: plain allocation.
            let at = unsafe { VirtualAlloc(std::ptr::null(), DST, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE | flags) };
            assert!(!at.is_null());
            for i in (0..DST).step_by(4096) {
                // SAFETY: inside the allocation.
                unsafe { at.cast::<u8>().add(i).write(1) };
            }
            at as usize
        };
        let dsts = [("cached", alloc(0)), ("write-combined", alloc(PAGE_WRITECOMBINE))];
        let source = src.0 as usize;
        for (what, dst) in dsts {
            for piece in [16usize << 10, 64 << 10, 256 << 10, 1 << 20] {
                for threads in [1usize, 4] {
                    let count = (64 << 20) / piece;
                    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
                    let mut next = || {
                        rng ^= rng << 13;
                        rng ^= rng >> 7;
                        rng ^= rng << 17;
                        rng as usize
                    };
                    let spans: Vec<(usize, usize)> = (0..count).map(|_| (next() % (SRC / piece) * piece, next() % (DST / piece) * piece)).collect();
                    let time = |wide: bool| {
                        let mut best = f64::MAX;
                        for _ in 0..4 {
                            let t = std::time::Instant::now();
                            std::thread::scope(|s| {
                                for k in 0..threads {
                                    let spans = &spans;
                                    s.spawn(move || {
                                        for &(from, to) in spans.iter().skip(k).step_by(threads) {
                                            // SAFETY: inside the allocations, which do not overlap.
                                            assert!(unsafe { copy_with((dst + to) as *mut u8, (source + from) as *const u8, piece, wide) });
                                        }
                                    });
                                }
                            });
                            best = best.min(t.elapsed().as_secs_f64());
                        }
                        (64.0 / 1024.0) / best
                    };
                    let (a, b) = (time(false), time(true));
                    println!("{what:>14} pieces of {:>4} KiB, {threads} thread(s): rep movsb {a:.1} GB/s, wide {b:.1} GB/s ({:+.0} %)", piece >> 10, (b / a - 1.0) * 100.0);
                }
            }
        }
    }

    /// Missing, forbidden and read-only pages: the copy fails, at any byte,
    /// and the process goes on.
    #[test]
    fn faults_are_failures() {
        assert!(on());
        let (a, b) = (Pages::new(3 << 12), Pages::new(3 << 12));
        a.fill();
        let mut old = 0;
        // SAFETY: pages of our allocations.
        unsafe {
            assert!(copy(b.0, a.0, b.1));
            VirtualProtect(a.0.add(4096).cast(), 4096, PAGE_NOACCESS, &mut old);
            assert!(!copy(b.0, a.0, b.1));
            assert!(copy(b.0, a.0, 4096));
            assert!(!copy(b.0, a.0.add(8191), 1));
            assert!(copy(b.0, a.0.add(8192), 4096));
            VirtualProtect(a.0.add(4096).cast(), 4096, PAGE_READWRITE, &mut old);
            VirtualFree(a.0.add(8192).cast(), 4096, MEM_DECOMMIT);
            assert!(!copy(b.0, a.0, b.1));
            VirtualProtect(b.0.add(4096).cast(), 4096, PAGE_READONLY, &mut old);
            assert!(!copy(b.0, a.0, 8192));
            assert!(!copy(std::ptr::without_provenance_mut(0x10), a.0, 4));
            assert!(!copy(b.0, std::ptr::without_provenance(usize::MAX - 7), 4));
            VirtualProtect(b.0.add(4096).cast(), 4096, PAGE_READWRITE, &mut old);
        }
        // Many faults, on several threads at once.
        let at = a.0 as usize;
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(move || {
                    let mut to = [0u8; 64];
                    for _ in 0..500 {
                        // SAFETY: a decommitted page and our own buffer.
                        assert!(!unsafe { copy(to.as_mut_ptr(), (at + 8192) as *const u8, 64) });
                    }
                });
            }
        });
    }

    #[test]
    fn merge_newer_matches_reference_and_recovers_faults() {
        assert!(on());
        let page = 4096usize;
        let title_ref = Pages::new(page);
        let title_got = Pages::new(page);
        let card = Pages::new(page);
        let held_ref = Pages::new(page);
        let held_got = Pages::new(page);

        let mut rng = 0x1234_5678_9ABC_DEF0u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng as u32
        };

        for mode in 0..6 {
            // SAFETY: all buffers are 4096 bytes and 4096-byte aligned.
            unsafe {
                let t_ref = std::slice::from_raw_parts_mut(title_ref.0.cast::<u32>(), page / 4);
                let t_got = std::slice::from_raw_parts_mut(title_got.0.cast::<u32>(), page / 4);
                let c = std::slice::from_raw_parts_mut(card.0.cast::<u32>(), page / 4);
                let h_ref = std::slice::from_raw_parts_mut(held_ref.0.cast::<u32>(), page / 4);
                let h_got = std::slice::from_raw_parts_mut(held_got.0.cast::<u32>(), page / 4);
                for i in 0..page / 4 {
                    let base = next();
                    h_ref[i] = base;
                    h_got[i] = base;
                    match mode {
                        0 => {
                            // All equal
                            c[i] = base;
                            t_ref[i] = base;
                        }
                        1 => {
                            // All card changed, no conflict
                            c[i] = base ^ 0x00FF_00AA;
                            t_ref[i] = base;
                        }
                        2 => {
                            // All card changed, all conflict
                            c[i] = base ^ 0x00FF_00AA;
                            t_ref[i] = base ^ 0x1100_0000;
                        }
                        3 => {
                            // Sparse random changes + conflicts
                            let r = next() % 16;
                            c[i] = if r < 3 { base ^ 0x01 } else { base };
                            t_ref[i] = if r == 1 || r == 5 { base ^ 0x0100_0000 } else { base };
                        }
                        4 => {
                            // The title holds some of the card's new dwords already, in blocks with others that are stored or kept.
                            c[i] = base ^ 0x0000_0100;
                            t_ref[i] = match next() % 3 {
                                0 => base,
                                1 => c[i],
                                _ => base ^ 0x0200_0000,
                            };
                        }
                        _ => {
                            // Dense mixed changes + byte-level diffs inside dwords
                            let r = next() % 4;
                            c[i] = if r != 0 { base ^ (1 << (next() % 32)) } else { base };
                            t_ref[i] = if r == 2 { base ^ (1 << (next() % 32)) } else { base };
                        }
                    }
                    t_got[i] = t_ref[i];
                }
                // Compute scalar reference
                let mut ref_blocks = 0u64;
                let mut ref_dwords = 0u64;
                let mut ref_kept = 0u64;
                for blk in 0..page / 32 {
                    let mut blk_wrote = false;
                    for d in 0..8 {
                        let i = blk * 8 + d;
                        if c[i] != h_ref[i] {
                            if t_ref[i] == h_ref[i] {
                                t_ref[i] = c[i];
                                h_ref[i] = c[i];
                                ref_dwords += 1;
                                blk_wrote = true;
                            } else if t_ref[i] == c[i] {
                                h_ref[i] = c[i];
                            } else {
                                ref_kept += 1;
                            }
                        }
                    }
                    ref_blocks += u64::from(blk_wrote);
                }
                let (got, got_kept) = merge_newer(title_got.0, card.0, held_got.0, page, false);
                assert!(got.there, "mode {mode}: unexpected fault");
                assert_eq!(got.new, ref_blocks, "mode {mode}: blocks");
                assert_eq!(got.dwords, ref_dwords, "mode {mode}: dwords");
                assert_eq!(got_kept, ref_kept, "mode {mode}: kept");
                assert_eq!(t_got, t_ref, "mode {mode}: title bytes");
                assert_eq!(h_got, h_ref, "mode {mode}: held bytes");
            }
        }

        // Fault recovery: PAGE_READONLY on title must fail cleanly without crashing.
        let mut old = 0;
        // SAFETY: valid 4096-byte page allocations.
        unsafe {
            std::ptr::write_bytes(held_got.0, 0x11, page);
            std::ptr::write_bytes(title_got.0, 0x11, page);
            std::ptr::write_bytes(card.0, 0x22, page);
            VirtualProtect(title_got.0.cast(), page, PAGE_READONLY, &mut old);
            let (got, kept) = merge_newer(title_got.0, card.0, held_got.0, page, false);
            assert!(!got.there);
            assert_eq!((got.new, got.dwords, kept), (0, 0, 0));
            assert_eq!(std::slice::from_raw_parts(held_got.0, page), &vec![0x11u8; page][..]);
            let (got_take, _) = merge_newer(title_got.0, card.0, held_got.0, page, true);
            assert!(!got_take.there);
            assert_eq!(std::slice::from_raw_parts(held_got.0, page), &vec![0x22u8; page][..]);
            VirtualProtect(title_got.0.cast(), page, PAGE_READWRITE, &mut old);
        }
    }

    #[test]
    #[ignore]
    fn merge_newer_bench() {
        assert!(on());
        const PAGES: usize = 2048;
        const BYTES: usize = PAGES * 4096;
        let title_a = Pages::new(BYTES);
        let title_b = Pages::new(BYTES);
        let card = Pages::new(BYTES);
        let held_a = Pages::new(BYTES);
        let held_b = Pages::new(BYTES);
        // SAFETY: valid allocations of BYTES.
        unsafe {
            let mut rng = 0x9E37_79B9_7F4A_7C15u64;
            let mut next = || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng as u32
            };
            let ta = std::slice::from_raw_parts_mut(title_a.0.cast::<u32>(), BYTES / 4);
            let tb = std::slice::from_raw_parts_mut(title_b.0.cast::<u32>(), BYTES / 4);
            let c = std::slice::from_raw_parts_mut(card.0.cast::<u32>(), BYTES / 4);
            let ha = std::slice::from_raw_parts_mut(held_a.0.cast::<u32>(), BYTES / 4);
            let hb = std::slice::from_raw_parts_mut(held_b.0.cast::<u32>(), BYTES / 4);
            // Realistic mix: 50% equal pages, 40% sparse-diff (4 blocks/page), 10% dense-diff + conflicts.
            for p in 0..PAGES {
                for d in 0..1024 {
                    let i = p * 1024 + d;
                    let v = next();
                    ha[i] = v;
                    hb[i] = v;
                    ta[i] = v;
                    tb[i] = v;
                    c[i] = v;
                }
                if p % 10 < 4 {
                    for b in [0usize, 32, 64, 96] {
                        let i = p * 1024 + b * 8;
                        c[i] ^= 0x1234;
                    }
                } else if p % 10 == 9 {
                    for d in (0..1024).step_by(4) {
                        let i = p * 1024 + d;
                        c[i] ^= 0x5678;
                        if d % 16 == 0 {
                            ta[i] ^= 0xABCD;
                            tb[i] ^= 0xABCD;
                        }
                    }
                }
            }
            // Benchmark old path (differ + copy + vector_sparse + merge) vs fused merge_newer.
            let mut seen = [0u8; 4096];
            let mut patched = [0u8; 4096];
            let t0 = std::time::Instant::now();
            for p in 0..PAGES {
                let off = p * 4096;
                if differ(card.0.add(off), held_a.0.add(off), 4096) {
                    assert!(copy(seen.as_mut_ptr(), title_a.0.add(off), 4096));
                    let had = std::slice::from_raw_parts(held_a.0.add(off), 4096);
                    let cd = std::slice::from_raw_parts(card.0.add(off), 4096);
                    let kept = crate::land::newer_patch_bench(&seen, had, cd, &mut patched);
                    let src = if kept == 0 { card.0.add(off) } else { patched.as_ptr() };
                    let _ = merge(title_a.0.add(off), src, held_a.0.add(off), 4096, true);
                }
            }
            let old_us = t0.elapsed().as_micros();

            let t1 = std::time::Instant::now();
            for p in 0..PAGES {
                let off = p * 4096;
                let _ = merge_newer(title_b.0.add(off), card.0.add(off), held_b.0.add(off), 4096, true);
            }
            let new_us = t1.elapsed().as_micros();
            assert_eq!(ta, tb);
            assert_eq!(ha, hb);
            println!("merge_newer_bench ({PAGES} pages): old={old_us} us, fused={new_us} us ({:.2}x faster)", old_us as f64 / new_us.max(1) as f64);
        }
    }
}
