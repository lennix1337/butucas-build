//! The title facts that features on by default need (`scripts/title-facts.txt`, key names only), against the facts in use.
//!
//! The embedded facts hold every key of the table (a test here holds them to it). A developer's override folder
//! (`VICTORY_TITLE_DIR`) made before a feature existed has no keys for it, and the feature then does nothing without a
//! word (the lookups in [`crate::title`] answer nothing). This module names such features once, at the start, so a log
//! can say what is off and why.

use crate::title;

const TABLE: &str = include_str!("../../../scripts/title-facts.txt");

/// One feature that is on by default and lacks keys in the facts in use.
pub struct Gap {
    pub id: &'static str,
    pub name: &'static str,
    pub cost: &'static str,
    pub keys: Vec<&'static str>,
}

/// `VAR=value` is met when VAR is unset (the launcher's default stands) or equal; `-` always is.
fn on(switch: &str) -> bool {
    match switch.split_once('=') {
        Some((var, value)) => std::env::var(var).map_or(true, |v| v == value),
        None => true,
    }
}

fn parse(table: &'static str, has: impl Fn(&str) -> bool, env_on: impl Fn(&str) -> bool) -> Vec<Gap> {
    table
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let f: Vec<&str> = l.split('|').collect();
            let [id, switch, keys, _pt, name, cost] = f[..] else { return None };
            let missing: Vec<&str> = keys.split_whitespace().filter(|k| !has(k)).collect();
            (env_on(switch) && !missing.is_empty()).then_some(Gap { id, name, cost, keys: missing })
        })
        .collect()
}

/// The features on by default whose keys are not all in the facts in use.
pub fn gaps() -> Vec<Gap> {
    parse(TABLE, title::has, on)
}

/// Whether feature `id` is on and lacks keys (its own line says it; others need not repeat).
pub fn lacks(id: &str) -> bool {
    gaps().iter().any(|g| g.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_feature_lacks_only_the_keys_that_are_not_there() {
        let g = parse(TABLE, |k| k != "leave_out" && k != "fence_park.rva", |_| true);
        let leave = g.iter().find(|g| g.id == "leave_out").unwrap();
        assert_eq!(leave.keys, ["leave_out"]);
        let park = g.iter().find(|g| g.id == "fence_park").unwrap();
        assert_eq!(park.keys, ["fence_park.rva"]);
        assert!(g.iter().all(|g| g.id == "leave_out" || g.id == "fence_park"));
    }

    #[test]
    fn the_embedded_facts_leave_no_feature_short() {
        let short: Vec<_> = parse(TABLE, title::embedded_has, |_| true).into_iter().map(|g| (g.id, g.keys)).collect();
        assert!(short.is_empty(), "title.toml lacks keys of scripts/title-facts.txt: {short:?}");
    }

    #[test]
    fn a_switch_that_is_off_hides_its_feature() {
        assert!(parse(TABLE, |_| false, |s| s == "-").iter().all(|g| ["frame_pace", "leave_out", "wide_programs", "scene_lists"].contains(&g.id)));
        assert!(on("-"));
    }

    #[test]
    fn every_line_has_six_fields() {
        let lines = TABLE.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).count();
        assert_eq!(parse(TABLE, |_| false, |_| true).len(), lines);
    }
}
