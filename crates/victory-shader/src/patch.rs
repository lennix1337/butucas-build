//! `VICTORY_SHADER_PATCH=1` (off by default, read once): stretches of a title program's GFX10 code replaced
//! before anything reads it, by rules of the title's facts (`shader.patch` of [`victory_core::title`]; none
//! without them). For a program whose code has no good form on a host of 32-lane waves (a serial walk spread
//! over a wave of 64, which then translates a lane at a time), or that reads memory no lane has written (a
//! group's shared words that only thread 0 stores, in groups where thread 0 is not running), and only on such
//! a host. A rule is valid console code with the console's results; its words are the title's, so they stay in
//! the title folder.
//!
//! One rule a string: `<code bytes> <FNV-1a 64 of the code as stored> <from> <to> <word> ...`, all but the
//! first in hex. The words replace `from..to`; what they do not fill is `s_nop`. The key is the code, so
//! containers that differ only around it share a rule, and a program of another build is not touched.
//! Part of the translation: the shader cache keys on the switch and on [`key`].

use std::sync::atomic::{AtomicU64, Ordering};

const S_NOP: u32 = 0xBF80_0000;

struct Rule {
    len: usize,
    fnv: u64,
    from: usize,
    to: usize,
    words: Vec<u32>,
}

/// Programs patched since the start (a translation served from the shader cache is not parsed for it).
static APPLIED: AtomicU64 = AtomicU64::new(0);

/// See [`APPLIED`].
pub fn applied() -> u64 {
    APPLIED.load(Ordering::Relaxed)
}

pub fn on() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_SHADER_PATCH"))
}

/// `VICTORY_DECAL_DEFRAG_PATCH=1` (off): only restore the original compute
/// containers of `shader.patch_runs` with one complete matching code rule.
/// Never use the broad patch catalog on other programs for this switch.
pub fn decal_on() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_DECAL_DEFRAG_PATCH"))
}

fn restore_enabled() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| {
        let off = |name| crate::asked::var_os(name).is_none_or(|v| v.is_empty() || v == "0");
        (on() || decal_on()) && off("VICTORY_SHADER_REPLACE") && off("VICTORY_NATIVE_PASSES")
    })
}

/// `VICTORY_WATER_TILE_ALLOC=1` (off): independent, exact-code rules for the
/// water tile lists' per-lane slot reservations. The other shader patches
/// need not be enabled, and the normal translation still tracks all stores.
pub fn tile_alloc_on() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_WATER_TILE_ALLOC"))
}

/// The rules as written, for [`crate::emit::title_key`]; empty with the switch off.
pub(crate) fn key() -> String {
    let all = |list| crate::asked::list(list).join(";");
    let mut key = if on() { all("shader.patch") } else { String::new() };
    if on() || decal_on() {
        use std::fmt::Write;
        let _ = write!(key, ";decal-defrag-v1:{}:{}:{}:{}:", decal_on(), restore_enabled(), restore_names().is_some(), restore_rules().is_some());
        key.push_str(&all("shader.patch_runs"));
        key.push(':');
        key.push_str(&all("shader.patch"));
    }
    if tile_alloc_on() {
        key.push_str(";water-tile-alloc:");
        key.push_str(&all("shader.water_tile_alloc"));
    }
    key
}

fn parse(text: &str) -> Option<Rule> {
    let mut f = text.split_whitespace();
    let len = f.next()?.parse().ok()?;
    let fnv = u64::from_str_radix(f.next()?, 16).ok()?;
    let from = usize::from_str_radix(f.next()?, 16).ok()?;
    let to = usize::from_str_radix(f.next()?, 16).ok()?;
    let words: Vec<u32> = f.map(|w| u32::from_str_radix(w, 16)).collect::<Result<_, _>>().ok()?;
    let fits = from < to && to <= len && from % 4 == 0 && to % 4 == 0 && words.len() <= (to - from) / 4;
    fits.then_some(Rule { len, fnv, from, to, words })
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

fn restore_rules() -> Option<&'static [Rule]> {
    static RULES: crate::asked::Memo<Option<Vec<Rule>>> = crate::asked::Memo::new();
    RULES.get(|| parse_restore_rules(&crate::asked::strict_list("shader.patch")?)).as_deref()
}

fn parse_restore_rules(text: &[&str]) -> Option<Vec<Rule>> {
    text.iter().map(|s| parse(s).filter(|r| !r.words.is_empty() && r.len.is_multiple_of(4))).collect()
}

fn restore_identity(bytes: &[u8], c: &crate::Container<'_>, names: &[&str]) -> bool {
    let hash = blake3::hash(bytes).to_hex();
    names.iter().filter(|&&h| h == &hash[..16]).count() == 1
        && c.parts.iter().filter(|p| p.fourcc == crate::FourCC::DXIL).count() == 1
        && c.part(crate::FourCC::ACCC).is_none()
        && c.part(crate::FourCC::PIECES).is_none()
        && c.part(crate::FourCC::DXIL).is_some_and(|p| crate::native::is_xdat_native(p.data))
        && bytes.get(0x18..0x1c).is_some_and(|s| u32::from_le_bytes(s.try_into().expect("four bytes")) as usize == bytes.len())
}

fn restore_names() -> Option<&'static [&'static str]> {
    static NAMES: crate::asked::Memo<Option<Vec<&'static str>>> = crate::asked::Memo::new();
    NAMES.get(|| {
        let names = crate::asked::strict_list("shader.patch_runs")?;
        names.iter().all(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())).then_some(names)
    }).as_deref()
}

pub(crate) fn restore_candidate(bytes: &[u8], c: &crate::Container<'_>) -> bool {
    // (which programs are restored is asked of each; the switches only of those)
    crate::emit::host_settings()[0] == 32
        && crate::asked::restore(crate::emit::sites::hash(bytes))
        && restore_enabled()
        && restore_names().is_some_and(|names| restore_identity(bytes, c, names))
}

/// The rules that restore the program of `hash`, if `shader.patch_runs` names it: what a
/// translation takes of the two lists ([`crate::asked`]).
pub(crate) fn restored_by(hash: u64) -> Option<Vec<&'static str>> {
    let name = format!("{hash:016x}");
    restore_names()?.contains(&name.as_str()).then(|| crate::asked::strict_list("shader.patch").unwrap_or_default())
}

fn restore_rule<'a>(programs: &[crate::NativeProgram], rules: &'a [Rule]) -> Option<&'a Rule> {
    let [p] = programs else { return None };
    if p.stage != crate::HwStage::Cs || !p.wave64
        || !matches!(&p.io, crate::native::StageIo::Cs(cs) if cs.threads == [128, 1, 1])
    {
        return None;
    }
    let fnv = fnv1a(&p.code);
    let mut matching = rules.iter().filter(|r| r.len == p.code.len() && r.fnv == fnv);
    let rule = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    // Validate the entire resulting instruction stream, including branches
    // across the replaced interval. No partial application on a bad rule.
    let mut code = p.code.clone();
    apply_rule(&mut code, rule);
    (code != p.code && crate::gfx10::decode(&code).is_ok()).then_some(rule)
}

/// The admission check and the actual native decode use the same selector on
/// the unmodified code, never on a stock alias or a reconstructed container.
pub fn decal_selected(bytes: &[u8]) -> bool {
    if !restore_enabled() || crate::emit::host_settings()[0] != 32 {
        return false;
    }
    // Avoid inflating any other program on the pipeline creation thread.
    let hash = blake3::hash(bytes).to_hex();
    if !restore_names().is_some_and(|names| names.contains(&&hash[..16])) {
        return false;
    }
    let Ok(c) = crate::Container::parse(bytes) else { return false };
    if !restore_candidate(bytes, &c) {
        return false;
    }
    let Some(part) = c.part(crate::FourCC::DXIL) else { return false };
    let Ok(programs) = crate::native::native_programs_raw(part.data) else { return false };
    restore_rules().is_some_and(|rules| restore_rule(&programs, rules).is_some())
}

pub(crate) fn apply_decal(programs: &mut [crate::NativeProgram]) -> bool {
    let Some(rule) = restore_rules().and_then(|rules| restore_rule(programs, rules)) else { return false };
    apply_rule(&mut programs[0].code, rule);
    APPLIED.fetch_add(1, Ordering::Relaxed);
    true
}

fn apply_rule(code: &mut [u8], rule: &Rule) {
    let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
    for (word, at) in words.zip(code[rule.from..rule.to].as_chunks_mut::<4>().0) {
        *at = word.to_le_bytes();
    }
}

/// `VICTORY_SUN_TILE_PACK` (on; `=0` is the code as the title stored it): the rules of `shader.sun_tile_pack`
/// (the same string form as `shader.patch`), for the one program `emit.sun_tile_pack` names
/// ([`crate::emit`] `title_rules`; no other program takes them, whatever its code). They pack the sun
/// shadow's per-tile result into the word the tile store reads, with integer scalar code only: the
/// result is exact for every input, and `s_nop` fills nothing. Not part of `VICTORY_SHADER_PATCH`.
fn sun_tile_on() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::var("VICTORY_SUN_TILE_PACK").ok().as_deref().map(str::trim) != Some("0"))
}

/// The rules as written, for the key of the program that takes them.
pub(crate) fn sun_tile_key() -> String {
    format!(";sun-tile-pack:{}", crate::asked::list("shader.sun_tile_pack").join(";"))
}

/// The rules of `list` for code of `len` bytes, if `on`. The switch is asked only for a length a
/// rule of the list is for, so that flipping it retranslates the programs of those lengths.
fn rules_for(list: &'static str, len: usize, on: fn() -> bool, out: &mut Vec<Rule>) {
    if crate::asked::lengths(list).contains(&len) && on() {
        out.extend(crate::asked::rules(list, len).into_iter().filter_map(parse));
    }
}

/// `code` (a program's GFX10 code as stored) with what the rules replace in it. Any thread that translates.
pub(crate) fn apply(code: &mut [u8]) {
    // (only for a host of 32-lane waves: with the console's waves the title's code has its form; asked
    // each time, as the host is known only once its device is made)
    if crate::emit::host_settings()[0] != 32 {
        return;
    }
    let len = code.len();
    let mut rules = Vec::new();
    rules_for("shader.patch", len, on, &mut rules);
    rules_for("shader.water_tile_alloc", len, tile_alloc_on, &mut rules);
    // (the sun tile rules are the program's own: the thread translating it says so)
    if crate::emit::sun_tile_pack_now() {
        rules_for("shader.sun_tile_pack", len, sun_tile_on, &mut rules);
    }
    if rules.is_empty() {
        return;
    }
    let fnv = fnv1a(code);
    let mut any = false;
    for rule in rules.iter().filter(|r| r.fnv == fnv) {
        apply_rule(code, rule);
        any = true;
    }
    if any {
        APPLIED.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(all(test, windows))]
mod decal_gpu_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{ComputeIo, StageIo};

    fn compute() -> crate::NativeProgram {
        crate::NativeProgram {
            stage: crate::HwStage::Cs,
            wave64: true,
            vgprs: 4,
            layout: vec![],
            used: vec![],
            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [128, 1, 1] }),
            code: [S_NOP, 0xBF81_0000u32].into_iter().flat_map(u32::to_le_bytes).collect(),
        }
    }

    #[test]
    fn restoration_requires_one_complete_matching_rule_and_layout() {
        let p = compute();
        let rule = format!("8 {:016x} 0 4 bf800001", fnv1a(&p.code));
        let rules = parse_restore_rules(&[&rule]).unwrap();
        let selected = restore_rule(std::slice::from_ref(&p), &rules).unwrap();
        let mut code = p.code.clone();
        apply_rule(&mut code, selected);
        assert_eq!(&code[..4], &0xBF80_0001u32.to_le_bytes());
        assert_eq!(&code[4..], &p.code[4..]);
        assert!(restore_rule(std::slice::from_ref(&p), &[]).is_none());
        assert!(restore_rule(&[p.clone(), p.clone()], &rules).is_none());
        let duplicate = parse_restore_rules(&[&rule, &rule]).unwrap();
        assert!(restore_rule(std::slice::from_ref(&p), &duplicate).is_none());
        let mut mismatch = p.clone();
        mismatch.code[0] ^= 2;
        assert!(restore_rule(&[mismatch], &rules).is_none());
        let mut mismatch = p.clone();
        mismatch.wave64 = false;
        assert!(restore_rule(&[mismatch], &rules).is_none());
        let mut mismatch = p.clone();
        mismatch.io = StageIo::Cs(ComputeIo { rsrc2: 0, threads: [64, 1, 1] });
        assert!(restore_rule(&[mismatch], &rules).is_none());
        for bad in ["malformed", "8 1 0 4", "8 1 1 4 bf800001", "8 1 0 c bf800001", "8 1 0 4 bf800001 bf800001"] {
            assert!(parse_restore_rules(&[&rule, bad]).is_none(), "{bad}");
        }
        let noop = format!("8 {:016x} 0 4 bf800000", fnv1a(&p.code));
        let noop = parse_restore_rules(&[&noop]).unwrap();
        assert!(restore_rule(std::slice::from_ref(&p), &noop).is_none());
        let bad_branch = format!("8 {:016x} 0 4 bf827fff", fnv1a(&p.code));
        let bad_branch = parse_restore_rules(&[&bad_branch]).unwrap();
        assert!(restore_rule(&[p], &bad_branch).is_none());
    }

    fn container(fourcc: crate::FourCC, part: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; 36];
        bytes[..4].copy_from_slice(b"DXBC");
        bytes[0x18..0x1c].copy_from_slice(&((44 + part.len()) as u32).to_le_bytes());
        bytes[0x1c..0x20].copy_from_slice(&1u32.to_le_bytes());
        bytes[0x20..0x24].copy_from_slice(&36u32.to_le_bytes());
        bytes.extend_from_slice(&fourcc.0);
        bytes.extend_from_slice(&(part.len() as u32).to_le_bytes());
        bytes.extend_from_slice(part);
        bytes
    }

    #[test]
    fn restoration_identity_is_original_container_not_native_part_or_alias() {
        let mut xdat = vec![0; 36];
        xdat[24..28].copy_from_slice(b"XDAT");
        let bytes = container(crate::FourCC::DXIL, &xdat);
        let hash = blake3::hash(&bytes).to_hex();
        let name = &hash[..16];
        let parsed = crate::Container::parse(&bytes).unwrap();
        assert!(restore_identity(&bytes, &parsed, &[name]));
        assert!(!restore_identity(&bytes, &parsed, &[name, name]));
        assert!(!restore_identity(&bytes, &parsed, &[]));
        let mut alias = bytes.clone();
        alias[4] = 1; // same native part, different original container
        assert!(!restore_identity(&alias, &crate::Container::parse(&alias).unwrap(), &[name]));
        for fourcc in [crate::FourCC::ACCC, crate::FourCC::PIECES] {
            let alias = container(fourcc, &xdat);
            let hash = blake3::hash(&alias).to_hex();
            assert!(!restore_identity(&alias, &crate::Container::parse(&alias).unwrap(), &[&hash[..16]]));
        }
        xdat[..4].copy_from_slice(b"FSPX");
        let alias = container(crate::FourCC::DXIL, &xdat);
        let hash = blake3::hash(&alias).to_hex();
        assert!(!restore_identity(&alias, &crate::Container::parse(&alias).unwrap(), &[&hash[..16]]));
    }

    /// Run in its own test process with the targeted switch on and an original
    /// container and title facts outside the source tree. Never embed a game
    /// fixture or its identity in this test. This checks admission/decode
    /// agreement, not execution equivalence of the two GPU programs.
    #[test]
    #[ignore = "requires external original container and title facts"]
    fn external_decal_container_admission_matches_decode() {
        let path = std::path::PathBuf::from(crate::asked::var_os("VICTORY_DECAL_QUALIFY_CONTAINER")
            .expect("set the external container path"));
        victory_core::ensure_outside_repo(&path).expect("external fixture only");
        assert!(decal_on() && !on() && restore_enabled(), "enable only the targeted patch");
        let bytes = std::fs::read(path).expect("read external container");
        let c = crate::Container::parse(&bytes).expect("parse external container");
        crate::emit::with_test_host_wave(32, || {
            assert!(decal_selected(&bytes), "actual original container rejected");
            let raw = crate::native::native_programs_raw(c.part(crate::FourCC::DXIL).unwrap().data).unwrap();
            let rule = restore_rule(&raw, restore_rules().unwrap()).expect("unique complete rule");
            let mut expected = raw.clone();
            apply_rule(&mut expected[0].code, rule);
            assert!(expected[0].code != raw[0].code);
            assert!(expected[0].code[..rule.from] == raw[0].code[..rule.from]);
            assert!(expected[0].code[rule.to..] == raw[0].code[rule.to..]);
            let actual = crate::native::container_programs(&bytes, &c).unwrap();
            assert!(actual == expected, "admission and actual native decode disagree");
            assert!(crate::gfx10::decode(&actual[0].code).is_ok());
        });
        crate::emit::with_test_host_wave(64, || assert!(!decal_selected(&bytes)));
    }

    // Models of the scan's observable ordered candidate list, not an ISA
    // interpreter. The input is an already traversed, valid header sequence:
    // address recurrence, bounds, LDS aliasing and the unchanged suffix need
    // separate qualification on the real program. Include rejected headers in
    // each 64-header batch; stopping after 64 *accepted* headers is not exact.
    fn candidate(forward: bool, header: u32) -> bool {
        if forward {
            (header as i32) >= 0 && (header & 0x00ff_fffe) > 1
        } else {
            (header as i32) < 0
        }
    }

    type Header = (u32, u32); // header word and computed next cursor

    fn wave_append(headers: &[Header], cap: usize, forward: bool) -> (Vec<Header>, usize) {
        let mut out = Vec::new();
        let mut examined = 0;
        for wave in headers.chunks(64) {
            examined += wave.len();
            let mask = wave.iter().enumerate().fold(0u64, |mask, (lane, &(word, _))| {
                mask | (u64::from(candidate(forward, word)) << lane)
            });
            let base = out.len();
            let mut writes = vec![None; (mask.count_ones() as usize).min(cap - base)];
            for (lane, &header) in wave.iter().enumerate() {
                if mask & (1u64 << lane) == 0 { continue; }
                let rank = (mask & ((1u64 << lane) - 1)).count_ones() as usize;
                if let Some(slot) = writes.get_mut(rank) { *slot = Some(header); }
            }
            out.extend(writes.into_iter().map(Option::unwrap));
            if out.len() == cap { break; }
        }
        (out, examined)
    }

    fn scalar_append(headers: &[Header], cap: usize, forward: bool) -> (Vec<Header>, usize) {
        let mut out = Vec::new();
        let mut examined = 0;
        for &header in headers {
            examined += 1;
            if candidate(forward, header.0) && out.len() < cap { out.push(header); }
            if examined % 64 == 0 && out.len() == cap { break; }
        }
        (out, examined)
    }

    #[test]
    fn scalar_candidate_append_matches_wave_rank_at_batch_and_capacity_edges() {
        let words = [0, 1, 2, 3, 0x7fff_ffff, 0x8000_0000, u32::MAX, 0x0100_0001];
        for len in [0, 1, 63, 64, 65, 127, 128, 129, 257] {
            for pattern in 0..words.len() {
                let mixed: Vec<Header> = (0..len).map(|i| (words[(i + pattern) % words.len()], i as u32 * 4)).collect();
                let uniform: Vec<Header> = (0..len).map(|i| (words[pattern], i as u32 * 4)).collect();
                for headers in [&mixed, &uniform] {
                    for cap in [0, 1, 2, 31, 32, 63, 64, 65, 127, 128, 129, 300] {
                        for forward in [false, true] {
                            assert_eq!(wave_append(headers, cap, forward), scalar_append(headers, cap, forward));
                        }
                    }
                }
            }
        }
    }
}
