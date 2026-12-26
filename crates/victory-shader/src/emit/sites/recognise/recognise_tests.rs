use super::*;
use std::collections::HashSet;

use crate::emit::sites::{Field, Mask, Meaning, Tmin};

/// The programs in the folder `VICTORY_RT_CONTAINERS` (`<hash>.cdxil`), built.
fn built(path: &std::path::Path) -> (Vec<u8>, crate::NativeProgram, Program) {
    let bytes = std::fs::read(path).expect("container");
    let c = crate::Container::parse(&bytes).expect("container");
    let mut programs = crate::native::container_programs(&bytes, &c).expect("programs");
    let native = programs.swap_remove(0);
    let p = crate::spill::build(&native).expect("built");
    (bytes, native, p)
}

/// The facts' checks on the programs `VICTORY_RT_HASHES` names, under the process's switches.
#[test]
#[ignore]
fn plan_listed() {
    let dir = std::path::PathBuf::from(std::env::var_os("VICTORY_RT_CONTAINERS").expect("VICTORY_RT_CONTAINERS"));
    crate::emit::sites::host_binds();
    for name in std::env::var("VICTORY_RT_HASHES").expect("VICTORY_RT_HASHES").split(',') {
        let (bytes, native, p) = built(&dir.join(format!("{name}.cdxil")));
        match crate::emit::sites::plan(crate::emit::sites::hash(&bytes), &native, &p) {
            None => println!("{name}: not listed"),
            Some(Ok(plan)) => println!("{name}: {} sites", plan.len()),
            Some(Err(why)) => println!("{name}: {why}"),
        }
    }
}

/// The programs `VICTORY_RT_HASHES` names translated as the process's switches say, written
/// to the folder `VICTORY_RT_DXIL`.
#[test]
#[ignore]
fn translate_listed() {
    let dir = std::path::PathBuf::from(std::env::var_os("VICTORY_RT_CONTAINERS").expect("VICTORY_RT_CONTAINERS"));
    let out = std::path::PathBuf::from(std::env::var_os("VICTORY_RT_DXIL").expect("VICTORY_RT_DXIL"));
    crate::emit::sites::host_binds();
    crate::emit::set_view_heap_limit(999_999);
    crate::emit::set_host_max_wave(32);
    let mut validator = crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref()).expect("a validator");
    for name in std::env::var("VICTORY_RT_HASHES").expect("VICTORY_RT_HASHES").split(',') {
        let bytes = std::fs::read(dir.join(format!("{name}.cdxil"))).expect("container");
        match crate::emit::translate(&bytes) {
            Ok(mut shader) => {
                let valid = validator.validate(&mut shader.dxil).map_or_else(|why| format!("INVALID {why}"), |()| "valid".into());
                println!("{name}: {} bytes, {valid}", shader.dxil.len());
                std::fs::write(out.join(format!("{name}.dxil")), &shader.dxil).expect("written");
            }
            Err(e) => println!("{name}: {e}"),
        }
    }
}

/// The recogniser on the programs `VICTORY_RT_HASHES` names: what it reads of each, and
/// whether the checks take it.
#[test]
#[ignore]
fn recognise_named() {
    let dir = std::path::PathBuf::from(std::env::var_os("VICTORY_RT_CONTAINERS").expect("VICTORY_RT_CONTAINERS"));
    crate::emit::sites::host_binds();
    for name in std::env::var("VICTORY_RT_HASHES").expect("VICTORY_RT_HASHES").split(',') {
        let (_, native, p) = built(&dir.join(format!("{name}.cdxil")));
        match recognise(&native, &p) {
            Err(why) => println!("{name}: {why}"),
            Ok(sites) => {
                let sites: &'static [_] = sites.leak();
                match crate::emit::sites::checked(sites, 64, &native, &p) {
                    Ok(plan) => println!("{name}: {} sites read and taken", plan.len()),
                    Err(why) => println!("{name}: {} sites read, refused: {why}", sites.len()),
                }
                if std::env::var_os("VICTORY_RT_SHOW").is_some() {
                    for s in sites {
                        println!("{s:x?}");
                    }
                }
            }
        }
    }
}

/// A site as text, a field a line, what has no order sorted. The cap aside: the table
/// records none, and the translation takes the walk's own (`Entry::complete`).
fn fields(s: &Site) -> Vec<String> {
    let outputs = |list: &[(u8, Meaning)]| {
        // (the table gives a walk's count and cap flag as 0, the recogniser as the query
        // loop's, which is what the translation takes)
        let given = |m: Meaning| if matches!(m, Meaning::Count | Meaning::GaveUp) { Meaning::Zero } else { m };
        let mut list: Vec<_> = list.iter().map(|o| format!("v{} {:?}", o.0, given(o.1))).collect();
        list.sort();
        list.join(", ")
    };
    let loads = |list: &[(usize, Field)]| {
        let mut list = list.to_vec();
        list.sort_by_key(|l| l.0);
        list.iter().map(|l| format!("{:#x} {:?}", l.0, l.1)).collect::<Vec<_>>().join(", ")
    };
    let mut out = vec![
        format!("entry {:#x}", s.entry),
        format!("exit {:#x}", s.exit),
        format!("test {:#x}", s.test),
        format!("bottom {:x?}", s.bottom),
        format!("ray {:?}", s.ray),
        format!("view {:x?}", s.view),
        format!("roots {:x?}", s.roots),
        format!("flags {:#x} {:?}", s.flags.fixed, s.flags.reg),
        format!("mask {:?}", s.mask),
        format!("tmin {:?}", s.tmin),
        format!("outputs {}", outputs(s.outputs)),
        format!("loads {}", loads(s.loads)),
        format!("group {}", s.group),
    ];
    if let Some(b) = &s.body {
        let mut candidates: Vec<_> = b.candidates.iter().map(|c| format!("{:?} {:?}", c.0, c.1)).collect();
        candidates.sort();
        out.extend([
            format!("body from {:#x}", b.c),
            format!("body to {:#x}", b.j),
            format!("decision v{}", b.decision),
            format!("commit {:x?}", b.commit),
            format!("candidates {}", candidates.join(", ")),
            format!("body loads {}", loads(b.loads)),
        ]);
    } else {
        out.push("no body".into());
    }
    out
}

/// The recogniser reads of every program in the facts what the facts say, field by field.
/// The programs' containers are of the player's own game: `VICTORY_RT_CONTAINERS`.
#[test]
#[ignore]
fn recognised_as_the_facts() {
    let dir = std::path::PathBuf::from(std::env::var_os("VICTORY_RT_CONTAINERS").expect("VICTORY_RT_CONTAINERS"));
    crate::emit::sites::host_binds();
    let (mut sites, mut differ) = (0, 0);
    for entry in crate::emit::sites::table() {
        let name = format!("{:016x}", entry.hash);
        let (_, native, p) = built(&dir.join(format!("{name}.cdxil")));
        sites += entry.sites.len();
        let found = match recognise(&native, &p) {
            Ok(found) => found,
            Err(why) => {
                println!("{name}: {why}");
                differ += entry.sites.len();
                continue;
            }
        };
        assert_eq!(found.len(), entry.sites.len(), "{name}: the walks");
        for (k, (fact, read)) in entry.sites.iter().zip(&found).enumerate() {
            let (fact, read) = (fields(fact), fields(read));
            let wrong: Vec<_> = fact.iter().filter(|f| !read.contains(f)).collect();
            let got: Vec<_> = read.iter().filter(|r| !fact.contains(r)).collect();
            if !wrong.is_empty() || !got.is_empty() {
                differ += 1;
                println!("{name} site {k}:\n  facts {wrong:#?}\n  read  {got:#?}");
            }
        }
    }
    println!("{} of {sites} sites as the facts have them", sites - differ);
    assert_eq!(differ, 0);
}

/// Every program of the folder `VICTORY_RT_CONTAINERS` with a walk: how many walks it has,
/// and whether the recogniser reads them and the checks take what it reads. Nothing is
/// asked of the outcome: it is the list of what is covered and why the rest is not.
#[test]
#[ignore]
fn coverage() {
    let dir = std::path::PathBuf::from(std::env::var_os("VICTORY_RT_CONTAINERS").expect("VICTORY_RT_CONTAINERS"));
    crate::emit::sites::host_binds();
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("the folder")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".cdxil").map(str::to_string))
        .filter(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    names.sort();
    let (mut programs, mut taken) = (0, 0);
    for name in &names {
        let (_, native, p) = built(&dir.join(format!("{name}.cdxil")));
        let walks = walks(&Flow::new(&p)).ok().map(|w| w.len());
        let count = walks.map_or("?".to_string(), |n| n.to_string());
        if walks == Some(0) {
            continue;
        }
        // (what names a program with a walk without decoding it: its cache key)
        let bytes = std::fs::read(dir.join(format!("{name}.cdxil"))).expect("container");
        assert!(crate::emit::sites::has_node_test(&bytes), "{name}");
        programs += 1;
        let start = std::time::Instant::now();
        let result = match recognise(&native, &p) {
            Err(why) => format!("refused: {why}"),
            Ok(sites) => {
                let sites: &'static [_] = sites.leak();
                match crate::emit::sites::checked(sites, 64, &native, &p) {
                    Ok(plan) => {
                        taken += 1;
                        format!("{} host queries", plan.len())
                    }
                    Err(why) => format!("read, not taken: {why}"),
                }
            }
        };
        println!("RT-COVER {name} walks {count} wave{} {result} ({} ms)", if p.wave64 { 64 } else { 32 }, start.elapsed().as_millis());
    }
    println!("RT-COVER {taken} of {programs} programs with walks get host queries");
}

// Made-up instructions for what the compares of a walk are read as.

/// v4..v7 = the four words at +48 of the address in v0 (an instance's, or for the tests of
/// the hit's arithmetic the triangle test's result).
const LOAD: [u32; 2] = [0xDC38_8030, 0x047D_0000];
/// v9 = v4 * rcp(v5): the hit's t over those words.
const T: [u32; 2] = [0x7E10_5505, 0x0E12_1104];
const END: u32 = 0xBF81_0000;
/// `v_cmp_* vcc, src0, v(vsrc1)`.
fn compare(op: u32, src0: u32, vsrc1: u32) -> u32 {
    0x7C00_0000 | op << 17 | vsrc1 << 9 | src0
}
const LT_U32: u32 = 0xC1;
const EQ_U32: u32 = 0xC2;
const NE_U32: u32 = 0xC5;
const GT_F32: u32 = 0x04;
const EQ_F32: u32 = 0x02;
const LITERAL: u32 = 255;
/// The inline constants 0 and 1.0.
const ZERO: u32 = 128;
const ONE_F32: u32 = 242;

/// What [`settings::account`] reads of `words` taken as the whole of a walk: the mask and
/// t min, or why the walk is refused. `test`: the instruction whose result is the
/// triangle's.
fn accounted(words: &[u32], test: (usize, usize)) -> Result<(Option<Mask>, Option<Tmin>), String> {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let p = crate::ir::build(&code, false, 16).expect("built");
    let f = Flow::new(&p);
    let walk = Walk { header: 0, exit: 0, blocks: vec![true; p.blocks.len()], tests: vec![test] };
    let w = Walked { f: &f, walk, entry: 0, triangle: test, ray: [0; 7], entering: HashSet::new() };
    let found = settings::account(&w, &HashSet::new(), &[], None)?;
    Ok((found.mask, found.tmin))
}

/// A walk that is not the facts' kind: the triangle test is nowhere.
const NO_TEST: (usize, usize) = (usize::MAX, 0);

#[test]
fn the_instance_word_is_compared_in_known_forms_only() {
    let with = |compare: &[u32]| [&LOAD[..], compare, &[END]].concat();
    // 0x3fffffff < word: the mask's two top bits
    let mask = accounted(&with(&[compare(LT_U32, LITERAL, 4), 0x3FFF_FFFF]), NO_TEST);
    assert_eq!(mask.expect("a mask test").0, Some(Mask::Const(0xC0)));
    // (word >> 30) & 1 != 0: one bit of it
    let bit = [0x2C10_089E, 0x3610_10FF, 1, compare(NE_U32, ZERO, 8)];
    assert_eq!(accounted(&with(&bit), NO_TEST).expect("one bit").0, Some(Mask::Const(0x40)));
    // word == 0x3fffffff says nothing a query can be told
    let other = accounted(&with(&[compare(EQ_U32, LITERAL, 4), 0x3FFF_FFFF]), NO_TEST);
    assert!(other.is_err_and(|why| why.contains("unrecognised compare")));
}

#[test]
fn the_hit_is_compared_in_known_forms_only() {
    let with = |compare: u32| [&LOAD[..], &T, &[compare, END]].concat();
    // 0 > t: rejected below t min 0
    let tmin = accounted(&with(compare(GT_F32, ZERO, 9)), (0, 0)).expect("t min");
    assert!(matches!(tmin.1, Some(Tmin::Const(t)) if t == 0.0));
    // t == 1.0 is no rule of a ray query
    let other = accounted(&with(compare(EQ_F32, ONE_F32, 9)), (0, 0));
    assert!(other.is_err_and(|why| why.contains("unrecognised compare")));
}

#[test]
fn a_rule_a_query_cannot_be_told_refuses_the_walk() {
    let with = |words: &[u32]| [words, &[END]].concat();
    // the triangle test's numerator itself compared, no arithmetic first
    let raw = accounted(&with(&[&LOAD[..], &[compare(EQ_F32, ONE_F32, 4)]].concat()), (0, 0));
    assert!(raw.is_err_and(|why| why.contains("unrecognised compare")));
    // the instance index (+112) against a register from outside: the ray's own instance left out
    let own = accounted(&with(&[0xDC30_8070, 0x047D_0000, compare(EQ_U32, 256 + 10, 4)]), NO_TEST);
    assert!(own.is_err_and(|why| why.contains("tells hits apart")));
    // the same load against all ones, which is no record of any instance
    let none = accounted(&with(&[0xDC30_8070, 0x047D_0000, compare(EQ_U32, LITERAL, 4), u32::MAX]), NO_TEST);
    assert!(none.is_ok());
}
