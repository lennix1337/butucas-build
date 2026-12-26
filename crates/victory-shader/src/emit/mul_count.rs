//! Diagnostics: a count per site of the legacy multiply, for a replayed frame
//! (`VICTORY_LEGACY_MUL_COUNT=<view heap slot>`, unset off; see [`crate::emit::lower`]'s `legacy_count`).
//!
//! A translation with it on writes, at every guarded legacy multiply, lane counts into a raw unordered view at that
//! slot of the view heap, [`STRIDE`] dwords a site. The site's place is given out here, in the order translations
//! ask, so the set of shaders and [`take`]'s table belong together: such a translation is for
//! `victory replay --retranslate`, not for a cache or a game.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

/// Dwords a site: 0 lanes that ran it, at the site that counts for its block and lane mask; 1 zero times an infinity;
/// 2 zero times a NaN; 3 a plain product of -0 where the guard gives +0; 4 of those, at a site with an addend, the sum
/// differs too; 5 of 1 and 2, the zero is source 0; 6 any of 1 to 3 in a helper lane; 7 nothing; 8 and 9 the two
/// sources' bits at a last NaN hit.
pub const STRIDE: u32 = 16;

#[derive(Default)]
struct Sites {
    at: HashMap<(String, usize), u32>,
    rows: Vec<String>,
    /// For each site, the one that counts the lanes it ran.
    groups: Vec<u32>,
    programs: BTreeMap<String, String>,
}

static SITES: Mutex<Option<Sites>> = Mutex::new(None);

/// The slot, when the count is asked for.
pub(crate) fn slot() -> Option<u32> {
    static SLOT: crate::asked::Memo<Option<u32>> = crate::asked::Memo::new();
    *SLOT.get(|| crate::asked::var("VICTORY_LEGACY_MUL_COUNT").ok().and_then(|v| v.trim().parse().ok()))
}

/// Whether program `hash` is listed in `VICTORY_LEGACY_MUL_BIRTH` (comma list of 16-hex title hashes, beside
/// the count): every register its instructions write is also looked at for an infinity or a NaN, a site an
/// instruction and register (word 1 lanes with an infinity, 2 with a NaN, 8 the bits of one of them), and a load's
/// view heap index is left in word 10 of its first register's site. This finds which operation makes the value
/// that a multiply's site met.
pub(crate) fn births(hash: &str) -> bool {
    static LIST: crate::asked::Memo<Vec<String>> = crate::asked::Memo::new();
    LIST.get(|| crate::asked::var("VICTORY_LEGACY_MUL_BIRTH").map(|v| v.split(',').map(|h| h.trim().to_owned()).collect()).unwrap_or_default())
        .iter()
        .any(|h| h == hash)
}

/// The place of the site at byte `offset` of program `hash`; `row` says what it is, `program` what the program is.
pub(crate) fn site(hash: &str, offset: usize, row: impl FnOnce() -> String, program: impl FnOnce() -> String) -> u32 {
    let mut all = SITES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let all = all.get_or_insert_with(Sites::default);
    if let Some(&at) = all.at.get(&(hash.to_owned(), offset)) {
        return at;
    }
    let at = all.rows.len() as u32;
    all.at.insert((hash.to_owned(), offset), at);
    all.rows.push(format!("{at}\t{hash}\t{offset}\t{}", row()));
    all.groups.push(at);
    all.programs.entry(hash.to_owned()).or_insert_with(program);
    at
}

/// The site at `at` has its lanes counted at `leader`.
pub(crate) fn group(at: u32, leader: u32) {
    let mut all = SITES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(g) = all.as_mut().and_then(|all| all.groups.get_mut(at as usize)) {
        *g = leader;
    }
}

/// The sites given out so far (a line each: place, program, offset, what it is, the site
/// that counts its lanes) and each program's listing.
pub fn take() -> (Vec<String>, BTreeMap<String, String>) {
    let all = SITES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take().unwrap_or_default();
    let rows = all.rows.into_iter().zip(all.groups).map(|(row, leader)| format!("{row}\t{leader}")).collect();
    (rows, all.programs)
}
