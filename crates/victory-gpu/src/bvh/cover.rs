//! Whether every walk of the title's structures has something that queries the host's. Host ray
//! tracing takes the title's structure builds over, so a walk left as the console wrote it then reads
//! memory nothing builds. The walks known are the programs of `rt_walkers.txt` and, once a preload has
//! read the title's files ([`super::found`]), every walking program it met there. What covers them
//! comes from the sources listed in [`check`] (the sites of `rt_sites.toml`, the replacement programs of
//! the `rt` group and, with `VICTORY_RT_AUTO`, the walks the translator reads from the console code);
//! the decision itself sees only the programs covered, so another source is one more entry there.

use std::path::PathBuf;

use crate::pipeline::replace;

/// The walkers that no source covers, by name.
fn uncovered<'a>(walkers: &'a [(String, String)], covered: &[u64]) -> Vec<&'a str> {
    walkers
        .iter()
        .filter(|(hash, _)| !u64::from_str_radix(hash, 16).is_ok_and(|h| covered.contains(&h)))
        .map(|(_, name)| name.as_str())
        .collect()
}

/// The decision, with its reason either way. No list of walkers is no knowledge of them: off.
fn decide(walkers: &[(String, String)], covered: &[u64]) -> Result<String, String> {
    if walkers.is_empty() {
        return Err("the programs that walk the title's structures are not known (rt_walkers.txt)".into());
    }
    let missing = uncovered(walkers, covered);
    if !missing.is_empty() {
        return Err(format!(
            "{} of the {} known walking programs have nothing in this build that queries the host's structures \
             ({}, ...)",
            missing.len(),
            walkers.len(),
            missing[0]
        ));
    }
    Ok(format!("every one of the {} known walking programs is covered", walkers.len()))
}

/// What the preload's record adds: its programs to the walkers, by hash where the list has no
/// name, and, where the recogniser is on, the ones it reads to what covers them.
fn found(walkers: &mut Vec<(String, String)>, covered: &mut Vec<u64>, programs: &[(u64, bool)], recogniser: bool) {
    for &(hash, queries) in programs {
        if !walkers.iter().any(|w| u64::from_str_radix(&w.0, 16) == Ok(hash)) {
            walkers.push((format!("{hash:016x}"), format!("{hash:016x}")));
        }
        if queries && recogniser {
            covered.push(hash);
        }
    }
}

/// What this run has, put to [`decide`].
pub(super) fn check() -> Result<String, String> {
    if let Some(file) = refusal_file().filter(|f| f.is_file()) {
        return Err(format!("an earlier run of this build refused a ray-tracing replacement ({})", file.display()));
    }
    // (a device without the tier is turned down by `supported`, with its own line; one with raw view
    // twins or larger heaps takes none of the replacements)
    let heaps = super::probe_device().is_none_or(|d| crate::descriptor::host::portable_heaps(&d));
    let unfit = !heaps || crate::draw::native::on() || victory_shader::emit::constants_raw();
    let replaced = if unfit { Vec::new() } else { replace::rt_programs() };
    // the sources of coverage, each the programs whose walks it turns into queries
    let mut covered = [victory_shader::emit::sites::table_programs(), replaced].concat();
    let mut walkers = super::walkers().to_vec();
    let recogniser = victory_shader::emit::sites::auto() != victory_shader::emit::sites::Auto::Off;
    let record = super::found::current();
    if let Some(record) = &record {
        found(&mut walkers, &mut covered, &record.programs, recogniser);
    }
    decide(&walkers, &covered).map_err(|why| {
        let why = if recogniser && record.is_none() {
            format!("{why}; the title's files were not read since this build or its settings changed (victory preload)")
        } else {
            why
        };
        if unfit {
            format!("{why}; this run's view heaps or constants are not the ones the replacement programs are written for")
        } else {
            why
        }
    })
}

/// Where a run of this executable keeps that it refused a ray-tracing replacement.
fn refusal_file() -> Option<PathBuf> {
    let dir = victory_core::Config::load().ok()?.cache_subdir("rt").ok()?;
    Some(dir.join(format!("refused-{}.txt", replace::pack_identity()?)))
}

/// A replacement of the `rt` group was refused at its pipeline, which only the title's shader could show.
/// A walk the sites do not list is then left over unbuilt structures, and the builds cannot be given back
/// in a run that has taken them: said as an error, and kept so that the next start of this build leaves
/// host ray tracing off. On the thread that translates.
pub(crate) fn refused(hash: &str, why: &str) {
    if !super::on() || u64::from_str_radix(hash, 16).is_ok_and(|h| victory_shader::emit::sites::table_programs().contains(&h)) {
        return;
    }
    let file = refusal_file();
    let kept = file.as_ref().is_some_and(|f| std::fs::write(f, format!("{hash}: {why}\n")).is_ok());
    tracing::error!(
        hash,
        why,
        kept,
        file = ?file,
        id = "E-GPU-RT-REPLACEMENT-REFUSED",
        "host ray tracing: a ray-tracing replacement was refused; its walks read structures nothing builds, and the \
         next start leaves host ray tracing off (delete the file to try again)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_rays_need_every_walker_covered() {
        let walkers: Vec<(String, String)> =
            [("1", "listed"), ("2", "replaced")].map(|(h, n)| (h.to_owned(), n.to_owned())).to_vec();
        assert!(decide(&walkers, &[1, 2]).is_ok());
        assert_eq!(uncovered(&walkers, &[1]), ["replaced"]);
        assert!(decide(&walkers, &[1]).is_err());
        assert!(decide(&[], &[1, 2]).is_err());
        // a walking program the preload met is a walker: covered by its translation only with
        // the recogniser on
        let (mut all, mut covered) = (walkers.clone(), vec![1, 2]);
        found(&mut all, &mut covered, &[(3, true)], false);
        assert!(decide(&all, &covered).is_err());
        found(&mut all, &mut covered, &[(3, true)], true);
        assert!(decide(&all, &covered).is_ok());
        found(&mut all, &mut covered, &[(4, false)], true);
        assert!(decide(&all, &covered).is_err());
    }
}
