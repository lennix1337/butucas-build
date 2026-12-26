//! Which structure views of a program are one: the loads of one place of one table.

use std::collections::BTreeSet;

use crate::ir::Program;
use crate::resource::Resources;

use super::{Site, View};

/// How many places the views of `sites` are loaded from: a view loaded twice from one fixed
/// place counts once (the lowering gives both one host structure). A view whose place `res`
/// does not tell counts as its own.
pub(super) fn places(p: &Program, res: Option<&Resources>, sites: &[Site]) -> usize {
    let mut fixed = BTreeSet::new();
    let mut other = BTreeSet::new();
    // (a structure picked from the view heap takes no structure slot)
    for site in sites.iter().filter(|s| matches!(s.view, View::Table(_))) {
        let at = site.view.load();
        let place = res.zip(super::unique_inst(p, at)).and_then(|(res, at)| {
            let a = res.scalar.iter().find(|s| s.0 == at)?.1;
            a.dynamic.is_none().then_some((a.param, a.offset))
        });
        match place {
            Some(place) => fixed.insert(place),
            None => other.insert(at),
        };
    }
    fixed.len() + other.len()
}
