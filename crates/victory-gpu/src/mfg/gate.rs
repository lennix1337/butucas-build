//! The two places in NVIDIA's DLSS-G (`nvngx_dlssg`, 310.x) that hold multi
//! frame generation to Blackwell cards, found in its mapped image. Pure: it
//! reads bytes and says where; `super` writes, in memory only.
//!
//! The pattern and its checks are adapted from larp
//! (github.com/gamingwithhomie/larp, `crates/larp-gpu/src/mfg.rs`,
//! GPL-3.0-or-later); the first of the two is also the one of dashdogy's MFG
//! Unlocker (MIT). Checked against DLSS-G 310.9.16 (2026-12-22): one match of
//! each.
//!
//! 1. The count check of an evaluation: `test dl, dl; jz near; mov esi, 5`
//!    (3 in older ones), whose far side starts `cmp r8d, 1` (one generated
//!    frame only). Its `0f 84` becomes `eb 04`: a jump to the `mov`.
//! 2. The count reported: `cmp ebp, 0x1b0; jl near; mov edi, 5`, whose far
//!    side is `mov edi, 1`. `0x1b0` is NVIDIA's architecture number of
//!    Blackwell and becomes `0x190`, Ada's: one byte.

/// Where to write, as offsets in the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sites {
    /// The two bytes of the count check's jump (an even address).
    pub(super) check: usize,
    /// The low byte of the architecture number.
    pub(super) reported: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Gates {
    Closed(Sites),
    /// Both already in the opened form: NVIDIA's own build, or somebody
    /// else's unlocker. Nothing is written.
    Open,
}

pub(super) const CHECK_OPENED: [u8; 2] = [0xeb, 0x04];
pub(super) const ADA: u8 = 0x90;

const EXECUTE: u32 = 0x2000_0000;
const AMD64: u16 = 0x8664;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// What of the PE headers is needed.
struct Layout {
    exec: Vec<std::ops::Range<usize>>,
    functions: std::ops::Range<usize>,
    resources: std::ops::Range<usize>,
}

fn layout(image: &[u8]) -> Option<Layout> {
    if u16_at(image, 0)? != 0x5a4d {
        return None;
    }
    let nt = u32_at(image, 0x3c)? as usize;
    if nt > 0x10_000 || u32_at(image, nt)? != 0x4550 || u16_at(image, nt + 4)? != AMD64 {
        return None;
    }
    let sections = u16_at(image, nt + 6)? as usize;
    let optional = nt + 24;
    let size = u16_at(image, nt + 20)? as usize;
    if sections > 96 || size < 112 || u16_at(image, optional)? != 0x20b {
        return None;
    }
    let directory = |index: usize| -> Option<std::ops::Range<usize>> {
        let at = 112 + index * 8;
        if size < at + 8 || u32_at(image, optional + 108)? as usize <= index {
            return Some(0..0);
        }
        let start = u32_at(image, optional + at)? as usize;
        let end = start.checked_add(u32_at(image, optional + at + 4)? as usize)?;
        (end <= image.len()).then_some(start..end)
    };
    let mut exec = Vec::new();
    for i in 0..sections {
        let at = optional + size + i * 40;
        if u32_at(image, at + 36)? & EXECUTE == 0 {
            continue;
        }
        let start = u32_at(image, at + 12)? as usize;
        let end = start.checked_add(u32_at(image, at + 8)? as usize)?;
        image.get(start..end)?;
        exec.push(start..end);
    }
    Some(Layout { exec, functions: directory(3)?, resources: directory(2)? })
}

/// Whether one function of the image's unwind table holds both offsets.
fn same_function(image: &[u8], layout: &Layout, first: usize, last: usize) -> bool {
    image[layout.functions.clone()].as_chunks::<12>().0.iter().any(|f| {
        let begin = u32_at(f, 0).unwrap_or(0) as usize;
        let end = u32_at(f, 4).unwrap_or(0) as usize;
        begin <= first && first <= last && last < end
    })
}

/// The offsets in the executable sections at which `matches` holds.
fn places(image: &[u8], layout: &Layout, len: usize, matches: impl Fn(&[u8]) -> bool) -> Vec<usize> {
    let mut found = Vec::new();
    for section in &layout.exec {
        for (offset, window) in image[section.clone()].windows(len).enumerate() {
            if matches(window) {
                found.push(section.start + offset);
            }
        }
    }
    found
}

/// The far side of a near branch whose next instruction is at `next`: forward,
/// within a function's reach, in one function with `site`, starting `expected`.
fn far_side(image: &[u8], layout: &Layout, site: usize, next: usize, displacement: u32, expected: &[u8]) -> bool {
    if !(0x10..=0x400).contains(&displacement) {
        return false;
    }
    let target = next + displacement as usize;
    image.get(target..target + expected.len()) == Some(expected)
        && same_function(image, layout, site, target + expected.len() - 1)
}

/// Both places, each exactly once and with everything around it as expected,
/// or why not. `image` is the module as mapped (an offset is an RVA).
pub(super) fn find(image: &[u8]) -> Result<Gates, &'static str> {
    let layout = layout(image).ok_or("not a 64-bit module")?;
    let check = places(image, &layout, 13, |w| {
        w[..2] == [0x84, 0xd2]
            && (w[2..4] == [0x0f, 0x84] || w[2..4] == CHECK_OPENED)
            && w[8] == 0xbe
            && matches!(w[9], 3 | 5)
            && w[10..13] == [0, 0, 0]
    });
    let reported = places(image, &layout, 17, |w| {
        w[..2] == [0x81, 0xfd]
            && matches!(w[2], 0xb0 | ADA)
            && w[3..6] == [1, 0, 0]
            && w[6..8] == [0x0f, 0x8c]
            && w[12..17] == [0xbf, 5, 0, 0, 0]
    });
    let one = |found: &[usize]| match found {
        [at] => Ok(*at),
        [] => Err("a frame count check of the known pattern is not in this DLSS-G"),
        _ => Err("a frame count check of the known pattern is there more than once"),
    };
    let (check, reported) = (one(&check)?, one(&reported)?);
    let disp = |at: usize| u32_at(image, at).unwrap_or(0);
    if !far_side(image, &layout, check, check + 8, disp(check + 4), &[0x41, 0x83, 0xf8, 0x01]) {
        return Err("the frame count check does not lead where it is expected to");
    }
    if !far_side(image, &layout, reported, reported + 12, disp(reported + 8), &[0xbf, 1, 0, 0, 0]) {
        return Err("the reported frame count does not lead where it is expected to");
    }
    match (image[check + 2..check + 4] == CHECK_OPENED, image[reported + 2] == ADA) {
        (true, true) => return Ok(Gates::Open),
        // Half a change is not an open DLSS-G: a count would be reported that is not accepted, or the reverse.
        (false, false) => {}
        _ => return Err("only one of its two places is already changed (another tool's); left as it is"),
    }
    if check % 2 != 0 {
        return Err("the frame count check is not where one write can change it");
    }
    Ok(Gates::Closed(Sites { check: check + 2, reported: reported + 2 }))
}

/// The module's file version, from its resources.
pub(super) fn version(image: &[u8]) -> Option<[u16; 4]> {
    let resources = image.get(layout(image)?.resources)?;
    // VS_FIXEDFILEINFO: its signature, the structure's version, then the file's version, high half first.
    let at = resources.windows(4).position(|w| w == 0xfeef_04bdu32.to_le_bytes())?;
    let (ms, ls) = (u32_at(resources, at + 8)?, u32_at(resources, at + 12)?);
    Some([(ms >> 16) as u16, ms as u16, (ls >> 16) as u16, ls as u16])
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHECK: usize = 0x1100;
    const REPORTED: usize = 0x1200;

    fn put(image: &mut [u8], at: usize, bytes: &[u8]) {
        image[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// A made-up module with one code section, one function and both places.
    fn image() -> Vec<u8> {
        let mut b = vec![0u8; 0x4000];
        put(&mut b, 0, b"MZ");
        put(&mut b, 0x3c, &0x80u32.to_le_bytes());
        put(&mut b, 0x80, b"PE\0\0");
        put(&mut b, 0x84, &AMD64.to_le_bytes());
        put(&mut b, 0x86, &1u16.to_le_bytes());
        put(&mut b, 0x94, &240u16.to_le_bytes());
        put(&mut b, 0x98, &0x20bu16.to_le_bytes());
        put(&mut b, 0x98 + 108, &16u32.to_le_bytes());
        // Resources and the unwind table.
        put(&mut b, 0x98 + 128, &0x3000u32.to_le_bytes());
        put(&mut b, 0x98 + 132, &0x100u32.to_le_bytes());
        put(&mut b, 0x98 + 136, &0x2000u32.to_le_bytes());
        put(&mut b, 0x98 + 140, &12u32.to_le_bytes());
        let section = 0x98 + 240;
        put(&mut b, section + 8, &0x1000u32.to_le_bytes());
        put(&mut b, section + 12, &0x1000u32.to_le_bytes());
        put(&mut b, section + 36, &EXECUTE.to_le_bytes());
        put(&mut b, 0x2000, &0x1000u32.to_le_bytes());
        put(&mut b, 0x2004, &0x1800u32.to_le_bytes());
        put(&mut b, CHECK, &[0x84, 0xd2, 0x0f, 0x84, 0x20, 0, 0, 0, 0xbe, 5, 0, 0, 0]);
        put(&mut b, CHECK + 8 + 0x20, &[0x41, 0x83, 0xf8, 0x01]);
        put(&mut b, REPORTED, &[0x81, 0xfd, 0xb0, 1, 0, 0, 0x0f, 0x8c, 0x40, 0, 0, 0, 0xbf, 5, 0, 0, 0]);
        put(&mut b, REPORTED + 12 + 0x40, &[0xbf, 1, 0, 0, 0]);
        put(&mut b, 0x3010, &0xfeef_04bdu32.to_le_bytes());
        put(&mut b, 0x3018, &0x0136_0009u32.to_le_bytes());
        put(&mut b, 0x301c, &0x0010_0000u32.to_le_bytes());
        b
    }

    #[test]
    fn both_places_once_are_the_two_writes() {
        let b = image();
        assert_eq!(find(&b), Ok(Gates::Closed(Sites { check: CHECK + 2, reported: REPORTED + 2 })));
        assert_eq!(version(&b), Some([310, 9, 16, 0]));
    }

    #[test]
    fn opened_places_are_left_alone_and_half_a_change_is_not_open() {
        let mut b = image();
        b[REPORTED + 2] = ADA;
        assert!(find(&b).is_err());
        put(&mut b, CHECK + 2, &CHECK_OPENED);
        assert_eq!(find(&b), Ok(Gates::Open));
        let mut b = image();
        put(&mut b, CHECK + 2, &CHECK_OPENED);
        assert!(find(&b).is_err());
    }

    #[test]
    fn anything_unexpected_is_refused() {
        let refused = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut b = image();
            change(&mut b);
            assert!(find(&b).is_err());
        };
        // One place missing, one twice.
        refused(&|b| b[CHECK] = 0x90);
        refused(&|b| b[REPORTED + 2] = 0x70);
        refused(&|b| {
            let copy = b[CHECK..CHECK + 13].to_vec();
            put(b, 0x1400, &copy);
        });
        // The far side is something else, or too far.
        refused(&|b| b[CHECK + 8 + 0x20] = 0xcc);
        refused(&|b| b[REPORTED + 12 + 0x40] = 0xcc);
        refused(&|b| b[CHECK + 5] = 0x10);
        // The function ends before the far side; the place is outside the code.
        refused(&|b| put(b, 0x2004, &(CHECK as u32 + 16).to_le_bytes()));
        refused(&|b| put(b, 0x98 + 240 + 36, &0u32.to_le_bytes()));
        assert!(find(&[0u8; 64]).is_err());
    }
}
