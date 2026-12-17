//! Exact-target, bounded, diagnostic-only live creation/lookup/draw provenance.
//! Separate from packed_draw_proof receipts: no command completion claimed.
//! All identifiers are local to one process; only hashes, not title bytes.
use super::{Shader, host::{GraphicsState, HostPipeline}};
use std::sync::{Arc, OnceLock, atomic::{AtomicU64, Ordering}};
use windows::core::Interface;

pub(super) const LOG: &str = "victory_gpu::host::packed_provenance";
pub(super) const KINDS: [&str; 4] = ["direct", "indexed", "indirect", "indirect-indexed"];
pub(super) const PHYSICAL: usize = 4;
pub(super) const LOOKUP: usize = 16;
const BUILD: usize = 18;
// Separate from translated demand, build, lookup and physical eligibility.
pub(super) const RECORD_BIND: usize = 20;
pub(super) const RECORD_DRAW: usize = 21; // direct, indexed, indirect (unclassified)
pub(super) const RECORD_SUBMIT: usize = 24;
pub(super) const RECORD_LEAVE: usize = 25;
pub(super) const TITLE_DROP: usize = 26;
const CATEGORIES: usize = 27;
// Four independent origins per target: book warming cannot starve live creation.
static REQUESTS: [[AtomicU64; 4]; 2] = [const { [const { AtomicU64::new(0) }; 4] }; 2];
static EVENTS: [[AtomicU64; CATEGORIES]; 2] = [const { [const { AtomicU64::new(0) }; CATEGORIES] }; 2];

// Independent provenance-only mode: two program families, at most one
// additional piece and one additional stock container per family. IDs never
// alias the existing exact packed targets. No query backing is requested.
const FAMILY_BIT: u64 = 1 << 63;
const FAMILY_SLOTS: usize = 8;
const SEQ_LIMIT: u64 = (FAMILY_BIT - 1) >> 5;
struct Family {
    program: [u8; 16],
    program_hex: String,
    piece: String,
    stock: String,
}
fn parse_families(value: &str) -> Option<Vec<Family>> {
    let mut out = Vec::<Family>::new();
    for item in value.split(',') {
        let mut parts = item.trim().split(':');
        let digest = |s: &str, n: usize| {
            (s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_ascii_lowercase())
        };
        let program_hex = digest(parts.next()?, 32)?;
        let mut program = [0; 16];
        for (i, b) in program.iter_mut().enumerate() {
            *b = u8::from_str_radix(&program_hex[i * 2..i * 2 + 2], 16).ok()?;
        }
        let piece = digest(parts.next()?, 64)?;
        let stock = digest(parts.next()?, 64)?;
        if parts.next().is_some() || out.len() == 2 || piece == stock
            || out.iter().any(|f| f.program == program || f.piece == piece || f.piece == stock
                || f.stock == piece || f.stock == stock) { return None; }
        out.push(Family { program, program_hex, piece, stock });
    }
    (!out.is_empty()).then_some(out)
}
fn families() -> Option<&'static [Family]> {
    static FAMILIES: OnceLock<Option<Vec<Family>>> = OnceLock::new();
    FAMILIES.get_or_init(|| {
        let value = std::env::var("VICTORY_PACKED_FAMILY_PROVENANCE").ok()?;
        // Do not alter any exact packed receipt/admission semantics.
        if crate::host::packed_draw_proof::target_hash(0).is_some() {
            tracing::warn!(target: LOG, "packed family provenance disabled: exact packed proof configured");
            return None;
        }
        let Some(families) = parse_families(&value) else {
            tracing::warn!(target: LOG, "invalid packed family provenance configuration");
            return None;
        };
        tracing::info!(target: LOG, families = %value, async_log = ?std::env::var("VICTORY_LOG_ASYNC").ok(),
            "packed family provenance configuration (no query proof)");
        Some(families)
    }).as_deref()
}
pub(super) fn family_enabled() -> bool { families().is_some() }
static FAMILY_HASHES: [OnceLock<String>; FAMILY_SLOTS] = [const { OnceLock::new() }; FAMILY_SLOTS];
static FAMILY_OVERFLOW: [std::sync::atomic::AtomicBool; FAMILY_SLOTS] =
    [const { std::sync::atomic::AtomicBool::new(false) }; FAMILY_SLOTS];
static FAMILY_REQUESTS: [[AtomicU64; 4]; FAMILY_SLOTS] =
    [const { [const { AtomicU64::new(0) }; 4] }; FAMILY_SLOTS];
static FAMILY_EVENTS: [[AtomicU64; CATEGORIES]; FAMILY_SLOTS] =
    [const { [const { AtomicU64::new(0) }; CATEGORIES] }; FAMILY_SLOTS];

// Format and full container digest both matter: a program key never becomes
// a container digest. Exact configured hashes cannot be admitted as the
// wrong format/family even if a corrupted configuration names them.
fn family_slot(families: &[Family], program: [u8; 16], piece: bool, hash: &str) -> Option<usize> {
    let index = families.iter().position(|f| f.program == program)?;
    let f = &families[index];
    if families.iter().enumerate().any(|(i, other)|
        (other.piece == hash && (i != index || !piece)) ||
        (other.stock == hash && (i != index || piece))) { return None; }
    let variant = if piece {
        if f.piece == hash { 0 } else { 2 }
    } else if f.stock == hash { 1 } else { 3 };
    Some(index * 4 + variant)
}
const VARIANTS: [&str; 4] = ["exact-piece", "exact-stock", "alternate-piece", "alternate-stock"];
fn family_program(bytes: &[u8]) -> Option<([u8; 16], bool)> {
    let container = victory_shader::Container::parse(bytes).ok()?;
    let pieces = container.parts.iter().filter(|p| p.fourcc == victory_shader::FourCC::PIECES).count();
    let hashes = container.parts.iter().filter(|p| p.fourcc == victory_shader::FourCC::HASH).count();
    if pieces + hashes != 1 { return None; }
    let piece = pieces == 1;
    let program = if piece { victory_shader::pieces::program_of_pieces(bytes)? }
        else { container.part(victory_shader::FourCC::HASH)?.data.get(4..20)?.try_into().ok()? };
    Some((program, piece))
}
fn family_select(families: &[Family], bytes: &[u8]) -> Option<usize> {
    let (program, piece) = family_program(bytes)?;
    // Do not hash unrelated stages; only the metadata lookup is global.
    if !families.iter().any(|f| f.program == program) { return None; }
    let digest = blake3::hash(bytes).to_hex();
    let slot = family_slot(families, program, piece, digest.as_str())?;
    let f = &families[slot / 4];
    let known = FAMILY_HASHES[slot].get_or_init(|| {
        tracing::info!(target: LOG, slot, program = %f.program_hex, variant = VARIANTS[slot % 4],
            vs = %digest, "packed family variant registered (not demand)");
        digest.to_string()
    });
    if known.as_str() != digest.as_str() {
        if !FAMILY_OVERFLOW[slot].swap(true, Ordering::Relaxed) {
            tracing::warn!(target: LOG, slot, program = %f.program_hex, kept = %known, omitted = %digest,
                "packed family variant capacity exhausted (coverage incomplete)");
        }
        return None;
    }
    Some(slot)
}
fn family_id(slot: usize, source: usize, seq: u64) -> Option<u64> {
    (slot < FAMILY_SLOTS && source < 4 && seq > 0 && seq <= SEQ_LIMIT)
        .then_some(FAMILY_BIT | (seq << 5) | ((source as u64) << 3) | slot as u64)
}
fn is_family(id: u64) -> bool { id & FAMILY_BIT != 0 }
fn family_index(id: u64) -> usize { (id & 7) as usize }
fn sequence(id: u64) -> u64 {
    if is_family(id) { (id & !FAMILY_BIT) >> 5 } else { id >> 3 }
}

/// Raw title graphics request refused before a reconstructed VS exists. The
/// caller reads just the bounded terminal metadata record on those failures.
/// No fabricated container/companion hash, no demand claim.
pub(super) fn family_raw_refusal(program: [u8; 16], phase: &'static str, reason: &str) {
    let Some(families) = families() else { return };
    let Some(index) = families.iter().position(|f| f.program == program) else { return };
    static RAW: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];
    let category = usize::from(phase == "graphics-parts");
    if let Some(ordinal) = take(&RAW[index][category]).filter(|n| sample_count(*n)) {
        tracing::info!(target: LOG, program = %families[index].program_hex, ordinal, phase, reason,
            frame = crate::frame::current(), world_seen = super::failures::world_up(),
            origin = "live-graphics-pieces", "packed family raw request refused before container reconstruction");
    }
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if family_enabled() { return true; }
        if !std::env::var("VICTORY_PACKED_PROVENANCE").is_ok_and(|v| v == "1") { return false; }
        let a = crate::host::packed_draw_proof::target_hash(0);
        let b = crate::host::packed_draw_proof::target_hash(1);
        tracing::info!(target: LOG, enabled = a.is_some(), target_0 = ?a, target_1 = ?b,
            async_log = ?std::env::var("VICTORY_LOG_ASYNC").ok(), "packed provenance configuration");
        a.is_some()
    })
}

fn take(counter: &AtomicU64) -> Option<u64> {
    counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        (n < SEQ_LIMIT).then_some(n + 1)
    }).ok().map(|n| n + 1)
}

fn sample_count(n: u64) -> bool { n != 0 && (n <= 64 || n.is_power_of_two()) }
pub(super) fn sampled(id: u64) -> bool { sample_count(sequence(id)) }
pub(super) fn hash(id: u64) -> &'static str {
    if is_family(id) {
        return FAMILY_HASHES[family_index(id)].get().map(String::as_str).unwrap_or_default();
    }
    crate::host::packed_draw_proof::target_hash((id & 1) as usize).unwrap_or_default()
}

/// Independent counters per target and event category, first 64 and powers
/// of two thereafter. No recurring allocation, lock or log flood.
pub(super) fn sample_event(id: u64, category: usize) -> Option<u64> {
    if id == 0 { return None; }
    let counter = if is_family(id) { &FAMILY_EVENTS[family_index(id)][category] }
        else { &EVENTS[(id & 1) as usize][category] };
    take(counter).filter(|n| sample_count(*n))
}

pub(super) fn stage_hashes<'a>(stages: impl Iterator<Item = (&'static str, &'a [u8])>) -> Vec<(&'static str, String)> {
    stages.map(|(stage, bytes)| (stage, blake3::hash(bytes).to_hex().to_string())).collect()
}

pub(super) fn state_hash(graphics: Option<&GraphicsState>) -> Option<String> {
    graphics.map(|g| {
        let mut bytes = Vec::new();
        g.put(&mut bytes);
        blake3::hash(&bytes).to_hex().to_string()
    })
}

pub(super) fn request<'a>(stages: impl Iterator<Item = (&'static str, &'a [u8])> + Clone,
    graphics: Option<&GraphicsState>, origin: &'static str) -> u64 {
    if !enabled() { return 0; }
    let Some((_, vs)) = stages.clone().find(|(stage, _)| *stage == "vertex") else { return 0 };
    let source = match origin {
        "live-graphics-pieces" => 0, "live-other" => 1, "book-name-only" => 2, "book-make" => 3,
        _ => return 0,
    };
    if let Some(families) = families() {
        let Some(slot) = family_select(families, vs) else { return 0 };
        let Some(seq) = take(&FAMILY_REQUESTS[slot][source]) else { return 0 };
        let Some(id) = family_id(slot, source, seq) else { return 0 };
        if sampled(id) {
            let companion_hashes = stage_hashes(stages);
            let state = state_hash(graphics);
            tracing::info!(target: LOG, request = id, sequence = seq, slot,
                program = %families[slot / 4].program_hex, variant = VARIANTS[slot % 4],
                origin, frame = crate::frame::current(), world_seen = super::failures::world_up(),
                vs = %hash(id), stages = ?companion_hashes, state = ?state,
                topology = graphics.map_or(0, |g| g.topology.0),
                "packed family exact-container request (not draw demand)");
        }
        return id;
    }
    let Some(target) = crate::host::packed_draw_proof::target_index(vs) else { return 0; };
    let Some(seq) = take(&REQUESTS[target][source]) else { return 0; };
    let id = (seq << 3) | ((source as u64) << 1) | target as u64;
    if sampled(id) {
        let companion_hashes = stage_hashes(stages);
        let state = state_hash(graphics);
        tracing::info!(target: LOG, request = id, sequence = seq, target_index = target,
            origin, frame = crate::frame::current(), vs = %crate::host::packed_draw_proof::target_hash(target).unwrap_or_default(),
            stages = ?companion_hashes, state = ?state, topology = graphics.map_or(0, |g| g.topology.0),
            "packed exact request (not draw demand)");
    }
    id
}

pub(super) fn from_shaders(shaders: &[Arc<Shader>], graphics: Option<&GraphicsState>, origin: &'static str) -> u64 {
    request(shaders.iter().map(|s| (s.stage, s.container.as_ref())), graphics, origin)
}

pub(super) fn refused(id: u64, stage: &[u8], phase: &'static str, reason: &str) {
    if sampled(id) {
        tracing::info!(target: LOG, request = id, phase, reason,
            failed_stage = %blake3::hash(stage).to_hex(), "packed exact request refused before handout");
    }
}

pub(super) fn pso(p: &HostPipeline) -> usize { p.pso.as_raw() as usize }

pub(super) fn build(id: u64, key: &str, made: Option<&HostPipeline>, origin: &'static str) {
    if let Some(ordinal) = sample_event(id, BUILD + usize::from(made.is_some())) {
        tracing::info!(target: LOG, request = id, vs = %hash(id), ordinal, title_key = %key, origin,
            frame = crate::frame::current(), made = made.is_some(), pso = made.map_or(0, pso),
            packed = made.is_some_and(|p| p.packed_vertex), proof = ?made.and_then(|p| p.packed_proof),
            rect_stage = made.is_some_and(|p| p.rects), host_name = ?made.map(|p| p.name.as_ref()),
            "packed host build result (publication not claimed)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packed_family_provenance_container_formats_are_distinct() {
        fn container(parts: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
            let mut bytes = vec![0; 32 + parts.len() * 4];
            bytes[..4].copy_from_slice(b"DXBC");
            bytes[28..32].copy_from_slice(&(parts.len() as u32).to_le_bytes());
            for (i, (tag, data)) in parts.iter().enumerate() {
                let offset = bytes.len() as u32;
                bytes[32 + i * 4..36 + i * 4].copy_from_slice(&offset.to_le_bytes());
                bytes.extend_from_slice(*tag);
                bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
                bytes.extend_from_slice(data);
            }
            let total = bytes.len() as u32;
            bytes[24..28].copy_from_slice(&total.to_le_bytes());
            bytes
        }
        let program = [0x12; 16];
        let mut stock = [0; 20];
        stock[4..20].copy_from_slice(&program);
        let mut piece = [0; 80];
        piece[..4].copy_from_slice(b"VPP1");
        piece[0x28..0x2c].copy_from_slice(&32u32.to_le_bytes());
        piece[48] = 0x43;
        piece[52..68].copy_from_slice(&program);
        let s = container(&[(b"HASH", &stock)]);
        let p = container(&[(b"VPCS", &piece)]);
        assert_eq!(family_program(&s), Some((program, false)));
        assert_eq!(family_program(&p), Some((program, true)));
        assert_ne!(blake3::hash(&s), blake3::hash(&p));
        assert_eq!(family_program(&container(&[(b"HASH", &stock), (b"VPCS", &piece)])), None);
        assert_eq!(family_program(&container(&[(b"HASH", &stock), (b"HASH", &stock)])), None);
        assert_eq!(family_program(&container(&[(b"HASH", &stock[..19])])), None);
        assert_eq!(family_program(&s[..s.len()-1]), None);
        piece[48] = 0;
        assert_eq!(family_program(&container(&[(b"VPCS", &piece)])), None);
    }
    #[test]
    fn packed_family_provenance_ids_and_selection_are_exact() {
        let program = "12".repeat(16);
        let program2 = "34".repeat(16);
        let piece = "a".repeat(64);
        let stock = "b".repeat(64);
        let alt = "c".repeat(64);
        let other = "d".repeat(64);
        let fs = parse_families(&format!("{program}:{piece}:{stock},{program2}:{other}:{alt}")).unwrap();
        assert_eq!(family_slot(&fs, [0x12; 16], true, &piece), Some(0));
        assert_eq!(family_slot(&fs, [0x12; 16], false, &stock), Some(1));
        assert_eq!(family_slot(&fs, [0x12; 16], true, &"e".repeat(64)), Some(2));
        assert_eq!(family_slot(&fs, [0x12; 16], false, &"e".repeat(64)), Some(3));
        assert_eq!(family_slot(&fs, [0x12; 16], false, &piece), None);
        assert_eq!(family_slot(&fs, [0x12; 16], true, &other), None);
        assert_eq!(family_slot(&fs, [0x99; 16], true, &piece), None);
        assert!(parse_families(&format!("{program}:{piece}:{stock},{program2}:{stock}:{other}")).is_none());
        assert!(parse_families(&format!("{program}:{piece}:{stock},{program}:{other}:{alt}")).is_none());
        assert!(parse_families("").is_none());
        assert!(parse_families(&format!("{program}:{piece}:{piece}")).is_none());
        assert!(parse_families(&format!("{program}:{piece}:{stock}:extra")).is_none());
        assert!(parse_families(&format!("{}:{piece}:{stock}", "z".repeat(32))).is_none());
        assert!(parse_families(&format!("{program}:{}:{stock}", &piece[..63])).is_none());
        assert!(parse_families(&format!("{program}:{piece}:{stock},")).is_none());
        assert_eq!(parse_families(&format!("{program}:{}:{stock}", piece.to_uppercase())).unwrap()[0].piece, piece);
        for slot in 0..8 {
            for source in 0..4 {
                let id = family_id(slot, source, 64).unwrap();
                assert!(is_family(id) && sampled(id));
                assert_eq!(family_index(id), slot);
                assert_eq!((id >> 3) & 3, source as u64);
                assert_eq!(sequence(id), 64);
                assert!(!sampled(family_id(slot, source, 65).unwrap()));
            }
        }
        assert!(family_id(8, 0, 1).is_none());
        assert!(family_id(0, 4, 1).is_none());
        assert!(family_id(0, 0, SEQ_LIMIT + 1).is_none());
        assert!(!is_family((SEQ_LIMIT << 3) | 7));
    }
    #[test]
    fn packed_provenance_sample_budget_is_bounded() {
        assert!(!sampled(0));
        assert!(sampled(8)); assert!(sampled(15));
        assert!(sampled(512)); assert!(sampled(519));
        assert!(!sampled(520)); assert!(sampled(1024));
        let a = AtomicU64::new(0);
        let b = AtomicU64::new(0);
        for _ in 0..100 { let _ = take(&a); }
        assert_eq!(take(&b), Some(1));
        assert_eq!(take(&a), Some(101));
    }
}
