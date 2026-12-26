//! Diagnostics (`VICTORY_UPCOPY_CHECK=1`; off by default): whether what goes
//! up to a copy in the card's memory is older than what the card holds.
//!
//! What every send up rests on: outside ranges shaders may be writing, and
//! but for what the title wrote since, a copy's CPU side holds what its card
//! side holds. Two looks at that, both on the card:
//!
//! - **at each send**: a refresh tells what the CPU's side held before
//!   ([`note`]) and what it took. Ahead of the send, in its place on the
//!   queue, the card's words are compared with the former. A word the title
//!   did not change (both are equal) and the card holds another value of is
//!   one the send puts an older value over;
//! - **at rest**: every few seconds, when the flights were settled for the
//!   sweep and nothing is in the air, every copy is compared whole with its
//!   CPU side. A word that differs is one a later send would undo. The log
//!   line says which buffers, what stands on the card, on the CPU's side and
//!   in title memory, and whether the range was declared as written at all
//!   (if not: a shader writes through a view nobody declared) and fetched
//!   lately (if so: what came down was not what the card ended with).
//!
//! The looks cost memory and time (the bytes sent twice more, and each
//! copy read over the bus at rest): the check is not for runs that are timed.

use std::collections::{BTreeMap, HashMap};

use windows::Win32::Foundation::CloseHandle;

use super::*;
use crate::shadow::Shadow;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_UPCOPY_CHECK").is_some_and(|v| v == "1"))
}

/// One dispatch looks at up to a piece: `words` words of the card's buffer
/// from `at`, beside `was` (what the CPU's side held when both were known to
/// be alike) and `new` (what the title has there now). Where the two are
/// equal and the card's word is another one, it is counted, and the first
/// found is kept: its offset, the card's value, the CPU's.
const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=5, b0), SRV(t0), SRV(t1), UAV(u0)"
cbuffer Look : register(b0) { uint at; uint words; uint was; uint now; uint found_at; };
ByteAddressBuffer card : register(t0);
ByteAddressBuffer cpu : register(t1);
RWByteAddressBuffer found : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= words) return;
    uint k = id.x * 4u, n;
    uint c = card.Load(at + k), w = cpu.Load(was + k);
    if (c == w || cpu.Load(now + k) != w) return;
    found.InterlockedAdd(found_at, 1u, n);
    if (n == 0u) found.Store3(found_at + 4u, uint3(at + k, c, w));
}
"#;

/// Bytes of an answer.
const ANSWER: u64 = 16;
const PIECE: usize = 64 << 10;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(SOURCE, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: the code lives through the calls; the root signature is
        // inside it.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .ok()?;
            Some(Pass { root, pso })
        }
    })
    .as_ref()
}

/// A piece a refresh took: its offset in the copy, what the CPU's side held
/// and what it holds now.
pub(crate) struct Taken {
    at: usize,
    was: Vec<u8>,
    new: Vec<u8>,
}

/// Refreshes since the last send, per copy (by its number).
static NOTED: Mutex<BTreeMap<u64, Vec<Taken>>> = Mutex::new(BTreeMap::new());

/// At most this much is looked at per submission.
const MOST: usize = 128 << 20;

/// Offsets `[at, at + was.len())` of `copy`'s CPU side held `was` and hold
/// `new` from here on. (Whole words: a word only partly in it is left out.)
pub(crate) fn note(copy: u64, at: usize, was: &[u8], new: &[u8]) {
    let skip = at.wrapping_neg() & 3;
    let n = was.len().min(new.len()).saturating_sub(skip) & !3;
    if n == 0 {
        return;
    }
    let at = at + skip;
    let (mut was, new) = (was[skip..skip + n].to_vec(), new[skip..skip + n].to_vec());
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.entry(copy).or_default();
    // What was noted before in this submission has not gone up yet: the card
    // knows what stood there before that. And what it took is not what goes
    // up where this took it again.
    for t in noted.iter_mut() {
        let (a, b) = (at.max(t.at), (at + n).min(t.at + t.was.len()));
        if a < b {
            was[a - at..b - at].copy_from_slice(&t.was[a - t.at..b - t.at]);
            t.new[a - t.at..b - t.at].copy_from_slice(&new[a - at..b - at]);
        }
    }
    noted.push(Taken { at, was, new });
}

/// A submission's look at what it sends up, until it has run.
pub(super) struct Looks {
    found: (ID3D12Resource, usize),
    _bytes: ID3D12Resource,
    /// Per answer: the copy, and the bytes looked at.
    of: Vec<(std::sync::Arc<Shadow>, usize)>,
}

/// Per copy, since the last line: sends looked at, their bytes, words an
/// older value went over, and the first few of them.
#[derive(Default)]
struct Stale {
    looked: u64,
    bytes: u64,
    sends: u64,
    words: u64,
    some: Vec<String>,
}

static STALE: Mutex<BTreeMap<(u64, u64), Stale>> = Mutex::new(BTreeMap::new());

/// Records the looks at what `dirty` sends up into `list`, ahead of the
/// sends.
pub(super) fn record(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)],
) -> Option<Looks> {
    let mut noted = std::mem::take(&mut *NOTED.lock().unwrap_or_else(|e| e.into_inner()));
    let mut all: Vec<(std::sync::Arc<Shadow>, Taken)> = Vec::new();
    let mut total = 0;
    for (shadow, _) in dirty {
        for taken in noted.remove(&shadow.id()).unwrap_or_default() {
            total += 2 * taken.was.len();
            if total <= MOST {
                all.push((shadow.clone(), taken));
            }
        }
    }
    if all.is_empty() {
        return None;
    }
    let pass = pass(host)?;
    let (bytes, to) = host.shared_buffer(total.min(MOST) as u64)?;
    let size = (all.len() as u64 * ANSWER).next_multiple_of(256);
    let (found, answers) = host.shared_buffer(size)?;
    // SAFETY: mappings of the sizes asked for; an open list, whose compute
    // state is set whole by what follows; live buffers, the ranges in them.
    unsafe {
        std::ptr::write_bytes(answers, 0, size as usize);
        list.SetComputeRootSignature(&pass.root);
        list.SetPipelineState(&pass.pso);
        list.SetComputeRootShaderResourceView(2, bytes.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(3, found.GetGPUVirtualAddress());
        let mut at = 0usize;
        for (i, (shadow, taken)) in all.iter().enumerate() {
            let n = taken.was.len();
            std::ptr::copy_nonoverlapping(taken.was.as_ptr(), to.add(at), n);
            std::ptr::copy_nonoverlapping(taken.new.as_ptr(), to.add(at + n), n);
            list.SetComputeRootShaderResourceView(1, shadow.buffer.GetGPUVirtualAddress());
            let constants = [taken.at as u32, (n / 4) as u32, at as u32, (at + n) as u32, (i as u64 * ANSWER) as u32];
            list.SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
            list.Dispatch((n / 4).div_ceil(64) as u32, 1, 1);
            at += 2 * n;
        }
        // The sends come after the looks.
        let mut seen = std::collections::HashSet::new();
        let done: Vec<D3D12_RESOURCE_BARRIER> = all
            .iter()
            .filter(|(s, _)| seen.insert(std::sync::Arc::as_ptr(s) as usize))
            .map(|(s, _)| transition(&s.buffer, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST))
            .collect();
        list.ResourceBarrier(&done);
    }
    Some(Looks {
        found: (found, answers as usize),
        _bytes: bytes,
        of: all.into_iter().map(|(s, t)| (s, t.was.len())).collect(),
    })
}

impl Looks {
    /// Whether `shadow` was looked at: it is left in `COPY_DEST`.
    pub(super) fn hold(&self, shadow: &Shadow) -> bool {
        self.of.iter().any(|(s, _)| s.id() == shadow.id())
    }

    /// The submission has run: what it found is counted.
    pub(super) fn read(self) {
        // SAFETY: the mapping holds an answer for each; the card has run.
        let answers = unsafe { std::slice::from_raw_parts(self.found.1 as *const [u32; 4], self.of.len()) };
        let mut stale = STALE.lock().unwrap_or_else(|e| e.into_inner());
        for ((shadow, bytes), &[words, at, card, cpu]) in self.of.iter().zip(answers) {
            let (start, len) = shadow.span();
            let e = stale.entry((start, len)).or_default();
            e.looked += 1;
            e.bytes += *bytes as u64;
            if words > 0 {
                e.sends += 1;
                e.words += u64::from(words);
                if e.some.len() < 4 {
                    e.some.push(format!("{words} words from +{at:#x} (card {card:#x}, sent {cpu:#x}; {})", known(shadow.id(), at as usize)));
                }
            }
        }
        line(&mut stale);
    }
}

/// Once a second: what was found since.
fn line(stale: &mut BTreeMap<(u64, u64), Stale>) {
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = now_ms();
    let said = SAID.load(Ordering::Relaxed);
    if now < said + 1000 || SAID.compare_exchange(said, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let all = std::mem::take(stale);
    let sum = |f: fn(&Stale) -> u64| all.values().map(f).sum::<u64>();
    tracing::info!(
        frame = crate::frame::current(),
        "up-copy check: {} pieces ({} KB) sent up again in {} buffers; {} of them put an older value over {} words the card had written",
        sum(|s| s.looked),
        sum(|s| s.bytes) >> 10,
        all.len(),
        sum(|s| s.sends),
        sum(|s| s.words),
    );
    let mut worst: Vec<_> = all.into_iter().filter(|(_, s)| s.words > 0).collect();
    worst.sort_by_key(|(_, s)| std::cmp::Reverse(s.words));
    for ((start, len), s) in worst.into_iter().take(12) {
        tracing::warn!(
            id = "E-GPU-HOST-UPCHECK-UP-COPY-CHECK-OLDER",
            "up-copy check: older values sent up to {start:#x}+{len:#x}: {} words in {} pieces: {}",
            s.words,
            s.sends,
            s.some.join(", ")
        );
    }
}

/// Of a copy: the ranges shaders were declared to write (joined), and the
/// frame each piece was last fetched in.
#[derive(Default)]
struct Known {
    declared: Vec<(usize, usize)>,
    fetched: HashMap<usize, u64>,
}

static KNOWN: Mutex<BTreeMap<u64, Known>> = Mutex::new(BTreeMap::new());

/// Offsets `[from, to)` of a copy were declared as written.
pub(super) fn declared(copy: u64, from: usize, to: usize) {
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let known = known.entry(copy).or_default();
    if !known.declared.iter().any(|r| r.0 <= from && to <= r.1) {
        join_ranges(&mut known.declared, [(from, to)]);
    }
}

/// A piece from offset `at` on of a copy was fetched.
pub(super) fn fetched(copy: u64, at: usize) {
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    known.entry(copy).or_default().fetched.insert(at / PIECE, crate::frame::current());
}

fn known(copy: u64, at: usize) -> String {
    let all = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(known) = all.get(&copy) else {
        return "no shader was declared to write the buffer".into();
    };
    if !touches(&known.declared, at, at + 4) {
        return "never declared as written there".into();
    }
    // (Fetched pieces begin where title memory's do; the copy may begin
    // inside one.)
    let last = [at / PIECE, (at / PIECE).saturating_sub(1)].iter().filter_map(|p| known.fetched.get(p)).max().copied();
    match last {
        Some(frame) => format!("declared; last fetched {} frames ago", crate::frame::current().saturating_sub(frame)),
        None => "declared; never fetched".into(),
    }
}

/// Reads of title memory through one copy while a flight in the air may
/// write it through another: (reader, writer) by their spans: how often, and
/// the last range they share.
type Crossed = BTreeMap<((u64, u64), (u64, u64)), (u64, usize, usize)>;
static CROSSED: Mutex<(u64, Crossed)> = Mutex::new((0, BTreeMap::new()));

/// Flights are in the air and `runs` are about to be prepared: which
/// refreshes of theirs read title memory that a flight may be writing through
/// another copy of it. Such a refresh takes what was there before the flight
/// (nothing waits for it), and no later one knows that it was too early but
/// for the landing's own write.
pub(super) fn reads(runs: &[&HostList]) {
    let mut writes: Vec<(std::sync::Arc<Shadow>, usize, usize)> = Vec::new();
    let mut all = Vec::new();
    for item in super::line().items() {
        if let Late::Run(flight) = item {
            for (shadow, ranges) in &flight.back {
                writes.extend(ranges.iter().map(|&(a, b)| (shadow.clone(), a, b)));
                join_ranges(&mut all, ranges.iter().copied());
            }
        }
    }
    if writes.is_empty() {
        return;
    }
    let mut crossed = CROSSED.lock().unwrap_or_else(|e| e.into_inner());
    // a set of refreshes is walked once per call, not once per member per
    // list: this is a diagnostic count, so a repeat of a set is not recounted.
    let mut once = super::sets::Once::default();
    for list in runs {
        for step in &list.deferred().copies {
            for (shadow, at, len) in super::sets::refreshes(step, &mut once) {
                let (from, to) = (at, at + len);
                if !touches(&all, from, to) {
                    continue;
                }
                for (writer, a, b) in &writes {
                    if *a < to && from < *b && !std::sync::Arc::ptr_eq(writer, shadow) {
                        let e = crossed.1.entry((shadow.span(), writer.span())).or_default();
                        *e = (e.0 + 1, (*a).max(from), (*b).min(to));
                    }
                }
            }
        }
    }
    let now = now_ms();
    if now < crossed.0 + 4000 {
        return;
    }
    crossed.0 = now;
    let mut all: Vec<_> = std::mem::take(&mut crossed.1).into_iter().collect();
    all.sort_by_key(|(_, e)| std::cmp::Reverse(e.0));
    for (((r, rn), (w, wn)), (n, a, b)) in all.into_iter().take(12) {
        tracing::warn!(
            id = "E-GPU-HOST-UPCHECK-UP-COPY-CHECK-REFRESHES",
            "up-copy check: {n} refreshes of {r:#x}+{rn:#x} read title memory that flights in the air may write through              {w:#x}+{wn:#x} (the last at {a:#x}..{b:#x})"
        );
    }
}

/// The title's buffer copies that are out of their place in a submission:
/// by what is wrong, bytes and destination: how often, the last source, and
/// (for shader writes) how much was declared.
type Misplaced = BTreeMap<(&'static str, usize, usize), (u64, usize, usize)>;
static MISPLACED: Mutex<(u64, Misplaced)> = Mutex::new((0, BTreeMap::new()));

/// A submission is about to be prepared: its title buffer copies are done on
/// the CPU then, all of them before the first of its draws runs. Where that
/// is not the order of its lists: what an earlier draw of it reads of the
/// destination, or shaders of it write there, or an earlier copy of it put
/// there for what lies between; and a source that shaders of it write first.
pub(super) fn order(runs: &[&HostList]) {
    let (mut read, mut written, mut copied): (Vec<(usize, usize)>, Vec<(usize, usize)>, Vec<(usize, usize)>) =
        (Vec::new(), Vec::new(), Vec::new());
    let meets = |all: &[(usize, usize)], from: usize, to: usize| all.iter().rev().find(|r| r.0 < to && from < r.1).copied();
    let mut misplaced = MISPLACED.lock().unwrap_or_else(|e| e.into_inner());
    let mut once = super::sets::Once::default();
    for list in runs {
        for step in &list.deferred().copies {
            match step {
                // a repeat of a set adds ranges its first occurrence added
                // already, and earlier, and `read` is only searched for an
                // earlier overlapping range, so skipping it changes nothing.
                Step::Refresh(..) | Step::RefreshSet(_) => {
                    for (_, at, len) in super::sets::refreshes(step, &mut once) {
                        read.push((at, at + len));
                    }
                }
                Step::GpuWrite(_, at, len) => written.push((*at, *at + *len)),
                &Step::Copy(dst, src, len) => {
                    let mut say = |what: &'static str, range: (usize, usize)| {
                        let e = misplaced.1.entry((what, len, dst)).or_default();
                        *e = (e.0 + 1, src, range.1 - range.0);
                    };
                    if let Some(r) = meets(&written, src, src + len) {
                        say("its source is declared written earlier in the submission", r);
                    }
                    if let Some(r) = meets(&written, dst, dst + len) {
                        say("its destination is declared written earlier in the submission", r);
                    }
                    if let Some(r) = meets(&copied, dst, dst + len) {
                        say("its destination is copied to earlier in the submission", r);
                    } else if let Some(r) = meets(&read, dst, dst + len) {
                        say("its destination is read earlier in the submission", r);
                    }
                    copied.push((dst, dst + len));
                }
                _ => {}
            }
        }
    }
    let now = now_ms();
    if now < misplaced.0 + 4000 {
        return;
    }
    misplaced.0 = now;
    let mut all: Vec<_> = std::mem::take(&mut misplaced.1).into_iter().collect();
    all.sort_by_key(|(_, e)| std::cmp::Reverse(e.0));
    let mut kinds: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for ((what, len, _), (n, ..)) in &all {
        let e = kinds.entry(what).or_default();
        *e = (e.0 + n, e.1 + n * *len as u64);
    }
    for (what, (n, bytes)) in kinds {
        tracing::warn!(id = "E-GPU-HOST-UPCHECK-UP-COPY-CHECK-COPIES", "up-copy check, copies out of place: {n} ({bytes} bytes): {what}");
    }
    for ((what, len, dst), (n, src, declared)) in all.into_iter().take(16) {
        tracing::warn!(id = "E-GPU-HOST-UPCHECK-UP-COPY-CHECK-COPY", "up-copy check, a copy out of place: {n} times {len:#x} bytes from {src:#x} to {dst:#x}: {what} ({declared:#x} bytes there)");
    }
}

/// A run of words that differ at rest.
struct Differs {
    shadow: std::sync::Arc<Shadow>,
    at: usize,
    len: usize,
    words: u32,
}

/// Nothing is in the air, and nothing is sent meanwhile (the submission
/// lock is held): compares every copy in the card's memory with its CPU
/// side, every few seconds.
pub(super) fn at_rest(host: &Host) {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = now_ms();
    if now < LAST.load(Ordering::Relaxed) + 4000 {
        return;
    }
    let began = std::time::Instant::now();
    if look(host).is_none() {
        tracing::warn!(id = "E-GPU-HOST-UPCHECK-UP-COPY-CHECK-LOOK", "up-copy check: the look at rest could not be made");
    }
    look_for_stale();
    tracing::info!(ms = began.elapsed().as_millis(), "up-copy check: the look at rest is done");
    LAST.store(now_ms(), Ordering::Relaxed);
}

/// At rest: copies of title memory, whatever reads them (meshes too), that
/// are not what title memory holds although nothing told that it changed: a
/// refresh will not bring them up to date.
fn look_for_stale() {
    const MOST: usize = 1 << 30;
    let mut by: BTreeMap<(u64, u64), (bool, u64, usize, Vec<String>)> = BTreeMap::new();
    let compared = crate::shadow::stale_pages(MOST, &mut |shadow, page, words, (at, copy, title)| {
        let e = by.entry(shadow.span()).or_insert((shadow.carded(), 0, 0, Vec::new()));
        e.1 += words as u64;
        e.2 += 1;
        if e.3.len() < 4 {
            e.3.push(format!("{words} words in the 64 KiB at {page:#x} (the first at {at:#x}: the copy {copy:#x}, title memory {title:#x})"));
        }
    });
    tracing::info!(
        "up-copy check at rest: {} MB of copies held for unchanged compared with title memory, {} copies are stale",
        compared >> 20,
        by.len()
    );
    let mut by: Vec<_> = by.into_iter().collect();
    by.sort_by_key(|(_, e)| std::cmp::Reverse(e.1));
    for ((start, len), (carded, words, pages, some)) in by.into_iter().take(16) {
        tracing::warn!(
            id = "E-GPU-HOST-UPCHECK-UP-COPY-CHECK-REST",
            "up-copy check at rest, stale: {start:#x}+{len:#x} ({}): {words} words in {pages} pages are not title memory's, and nothing \
             told of it: {}",
            if carded { "on the card" } else { "in PC memory" },
            some.join("; ")
        );
    }
}

/// Sends `list` (recorded by `f`) and waits for it.
fn run(host: &Host, f: impl FnOnce(&ID3D12GraphicsCommandList)) -> Option<()> {
    let (allocator, list) = host.make_prelude()?;
    // SAFETY: objects of our own, waited for before they go.
    unsafe {
        allocator.Reset().ok()?;
        list.Reset(&allocator, None).ok()?;
        f(&list);
        list.Close().ok()?;
        let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
        let event = CreateEventW(None, false, false, None).ok()?;
        host.queue.ExecuteCommandLists(&[Some(list.cast().ok()?)]);
        let done = host.queue.Signal(&fence, 1).and_then(|()| fence.SetEventOnCompletion(1, event));
        if done.is_ok() {
            WaitForSingleObject(event, INFINITE);
        }
        let _ = CloseHandle(event);
        done.ok()
    }
}

/// The words that differ.
fn look(host: &Host) -> Option<u64> {
    let pass = pass(host)?;
    let copies = crate::shadow::carded_copies();
    // (copy, offset, bytes)
    let mut pieces: Vec<(std::sync::Arc<Shadow>, usize, usize)> = Vec::new();
    for shadow in &copies {
        // What has not gone up yet differs rightly.
        let dirty = shadow.card_dirty_now();
        let len = shadow.span().1 as usize & !3;
        for at in (0..len).step_by(PIECE) {
            let n = PIECE.min(len - at);
            if !dirty.iter().any(|&(a, b)| a < at + n && b > at) {
                pieces.push((shadow.clone(), at, n));
            }
        }
    }
    if pieces.is_empty() {
        return Some(0);
    }
    let size = (pieces.len() as u64 * ANSWER).next_multiple_of(256);
    let (found, answers) = host.shared_buffer(size)?;
    // SAFETY: a mapping of that size.
    unsafe { std::ptr::write_bytes(answers, 0, size as usize) };
    run(host, |list| {
        // SAFETY: an open list; live buffers (held by `pieces`).
        unsafe {
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(&pass.pso);
            list.SetComputeRootUnorderedAccessView(3, found.GetGPUVirtualAddress());
            let mut bound = 0;
            for (i, (shadow, at, n)) in pieces.iter().enumerate() {
                let Some((Some(staging), ..)) = shadow.card_sides() else {
                    continue;
                };
                if bound != shadow.id() {
                    bound = shadow.id();
                    list.SetComputeRootShaderResourceView(1, shadow.buffer.GetGPUVirtualAddress());
                    list.SetComputeRootShaderResourceView(2, staging.GetGPUVirtualAddress());
                }
                let at = *at as u32;
                let constants = [at, (*n / 4) as u32, at, at, (i as u64 * ANSWER) as u32];
                list.SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
                list.Dispatch((*n / 4).div_ceil(64) as u32, 1, 1);
            }
        }
    })?;
    // SAFETY: the mapping holds an answer for each; the card has run.
    let answers = unsafe { std::slice::from_raw_parts(answers as *const [u32; 4], pieces.len()) };
    let differs: Vec<Differs> = pieces
        .iter()
        .zip(answers)
        .filter(|(_, a)| a[0] > 0)
        .map(|((shadow, at, len), a)| Differs {
            shadow: shadow.clone(),
            at: *at,
            len: *len,
            words: a[0],
        })
        .collect();
    let bytes: u64 = pieces.iter().map(|p| p.2 as u64).sum();
    let words: u64 = differs.iter().map(|d| u64::from(d.words)).sum();
    tracing::info!(
        frame = crate::frame::current(),
        "up-copy check at rest: {} copies, {} MB; {words} words in {} pieces of them differ from the CPU's side",
        copies.len(),
        bytes >> 20,
        differs.len()
    );
    if differs.is_empty() {
        return Some(0);
    }
    // Per copy, what stands where, of a few pieces.
    const SHOWN: usize = 64;
    let shown = &differs[..differs.len().min(SHOWN)];
    let (held, data) = host.shared_buffer((SHOWN * PIECE) as u64)?;
    run(host, |list| {
        for (i, d) in shown.iter().enumerate() {
            // SAFETY: an open list; live buffers, the ranges in them.
            unsafe { list.CopyBufferRegion(&held, (i * PIECE) as u64, &d.shadow.buffer, d.at as u64, d.len as u64) };
        }
    })?;
    let mut by: BTreeMap<(u64, u64), (u64, usize, Vec<String>)> = BTreeMap::new();
    for d in &differs {
        let e = by.entry(d.shadow.span()).or_default();
        e.0 += u64::from(d.words);
        e.1 += 1;
    }
    for (i, d) in shown.iter().enumerate() {
        let (start, _) = d.shadow.span();
        // SAFETY: the mapping; the copy into it has run.
        let card = unsafe { std::slice::from_raw_parts(data.add(i * PIECE).cast_const(), d.len) };
        let cpu = d.shadow.card_held(d.at, d.len);
        let mut title = vec![0u8; d.len];
        let mapped = read_into((start as usize + d.at) as *const u8, &mut title);
        // Of the words that differ: title memory holds the CPU side's
        // value, the card's, another one.
        let (mut as_cpu, mut as_card, mut other) = (0, 0, 0);
        let mut first = None;
        let (mut low, mut high) = (usize::MAX, 0);
        for at in (0..d.len & !3).step_by(4) {
            let word = |b: &[u8]| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
            let (c, h, t) = (word(card), word(&cpu), word(&title));
            if c == h {
                continue;
            }
            (low, high) = (low.min(at), at);
            first.get_or_insert((at, c, h, t));
            if t == h {
                as_cpu += 1;
            } else if t == c {
                as_card += 1;
            } else {
                other += 1;
            }
        }
        let Some((at, c, h, t)) = first else {
            continue;
        };
        if let Some(e) = by.get_mut(&d.shadow.span())
            && e.2.len() < 6
        {
            e.2.push(format!(
                "{} words in +{:#x}..{:#x} (title memory: {as_cpu} as the CPU's side, {as_card} as the card, {other} neither{}; first: \
                 card {c:#x}, CPU {h:#x}, title {t:#x}; {})",
                d.words,
                d.at + low,
                d.at + high + 4,
                if mapped { "" } else { ", not all mapped" },
                known(d.shadow.id(), d.at + at)
            ));
        }
    }
    let mut by: Vec<_> = by.into_iter().collect();
    by.sort_by_key(|(_, e)| std::cmp::Reverse(e.0));
    for ((start, len), (words, pieces, some)) in by.into_iter().take(16) {
        tracing::warn!(
            id = "E-GPU-HOST-UPCHECK-UP-COPY-CHECK-REST-2",
            "up-copy check at rest: {start:#x}+{len:#x}: {words} words in {pieces} pieces are not the CPU side's: {}",
            some.join("; ")
        );
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_cut_to_whole_words() {
        // Bytes 5..18 of a copy: the words at 8 and 12.
        let (was, new): (Vec<u8>, Vec<u8>) = ((5..18).collect(), (105..118).collect());
        note(u64::MAX, 5, &was, &new);
        let noted = NOTED.lock().unwrap_or_else(|e| e.into_inner()).remove(&u64::MAX).expect("noted");
        let [t] = &noted[..] else { panic!("one piece") };
        assert_eq!((t.at, &t.was[..], &t.new[..]), (8, &was[3..11], &new[3..11]));
    }

    /// The tests below want processes of their own with the relay on: each
    /// `VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 VICTORY_UPCOPY_CHECK=1 cargo
    /// test -p victory-gpu --lib upcheck -- --ignored --test-threads=1
    /// <name>`.
    const LEN: usize = 4 << 20;

    /// Title memory of our own (write-watched, or a view of a section, which
    /// is guarded), and the card copy of the title buffer it is.
    fn title(resource: usize, view: bool) -> (&'static mut [u8], usize, std::sync::Arc<Shadow>) {
        let all = title_of(resource, view, LEN);
        assert!(all.2.carded(), "the copy is in the card's memory");
        all
    }

    fn title_of(resource: usize, view: bool, len: usize) -> (&'static mut [u8], usize, std::sync::Arc<Shadow>) {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_COMMIT, MEM_RESERVE, MapViewOfFile, PAGE_READWRITE, VirtualAlloc,
        };
        const WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: memory of our own, never freed.
        let base = unsafe {
            if view {
                let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, len as u32, std::ptr::null());
                assert!(!section.is_null());
                MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, len).Value.cast::<u8>()
            } else {
                VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | WRITE_WATCH, PAGE_READWRITE).cast::<u8>()
            }
        };
        assert!(!base.is_null());
        crate::shadow::register(resource, base as u64, len as u64);
        let shadow = crate::shadow::find(base as u64, 64).expect("a copy");
        assert!(super::super::relay_exact() && super::super::relay_copy(), "set VICTORY_RELAY=2 VICTORY_RELAY_COPY=1");
        // SAFETY: `len` bytes just committed.
        (unsafe { std::slice::from_raw_parts_mut(base, len) }, base as usize, shadow)
    }

    /// Work for the card that takes some milliseconds.
    struct Slow(ID3D12Resource, ID3D12Resource);

    impl Slow {
        fn new(host: &Host) -> Slow {
            Slow(host.uav_buffer(64 << 20).unwrap(), host.uav_buffer(64 << 20).unwrap())
        }

        fn record(&self, list: &HostList, times: usize) {
            // SAFETY: an open list; live buffers.
            unsafe {
                for _ in 0..times {
                    list.list.CopyBufferRegion(&self.1, 0, &self.0, 0, 64 << 20);
                    list.list.ResourceBarrier(&[
                        transition(&self.1, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON),
                    ]);
                }
            }
        }
    }

    /// A shader's stand-in: `bytes` go to offset `at` of the copy.
    fn write(host: &Host, list: &HostList, shadow: &Shadow, at: usize, bytes: &[u8]) {
        let (upload, data) = host.upload_buffer(bytes.len() as u64).unwrap();
        // SAFETY: the mapping; an open list and live buffers.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
            list.list.CopyBufferRegion(&shadow.buffer, at as u64, &upload, 0, bytes.len() as u64);
            list.list
                .ResourceBarrier(&[transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
        }
        list.keep(&upload);
    }

    /// What the card's side holds, nothing being in the air.
    fn card(host: &Host, shadow: &Shadow) -> Vec<u8> {
        let (held, data) = host.shared_buffer(LEN as u64).unwrap();
        // SAFETY: an open list; live buffers.
        run(host, |list| unsafe { list.CopyBufferRegion(&held, 0, &shadow.buffer, 0, LEN as u64) }).unwrap();
        // SAFETY: the mapping; the copy has run.
        unsafe { std::slice::from_raw_parts(data, LEN) }.to_vec()
    }

    /// A slot a bake needs pointed at a new texture while a list in the air
    /// reads it (`Host::behind_the_card`,
    /// `HostHeap::show_later_than_the_card`): that list reads what the slot
    /// held, the list sent after reads the new texture's bytes, which went
    /// behind the first, and nobody waits for the card. The control writes
    /// the slot at once: the list in the air then reads the new texture.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 and a process of its own"]
    fn a_slot_written_behind_the_lists_in_the_air() {
        use crate::descriptor::{View, host::HostHeap};
        let Some(host) = host() else {
            return;
        };
        const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=1,b0), DescriptorTable(SRV(t0,flags=DESCRIPTORS_VOLATILE)), UAV(u0)"
cbuffer C : register(b0) { uint at; }
Texture2D<float4> t : register(t0);
RWByteAddressBuffer o : register(u0);
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() { o.Store(at, (uint)(t.Load(int3(0, 0, 0)).x * 255.0 + 0.5)); }
"#;
        let code = compile(SOURCE, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
        // SAFETY: the code, with the root signature in it, lives through the calls.
        let (root, pso) = unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .unwrap();
            (root, pso)
        };
        let slow = Slow::new(host);
        let answers = host.uav_buffer(256).unwrap();
        let (held, read) = host.shared_buffer(256).unwrap();
        // Records the upload of a 4x4 texture of the title's full of `value`.
        let upload = |list: &HostList, texture: crate::object::This, value: u8| {
            let before = crate::resource::host_transition(texture, D3D12_RESOURCE_STATE_COPY_DEST.0 as u32);
            let to = crate::resource::host_resource(texture).unwrap();
            let (from, data) = host.upload_buffer(1024).unwrap();
            // SAFETY: the mapping; an open list, live resources; the
            // footprint is within the buffer.
            unsafe {
                std::ptr::write_bytes(data, value, 1024);
                if let Some((_, before)) = before {
                    list.list.ResourceBarrier(&[transition(to, D3D12_RESOURCE_STATES(before as i32), D3D12_RESOURCE_STATE_COPY_DEST)]);
                }
                let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: 4,
                        Height: 4,
                        Depth: 1,
                        RowPitch: 256,
                    },
                };
                list.list.CopyTextureRegion(
                    &D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(to),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    },
                    0,
                    0,
                    0,
                    &D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&from),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                    },
                    None,
                );
                let after = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
                list.list.ResourceBarrier(&[transition(to, D3D12_RESOURCE_STATE_COPY_DEST, after)]);
                crate::resource::host_transition(texture, after.0 as u32);
            }
            list.keep(&from);
        };
        // A title heap, so that the slots are written as in a run
        // (`Shown::show` looks the host heap up among the title's).
        let mut title: crate::object::This = std::ptr::null_mut();
        let desc: [u32; 4] = [0, 8, 1, 0];
        assert_eq!(
            crate::descriptor::create_heap(std::ptr::null_mut(), desc.as_ptr().cast(), &crate::object::IUNKNOWN, &mut title),
            crate::object::S_OK
        );
        let heap: &'static HostHeap = crate::descriptor::heap(title).host().unwrap();
        const SLOT: u32 = 1;
        // Records the slot's texel into answer `at`.
        let reader = |list: &HostList, at: u32| {
            // SAFETY: an open list; our pipeline, heap and buffers.
            unsafe {
                list.list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
                list.list.SetComputeRootSignature(&root);
                list.list.SetPipelineState(&pso);
                list.list.SetComputeRoot32BitConstant(0, at * 4, 0);
                list.list.SetComputeRootDescriptorTable(1, heap.gpu_handle(SLOT));
                list.list.SetComputeRootUnorderedAccessView(2, answers.GetGPUVirtualAddress());
                list.list.Dispatch(1, 1, 1);
                list.list.ResourceBarrier(&[transition(&answers, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.list.CopyBufferRegion(&held, u64::from(at) * 4, &answers, u64::from(at) * 4, 4);
            }
        };
        for round in 0..8u8 {
            let behind = round % 4 != 3;
            let (old, new) = (crate::resource::test_texture(4), crate::resource::test_texture(4));
            let (was, is) = (round * 2 + 17, round * 2 + 18);
            let first = host.new_list().unwrap();
            upload(&first, old, was);
            first.close();
            run_and_settle(host, &first);
            let slot: &'static mut [u32; 4] = Box::leak(Box::new([0; 4]));
            let handle = slot.as_mut_ptr() as u64;
            crate::descriptor::record_for_test(handle, View::Shader(old as usize, None));
            heap.mirror(SLOT, handle, true);
            assert!(heap.texture_slot_made_from(SLOT, handle));
            let in_air = host.new_list().unwrap();
            slow.record(&in_air, 30);
            reader(&in_air, 0);
            in_air.close();
            let number = host.execute_own(&in_air);
            assert_ne!(number, 0);
            let bytes = host.new_list().unwrap();
            upload(&bytes, new, is);
            bytes.close();
            assert_ne!(host.execute_unwaited(&bytes), 0);
            crate::descriptor::record_for_test(handle, View::Shader(new as usize, None));
            let began = std::time::Instant::now();
            if behind {
                let (_, key) = heap.prepare_bake_slot(SLOT, handle).unwrap();
                let (shown, all) = heap.show_later_than_the_card(&[(SLOT, handle, key)]).unwrap();
                assert!(all && !shown.is_empty() && heap.bake_slot_published(SLOT, key));
                assert!(host.behind_the_card(Box::new(move || shown.show())).is_ok());
            } else {
                heap.mirror(SLOT, handle, true);
            }
            let after = host.new_list().unwrap();
            reader(&after, 1);
            after.close();
            assert_ne!(host.execute_own(&after), 0);
            let stood = began.elapsed();
            let still_in_air = crate::host::submissions().1 < number;
            settle_now(WHY_SYNC);
            // SAFETY: the mapping; both readers have run.
            let got = unsafe { std::slice::from_raw_parts(read.cast::<u32>(), 2) };
            eprintln!(
                "round {round}, {}: the list in the air read {} (held {was}), the one after {} (new {is}); in the air when sent: {still_in_air}; the thread was away {} us",
                if behind { "written behind" } else { "written at once" },
                got[0],
                got[1],
                stood.as_micros()
            );
            assert_eq!(got[1], u32::from(is));
            assert!(still_in_air, "the first reader must still be in the air");
            if behind {
                assert_eq!(got[0], u32::from(was), "the list in the air must read the old view");
            } else {
                assert_ne!(got[0], u32::from(was), "the control must show the fault");
            }
        }
    }

    /// What a point of the queue costs the card when it has nothing else
    /// to run: from asking to the work starting.
    #[test]
    #[ignore = "a measurement; wants a host GPU"]
    fn a_point_behind_the_card_is_quick() {
        let Some(host) = host() else {
            return;
        };
        let (told, heard) = std::sync::mpsc::channel();
        let mut us: Vec<u128> = (0..200)
            .map(|_| {
                let (asked, told) = (std::time::Instant::now(), told.clone());
                assert!(host.behind_the_card(Box::new(move || told.send(asked.elapsed().as_micros()).unwrap())).is_ok());
                heard.recv().unwrap()
            })
            .collect();
        us.sort_unstable();
        eprintln!("asked to run, us: median {}, p95 {}, most {}", us[100], us[190], us[199]);
    }

    /// Runs `list` and waits for it.
    fn run_and_settle(host: &Host, list: &HostList) {
        assert_ne!(host.execute_own(list), 0);
        settle_now(WHY_SYNC);
    }

    /// A texture bake's upload is not waited for when no slot moves
    /// (`Host::execute_unwaited`): a list sent after it must read its bytes,
    /// while it is still in the air.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 and a process of its own"]
    fn a_list_sent_behind_an_unwaited_upload_reads_its_bytes() {
        let Some(host) = host() else {
            return;
        };
        const BYTES: u64 = 64 << 10;
        let slow = Slow::new(host);
        let to = host.uav_buffer(BYTES).unwrap();
        let (held, read) = host.shared_buffer(BYTES).unwrap();
        for round in 1..=12u8 {
            let (from, data) = host.upload_buffer(BYTES).unwrap();
            // SAFETY: the mapping.
            unsafe { std::ptr::write_bytes(data, round, BYTES as usize) };
            let upload = host.new_list().unwrap();
            slow.record(&upload, 30);
            // SAFETY: an open list; live buffers (a buffer's state decays between submissions).
            unsafe { upload.list.CopyBufferRegion(&to, 0, &from, 0, BYTES) };
            upload.close();
            let number = host.execute_unwaited(&upload);
            assert_ne!(number, 0, "the upload must be flown");
            let reader = host.new_list().unwrap();
            // SAFETY: as above.
            unsafe { reader.list.CopyBufferRegion(&held, 0, &to, 0, BYTES) };
            reader.close();
            let in_air = crate::host::submissions().1 < number;
            assert_ne!(host.execute_own(&reader), 0);
            settle_now(WHY_SYNC);
            // SAFETY: the mapping; both lists have run.
            let got = unsafe { std::slice::from_raw_parts(read, BYTES as usize) };
            assert!(got.iter().all(|&b| b == round), "round {round}: read {} (upload in the air when sent: {in_air})", got[0]);
            eprintln!("round {round}: upload in the air when the reader was sent: {in_air}");
        }
    }

    /// A second write to a cold piece in the same frame must be visible in
    /// title memory when the queue's fence is published. Run this same test
    /// in separate processes with VICTORY_COMPARE_HOT=0 and =1. The oracle
    /// is identical; the control does not accept a delayed CPU value.
    ///
    /// Set VICTORY_D3D12_DEBUG=1 VICTORY_RELAY=2 VICTORY_RELAY_COPY=1
    /// VICTORY_CARD_BUFFERS_MIN_KB=64 VICTORY_LATE_WAIT=3. Set
    /// VICTORY_EARLY_SIGNAL, VICTORY_DECLARE_LEARNED, VICTORY_DECLARE_BOUND,
    /// VICTORY_DECLARE_PAGES, VICTORY_MARKS, VICTORY_PLACED_BEHIND,
    /// VICTORY_PICKED_WRITES and VICTORY_UPCOPY_CHECK to 0.
    #[test]
    #[ignore = "wants diagnostics, a host GPU, the documented relay settings and a process of its own"]
    fn cold_piece_is_visible_when_its_queue_fence_completes() {
        use super::super::{early_signals, hot, late_signal};
        use crate::object::{S_OK, This};
        use std::ffi::{CStr, c_void};
        use std::sync::Mutex;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_MESSAGE_CALLBACK_IGNORE_FILTERS, D3D12_MESSAGE_CATEGORY, D3D12_MESSAGE_ID,
            D3D12_MESSAGE_SEVERITY, D3D12_MESSAGE_SEVERITY_ERROR, D3D12_MESSAGE_SEVERITY_WARNING,
            ID3D12InfoQueue1,
        };
        use windows::core::{Interface, PCSTR};

        // The relay drains InfoQueue. Its callbacks keep independent notes,
        // and this context stays valid even if unregistering a callback fails.
        static NOTES: Mutex<Vec<(i32, String)>> = Mutex::new(Vec::new());
        unsafe extern "system" fn note(
            category: D3D12_MESSAGE_CATEGORY,
            severity: D3D12_MESSAGE_SEVERITY,
            id: D3D12_MESSAGE_ID,
            description: PCSTR,
            context: *mut c_void,
        ) {
            if severity.0 > D3D12_MESSAGE_SEVERITY_WARNING.0 {
                return;
            }
            let description = if description.0.is_null() {
                String::from("<no description>")
            } else {
                // SAFETY: D3D12 owns the terminated text until this callback returns.
                unsafe { CStr::from_ptr(description.0.cast()) }.to_string_lossy().into_owned()
            };
            // SAFETY: registration passes the stable NOTES mutex, never freed.
            let notes = unsafe { &*context.cast::<Mutex<Vec<(i32, String)>>>() };
            notes.lock().unwrap_or_else(|e| e.into_inner()).push((
                severity.0,
                format!("id={} category={} severity={}: {description}", id.0, category.0, severity.0),
            ));
        }
        struct DebugCapture {
            queue: ID3D12InfoQueue1,
            cookie: Option<u32>,
            notes: &'static Mutex<Vec<(i32, String)>>,
        }
        impl DebugCapture {
            fn finish(mut self) -> Vec<(i32, String)> {
                let cookie = self.cookie.take().expect("a registered debug callback");
                // SAFETY: the registration is ours. Hold no notes lock while
                // unregister waits for callbacks already using that mutex.
                unsafe { self.queue.UnregisterMessageCallback(cookie) }.expect("unregister the D3D12 callback");
                std::mem::take(&mut *self.notes.lock().unwrap_or_else(|e| e.into_inner()))
            }
        }
        impl Drop for DebugCapture {
            fn drop(&mut self) {
                if let Some(cookie) = self.cookie.take() {
                    // SAFETY: cleanup after an earlier failed assertion. The
                    // static context survives even an unregister failure.
                    if let Err(error) = unsafe { self.queue.UnregisterMessageCallback(cookie) } {
                        if std::thread::panicking() {
                            eprintln!("D3D12 callback cleanup also failed: {error}");
                        } else {
                            panic!("unregister the D3D12 callback: {error}");
                        }
                    }
                }
            }
        }

        let requested_hot = match std::env::var("VICTORY_COMPARE_HOT").as_deref() {
            Ok("0") => false,
            Ok("1") => true,
            _ => panic!("select VICTORY_COMPARE_HOT=0 or =1 explicitly for this process"),
        };
        assert_eq!(hot::on(), requested_hot, "the effective initial HOT setting must match this control");
        assert!(!crate::switch::on("VICTORY_D3D12_WARP"), "this gate requires the hardware adapter");
        assert!(!early_signals(), "set VICTORY_EARLY_SIGNAL=0: the fence must follow the real landing");
        assert!(
            !crate::toggled_off!("VICTORY_DECLARE_LEARNED") && !hot::learned() && !crate::declare::bound(),
            "disable learned and bounded write declarations in both controls",
        );
        assert!(!crate::toggled_off!("VICTORY_DECLARE_PAGES"), "set VICTORY_DECLARE_PAGES=0");
        assert!(!crate::toggled_off!("VICTORY_MARKS"), "set VICTORY_MARKS=0");
        assert!(!crate::toggled_off!("VICTORY_PLACED_BEHIND"), "set VICTORY_PLACED_BEHIND=0");
        assert!(!crate::picked::on() && !on(), "disable picked writes and the separate upcopy diagnostic");
        let host = host().expect("a host GPU is required");
        assert!(host.messages.is_some(), "enable the D3D12 debug layer in a diagnostics build");
        assert_eq!(host.log_messages(), None, "device setup");
        let queue: ID3D12InfoQueue1 = host.messages.as_ref().unwrap().cast().expect("ID3D12InfoQueue1 is required");
        let mut cookie = 0;
        // SAFETY: the function has the SDK callback ABI, and NOTES outlives
        // the registration. IGNORE_FILTERS also observes suppressed errors.
        unsafe {
            queue.RegisterMessageCallback(
                Some(note),
                D3D12_MESSAGE_CALLBACK_IGNORE_FILTERS,
                (&NOTES as *const Mutex<Vec<(i32, String)>>).cast_mut().cast(),
                &mut cookie,
            )
        }
        .expect("register the D3D12 callback");
        let debug = DebugCapture { queue, cookie: Some(cookie), notes: &NOTES };
        let (_, start, shadow) = title(0x9b00, false);
        let span = shadow.card_span(start, start + LEN).expect("the whole card copy");
        assert!(span.pieces >= 8, "the declaration must be large enough for cold-piece cuts");
        const AT: usize = (5 << 16) + 512;
        const NEW: u32 = 0xa5b6_c7d8;
        let zero = 0u32.to_le_bytes();

        // Establish both card sides through the ordinary submit/landing path.
        let setup = host.new_list().unwrap();
        shadow.refresh(&setup, start as u64, LEN as u64);
        shadow.gpu_writes(&setup, start as u64, LEN as u64);
        write(host, &setup, &shadow, AT, &zero);
        setup.close();
        assert_ne!(host.execute_own(&setup), 0, "the setup must use the asynchronous relay");
        settle_now(WHY_SYNC);
        assert!(
            shadow.card_sides().is_some_and(|(_, before, _)| before.is_some()),
            "the compare twin is required to exercise the cold-piece path",
        );
        // Expire both existing hot windows (240 changed frames, 8 sent).
        // No piece state is injected, and no production cut is called here.
        for _ in 0..300 {
            crate::frame::test_advance();
        }
        let frame = crate::frame::current();

        // The first declaration in this frame compares an unchanged value.
        let first = host.new_list().unwrap();
        shadow.gpu_writes(&first, start as u64, LEN as u64);
        write(host, &first, &shadow, AT, &zero);
        first.close();
        assert_ne!(host.execute_own(&first), 0, "the first declaration must be flown");
        settle_now(WHY_SYNC);
        // SAFETY: title memory is live, aligned, and its landing has finished.
        assert_eq!(unsafe { ((start + AT) as *const u32).read_volatile() }, 0);

        // The following submission changes that same piece without a frame
        // advance or a CPU write which would make it recently sent again.
        let second = host.new_list().unwrap();
        shadow.gpu_writes(&second, start as u64, LEN as u64);
        write(host, &second, &shadow, AT, &NEW.to_le_bytes());
        second.close();
        let mut fence: This = std::ptr::null();
        assert_eq!(
            crate::fence::create(std::ptr::null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut fence),
            S_OK,
        );
        assert_ne!(host.execute_own(&second), 0, "the second declaration must be flown");
        let queued = late_signal(fence as usize, 1);
        if !queued {
            // With early signals disabled, a false result means the helper
            // already finished the flight. This is Queue::Signal's fallback.
            assert_eq!(crate::fence::signal(fence, 1), S_OK);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while crate::fence::completed(fence) < 1 {
            assert!(std::time::Instant::now() < deadline, "the real queue fence did not complete");
            std::thread::yield_now();
        }
        // The Acquire in completed observes publication after the landing.
        // Save the title value before any new submission or frame advance.
        // SAFETY: the allocation is live and the completed fence orders writes.
        let observed = unsafe { ((start + AT) as *const u32).read_volatile() };
        assert_eq!(hot::on(), requested_hot, "the effective final HOT setting must match this control");
        assert_eq!(crate::frame::current(), frame, "both declarations and the observation share one frame");
        eprintln!(
            "compare_hot={} queued_signal={queued} frame={frame} title_after_fence={observed:#010x} expected={NEW:#010x}",
            hot::on(),
        );

        // This later readback distinguishes a lost GPU write from delayed
        // publication. It cannot change the already captured CPU observation.
        let gpu = card(host, &shadow);
        settle_now(WHY_SYNC);
        let notes = debug.finish();
        for (_, message) in &notes {
            eprintln!("D3D12 callback: {message}");
        }
        let errors: Vec<_> = notes.iter().filter(|(severity, _)| *severity <= D3D12_MESSAGE_SEVERITY_ERROR.0).collect();
        assert!(errors.is_empty(), "D3D12 errors/corruption during cold-piece publication: {errors:#?}");
        assert_eq!(&gpu[AT..AT + 4], NEW.to_le_bytes().as_slice(), "the GPU did perform the second write");
        assert_eq!(observed, NEW, "a completed queue fence must expose the second write in title memory");
    }

    /// (e) of the list in `Host::relay_card_back`'s fetch: a flight's result
    /// is fetched while the next flight is at the same bytes, which ends with
    /// what it found. Without `VICTORY_FETCH_CHECK` title memory keeps what
    /// was in between, and the next refresh of the 64 KiB sends it up.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 and a process of its own"]
    fn a_result_caught_in_between_is_put_right() {
        let Some(host) = host() else {
            return;
        };
        let (title, start, shadow) = title(0x3333, false);
        let slow = Slow::new(host);
        let (mut wrong, mut undone) = (0, 0);
        let mut lists = Vec::new();
        const ROUNDS: usize = 12;
        for round in 0..ROUNDS {
            let result: Vec<u8> = (0..256).map(|i| (round * 17 + i + 1) as u8).collect();
            let between = vec![0u8; 256];
            let a = host.new_list().unwrap();
            shadow.refresh(&a, start as u64, LEN as u64);
            shadow.gpu_writes(&a, start as u64, LEN as u64);
            write(host, &a, &shadow, 1024, &result);
            a.close();
            let b = host.new_list().unwrap();
            shadow.gpu_writes(&b, start as u64, LEN as u64);
            write(host, &b, &shadow, 1024, &between);
            slow.record(&b, 60);
            write(host, &b, &shadow, 1024, &result);
            b.close();
            host.execute_own(&a);
            host.execute_own(&b);
            settle_now(WHY_SYNC);
            wrong += usize::from(title[1024..1280] != result[..]);
            // The title writes beside it: the refresh takes the 64 KiB.
            title[4096] = round as u8 + 1;
            let c = host.new_list().unwrap();
            shadow.refresh(&c, start as u64, LEN as u64);
            c.close();
            host.execute_own(&c);
            settle_now(WHY_SYNC);
            let holds = card(host, &shadow);
            assert_eq!(holds[4096], round as u8 + 1, "the title's write is on the card");
            undone += usize::from(holds[1024..1280] != result[..]);
            lists.extend([a, b, c]);
        }
        eprintln!(
            "{wrong} of {ROUNDS} results wrong in title memory, {undone} undone on the card; pieces checked, suspect, put right: {:?}",
            super::torn::STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect::<Vec<_>>()
        );
        assert_eq!(look(host), Some(0));
        assert_eq!((wrong, undone), (0, 0), "without VICTORY_FETCH_CHECK=1 most are wrong");
    }

    /// What nobody declared: a shader writes a piece through a view that was
    /// not known. The title writes another byte of the piece: it goes up
    /// whole, with title memory's older bytes, and the check says so.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 VICTORY_UPCOPY_CHECK=1 and a process of its own"]
    fn the_check_finds_an_undeclared_write_undone() {
        let Some(host) = host() else {
            return;
        };
        assert!(on(), "set VICTORY_UPCOPY_CHECK=1");
        let (title, start, shadow) = title(0x4444, false);
        let a = host.new_list().unwrap();
        shadow.refresh(&a, start as u64, LEN as u64);
        shadow.gpu_writes(&a, start as u64, 1 << 16);
        write(host, &a, &shadow, (5 << 16) + 512, &[0x77; 64]);
        a.close();
        host.execute_own(&a);
        settle_now(WHY_SYNC);
        assert_eq!(card(host, &shadow)[(5 << 16) + 512], 0x77);
        assert!(title[(5 << 16) + 512] == 0, "it never comes back");
        assert_eq!(look(host), Some(16), "the look at rest finds it");
        title[(5 << 16) + 9000] = 1;
        let b = host.new_list().unwrap();
        shadow.refresh(&b, start as u64, LEN as u64);
        b.close();
        host.execute_own(&b);
        settle_now(WHY_SYNC);
        let undone = card(host, &shadow)[(5 << 16) + 512] == 0;
        let stale = STALE.lock().unwrap_or_else(|e| e.into_inner());
        let found = stale.get(&shadow.span()).map_or(0, |s| s.words);
        eprintln!("undone on the card: {undone}; the check found {found} words");
        assert_eq!((undone, found), (true, 16));
    }

    /// A shader that writes through views it picks: its buffer is found when
    /// it comes to it in turn, and what it writes from then on is landed.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 VICTORY_PICKED_WRITES=1 VICTORY_PICKED_MB=1 and a process of its own"]
    fn writes_through_picked_views_come_back() {
        let Some(host) = host() else {
            return;
        };
        assert!(crate::picked::on(), "set VICTORY_PICKED_WRITES=1");
        let (title, start, shadow) = title(0x6666, true);
        crate::picked::shown(vec![(shadow.clone(), start as u64, (start + LEN) as u64)], true);
        let at = (37 << 16) + 512;
        let mut lists = Vec::new();
        let mut back = Vec::new();
        for round in 0..12u8 {
            // Turns go by frames.
            crate::frame::test_advance();
            title[(37 << 16) + 9000] = round + 1;
            let list = host.new_list().unwrap();
            shadow.refresh(&list, start as u64, LEN as u64);
            crate::picked::runs_in(&list);
            write(host, &list, &shadow, at, &[0x40 + round; 64]);
            list.close();
            host.execute_own(&list);
            settle_now(WHY_SYNC);
            back.push(title[at..at + 64] == [0x40 + round; 64]);
            // The title's own write beside it is on the card, and the
            // shader's stays, once its buffer is known.
            let next = host.new_list().unwrap();
            shadow.refresh(&next, start as u64, LEN as u64);
            next.close();
            host.execute_own(&next);
            settle_now(WHY_SYNC);
            if *back.last().unwrap() {
                let holds = card(host, &shadow);
                assert_eq!((holds[(37 << 16) + 9000], holds[at]), (round + 1, 0x40 + round));
                assert_eq!(look(host), Some(0));
            }
            lists.extend([list, next]);
        }
        eprintln!("came back, by round: {back:?}");
        let first = back.iter().position(|b| *b).expect("it is found");
        assert!(first <= 6 && back[first..].iter().all(|b| *b), "{back:?}");
    }

    /// The title copies another value to the same bytes in each of three
    /// submissions, and each has a draw (a copy here) that reads them. The
    /// card is busy meanwhile, so all three are prepared before the first
    /// runs: each must read its own.
    fn each_reads_its_own(len: usize, resource: usize, carded: bool) {
        let Some(host) = host() else {
            return;
        };
        let (title, start, shadow) = title_of(resource, true, len);
        assert_eq!(shadow.carded(), carded, "where the copy is");
        let slow = Slow::new(host);
        let (out, out_data) = host.shared_buffer(1 << 16).unwrap();
        let mut lists = Vec::new();
        const AT: usize = 8192;
        // All there once.
        let all = host.new_list().unwrap();
        shadow.refresh(&all, start as u64, len as u64);
        all.close();
        host.execute_own(&all);
        settle_now(WHY_SYNC);
        lists.push(all);
        let mut wrong = Vec::new();
        for round in 0..6u8 {
            for v in 0..3u8 {
                title[65_536 + usize::from(v) * 256..][..256].fill(round * 16 + v + 1);
            }
            let busy = host.new_list().unwrap();
            slow.record(&busy, 40);
            busy.close();
            host.execute_own(&busy);
            lists.push(busy);
            for v in 0..3usize {
                let list = host.new_list().unwrap();
                list.defer_copy((start + AT) as *mut u8, (start + 65_536 + v * 256) as *const u8, 256);
                shadow.refresh(&list, (start + AT) as u64, 256);
                // SAFETY: an open list; live buffers.
                unsafe {
                    list.list.CopyBufferRegion(&out, (v * 256) as u64, &shadow.buffer, AT as u64, 256);
                }
                list.close();
                host.execute_own(&list);
                lists.push(list);
            }
            settle_now(WHY_SYNC);
            // SAFETY: a mapping of 64 KiB; the copies into it have run.
            let read = unsafe { std::slice::from_raw_parts(out_data, 768) };
            for v in 0..3u8 {
                let got = read[usize::from(v) * 256];
                if got != round * 16 + v + 1 {
                    wrong.push((round, v, got - round * 16));
                }
            }
        }
        eprintln!("read another submission's value (round, submission, whose + 1): {wrong:?}");
        let stale = STALE.lock().unwrap_or_else(|e| e.into_inner());
        let found = stale.get(&shadow.span()).map_or(0, |s| s.words);
        eprintln!("the check at sends found {found} words");
        assert!(wrong.is_empty());
        assert_eq!(found, 0);
        // With the debug layer (`VICTORY_D3D12_DEBUG=1`, diagnostics).
        assert_eq!(host.log_messages(), None);
    }

    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 and a process of its own"]
    fn each_submission_reads_its_own_copy_on_the_card() {
        each_reads_its_own(LEN, 0x7777, true);
    }

    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 and a process of its own"]
    fn each_submission_reads_its_own_copy_in_pc_memory() {
        each_reads_its_own(256 << 10, 0x8888, std::env::var_os("VICTORY_CARD_ALL").is_some_and(|v| v == "1"));
    }

    /// What a draw of `list` reads at `at`: comes to `out`.
    fn read_out(list: &HostList, shadow: &std::sync::Arc<Shadow>, at: usize, n: usize, out: (&ID3D12Resource, u64)) {
        shadow.refresh(list, shadow.span().0 + at as u64, n as u64);
        // SAFETY: an open list; live buffers.
        unsafe {
            list.list.CopyBufferRegion(out.0, out.1, &shadow.buffer, at as u64, n as u64);
            list.list
                .ResourceBarrier(&[transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        }
    }

    /// Copies, shader writes and reads in random order, within lists and
    /// across submissions in the air, the title's CPU writing sources in
    /// between: every read sees what stands before it, and in the end title
    /// memory and the copies hold the last of everything.
    fn in_order(resource: usize, sizes: [usize; 3]) {
        let Some(host) = host() else {
            return;
        };
        let buffers: Vec<_> = sizes.iter().enumerate().map(|(i, &n)| title_of(resource + i, i == 0, n)).collect();
        let slow = Slow::new(host);
        let (out, out_data) = host.shared_buffer(1 << 20).unwrap();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64 ^ resource as u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as usize % n
        };
        // Of each buffer: the first 4 KiB are the title's own (sources), the
        // next 12 are written by copies and shaders.
        const OWN: usize = 4096;
        const ALL: usize = 16384;
        // (Of the third only the first 4 KiB: shaders never write it.)
        let mut model = [vec![0u8; ALL], vec![0u8; ALL], vec![0u8; ALL]];
        let mut titles: Vec<&'static mut [u8]> = Vec::new();
        let mut made = Vec::new();
        for (title, start, shadow) in buffers {
            titles.push(title);
            made.push((start, shadow));
        }
        let mut lists = Vec::new();
        for (start, shadow) in &made {
            let all = host.new_list().unwrap();
            shadow.refresh(&all, *start as u64, ALL as u64);
            all.close();
            host.execute_own(&all);
            lists.push(all);
        }
        settle_now(WHY_SYNC);
        for round in 0..150 {
            // (offset in `out`, what was expected, where from)
            let mut expected: Vec<(usize, Vec<u8>, String)> = Vec::new();
            let mut told = String::new();
            for submission in 0..1 + next(5) {
                for _ in 0..next(6) {
                    let (b, at) = (next(3), next(OWN / 64) * 64);
                    let value = next(255) as u8 + 1;
                    // (A copy with one side is what submissions in the air
                    // read: the title's CPU waits for them, as it does.)
                    if !made[b].1.carded() {
                        settle_now(WHY_SYNC);
                    }
                    titles[b][at..at + 64].fill(value);
                    model[b][at..at + 64].fill(value);
                }
                let list = host.new_list().unwrap();
                if next(3) == 0 {
                    slow.record(&list, 4 + next(12));
                }
                for op in 0..1 + next(10) {
                    let word = |next: &mut dyn FnMut(usize) -> usize| OWN + next((ALL - OWN - 256) / 4) * 4;
                    match next(5) {
                        0 | 1 => {
                            let (d, s) = (next(2), next(3));
                            let n = 4 * (1 + next(64));
                            let to = word(&mut next);
                            let from = if s == 2 || next(2) == 0 { next((OWN - 256) / 4) * 4 } else { word(&mut next) };
                            if d == s && from < to + n && to < from + n {
                                continue;
                            }
                            assert!(list.place_copy(made[d].0 + to, made[s].0 + from, n), "done in the list");
                            let bytes = model[s][from..from + n].to_vec();
                            model[d][to..to + n].copy_from_slice(&bytes);
                            told += &format!("\n  s{submission} op{op}: copy {d}+{to:#x} <- {s}+{from:#x} {n:#x}");
                        }
                        2 => {
                            let (b, at, n) = (next(2), word(&mut next), 4 * (1 + next(32)));
                            let value = next(255) as u8 + 1;
                            let (start, shadow) = &made[b];
                            shadow.refresh(&list, (*start + at) as u64, n as u64);
                            shadow.gpu_writes(&list, (*start + at) as u64, n as u64);
                            write(host, &list, shadow, at, &vec![value; n]);
                            model[b][at..at + n].fill(value);
                            told += &format!("\n  s{submission} op{op}: shader {b}+{at:#x} {n:#x} = {value:#x}");
                        }
                        _ => {
                            let (b, n) = (next(2), 256);
                            let at = if next(4) == 0 { next((OWN - 256) / 4) * 4 } else { word(&mut next) };
                            let place = expected.len() * 256;
                            read_out(&list, &made[b].1, at, n, (&out, place as u64));
                            expected.push((place, model[b][at..at + n].to_vec(), format!("s{submission} op{op}: read {b}+{at:#x}")));
                        }
                    }
                }
                list.close();
                host.execute_own(&list);
                lists.push(list);
            }
            settle_now(WHY_SYNC);
            for (at, bytes, what) in expected {
                // SAFETY: inside the mapping; the copies into it have run.
                let got = unsafe { std::slice::from_raw_parts(out_data.add(at), bytes.len()) };
                if let Some(k) = (0..bytes.len()).find(|&k| got[k] != bytes[k]) {
                    panic!("round {round}, {what}: at +{k:#x} {:#x}, not {:#x}{told}", got[k], bytes[k]);
                }
            }
            for (b, title) in titles.iter().enumerate() {
                if let Some(k) = (0..ALL).find(|&k| title[k] != model[b][k]) {
                    panic!("round {round}: title memory {b}+{k:#x} is {:#x}, not {:#x}{told}", title[k], model[b][k]);
                }
            }
            // Brought up to date by the next, the copies hold it too.
            let list = host.new_list().unwrap();
            for (b, (_, shadow)) in made.iter().enumerate() {
                read_out(&list, shadow, 0, ALL, (&out, (b * ALL) as u64));
            }
            list.close();
            host.execute_own(&list);
            lists.push(list);
            settle_now(WHY_SYNC);
            for (b, model) in model.iter().enumerate() {
                // SAFETY: as above.
                let got = unsafe { std::slice::from_raw_parts(out_data.add(b * ALL), ALL) };
                if let Some(k) = (0..ALL).find(|&k| got[k] != model[k]) {
                    panic!("round {round}: the copy {b}+{k:#x} is {:#x}, not {:#x}{told}", got[k], model[k]);
                }
            }
            if on() {
                assert_eq!(look(host), Some(0), "round {round}");
            }
        }
        eprintln!(
            "copies at their place, bytes, out of host copies, into textures: {:?}",
            super::place::STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect::<Vec<_>>()
        );
    }

    /// Two buffers with two sides.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 and a process of its own"]
    fn copies_stand_where_the_list_has_them_on_the_card() {
        in_order(0x9100, [LEN, LEN, LEN]);
    }

    /// One in the card's memory, one in the PC's (one side without
    /// `VICTORY_CARD_ALL`).
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 and a process of its own"]
    fn copies_stand_where_the_list_has_them_mixed() {
        in_order(0x9200, [LEN, 256 << 10, 256 << 10]);
    }

    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 and a process of its own"]
    fn copies_stand_where_the_list_has_them_in_pc_memory() {
        in_order(0x9300, [256 << 10, 256 << 10, LEN]);
    }

    /// As the title records it: copy, draw, copy, draw in one list; a source
    /// a shader writes first; a counter copied to zero and counted up.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 and a process of its own"]
    fn copy_draw_copy_draw() {
        let Some(host) = host() else {
            return;
        };
        let (title, start, shadow) = title_of(0x9400, true, LEN);
        let (out, out_data) = host.shared_buffer(1 << 16).unwrap();
        let all = host.new_list().unwrap();
        shadow.refresh(&all, start as u64, LEN as u64);
        all.close();
        host.execute_own(&all);
        settle_now(WHY_SYNC);
        title[0..64].fill(1);
        title[64..128].fill(2);
        title[128..192].fill(0);
        let list = host.new_list().unwrap();
        const D: usize = 0x10000;
        const S: usize = 0x20000;
        assert!(list.place_copy(start + D, start, 64));
        read_out(&list, &shadow, D, 64, (&out, 0));
        assert!(list.place_copy(start + D, start + 64, 64));
        read_out(&list, &shadow, D, 64, (&out, 64));
        // A shader writes S, and it is copied on.
        shadow.gpu_writes(&list, (start + S) as u64, 64);
        write(host, &list, &shadow, S, &[7; 64]);
        assert!(list.place_copy(start + D + 64, start + S, 64));
        read_out(&list, &shadow, D + 64, 64, (&out, 128));
        // Zero, counted up, taken away.
        assert!(list.place_copy(start + D + 128, start + 128, 64));
        shadow.gpu_writes(&list, (start + D + 128) as u64, 64);
        write(host, &list, &shadow, D + 128, &[5; 64]);
        assert!(list.place_copy(start + D + 192, start + D + 128, 64));
        read_out(&list, &shadow, D + 192, 64, (&out, 192));
        // What a copy into a texture takes of S here.
        let between = list.place_source(start + S, 64).expect("shaders write it");
        shadow.gpu_writes(&list, (start + S) as u64, 64);
        write(host, &list, &shadow, S, &[9; 64]);
        // SAFETY: an open list; live buffers.
        unsafe { list.list.CopyBufferRegion(&out, 256, &between, 0, 64) };
        assert!(list.place_source(start + (1 << 20), 64).is_some(), "the buffer is written");
        // And zero for the next frame.
        assert!(list.place_copy(start + D + 128, start + 128, 64));
        list.close();
        host.execute_own(&list);
        settle_now(WHY_SYNC);
        // SAFETY: the mapping; the copies into it have run.
        let read = unsafe { std::slice::from_raw_parts(out_data, 320) };
        assert_eq!(read[256], 7, "what a texture takes");
        assert_eq!([read[0], read[64], read[128], read[192]], [1, 2, 7, 5], "what the draws read");
        assert_eq!(
            [title[D], title[D + 64], title[D + 128], title[D + 192], title[S]],
            [2, 7, 0, 5, 9],
            "title memory"
        );
        let holds = card(host, &shadow);
        assert_eq!([holds[D], holds[D + 64], holds[D + 128], holds[D + 192], holds[S]], [2, 7, 0, 5, 9], "the card");
        assert_eq!(look(host), Some(0));
        // With the debug layer.
        if let Some(said) = host.log_messages() {
            eprintln!("{said}");
        }
    }

    /// A list writes a constant buffer and binds it next (`host/card_order.rs`): what the card fill gives the read
    /// is what was written, not what stood there before the list, after a copy of the title's and after a shader's
    /// write, and the source is left in the state the write left it. Fails with `VICTORY_CARD_FILL_ORDER=0`.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 and a process of its own"]
    fn a_constant_the_list_copied_is_read_after_the_copy() {
        let Some(host) = host() else {
            return;
        };
        let (title, start, shadow) = title_of(0x9480, true, LEN);
        const D: usize = 0x10000;
        const S: usize = 0x20000;
        title[0..64].fill(2);
        title[D..D + 64].fill(1);
        title[S..S + 64].fill(1);
        let (out, out_data) = host.shared_buffer(1 << 16).unwrap();
        let all = host.new_list().unwrap();
        shadow.refresh(&all, start as u64, LEN as u64);
        all.close();
        host.execute_own(&all);
        settle_now(WHY_SYNC);
        let list = host.new_list().unwrap();
        let fill = |from: usize, to: u64| {
            let (chunk, gpu) = list.card_fill_any(&shadow, (start + from) as u64, 64).expect("a fill");
            // SAFETY: an open list; the fill's buffer is in the read states, which a copy source is one of.
            unsafe { list.list.CopyBufferRegion(&out, to, &*chunk, gpu - chunk.GetGPUVirtualAddress(), 64) };
        };
        let turn = |before, after| {
            // SAFETY: an open list and a live buffer.
            unsafe { list.list.ResourceBarrier(&[transition(&shadow.buffer, before, after)]) };
        };
        assert!(list.place_copy(start + D, start, 64));
        fill(D, 0);
        // A shader's write: the stand-in's bytes, the declaration, and the state a dispatch promotes the copy to.
        write(host, &list, &shadow, S, &[7; 64]);
        shadow.gpu_writes(&list, (start + S) as u64, 64);
        turn(D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        fill(S, 64);
        turn(D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
        list.close();
        host.execute_own(&list);
        settle_now(WHY_SYNC);
        // SAFETY: the mapping; the copy into it has run.
        let read = unsafe { std::slice::from_raw_parts(out_data, 128) };
        assert_eq!([read[0], read[64]], [2, 7]);
        // (Said with `VICTORY_D3D12_DEBUG=1` in a diagnostics build: the states the copies leave.)
        assert_eq!(host.log_messages(), None);
    }

    /// The compare list follows title copies in the same ExecuteCommandLists:
    /// there is no buffer-state decay between the copies and its root SRVs.
    /// Match the launcher's VICTORY_CARD_BUFFERS_MIN_KB=64: the device's
    /// default threshold can leave these 4 MiB fixtures in shared memory.
    #[test]
    #[ignore = "wants diagnostics, VICTORY_D3D12_DEBUG=1 VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 VICTORY_CARD_BUFFERS_MIN_KB=64 and a process of its own"]
    fn placed_copies_are_readable_in_the_same_submission() {
        let host = host().expect("a host GPU is required");
        assert!(host.messages.is_some(), "enable the D3D12 debug layer in a diagnostics build");
        assert_eq!(host.log_messages(), None, "device setup");
        let pass = pass(host).expect("the compare pipeline");
        let (reference, reference_data) = host.upload_buffer(64).unwrap();
        let (found, found_data) = host.shared_buffer(256).unwrap();
        // SAFETY: mappings of the requested sizes, not submitted yet.
        unsafe {
            std::ptr::write_bytes(reference_data, 0, 64);
            std::ptr::write_bytes(found_data, 0, 256);
        }
        let mut cases = Vec::new();
        for kind in 0..3 {
            let (_, start, source) = title_of(0x9600 + kind * 2, false, LEN);
            assert!(source.carded(), "set VICTORY_CARD_BUFFERS_MIN_KB=64 to exercise a default-heap title buffer");
            let list = host.new_list().unwrap();
            let value = 0x21u8 + kind as u8;
            let bytes = [value; 64];
            let (target, at) = if kind == 0 {
                // The list's private upload memory supplies the copy.
                assert!(list.place_copy(start, bytes.as_ptr() as usize, bytes.len()));
                (source, 0)
            } else {
                // A source already owned by GPU writes, either another
                // buffer or an earlier range of the destination itself.
                source.gpu_writes(&list, start as u64, 64);
                write(host, &list, &source, 0, &bytes);
                let (target, to, at) = if kind == 1 {
                    let (_, to, target) = title_of(0x9601 + kind * 2, false, LEN);
                    (target, to, 0)
                } else {
                    (source.clone(), start + 256, 256)
                };
                assert!(list.place_copy(to, start, 64));
                (target, at)
            };
            // This test submits the host lists directly so their debug
            // errors cannot be consumed by the normal landing logger.
            for step in &list.deferred().copies {
                if let Step::Placed(placed) = step {
                    placed.prepare(true);
                }
            }
            list.close();
            cases.push((list, target, at, u32::from_le_bytes([value; 4])));
        }
        let check = host.new_list().unwrap();
        // SAFETY: open list; all buffers and the pipeline live through the
        // fence. Each dispatch writes its own 16-byte result.
        unsafe {
            check.list.SetComputeRootSignature(&pass.root);
            check.list.SetPipelineState(&pass.pso);
            check.list.SetComputeRootShaderResourceView(2, reference.GetGPUVirtualAddress());
            check.list.SetComputeRootUnorderedAccessView(3, found.GetGPUVirtualAddress());
            for (i, (_, shadow, at, _)) in cases.iter().enumerate() {
                check.list.SetComputeRootShaderResourceView(1, shadow.buffer.GetGPUVirtualAddress());
                let constants = [*at, 16, 0, 0, i as u32 * 16];
                check.list.SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
                check.list.Dispatch(1, 1, 1);
            }
        }
        check.close();
        let lists: Vec<_> = cases.iter().map(|(list, ..)| list).chain([&check])
            .map(|list| Some(list.list.cast::<ID3D12CommandList>().unwrap())).collect();
        // SAFETY: closed, live command lists; the single call deliberately
        // shares one promotion/decay scope. No submission helper drains the
        // debug queue before it is asserted below.
        unsafe {
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            paged_before(&host.queue, &HOST_PAGED);
            host.queue.ExecuteCommandLists(&lists);
            host.queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            let done = WaitForSingleObject(event, 10_000);
            CloseHandle(event).unwrap();
            assert_eq!(done, windows::Win32::Foundation::WAIT_OBJECT_0, "copy/compare fence");
        }
        assert_eq!(host.log_messages(), None, "copy/compare resource states");
        // SAFETY: each answer is inside the mapping and the fence completed.
        let answers = unsafe { std::slice::from_raw_parts(found_data.cast::<[u32; 4]>(), cases.len()) };
        for ((_, _, at, value), answer) in cases.iter().zip(answers) {
            assert_eq!(answer[0], 16, "all copied words were read by the shader");
            assert!(answer[1] >= *at && answer[1] < *at + 64);
            assert_eq!(&answer[2..], &[*value, 0]);
        }
    }

    /// The copy must finish reading its source before a later shader
    /// overwrites it. Unlike `write`, this overwrite is a real dispatch:
    /// no copy or global barrier can hide a missing COPY -> ALL dependency.
    #[test]
    #[ignore = "wants diagnostics, VICTORY_D3D12_DEBUG=1 VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 VICTORY_CARD_BUFFERS_MIN_KB=64 VICTORY_PLACE_COPY_TRANSITION_ONLY=1 and a process of its own"]
    fn placed_copy_finishes_reading_before_source_overwrite() {
        assert!(crate::toggled_off!("VICTORY_PLACE_COPY_TRANSITION_ONLY"), "enable the optimized copy path");
        let host = host().expect("a host GPU is required");
        assert!(host.messages.is_some(), "enable the D3D12 debug layer in a diagnostics build");
        assert_eq!(host.log_messages(), None, "device setup");
        const OVERWRITE: &str = r#"
#define RS "RootConstants(num32BitConstants=3, b0), UAV(u0), UAV(u1), UAV(u2)"
cbuffer Work : register(b0) { uint words; uint destination; uint value; };
RWByteAddressBuffer source : register(u0);
RWByteAddressBuffer target : register(u1);
RWByteAddressBuffer observed : register(u2);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= words) return;
    uint at = id.x * 4u;
    source.Store(at, value ^ id.x);
    observed.Store(at, target.Load(destination + at));
}
"#;
        let code = compile(OVERWRITE, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
        // SAFETY: the code contains the root signature and lives through
        // creation; the description borrows that live signature.
        let (root, pso) = unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
            let pso: ID3D12PipelineState = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            }).unwrap();
            (root, pso)
        };
        const BYTES: usize = 1 << 20;
        const WORDS: usize = BYTES / 4;
        const NEW: u32 = 0xa7d3_1c69;
        let old = |i: usize| 0x318e_5f02u32 ^ (i as u32).wrapping_mul(0x9e37_79b9);
        let bytes: Vec<u8> = (0..WORDS).flat_map(|i| old(i).to_le_bytes()).collect();
        for same in [true, false] {
            let (_, start, source) = title_of(0x9700 + usize::from(same), false, LEN);
            let (target, to, offset) = if same {
                (source.clone(), start + 2 * BYTES, 2 * BYTES)
            } else {
                let (_, to, target) = title_of(0x9702, false, LEN);
                (target, to, 0)
            };
            assert!(source.carded() && target.carded(), "use device-local title copies");
            let (observed, observed_data) = host.shared_buffer(BYTES as u64).unwrap();
            let (after, after_data) = host.shared_buffer(BYTES as u64).unwrap();
            let list = host.new_list().unwrap();
            source.gpu_writes(&list, start as u64, BYTES as u64);
            write(host, &list, &source, 0, &bytes);
            assert!(list.place_copy(to, start, BYTES));
            // SAFETY: an open list, live resources, disjoint source and
            // destination ranges inside their buffers. In the self-copy
            // case nothing synchronizes between place_copy and Dispatch.
            unsafe {
                if !same {
                    // A distinct source still has its legacy read state.
                    // This case needs the state change; the self-copy above
                    // relies only on place_copy's final transition.
                    list.list.ResourceBarrier(&[transition(
                        &source.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    )]);
                }
                list.list.SetComputeRootSignature(&root);
                list.list.SetPipelineState(&pso);
                list.list.SetComputeRoot32BitConstants(0, 3, [WORDS as u32, offset as u32, NEW].as_ptr().cast(), 0);
                list.list.SetComputeRootUnorderedAccessView(1, source.buffer.GetGPUVirtualAddress());
                list.list.SetComputeRootUnorderedAccessView(2, target.buffer.GetGPUVirtualAddress());
                list.list.SetComputeRootUnorderedAccessView(3, observed.GetGPUVirtualAddress());
                list.list.Dispatch((WORDS as u32).div_ceil(64), 1, 1);
                list.list.ResourceBarrier(&[transition(
                    &source.buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.list.CopyBufferRegion(&after, 0, &source.buffer, 0, BYTES as u64);
            }
            list.close();
            // SAFETY: the closed list, resources and pipeline live through
            // the fence; no submission helper consumes the debug messages.
            unsafe {
                let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                let event = CreateEventW(None, false, false, None).unwrap();
                paged_before(&host.queue, &HOST_PAGED);
                host.queue.ExecuteCommandLists(&[Some(list.list.cast::<ID3D12CommandList>().unwrap())]);
                host.queue.Signal(&fence, 1).unwrap();
                fence.SetEventOnCompletion(1, event).unwrap();
                let done = WaitForSingleObject(event, 10_000);
                CloseHandle(event).unwrap();
                assert_eq!(done, windows::Win32::Foundation::WAIT_OBJECT_0, "copy/overwrite fence");
            }
            assert_eq!(host.log_messages(), None, "copy/overwrite resource states, same buffer: {same}");
            // SAFETY: both mappings contain WORDS aligned dwords and the
            // fence completed every GPU write before these CPU reads.
            let (observed, after) = unsafe {
                (std::slice::from_raw_parts(observed_data.cast::<u32>(), WORDS),
                 std::slice::from_raw_parts(after_data.cast::<u32>(), WORDS))
            };
            for i in 0..WORDS {
                assert_eq!(observed[i], old(i), "copied word {i}, same buffer: {same}");
                assert_eq!(after[i], NEW ^ i as u32, "overwritten word {i}, same buffer: {same}");
            }
        }
    }

    /// Declared writes beside the title's own, in the same 64 KiB pieces and
    /// dword by dword, flights landing while later ones are in the air: in
    /// the end title memory and the card hold what each wrote last. (A byte
    /// is written by flights or by the title, not both at a time.)
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 and a process of its own"]
    fn declared_writes_beside_the_titles_own_stay() {
        let Some(host) = host() else {
            return;
        };
        for view in [false, true] {
            beside(host, 0x5555 + usize::from(view), view);
        }
    }

    fn beside(host: &Host, resource: usize, view: bool) {
        let (title, start, shadow) = title(resource, view);
        let slow = Slow::new(host);
        // A small generator: the runs are the same each time.
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as usize % n
        };
        // What memory should hold: pieces 0..8 are used, words of them by
        // turns the title's (even) and the shaders' (odd).
        const USED: usize = 8 << 16;
        let mut model = vec![0u8; USED];
        let mut lists = Vec::new();
        for round in 0..800usize {
            // The title writes some of its words, flights in the air or not.
            for _ in 0..next(24) {
                let at = next(USED / 8) * 8;
                let value = ((round as u32) << 8 | next(256) as u32).to_le_bytes();
                title[at..at + 4].copy_from_slice(&value);
                model[at..at + 4].copy_from_slice(&value);
            }
            // A submission: reads all or a part, writes a declared part.
            let list = host.new_list().unwrap();
            let (from, to) = match next(4) {
                0 => (0, LEN),
                1 => {
                    let a = next(8) << 16;
                    (a, a + (1 << 16))
                }
                _ => {
                    let a = next(USED - 4096) & !255;
                    (a, a + 256 * (1 + next(16)))
                }
            };
            shadow.refresh(&list, (start + from) as u64, (to - from) as u64);
            if next(5) > 0 {
                shadow.gpu_writes(&list, (start + from) as u64, (to - from) as u64);
                if next(3) == 0 {
                    slow.record(&list, 1 + next(3));
                }
                for _ in 0..1 + next(6) {
                    let words = (to.min(USED) - from) / 8;
                    let at = from + next(words) * 8 + 4;
                    // Now and then something in between first.
                    if next(4) == 0 {
                        write(host, &list, &shadow, at, &[0xEE; 4]);
                        slow.record(&list, 1);
                    }
                    let value = if next(3) == 0 { [7, 7, 7, 7] } else { (0x8000_0000 | (round as u32) << 8 | next(256) as u32).to_le_bytes() };
                    write(host, &list, &shadow, at, &value);
                    model[at..at + 4].copy_from_slice(&value);
                }
            }
            list.close();
            host.execute_own(&list);
            lists.push(list);
            if round % 40 == 39 {
                // Everything refreshed, landed and looked at.
                let all = host.new_list().unwrap();
                shadow.refresh(&all, start as u64, LEN as u64);
                all.close();
                host.execute_own(&all);
                settle_now(WHY_SYNC);
                let all = host.new_list().unwrap();
                shadow.refresh(&all, start as u64, LEN as u64);
                all.close();
                host.execute_own(&all);
                settle_now(WHY_SYNC);
                lists.push(all);
                assert_eq!(look(host), Some(0), "round {round}: the card's side is the CPU's side");
                let holds = card(host, &shadow);
                let wrong = |held: &[u8]| (0..USED / 4).filter(|w| held[w * 4..w * 4 + 4] != model[w * 4..w * 4 + 4]).collect::<Vec<_>>();
                let (on_card, in_title) = (wrong(&holds), wrong(title));
                assert!(
                    on_card.is_empty() && in_title.is_empty(),
                    "round {round}: words {on_card:x?} on the card and {in_title:x?} in title memory are not what was written last"
                );
                assert_eq!(host.log_messages(), None);
            }
        }
    }
}
