//! Lowering rules of single programs, from the title's facts ([`victory_core::title`]).
//!
//! A program is named by the first 16 hex digits of the BLAKE3 of its container (the hash the layer's log
//! prints); the facts hold nothing else about it, so the tree carries no identity and no code offset of the
//! title. Each list is read once. A rule whose list is missing, or whose switch is `=0`, does not exist: the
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
use std::sync::OnceLock;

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

struct Tables {
    cube: Vec<(u64, usize)>,
    local: Vec<(u64, usize, usize)>,
    rounded: Vec<u64>,
    submerged: Vec<u64>,
    sun_tile: Vec<u64>,
}

fn switch_on(name: &str) -> bool {
    std::env::var(name).ok().as_deref().map(str::trim) != Some("0")
}

fn id(text: &str) -> Option<u64> {
    (text.len() == 16).then(|| u64::from_str_radix(text, 16).ok()).flatten()
}

fn offset(text: &str) -> Option<usize> {
    usize::from_str_radix(text.trim_start_matches("0x"), 16).ok()
}

/// The lists, parsed once; an entry that does not parse is dropped (a rule that is not exact is no rule).
/// A list is read only while its switch is on.
fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let list = |key: &str, switch: &str| -> Vec<&'static str> {
            if switch_on(switch) { victory_core::title::list(key) } else { Vec::new() }
        };
        let ids = |key: &str, switch: &str| -> Vec<u64> { list(key, switch).into_iter().filter_map(id).collect() };
        Tables {
            cube: list("emit.cube_arrays", "VICTORY_CUBE_ARRAYS")
                .into_iter()
                .filter_map(|e| {
                    let (h, at) = e.split_once(':')?;
                    Some((id(h)?, offset(at)?))
                })
                .collect(),
            local: list("emit.local_wave_body", "VICTORY_LOCAL_WAVE_BODY")
                .into_iter()
                .filter_map(|e| {
                    let mut f = e.split(':');
                    let (h, from, to) = (id(f.next()?)?, offset(f.next()?)?, offset(f.next()?)?);
                    (f.next().is_none() && from < to).then_some((h, from, to))
                })
                .collect(),
            rounded: ids("emit.rounded_point_samples", "VICTORY_ROUNDED_POINT_SAMPLES"),
            submerged: ids("emit.submerged_volume_columns", "VICTORY_SUBMERGED_VOLUME_COLUMNS"),
            sun_tile: ids("emit.sun_tile_pack", "VICTORY_SUN_TILE_PACK"),
        }
    })
}

impl Tables {
    fn is_empty(&self) -> bool {
        self.cube.is_empty()
            && self.local.is_empty()
            && self.rounded.is_empty()
            && self.submerged.is_empty()
            && self.sun_tile.is_empty()
    }
}

/// The hash a program is known by: the first 16 hex digits of the BLAKE3 of its container, as a number.
fn hash(container: &[u8]) -> u64 {
    let h = blake3::hash(container);
    u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("eight bytes"))
}

/// The rules for the program of `container`. `wave32`: the host runs 32-lane waves (a rule that splits the two
/// halves of a console wave means nothing elsewhere).
fn of(container: &[u8], wave32: bool) -> Rules {
    let t = tables();
    if t.is_empty() {
        return Rules::default();
    }
    let h = hash(container);
    Rules {
        cube_array_sample: t.cube.iter().find(|e| e.0 == h).map(|e| e.1),
        local_wave_body: t.local.iter().find(|e| e.0 == h && wave32).map(|e| (e.1, e.2)),
        rounded_points: t.rounded.contains(&h),
        submerged_volume_columns: t.submerged.contains(&h),
        sun_tile_pack: t.sun_tile.contains(&h),
    }
}

/// Runs `f` with the rules of `container`'s program for this thread. Nothing is hashed when no list has an
/// entry (the usual case without the title's facts).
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
