//! Which of the pointers a candidate body reads is the candidate's triangle.

use crate::ir::Reg;

use super::super::Meaning;

/// Makes exactly one of the pointer candidates the triangle where several may be: the one a
/// triangle's field is loaded through (`fields`), else the one VGPR the commit keeps as the
/// committed triangle (`kept`). The others are pointers the body only takes addresses from
/// and tests against zero, which the checks of [`super::super::memory_check`] hold them to:
/// [`Meaning::Instance`]. Where neither names one register, nothing changes.
pub(super) fn one_triangle(candidates: &mut [(Reg, Meaning)], fields: &dyn Fn(Reg) -> bool, kept: &dyn Fn(Reg) -> bool) {
    let hits: Vec<Reg> = candidates.iter().filter(|c| c.1 == Meaning::Hit).map(|c| c.0).collect();
    if hits.len() < 2 {
        return;
    }
    let only = |pick: &dyn Fn(Reg) -> bool| {
        let mut found = hits.iter().copied().filter(|&r| pick(r));
        found.next().filter(|_| found.next().is_none())
    };
    let loaded = only(fields);
    let Some(triangle) = loaded.or_else(|| only(&|r| matches!(r, Reg::V(_)) && kept(r))) else { return };
    for c in candidates.iter_mut().filter(|c| c.1 == Meaning::Hit && c.0 != triangle) {
        c.1 = Meaning::Instance;
    }
}
