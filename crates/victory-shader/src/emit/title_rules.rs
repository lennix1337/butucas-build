//! Lowering rules of single programs, from the title's facts ([`victory_core::title`]).
//!
//! A program is named by the first 16 hex digits of the BLAKE3 of its container (the hash the layer's log
//! prints); the facts hold nothing else about it, so the tree carries no identity and no code offset of the
//! title. A rule whose list is missing, or whose switch is `=0`, does not exist: the
//! program then translates exactly as it did before the rule was written. Every rule is a field of [`Rules`],
//! the lowering reads the field of the program it is translating ([`current`]), and the field is set only for
//! a container named in a list, so the translation of every other program does not pass through any code of
//! a rule (the default [`Rules`] is all `None` / `false`, and each use is guarded by its field).
//!
//! | list | entry | switch (on unless `=0`) | what |
//! |---|---|---|---|
//! | `emit.cube_arrays` | `hash:offset` (hex) | `VICTORY_CUBE_ARRAYS` | the sample at `offset` reads a cube array |
//! | `emit.rounded_point_samples` | `hash` | `VICTORY_ROUNDED_POINT_SAMPLES` | point samples rounded as the console does |
//! | `emit.local_wave_body` | `hash:from:to` (hex) | `VICTORY_LOCAL_WAVE_BODY` | wave operations of `from..to` per half wave |
//! | `emit.submerged_volume_columns` | `hash` | `VICTORY_SUBMERGED_VOLUME_COLUMNS` | 3D volume stores split by owned columns |
//! | `emit.sun_tile_pack` | `hash` | `VICTORY_SUN_TILE_PACK` | the code rules of `shader.sun_tile_pack` apply to it |
//! | (none: `sites.rs`) | | `VICTORY_RT_COMMITTED_GUARD` | committed hit getters only behind a hit |
//!
//! The cache key of a translation names what applies to its program ([`key`]), so a changed list or switch
//! retranslates the programs it names and no others.

use std::cell::Cell;

/// What applies to the program being translated. All off by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Rules {
    /// Console offset of the one `image_sample_lz` that samples a cube array.
    pub cube_array_sample: Option<usize>,
    /// Console byte range `[from, to)` whose wave operations are per half wave (32-lane host only).
    pub local_wave_body: Option<(usize, usize)>,
    /// Point samples whose console sampler rounds are nudged to the texel the console reads.
    pub rounded_points: bool,
    /// 3D volume stores are partitioned by the columns a group owns.
    pub submerged_volume_columns: bool,
    /// The rules of `shader.sun_tile_pack` apply to this program's code ([`crate::patch`]).
    pub sun_tile_pack: bool,
}

thread_local! {
    static CURRENT: Cell<Rules> = const { Cell::new(Rules {
        cube_array_sample: None,
        local_wave_body: None,
        rounded_points: false,
        submerged_volume_columns: false,
        sun_tile_pack: false,
    }) };
}

/// The rules of the program this thread is translating ([`with`]); none outside a translation.
pub(crate) fn current() -> Rules {
    CURRENT.get()
}

fn switch_on(name: &'static str) -> bool {
    crate::asked::var(name).ok().as_deref().map(str::trim) != Some("0")
}

fn id(text: &str) -> Option<u64> {
    (text.len() == 16).then(|| u64::from_str_radix(text, 16).ok()).flatten()
}

fn offset(text: &str) -> Option<usize> {
    usize::from_str_radix(text.trim_start_matches("0x"), 16).ok()
}

/// The entries of `list` for the program of `hash`, none while the rule's switch is `=0`. The switch is asked
/// only of a program the list names, so that flipping it retranslates those and no others.
fn named(list: &'static str, switch: &'static str, hash: u64) -> Vec<&'static str> {
    let entries = crate::asked::by_hash(list, hash);
    if entries.is_empty() || !switch_on(switch) { Vec::new() } else { entries }
}

/// The hash a program is known by: the first 16 hex digits of the BLAKE3 of its container, as a number.
fn hash(container: &[u8]) -> u64 {
    let h = blake3::hash(container);
    u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("eight bytes"))
}

/// The rules for the program of `container`; an entry that does not parse is dropped (a rule that is not exact
/// is no rule). `wave32`: the host runs 32-lane waves (a rule that splits the two halves of a console wave means
/// nothing elsewhere).
fn of(container: &[u8], wave32: bool) -> Rules {
    let h = hash(container);
    let listed = |list, switch| named(list, switch, h).into_iter().any(|e| id(e) == Some(h));
    Rules {
        cube_array_sample: named("emit.cube_arrays", "VICTORY_CUBE_ARRAYS", h)
            .into_iter()
            .find_map(|e| offset(e.split_once(':')?.1)),
        local_wave_body: wave32.then(|| {
            named("emit.local_wave_body", "VICTORY_LOCAL_WAVE_BODY", h).into_iter().find_map(|e| {
                let mut f = e.split(':').skip(1);
                let (from, to) = (offset(f.next()?)?, offset(f.next()?)?);
                (f.next().is_none() && from < to).then_some((from, to))
            })
        }).flatten(),
        rounded_points: listed("emit.rounded_point_samples", "VICTORY_ROUNDED_POINT_SAMPLES"),
        submerged_volume_columns: listed("emit.submerged_volume_columns", "VICTORY_SUBMERGED_VOLUME_COLUMNS"),
        sun_tile_pack: listed("emit.sun_tile_pack", "VICTORY_SUN_TILE_PACK"),
    }
}

/// Runs `f` with the rules of `container`'s program for this thread.
pub(crate) fn with<R>(container: &[u8], f: impl FnOnce() -> R) -> R {
    let rules = of(container, super::lower::host_max_wave() == 32);
    if rules == Rules::default() {
        return f();
    }
    struct Restore(Rules);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT.set(self.0);
        }
    }
    let _restore = Restore(CURRENT.replace(rules));
    f()
}

/// What the shader cache adds to the key of `container`'s translation: nothing for a program no rule names;
/// else the rules that apply to it, so that an edit of a list or a switch retranslates the programs it
/// changes and no others.
pub(crate) fn key(container: &[u8]) -> Vec<u8> {
    let rules = of(container, super::lower::host_max_wave() == 32);
    if rules == Rules::default() {
        return Vec::new();
    }
    let mut key = format!("title-rules-v1 {rules:?}").into_bytes();
    if rules.sun_tile_pack {
        key.extend_from_slice(crate::patch::sun_tile_key().as_bytes());
    }
    key
}
