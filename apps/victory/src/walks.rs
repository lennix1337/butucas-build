//! A preload's look at the title's walking programs: with host ray tracing asked for, every
//! program that walks structures is translated with host queries where the translator reads it,
//! and recorded with what became of it (`victory_gpu::bvh::Found`). The gate of the run
//! (`victory_gpu::bvh::on`) takes that record, so it says by itself whether this build covers
//! every walk the player's own files hold.

/// Whether a run with these settings would take the title's ray tracing over, the coverage of
/// its walking programs aside.
pub(crate) fn host_rays_asked() -> bool {
    #[cfg(windows)]
    return std::env::var_os("VICTORY_RT_HOST").is_some_and(|v| v == "1")
        && victory_gpu::bvh::supported();
    #[cfg(not(windows))]
    false
}

/// Whether a preload has nothing left to find: host ray tracing is not asked for, or the record
/// of an earlier one holds (the same translator, switches and files).
pub(crate) fn recorded() -> bool {
    #[cfg(windows)]
    return !host_rays_asked() || victory_gpu::bvh::recorded();
    #[cfg(not(windows))]
    true
}

/// The walking programs one preload meets. Without host ray tracing asked for, nothing is done.
pub(crate) struct Walks {
    #[cfg(windows)]
    found: Option<std::sync::Mutex<(victory_gpu::bvh::Found, Vec<Vec<u8>>)>>,
}

impl Walks {
    /// Before the first translation: a walking program is translated with host queries from here
    /// on, as a run with host ray tracing makes it.
    pub(crate) fn start() -> Self {
        #[cfg(windows)]
        {
            let asked = host_rays_asked();
            if asked {
                victory_gpu::bvh::substitute();
            }
            Self {
                found: asked.then(Default::default),
            }
        }
        #[cfg(not(windows))]
        Self {}
    }

    /// A container of the file at `path`, after its translation was made, or after it
    /// panicked (`translated` false: a walking one is then recorded as not covered). Any
    /// thread.
    pub(crate) fn container(&self, container: &[u8], path: &std::path::Path, translated: bool) {
        #[cfg(windows)]
        if let Some(found) = &self.found
            && let Some(walking) = match translated {
                true => victory_gpu::bvh::walking(container),
                false => victory_gpu::bvh::walking_untranslated(container),
            }
        {
            let mut found = found.lock().unwrap_or_else(|e| e.into_inner());
            found.0.add(walking, path);
            if translated {
                found.1.push(container.to_vec());
            }
        }
        #[cfg(not(windows))]
        let _ = (container, path, translated);
    }

    /// After the last one: the record of the title's folders `roots`, its line, and the gate on
    /// it. Where the gate leaves host ray tracing off, a run translates the walking programs
    /// without queries, so those translations are made too.
    pub(crate) fn finish(self, roots: &[std::path::PathBuf]) -> anyhow::Result<()> {
        #[cfg(windows)]
        if let Some(found) = self.found {
            let (found, programs) = found.into_inner().unwrap_or_else(|e| e.into_inner());
            println!("{}", found.record(roots)?);
            if !victory_gpu::bvh::on() {
                victory_gpu::bvh::unsubstitute();
                for container in &programs {
                    let _ = std::panic::catch_unwind(|| {
                        victory_hle::modules::d3d12x::precompile(container)
                    });
                }
            }
        }
        #[cfg(not(windows))]
        let _ = roots;
        Ok(())
    }
}
