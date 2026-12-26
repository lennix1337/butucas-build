//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (the resolve program) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! `VICTORY_AMBIENT_GATHER_HALF=1` is an experimental approximation, off
//! by default: untouched rows contain camera-space lighting from an earlier
//! gather, not reprojected samples. The diffuse and reflection roles also
//! share the points buffer. Use full gathers for the faithful fallback.
//!
//! `VICTORY_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `VICTORY_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//! `VICTORY_AMBIENT_V2=1`: a brighter estimate for rooms lit through a window ([`V2`]).
//! `VICTORY_AMBIENT_ONCE=1`: one bounce of the title's own light, without the
//! stand-in's light coming back to it ([`once`]).
//!
//! `VICTORY_AMBIENT_SPREAD=<pixels>` (12; 0: off) is how far around a pixel
//! the light the title left is averaged before it counts. The title's
//! program leaves one value for a whole tile of probes, and counting it up
//! to `most` times the estimate drew the tiles on walls and around
//! characters as squares of another brightness (a staircase where a soft
//! shade should be). Averaged over three tiles the squares fade into ramps
//! and an isolated stale tile hardly counts, while the sky's light outdoors,
//! which is the same all around, still does.
//!
//! `VICTORY_AMBIENT_SPREAD=<pixels>` (12; 0: off) is how far around a pixel
//! the light the title left is averaged before it counts. The title's
//! program leaves one value for a whole tile of probes, and counting it up
//! to `most` times the estimate drew the tiles on walls and around
//! characters as squares of another brightness (a staircase where a soft
//! shade should be). Averaged over three tiles the squares fade into ramps
//! and an isolated stale tile hardly counts, while the sky's light outdoors,
//! which is the same all around, still does.
//!
//! `VICTORY_AMBIENT_TRUST=<factor>` (1.5; 0: off) bounds how many times the
//! estimate the light the title left may count for at a pixel (up to four)
//! by the frame's typical multiple times the factor. The typical multiple is
//! the median over a grid of pixels that show something (not the sky): about
//! 1 in a room, where the title leaves no light but stale memory (clouds of it
//! drew white blotches on a canteen's floor, four times the light around),
//! and as high as the sky's light is outdoors, where it still counts.
//!
//! `VICTORY_AMBIENT_BACK=<share>` (0.5; 0.2 as it was) is the least share of
//! the room's mean light a surface gets whichever way it faces: the estimate
//! is brighter towards the light visible on screen and dimmer away from it,
//! and the side that faces the camera of someone against a bright doorway
//! was left a fifth of the mean, a near-black silhouette.
//!
//! `VICTORY_AMBIENT_CUT=<times>` (1.6; 0 never) is how many times the
//! picture's light must change in one frame for the room's slow mean to be
//! replaced at once instead of followed (4% a frame, some seconds to build up
//! after a cut of the camera). The air's bound and a share of every pixel's
//! light come from that mean.
//!
//! `VICTORY_AMBIENT_SETTLE=<ms>` has the room's slow mean follow by the clock
//! (a time constant) instead of 0.04 a frame (see `settle`).
//! `VICTORY_AMBIENT_DECAY_MS=<ms>` (off unset) keeps a separate, slower time
//! constant when the picture gets darker and skips the 1-frame `cut` reset on
//! darkening, so turning a third-person camera away from a lamp or window does
//! not wipe the room's light at once while brightening stays fast.
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `VICTORY_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//!
//! Reflections are traced too, at half the picture's size: rays the
//! title's screen-space march resolves take the
//! light seen on screen; the others go to the structures, find nothing, and
//! the miss program gives each the sky's light from the sky's cube maps (in a
//! cutscene frame, capture haze2: 10 to 30 against 0.01 to 0.1 for the room
//! the eyes and floors are in, and blue). `VICTORY_AMBIENT_SPECULAR` puts in,
//! right after that program, the same estimate taken along the reflected
//! direction ([`Role::Miss`]); the screen-space resolve that comes next
//! still writes what it found over it.
//!
//! The air clamp above bounds the title's volume of froxels. The veil itself
//! comes another way too: marched along rays (the gather programs
//! write the in-scatter image, the two reconstruct
//! programs take it up to the picture's resolution), lit by the transparency
//! probes, which without rays are the open sky indoors.
//! `VICTORY_AMBIENT_MARCH=<multiple>` (with `VICTORY_AMBIENT` a number, not
//! `constant:`, which has no slow mean) holds that image to the multiple of
//! the room's slow mean luminance before either reconstruct reads it, hue
//! and alpha kept. Unset or 0: off, and nothing of it is made. The multiple
//! of about 1 is an estimate to begin measuring from, not a measured value
//! (ported from DoubleGhosty 27b76dea; compiled, not run in the game).
//!
//! The reflection stand-in has three more switches, all read once at load
//! (the clamp's pipeline is made with the pass), all off by default, and none
//! has any effect without `VICTORY_AMBIENT_SPECULAR`:
//! - `VICTORY_AMBIENT_SPECULAR_NODEPTH=1`: a variant of the miss program with
//!   no depth of the picture in its tables (the program found in the shader
//!   index has a 1x1 dummy there) cannot be given an estimate, so it kept the
//!   sky's light, 10 to 30 against the 0.01 to 0.1 of a room: white floors and
//!   glass. With this its image is held to `VICTORY_AMBIENT_SPECULAR_CAP`
//!   times the luma of the room's slow mean (3 unset), hue kept, NaN and
//!   infinity zeroed ([`Role::MissBound`]).
//! - `VICTORY_AMBIENT_SPECULAR_ALPHA`: unset or 0, the miss program's alpha
//!   layer (glass, TV panels) is left as the title wrote it. 1: it gets the
//!   estimate like the opaque layer, but its depth is of what lies behind the
//!   glass (dark patches on water around a boat). 2: the same bound as above
//!   instead of an estimate, so exteriors, where the room's mean is near the
//!   sky's level, hardly change and nothing is replaced.
//! - `VICTORY_AMBIENT_SPECULAR_CAP=<multiple>`: the multiple of the two
//!   bounds (3).
//!
//! `VICTORY_AMBIENT_PROBES=<multiple>` holds the in-scatter volume of
//! the gather-and-shade program for alpha (the volume transparent surfaces and particles
//! are lit through; its sky samples are open sky indoors without rays) to the
//! same bound the air has: that multiple of the light around, hue kept
//! ([`Role::Probes`]). Off unless set; it is a guess that this is where the
//! white specks come from, to be judged on a recorded frame.
//!
//! `VICTORY_AMBIENT_ROOM=<share>` is the least light a surface gets, as a
//! share of the room's slow mean (before `VICTORY_AMBIENT`'s share and the
//! creases' shade), where the estimate is far under it. Off (0) unset. See
//! `docs/interior-light.md` for the order to try these in.

use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};
use crate::object::This;

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Gives the reflection rays that found nothing the sky's light
    /// (the miss program, not its volumetrics variant nor the screen probes').
    Miss,
    /// Rebuilds the in-scatter marched along rays from its gathered image:
    /// followed before it runs, not after ([`clear_march`]).
    March,
    /// The in-scatter volume transparent surfaces and particles are lit
    /// through (the gather-and-shade program for alpha), held to a multiple of the light
    /// around like the air (`VICTORY_AMBIENT_PROBES`). Tagged only with that
    /// switch set.
    Probes,
    /// Never matched by name: what `Miss` is recorded as where the reflected
    /// light is only bounded, not estimated (a variant with no depth, or the
    /// alpha layer with `VICTORY_AMBIENT_SPECULAR_ALPHA=2`).
    MissBound,
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    role_by(names()?, container)
}

/// The names the programs carry in their containers: `ambient.resolve`, `.radiance`,
/// `.air`, `.march`, `.probes` and `.miss` of the title's facts
/// ([`victory_core::title`]). Without all six the stand-in follows no program.
struct Names {
    resolve: Vec<u8>,
    radiance: Vec<u8>,
    air: Vec<u8>,
    march: Vec<u8>,
    probes: Vec<u8>,
    /// The start of a variant's name, which goes on with eight hex digits of its hash.
    miss: Vec<u8>,
}

fn names() -> Option<&'static Names> {
    static NAMES: std::sync::OnceLock<Option<Names>> = std::sync::OnceLock::new();
    NAMES
        .get_or_init(|| {
            let get = |key: &str| victory_core::title::text(key).filter(|t| !t.is_empty()).map(|t| t.as_bytes().to_vec());
            Some(Names {
                resolve: get("ambient.resolve")?,
                radiance: get("ambient.radiance")?,
                air: get("ambient.air")?,
                march: get("ambient.march")?,
                probes: get("ambient.probes")?,
                miss: get("ambient.miss")?,
            })
        })
        .as_ref()
}

fn role_by(n: &Names, container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(&n.resolve) {
        Some(Role::Resolve)
    } else if has(&n.radiance) {
        Some(Role::Radiance)
    } else if has(&n.air) {
        Some(Role::Air)
    } else if has(&n.march) {
        Some(Role::March)
    } else if is_miss(&n.miss, container) {
        Some(Role::Miss)
    } else if probes() > 0.0 && has(&n.probes) {
        Some(Role::Probes)
    } else {
        None
    }
}

/// The miss name and the eight hex digits of a variant's hash.
fn is_miss(name: &[u8], container: &[u8]) -> bool {
    container.windows(name.len() + 9).any(|w| {
        w.starts_with(name) && w[name.len()..name.len() + 8].iter().all(u8::is_ascii_hexdigit) && w[name.len() + 8] == b'_'
    })
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where the reconstructs read the gathered in-scatter (R16G16B16A16_FLOAT):
/// root parameter and place in its table, in dwords. `Full` reads both,
/// `NoAlpha` the first.
pub(crate) const MARCH: [(u8, u32); 2] = [(1, 96), (1, 112)];
/// Where the gather-and-shade program for alpha writes its in-scatter volume (the 3D
/// image with colour; the one before it, at 48, holds transmittance and is
/// left alone). Worked out from the translated program: a store of three
/// colour channels through the handle at byte 224 of the second user table,
/// the other through byte 192 of it with saturated values.
pub(crate) const PROBES: (u8, u32) = (1, 56);
/// Where the miss program writes the reflected light (R11G11B10, half the
/// picture's size) and where it reads the depth it is given (a 32-bit depth
/// of the picture's size).
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);
pub(crate) const MISS_DEPTH: (u8, u32) = (0, 1000);
/// The miss program's first root constant: which surfaces its rays are of.
pub(crate) const MISS_OPAQUE: u32 = 0;
pub(crate) const MISS_ALPHA: u32 = 1;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| parse(&std::env::var("VICTORY_AMBIENT").unwrap_or_default()))
}

/// Whether a stand-in is on (for the diffuse light or for reflections):
/// set, and neither the title's builder nor host DXR 1.1 ray tracing runs.
pub(crate) fn on() -> bool {
    (set() != Set::Off || specular().is_some()) && !crate::pipeline::builder_runs() && !crate::bvh::hooked()
}

/// `VICTORY_AMBIENT_SPECULAR=<share>[,<sky>]`: reflections whose rays found
/// nothing take `share` of the estimate along the reflected direction
/// instead of the sky's light; `sky` (0 to 1, 0 if not given) of them stays
/// the title's sky, made no brighter than the estimate. Unset or 0: the
/// title's sky.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Specular {
    share: f32,
    sky: f32,
}

fn parse_specular(set: &str) -> Option<Specular> {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let share = parts.next().flatten().filter(|v| *v > 0.0)?;
    let sky = parts.next().flatten().map_or(0.0, |v| v.clamp(0.0, 1.0));
    Some(Specular { share, sky })
}

fn specular() -> Option<Specular> {
    static SET: OnceLock<Option<Specular>> = OnceLock::new();
    *SET.get_or_init(|| parse_specular(&std::env::var("VICTORY_AMBIENT_SPECULAR").unwrap_or_default()))
}

/// `VICTORY_AMBIENT_SPECULAR_NODEPTH=1` (read once, off unless exactly `1`):
/// a miss variant with no depth of the picture is held to [`cap`] times the
/// room's mean instead of being left with the title's sky.
fn nodepth() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| specular().is_some() && std::env::var("VICTORY_AMBIENT_SPECULAR_NODEPTH").is_ok_and(|v| v.trim() == "1"))
}

/// What the miss program's alpha layer gets (`VICTORY_AMBIENT_SPECULAR_ALPHA`,
/// read once): 0 nothing, 1 the estimate, 2 the bound.
pub(crate) fn alpha_layer() -> u8 {
    static SET: OnceLock<u8> = OnceLock::new();
    *SET.get_or_init(|| match std::env::var("VICTORY_AMBIENT_SPECULAR_ALPHA").unwrap_or_default().trim() {
        "1" => 1,
        "2" => 2,
        _ => 0,
    })
}

/// The multiple of the room's mean luma the reflected light is held to where
/// it is only bounded (`VICTORY_AMBIENT_SPECULAR_CAP=<multiple>`, 3 unset).
fn cap() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_SPECULAR_CAP").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(3.0)
    })
}

/// Whether the reflections' bound has a pipeline to be made.
fn bound_wanted() -> bool {
    specular().is_some() && (nodepth() || alpha_layer() == 2)
}

/// Whether a miss variant with no depth is bounded rather than left
/// ([`nodepth`]).
pub(crate) fn bounds_without_depth() -> bool {
    nodepth()
}

/// How many times the light around the in-scatter volume of
/// the gather-and-shade program for alpha may hold (`VICTORY_AMBIENT_PROBES=<multiple>`;
/// unset or 0: what the title has, and the program is not followed). Read
/// once.
pub(crate) fn probes() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| multiple(&std::env::var("VICTORY_AMBIENT_PROBES").unwrap_or_default()))
}

/// The least light a surface gets as a share of the room's slow mean
/// (`VICTORY_AMBIENT_ROOM=<share>`; unset or 0: none). Read once; it also
/// makes the shader's constants 20 instead of 16.
fn room() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_ROOM").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0).min(2.0)
    })
}

/// Minimum luminance floor for the room's slow mean (`VICTORY_AMBIENT_MIN=<luma>`;
/// unset or 0: off). Breaks the exponential dark-room collapse when no direct
/// light is visible in the camera frustum, preserving the scene's hue.
fn min_luma() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_MIN").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0).min(1.0)
    })
}

/// How many root constants the shader's signature has: the 16 it had, 20 with
/// `V2`, `ROOM` or `DECAY`, and 21 with `MIN` (see `RS`).
fn constants() -> u32 {
    if min_luma() > 0.0 {
        21
    } else if v2().is_some() || room() > 0.0 || decay_ms().is_some() {
        20
    } else {
        16
    }
}

/// `VICTORY_AMBIENT_ONCE=1`: the estimate is one bounce of the light the
/// title's own lighting put there, not of the stand-in's too.
///
/// The light the visible surfaces send out (the estimate's source) is that of
/// the frame before, which the stand-in had raised: its own light comes back
/// to it, reflected. With a share `level` of what surfaces send out, and
/// surfaces sending out a share `a` of the light they get (`e` their own),
/// the light settles at `level * e / (1 - level * a)` instead of
/// `level * (a * l + e)`: at 0.8 and walls that send out 0.6, 1.9 times
/// one bounce, more near pale surfaces and lamps (the overexposed rooms).
/// With this switch the raise notes, at the 25 places of each cell that the
/// next keep reads, which share of the light there is the title's own; the
/// keep counts each place's light by that share. Light that is the
/// surface's own (lamps) is counted down as well where the stand-in raised
/// it: shortcut, no albedo to tell the two apart.
fn once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_ONCE").is_some_and(|v| v == "1") || v2().is_some())
}

/// The most the air scatters, as a multiple of the light around
/// (`VICTORY_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_AIR").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

/// How far around a pixel the light the title left is averaged, in pixels
/// (`VICTORY_AMBIENT_SPREAD=<pixels>`; 12 unset, 0 off).
fn spread() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_SPREAD").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v >= 0.0).unwrap_or(12.0).min(64.0)
    })
}

/// How many times the frame's typical multiple the title's light may count
/// for at a pixel (`VICTORY_AMBIENT_TRUST=<factor>`; 1.5 unset, 0 off: any
/// multiple up to four, as before).
fn trust() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_TRUST").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v >= 0.0).unwrap_or(1.5).min(4.0)
    })
}

/// The least share of the room's mean light a surface gets whatever way it
/// faces (`VICTORY_AMBIENT_BACK=<share>`; 0.5 unset, 0.2 what it was).
fn back() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_BACK").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v >= 0.0).unwrap_or(0.5).min(1.0)
    })
}

/// `VICTORY_AMBIENT_V2=1`: a brighter estimate for rooms lit through a window
/// (off by default; unset the estimate is as it was). Four changes, each
/// from a reading of the estimate against a sunset cell, not a measurement:
/// - the title's own bounce only is counted (as `VICTORY_AMBIENT_ONCE`), so
///   the stand-in's light does not come back to it unbounded; the later
///   bounces are added in closed form instead: the estimate is multiplied by
///   `1 / (1 - bounce)`, which for surfaces that send a share `bounce` of
///   what they get is the sum of all the bounces and cannot run away
///   (`VICTORY_AMBIENT_V2_BOUNCE`, 0.45, at most 0.9);
/// - a floor of `VICTORY_AMBIENT_V2_FLOOR` (0.3) that is where the light is:
///   in `gather`, each point's mean is raised to that share of the light of
///   the bright cells around it (each cell weighed by its luma and by the
///   distance falloff the point's own sums use, over the luma of the slow
///   luma-weighted mean) and its direction term takes the way to those cells
///   as far as it raised the mean. A room lit by one window is brighter
///   towards it and stays darker in a far corner; no uniform tint;
/// - the least share for a surface turned away from the light is
///   `VICTORY_AMBIENT_V2_BACK` (0.75) instead of `VICTORY_AMBIENT_BACK`: the
///   mean over the whole sphere already counts the half behind a surface;
/// - `VICTORY_AMBIENT` (the share) stays what it is; 1 is a fair try with it.
///
/// Costs one more sum in the 1-thread mean pass and one more weighted sum in
/// the loop over the cells of `gather` (160 x 90 points x 2304 cells, a third
/// more work there, not measured); no pass added. Unset, the shader is built
/// without any of it: 16 root constants and the buffer as before.
#[derive(Clone, Copy, PartialEq, Debug)]
struct V2 {
    bounce: f32,
    floor: f32,
    back: f32,
}

fn parse_v2(on: &str, bounce: &str, floor: &str, back: &str) -> Option<V2> {
    if on.trim() != "1" {
        return None;
    }
    let num = |t: &str, d: f32, max: f32| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(d).min(max);
    Some(V2 { bounce: num(bounce, 0.45, 0.9), floor: num(floor, 0.3, 2.0), back: num(back, 0.75, 1.0) })
}

fn v2() -> Option<V2> {
    static SET: OnceLock<Option<V2>> = OnceLock::new();
    *SET.get_or_init(|| {
        let var = |n: &str| std::env::var(n).unwrap_or_default();
        parse_v2(
            &var("VICTORY_AMBIENT_V2"),
            &var("VICTORY_AMBIENT_V2_BOUNCE"),
            &var("VICTORY_AMBIENT_V2_FLOOR"),
            &var("VICTORY_AMBIENT_V2_BACK"),
        )
    })
}

/// How many times the picture's light must change in one frame for the
/// room's slow mean to be replaced at once (`VICTORY_AMBIENT_CUT=<times>`;
/// 1.6 unset, 0 never).
fn cut() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_CUT").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && (*v == 0.0 || *v > 1.0)).unwrap_or(1.6)
    })
}

fn multiple(set: &str) -> f32 {
    set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
}

/// The most the in-scatter marched along rays holds, as a multiple of the
/// room's slow mean (`VICTORY_AMBIENT_MARCH=<multiple>`; unset or 0: what
/// the title has, nothing made). Read once.
pub(crate) fn march() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| multiple(&std::env::var("VICTORY_AMBIENT_MARCH").unwrap_or_default()))
}

/// How many times the estimate the title's own result may keep
/// (`VICTORY_AMBIENT_MOST=<multiple>`, 4 when unset, as before). Without rays
/// the probes hold the sky's light indoors too; at 4 times the estimate a
/// room looked towards a window or the sky goes very bright. Ported from
/// DoubleGhosty fae84842.
fn most() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_MOST").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 1.0).unwrap_or(4.0)
    })
}

/// How the room's slow mean follows the frames
/// (`VICTORY_AMBIENT_SETTLE=<time constant in ms>`, e.g. `250`; unset or 0:
/// 0.04 of the way a frame, which is 25 frames: 0.8 s at 30 frames a second
/// and several seconds at 4-6). Set, it is the same share of the way a
/// second whatever the frame rate. The source of this had a second number,
/// a jump factor that takes a large change at once; that is
/// `VICTORY_AMBIENT_CUT` here (`followed` in the shader), so it is not read
/// from this switch. Ported from DoubleGhosty 53f23cfc (the time constant
/// only). Read once.
fn settle() -> Option<f32> {
    static SET: OnceLock<Option<f32>> = OnceLock::new();
    *SET.get_or_init(|| parse_settle(&std::env::var("VICTORY_AMBIENT_SETTLE").unwrap_or_default()))
}

/// Time constant in ms for the room's slow mean when the frame gets darker
/// (`VICTORY_AMBIENT_DECAY_MS=<ms>`; unset or 0: symmetric with `settle` and
/// `cut`, as before). Read once.
fn decay_ms() -> Option<f32> {
    static SET: OnceLock<Option<f32>> = OnceLock::new();
    *SET.get_or_init(|| parse_settle(&std::env::var("VICTORY_AMBIENT_DECAY_MS").unwrap_or_default()))
}

fn parse_settle(set: &str) -> Option<f32> {
    set.split(',').next()?.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

/// The share of the way the slow mean goes at a keeping that comes `ms`
/// after the last, for a time constant of `constant` ms.
fn follow_for(ms: f32, constant: f32) -> f32 {
    1.0 - (-ms / constant).exp()
}

/// Milliseconds since the last keeping ([`Role::Radiance`], once a frame);
/// the first, and after a pause of over a second, as a frame of 30.
fn frame_ms() -> f32 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.swap(now, AtomicOrdering::Relaxed);
    match now.saturating_sub(last) {
        0 => 1.0,
        dt if last == 0 || dt > 1000 => 33.0,
        dt => dt as f32,
    }
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("VICTORY_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

const SOURCE: &str = r#"
// `V2` (defined by `make` only with `VICTORY_AMBIENT_V2=1`) adds four root
// constants and one float4 of the cells' buffer; `ROOM_ON` (`VICTORY_AMBIENT_ROOM`)
// and `DECAY_ON` (`VICTORY_AMBIENT_DECAY_MS`) add the four constants alone.
// None set, the signature has the 16 constants and the buffer the size they had before.
#if defined(MIN_ON)
#define RS "RootConstants(num32BitConstants=21, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2), UAV(u3)"
#elif defined(V2) || defined(ROOM_ON) || defined(DECAY_ON)
#define RS "RootConstants(num32BitConstants=20, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2), UAV(u3)"
#else
#define RS "RootConstants(num32BitConstants=16, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2), UAV(u3)"
#endif
#define CX 64
#define CY 36
#define CELLS (CX * CY)
// Where the typical multiple is kept (cells' last one).
#define TYPICAL (2 * CELLS + 1)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float spread;
    float trust; float back; float cut; float once;
#if defined(V2) || defined(ROOM_ON) || defined(DECAY_ON) || defined(MIN_ON)
    float v2mult_; float v2floor_; float roomfloor_; float decay_;
#endif
#ifdef MIN_ON
    float min_luma_;
#endif
};
#ifdef V2
#define v2mult v2mult_
#define v2floor v2floor_
#else
#define v2mult 0.0
#define v2floor 0.0
#endif
// `ROOM_ON` (`VICTORY_AMBIENT_ROOM`): the least share of the room's slow mean.
#ifdef ROOM_ON
#define roomfloor roomfloor_
#else
#define roomfloor 0.0
#endif
// `DECAY_ON` (`VICTORY_AMBIENT_DECAY_MS`): slower follow when darkening, no cut wipe.
#ifdef DECAY_ON
#define decay_follow decay_
#else
#define decay_follow 0.0
#endif
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are, from SHARES on the share of the title's own
// light at each of the 25 places of a cell the keep reads (x; y: written).
#define SHARES (2 * CELLS + 2)
// After the shares (`V2` only): the room's slow mean weighted by each cell's
// own luma (what the lit parts of the picture average).
#define BRIGHT (SHARES + 25 * CELLS)
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

// The light of a surface from the mean around (`all`) and how the light
// varies with direction along its normal (`along`, per channel): it is
// brighter towards the light and dimmer away, but never under `back` times
// the mean. What is not on screen is taken to send out what is, so the side
// that faces the camera of someone against a bright doorway still gets that
// share of the room's light (the fifth it was before made silhouettes).
float3 faced(float3 all, float3 along) {
    return clamp(all + 1.2 * along, back * all, 2.5 * all);
}

// How much of the room's slow mean a frame's mean replaces: `follow` (a
// frame's share), or all of it where the picture's light changed by more than
// `cut` times either way in one frame, a cut of the camera to another place
// (the mean took some seconds to build up again before). `cut` 0: never.
float followed(float was_luma, float now_luma) {
    float r = now_luma / max(was_luma, 1e-6);
    if (decay_follow > 0.0 && now_luma < was_luma) {
        return decay_follow;
    }
    return cut > 0.0 && (r > cut || r * cut < 1.0) ? 1.0 : follow;
}

// The light at a point from what the title's program left there and the
// estimate. What it left counts as far as it can be true (the sky's light
// outdoors, not the blocks of other memory): how bright it is, up to a
// multiple of the estimate, but in the estimate's colour. Other memory has
// any colour, and a saturated one has little luma: bounded by brightness
// alone, a purple passed and tinted the papers on a cell's wall.
//
// `cap` (0: none) is the most that multiple may be, the frame's typical one
// times `trust`: the sky's light is much the same over a whole picture, while
// a cloud of stale memory is brighter than the rest of a room.
float3 raised_by(float was_luma, float3 found, float cap) {
    float k = clamp(was_luma / max(dot(found, LUMA), 1e-6), 1.0, most);
    return found * (cap > 0.0 ? min(k, max(cap, 1.0)) : k);
}
float3 raised(float3 was, float3 found, float cap) {
    return raised_by(dot(was, LUMA), found, cap);
}

// The brightness the title left, averaged over a square of `spread` pixels
// each way (5 x 5 taps); `luma_at` says what it left at a texel.
#define SMOOTHED float smoothed(int2 at) { \
    float sum = 0.0; \
    for (int j = -2; j <= 2; j++) for (int i = -2; i <= 2; i++) { \
        int2 q = clamp(at + int2(round(float2(i, j) * (spread * 0.5))), int2(0, 0), int2(width, height) - 1); \
        sum += luma_at(q); \
    } \
    return sum / 25.0; \
}

#ifdef RAISED
float luma_at(int2 q) { return cells[q.y * width + q.x].x; }
SMOOTHED
// For the tests: the averaged brightness of an image of `width` x `height`
// texels in `cells` (x), into `points` (x).
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void smoothed_at(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    points[at.y * width + at.x] = float4(smoothed(int2(at.xy)), 0.0, 0.0, 0.0);
}
// For the tests: `faced` of the mean (`cells`) and the variation (`points`);
// `followed` of the slow mean's luma (`cells` x) and the frame's (y).
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void faced_at(uint3 at : SV_DispatchThreadID) {
    points[at.x] = float4(faced(cells[at.x].rgb, points[at.x].rgb), 0.0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void followed_at(uint3 at : SV_DispatchThreadID) {
    points[at.x] = float4(followed(cells[at.x].x, cells[at.x].y), 0.0, 0.0, 0.0);
}
// For the tests: what `raise` makes of the light left (`cells`) and the
// estimate (`points`), into `points`.
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void raised_at(uint3 at : SV_DispatchThreadID) {
    points[at.x] = float4(raised(cells[at.x].rgb, points[at.x].rgb, cells[at.x].w), 0.0);
}
#endif

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        c /= max(1.0, dot(c, LUMA) / 20.0);
        // Not the stand-in's own light, reflected (`once`).
        float4 share = cells[SHARES + (at.y * CX + at.x) * 25 + y * 5 + x];
        sum += once > 0.0 && share.y > 0.0 ? c * saturate(share.x) : c;
    }
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0, lsum = 0;
    float wsum = 0;
    for (uint i = 0; i < CELLS; i++) {
        float3 c = cells[i].rgb;
        float l = dot(c, LUMA);
        sum += c;
        lsum += l * c;
        wsum += l;
    }
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    float3 next = was.a > 0.0 ? lerp(was.rgb, now, followed(dot(was.rgb, LUMA), dot(now, LUMA))) : now;
#ifdef MIN_ON
    if (min_luma_ > 0.0) {
        float nl = dot(next, LUMA);
        if (nl < min_luma_) {
            float wl = was.a > 0.0 ? dot(was.rgb, LUMA) : 0.0;
            if (nl > 1e-6) {
                next *= min_luma_ / nl;
            } else if (wl > 1e-6) {
                next = was.rgb * (min_luma_ / wl);
            } else {
                next = float3(1.0, 0.98, 0.94) * min_luma_;
            }
        }
    }
#endif
    cells[CELLS] = float4(next, 1.0);
#ifdef V2
    float4 wb = cells[BRIGHT];
    float3 nowb = wsum > 1e-6 ? lsum / wsum : now;
    cells[BRIGHT] = float4(wb.a > 0.0 ? lerp(wb.rgb, nowb, followed(dot(wb.rgb, LUMA), dot(nowb, LUMA))) : nowb, 1.0);
#endif
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
// Which point a thread makes. With `HALF` (0 or 1: the parity of the call;
// `VICTORY_AMBIENT_GATHER_HALF`) the dispatch has half the groups and each
// takes a pair of rows of the points, every second pair: the same sums for
// the points it makes, and the others keep what the call before left.
#ifdef HALF
uint3 gather_at(uint3 id) { return uint3(id.x, (id.y / 2u) * 4u + HALF * 2u + (id.y & 1u), 0u); }
#else
uint3 gather_at(uint3 id) { return id; }
#endif
#ifdef TILED
groupshared float4 sc[64];
groupshared float3 sl[64];
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void gather(uint3 thread_at : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    uint3 at = thread_at;
    bool live = at.x < PX && at.y < PY;
    float2 size = float2(width, height);
    float3 p = live ? seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size) : float3(0, 0, 1);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    float3 blight = 0, bred = 0, bgreen = 0, bblue = 0;
    for (uint base = 0; base < CELLS; base += 64) {
        sc[gi] = cells[CELLS + 1 + base + gi];
        sl[gi] = cells[base + gi].rgb;
        GroupMemoryBarrierWithGroupSync();
        if (live) {
            [unroll(8)]
            for (uint k = 0; k < 64; k++) {
                float4 c = sc[k];
                float3 L = sl[k];
                float3 d = c.xyz - p;
                float dd = dot(d, d);
                float w = c.w / (dd + r2);
                float3 dir = d * rsqrt(dd + 0.25 * r2);
                whole += w;
                toward += w * dir;
                light += w * L;
                red += w * L.r * dir;
                green += w * L.g * dir;
                blue += w * L.b * dir;
                if (v2floor > 0.0) {
                    float3 B = w * dot(L, LUMA) * L;
                    blight += B;
                    bred += B.r * dir;
                    bgreen += B.g * dir;
                    bblue += B.b * dir;
                }
            }
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (!live) return;
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    float4 pr = float4(red / whole - light.r * toward, light.r);
    float4 pg = float4(green / whole - light.g * toward, light.g);
    float4 pb = float4(blue / whole - light.b * toward, light.b);
    if (v2floor > 0.0) {
        float lref = max(dot(cells[BRIGHT].rgb, LUMA), 1e-6);
        float3 bdc = blight / (whole * lref);
        float3 floor_dc = v2floor * bdc;
        float3 dcs = float3(pr.w, pg.w, pb.w);
        float3 up = saturate((floor_dc - dcs) / max(floor_dc, 1e-6));
        float3 on_r = v2floor * (bred / (whole * lref) - bdc.r * toward);
        float3 on_g = v2floor * (bgreen / (whole * lref) - bdc.g * toward);
        float3 on_b = v2floor * (bblue / (whole * lref) - bdc.b * toward);
        pr = float4(lerp(pr.xyz, on_r, up.r), max(pr.w, floor_dc.r));
        pg = float4(lerp(pg.xyz, on_g, up.g), max(pg.w, floor_dc.g));
        pb = float4(lerp(pb.xyz, on_b, up.b), max(pb.w, floor_dc.b));
    }
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = pr;
    points[at0 + 1] = pg;
    points[at0 + 2] = pb;
}
#else
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void gather(uint3 thread_at : SV_DispatchThreadID) {
    uint3 at = gather_at(thread_at);
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    // `V2`: the same sums with each cell also weighed by its own luma, the
    // light of the bright cells near this point (and the way to them).
    float3 blight = 0, bred = 0, bgreen = 0, bblue = 0;
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cells[CELLS + 1 + i];
        float3 L = cells[i].rgb;
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25 * r2);
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
        if (v2floor > 0.0) {
            float3 B = w * dot(L, LUMA) * L;
            blight += B;
            bred += B.r * dir;
            bgreen += B.g * dir;
            bblue += B.b * dir;
        }
    }
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    float4 pr = float4(red / whole - light.r * toward, light.r);
    float4 pg = float4(green / whole - light.g * toward, light.g);
    float4 pb = float4(blue / whole - light.b * toward, light.b);
    if (v2floor > 0.0) {
        // A floor that is where the light is: what the bright cells around
        // this point send, as the distance-weighted mean of luma times light
        // over the luma of the slow luma-weighted mean (a point beside a
        // window gets the window's light, one in a far corner what little
        // the nearest bright cells weigh there), `v2floor` of it. It raises
        // the mean and takes the direction of the bright cells' light as far
        // as it raised it; `faced` then bounds it as it does the rest.
        float lref = max(dot(cells[BRIGHT].rgb, LUMA), 1e-6);
        float3 bdc = blight / (whole * lref);
        float3 floor_dc = v2floor * bdc;
        float3 dcs = float3(pr.w, pg.w, pb.w);
        float3 up = saturate((floor_dc - dcs) / max(floor_dc, 1e-6));
        float3 on_r = v2floor * (bred / (whole * lref) - bdc.r * toward);
        float3 on_g = v2floor * (bgreen / (whole * lref) - bdc.g * toward);
        float3 on_b = v2floor * (bblue / (whole * lref) - bdc.b * toward);
        pr = float4(lerp(pr.xyz, on_r, up.r), max(pr.w, floor_dc.r));
        pg = float4(lerp(pg.xyz, on_g, up.g), max(pg.w, floor_dc.g));
        pb = float4(lerp(pb.xyz, on_b, up.b), max(pb.w, floor_dc.b));
    }
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = pr;
    points[at0 + 1] = pg;
    points[at0 + 2] = pb;
}
#endif
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    float cap;
    if (constant > 0.0) {
        // The constant stand-in has no slow mean or points: the air is held
        // to a multiple of the constant itself.
        cap = air * constant;
    } else {
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        float far = float(at.z) / float(d);
        cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
    }
    float3 c = scattered[at];
    // A NaN or infinity in the air is summed along every view ray through
    // it: black or white patches floating in the room (tested as in `keep`;
    // Wine's compiler has no isnan/isinf). Ported from DoubleGhosty fae84842.
    if (any((asuint(c) & 0x7f800000u) == 0x7f800000u)) { scattered[at] = float3(0.0, 0.0, 0.0); return; }
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef MARCH
RWTexture2D<float4> marched : register(u0);
// No more than a multiple of the room's light as the last seconds showed it
// (`air` is that multiple here); the hue and the fourth channel stay.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void clear_march(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    marched.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float4 c = marched[at.xy];
    // (NaN or infinity: tested as in `keep`.)
    if (any((asuint(c.rgb) & 0x7f800000u) == 0x7f800000u)) { marched[at.xy] = float4(0.0, 0.0, 0.0, c.a); return; }
    float cap = air * dot(cells[CELLS].rgb, LUMA);
    float has = dot(c.rgb, LUMA);
    if (has > cap) marched[at.xy] = float4(c.rgb * (cap / has), c.a);
}
#endif

#ifdef REFLECT
RWTexture2D<float3> reflected : register(u0);
// Each texel of the reflections' image (half the picture's size): the light
// the points around send along the reflected direction, as `raise` takes it
// along the normal; `level` is the share, `constant` the share of the
// title's sky kept, made no brighter than that.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    // Nothing is reflected by the sky.
    if (c.z >= 999.0) return;
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float wgt = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    // Radiance from the first moments: three times the direction's share
    // for an even spread of directions, a little less for a smooth image.
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}

// What the miss program wrote, held to a multiple of the room's slow mean
// luma (`air` is that multiple here, as in `clear_march`), hue kept: for a
// variant with no depth to estimate from and for the alpha layer, where the
// sky's light (10 to 30 against 0.01 to 0.1 in a room) was white floors and
// glass. Texels the program did not write hold what the frame had before,
// bounded as well, and the screen-space resolve that follows writes over
// what it found. NaN and infinity are zeroed (tested as in `keep`).
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void bound_reflect(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float3 c = reflected[at.xy];
    if (any((asuint(c) & 0x7f800000u) == 0x7f800000u)) { reflected[at.xy] = float3(0.0, 0.0, 0.0); return; }
    float limit = air * dot(cells[CELLS].rgb, LUMA);
    float has = dot(c, LUMA);
    if (has > limit) reflected[at.xy] = c * (limit / has);
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
RWStructuredBuffer<float> lumas : register(u3);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
// The probe resolve can leave saturated violet/magenta memory behind. Apply
// the same rejection before averaging as `left_at` used without smoothing;
// otherwise the rejected light leaks into neighbouring pixels' luma.
float filtered_luma(float3 was) {
    // The sky keeps green above 0.4x blue; a sunset can have little blue.
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
    return dot(was, LUMA);
}
float luma_at(int2 q) { return filtered_luma(unpack(light[q])); }
SMOOTHED
// Into `lumas`, in a pass of its own: `raise` writes the image the taps read.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void smooth_luma(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    lumas[at.y * width + at.x] = smoothed(int2(at.xy));
}
// What the light at a pixel is worth by the stand-in's own estimate: the
// four points around it, the room's mean, and how open the place is.
float3 estimate(int2 p) {
    float2 size = float2(width, height);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is (as in beloooo's cd9f78ce).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    if (constant > 0.0) {
        return float3(1.0, 0.98, 0.94) * constant * open;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    float3 found = faced(all, float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum);
    float3 base = lerp(found, cells[CELLS].rgb, 0.2);
    // ROOM: a surface far from every lit one (the estimate is of the light on
    // screen) still gets a share of what the room as a whole sends out, per
    // channel so that the room's tint is the least it has.
    if (roomfloor > 0.0) base = max(base, roomfloor * cells[CELLS].rgb);
    // V2: the closed-form later bounces (the floor is in the points, `gather`).
    return base * level * (v2mult > 0.0 ? v2mult : 1.0) * open;
}

// The brightness the title left at a pixel (averaged, when that is on).
float left_at(int2 p) {
    if (spread > 0.0) return lumas[p.y * width + p.x];
    return filtered_luma(unpack(light[p]));
}
#ifdef TEST_LEFT_AT
// A GPU regression can exercise the unsmoothed production reader directly.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void left_at_for_test(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    lumas[at.y * width + at.x] = left_at(int2(at.xy));
}
#endif

// How many times the estimate the title's light is in most of the picture:
// the median of that multiple over a grid of pixels that show something
// (not the sky), as the most `raise` lets a pixel have.
#define TX 32
#define TY 28
groupshared uint bins[32];
groupshared uint seen_count;
[RootSignature(RS)]
[numthreads(256, 1, 1)]
void typical(uint t : SV_GroupIndex) {
    if (t < 32) bins[t] = 0;
    if (t == 0) seen_count = 0;
    GroupMemoryBarrierWithGroupSync();
    float2 size = float2(width, height);
    for (uint i = t; i < TX * TY; i += 256) {
        int2 p = int2((float2(i % TX, i / TX) + 0.5) / float2(TX, TY) * size);
        if (seen(p, size).z >= 999.0) continue;
        float k = clamp(left_at(p) / max(dot(estimate(p), LUMA), 1e-6), 1.0, most);
        uint bin = min(uint(log2(k) / log2(most) * 32.0), 31u);
        InterlockedAdd(bins[bin], 1);
        InterlockedAdd(seen_count, 1);
    }
    GroupMemoryBarrierWithGroupSync();
    if (t == 0) {
        uint n = 0, bin = 0;
        for (; bin < 31; bin++) {
            n += bins[bin];
            if (n * 2 >= seen_count) break;
        }
        float typ = exp2((float(bin) + 0.5) / 32.0 * log2(most));
        cells[TYPICAL] = float4(seen_count > 0 ? typ * trust : 0.0, typ, 0.0, 0.0);
    }
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 found = estimate(p);
    // A NaN or infinity must not reach the light (ported from DoubleGhosty 1bd5e1a3).
    found = any((asuint(found) & 0x7f800000u) == 0x7f800000u) ? 0.0 : max(found, 0.0);
    if (constant > 0.0) {
        light[p] = pack(found);
        return;
    }
    float cap = trust > 0.0 ? cells[TYPICAL].x : 0.0;
    float was_luma = left_at(p);
    float3 now = raised_by(was_luma, found, cap);
    light[p] = pack(now);
    if (once > 0.0) {
        // At the places the next keep reads, the share of the light that is
        // the title's own (`VICTORY_AMBIENT_ONCE`).
        float2 size = float2(width, height);
        float2 gc = (float2(p) + 0.5) / size * float2(CX, CY);
        uint2 cell = min(uint2(gc), uint2(CX - 1, CY - 1));
        uint2 k = min(uint2((gc - float2(cell)) * 5.0), uint2(4, 4));
        uint2 q = uint2((float2(cell) + (float2(k) + 0.5) / 5.0) * size / float2(CX, CY));
        if (q.x == uint(p.x) && q.y == uint(p.y)) {
            float share = min(was_luma, dot(now, LUMA)) / max(dot(now, LUMA), 1e-6);
            cells[SHARES + (cell.y * CX + cell.x) * 25 + k.y * 5 + k.x] = float4(share, 1.0, 0.0, 0.0);
        }
    }
}
#endif
"#;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 2 + 25 * CELLS) * 16;
/// One float4 more for `BRIGHT`, with `VICTORY_AMBIENT_V2=1` only.
fn cell_bytes() -> u64 {
    CELL_BYTES + if v2().is_some() { 16 } else { 0 }
}
const POINT_BYTES: u64 = 160 * 90 * 48;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    /// Wave32 `[numthreads(8, 8, 1)]` + 64-cell `groupshared` tiled `gather`
    /// (`VICTORY_AMBIENT_FAST=1`), compiled separately so a failure leaves
    /// the original `gather` standing.
    gather_tiled: Option<ID3D12PipelineState>,
    /// `gather` for half the rows of points, the even and the odd pairs
    /// (`VICTORY_AMBIENT_GATHER_HALF`); made apart, so a failure leaves the
    /// full one standing.
    gather_half: [Option<ID3D12PipelineState>; 2],
    raise: ID3D12PipelineState,
    smooth: ID3D12PipelineState,
    typical: ID3D12PipelineState,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    /// The marched in-scatter's clamp (`VICTORY_AMBIENT_MARCH`): made only
    /// with the switch on, and apart: a failure here leaves the stand-in
    /// itself standing. Its views are the host textures' own
    /// (`HostTexture::march_uav`).
    march: Option<ID3D12PipelineState>,
    /// The reflections' bound (`VICTORY_AMBIENT_SPECULAR_NODEPTH`, `_ALPHA=2`):
    /// made only with one of them on, and apart like `march`.
    bound: Option<ID3D12PipelineState>,
    cells: ID3D12Resource,
    points: ID3D12Resource,
    /// A float a pixel of the image ([`lumas`]), as large as the largest asked.
    lumas: Mutex<Option<(u64, ID3D12Resource)>>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let defs = format!(
            "{}{}{}{}",
            if v2().is_some() { "#define V2\n" } else { "" },
            if room() > 0.0 { "#define ROOM_ON\n" } else { "" },
            if decay_ms().is_some() { "#define DECAY_ON\n" } else { "" },
            if min_luma() > 0.0 { "#define MIN_ON\n" } else { "" },
        );
        let code = crate::host::compile(&format!("{defs}#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))?;
        // SAFETY: the root signature is inside the shader; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let gather_tiled = pipeline("GATHER\n#define TILED", s!("gather"))
        .inspect_err(|e| tracing::warn!(error = %e, id = "E-AMBIENT-NO-GATHER-TILED", "no tiled gather of the points"))
        .ok();
    // (`part` follows a `#define`: the second line defines the parity.)
    let gather_half = ["GATHER\n#define HALF 0", "GATHER\n#define HALF 1"].map(|part| {
        pipeline(part, s!("gather"))
            .inspect_err(|e| tracing::warn!(error = %e, id = "E-AMBIENT-NO-GATHER-HALF", "no half-rate gather of the points"))
            .ok()
    });
    let raise = pipeline("RAISE", s!("raise"))?;
    let smooth = pipeline("RAISE", s!("smooth_luma"))?;
    let typical = pipeline("RAISE", s!("typical"))?;
    let air = pipeline("AIR", s!("clear_air"))?;
    let reflect = pipeline("REFLECT", s!("reflect_light"))?;
    let march = (march() > 0.0)
        .then(|| pipeline("MARCH", s!("clear_march")))
        .and_then(|made| made.inspect_err(|e| tracing::warn!(error = %e, id = "E-AMBIENT-NO-MARCH-CLAMP", "no clamp of the marched in-scatter")).ok());
    let bound = bound_wanted()
        .then(|| pipeline("REFLECT", s!("bound_reflect")))
        .and_then(|made| made.inspect_err(|e| tracing::warn!(error = %e, id = "E-AMBIENT-NO-REFLECT-BOUND", "no bound for the reflected light")).ok());
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        gather_tiled,
        gather_half,
        raise,
        smooth,
        typical,
        air,
        reflect,
        march,
        bound,
        cells: made(cell_bytes())?,
        points: made(POINT_BYTES)?,
        lumas: Mutex::new(None),
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make(&host.device, |bytes| host.uav_buffer(bytes))
            .inspect_err(|e| tracing::warn!(error = %e, id = "E-DRAW-NO-INDIRECT-STANDIN", "no stand-in for the indirect light"))
            .ok()
    })
    .as_ref()
}

/// The buffer for the averaged brightness of an image of `pixels` pixels.
fn lumas(pass: &Pass, pixels: u64) -> Option<ID3D12Resource> {
    let mut held = pass.lumas.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((bytes, buffer)) = held.as_ref()
        && *bytes >= 4 * pixels
    {
        return Some(buffer.clone());
    }
    let buffer = host()?.uav_buffer(4 * pixels)?;
    *held = Some((4 * pixels, buffer.clone()));
    Some(buffer)
}

/// The passes of [`after`], for the card's time by pass (`card_split`).
#[derive(Clone, Copy)]
enum Step {
    Keep,
    Mean,
    Place,
    Gather,
    Smooth,
    Typical,
    Raise,
    Air,
    Reflect,
}

#[cfg(feature = "diagnostics")]
impl Step {
    fn site(self) -> crate::host::card_split::PassSite {
        use crate::host::card_split::PassSite as S;
        match self {
            Step::Keep => S::AmbientKeep,
            Step::Mean => S::AmbientMean,
            Step::Place => S::AmbientPlace,
            Step::Gather => S::AmbientGather,
            Step::Smooth => S::AmbientSmooth,
            Step::Typical => S::AmbientTypical,
            Step::Raise => S::AmbientRaise,
            Step::Air => S::AmbientAir,
            Step::Reflect => S::AmbientReflect,
        }
    }
}

/// Calls of `gather` since the start, by the role that made the points (the
/// diffuse stand-in's, the reflections'): the parity says which half of the
/// rows the call makes (`VICTORY_AMBIENT_GATHER_HALF`).
static GATHERS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

fn uav_barrier_of(list: &ID3D12GraphicsCommandList, resource: &ID3D12Resource) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: a borrowed pointer for the call; the barrier never releases it
                // (a clone here was a reference nothing gave back, one per call).
                pResource: unsafe { std::mem::transmute_copy(resource) },
            }),
        },
    };
    // SAFETY: an open list and a live resource held by the pass/list.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// `VICTORY_AMBIENT_FAST=1` (off by default, live with `VICTORY_AB`):
/// uses the Wave32 `[numthreads(8,8,1)]` + `groupshared` tiled `gather` kernel
/// (64x fewer UAV loads, 100% NVIDIA warp occupancy vs 50%), replaces internal
/// global UAV drains with targeted resource barriers, and elides the redundant
/// trailing global UAV barrier in `clear_march` immediately before `UAV -> SRV`.
fn fast_on() -> bool {
    crate::toggled_off!("VICTORY_AMBIENT_FAST")
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The UAV of the image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// A Texture2D SRV: the scene's depth for [`Role::Resolve`] and
    /// [`Role::Miss`], the heap's permanent null SRV for the other roles.
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    /// The size of the depth (the image's but for [`Role::Miss`]).
    pub(crate) depth_size: [u32; 2],
}

/// For the line every ten seconds: what the stand-in for reflections did.
struct Said {
    /// Dispatches of the miss program it followed, frames they were in,
    /// and those it left as they were: of water, and before a frame's
    /// light was kept (or no tables).
    ran: AtomicU64,
    frames: AtomicU64,
    water: AtomicU64,
    not_ready: AtomicU64,
    no_depth: AtomicU64,
    bounded: AtomicU64,
    last_frame: AtomicU64,
    /// Bit 0 opaque surfaces, 1 alpha, 2 water, 3 others.
    layers: AtomicU64,
}

static SAID_MISS: Said = Said {
    ran: AtomicU64::new(0),
    frames: AtomicU64::new(0),
    water: AtomicU64::new(0),
    not_ready: AtomicU64::new(0),
    no_depth: AtomicU64::new(0),
    bounded: AtomicU64::new(0),
    last_frame: AtomicU64::new(u64::MAX),
    layers: AtomicU64::new(0),
};

/// What came of a dispatch of the miss program, counted for the line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MissNote {
    Ran(u32),
    Water,
    NotReady,
    /// A variant with the rays' image but no depth of the picture in its
    /// tables: nothing to estimate from, the title's sky light stays.
    /// A bounded dispatch is counted as [`MissNote::Bound`] instead.
    NoDepth,
    /// A dispatch whose reflected light was held to a multiple of the room's
    /// mean ([`Role::MissBound`]), of the layer (the miss program's first
    /// root constant).
    Bound(u32),
}

/// Counts what came of a dispatch of the miss program; every ten seconds an
/// info line says it, so a run shows that the stand-in ran and where.
pub(crate) fn note_miss(note: MissNote) {
    use AtomicOrdering::Relaxed;
    if specular().is_none() {
        return;
    }
    let s = &SAID_MISS;
    match note {
        MissNote::Ran(layer) => {
            s.ran.fetch_add(1, Relaxed);
            s.layers.fetch_or(1 << layer.min(3), Relaxed);
            let frame = crate::frame::current();
            if s.last_frame.swap(frame, Relaxed) != frame {
                s.frames.fetch_add(1, Relaxed);
            }
        }
        MissNote::Water => {
            s.water.fetch_add(1, Relaxed);
        }
        MissNote::NotReady => {
            s.not_ready.fetch_add(1, Relaxed);
        }
        MissNote::NoDepth => {
            s.no_depth.fetch_add(1, Relaxed);
        }
        MissNote::Bound(_) => {
            s.bounded.fetch_add(1, Relaxed);
        }
    }
    // startup and periodic outcomes are status at info. missing resources
    // and pipeline failures have their own warnings at the failing call.
    static FIRST: AtomicU64 = AtomicU64::new(0);
    let bit = match note {
        MissNote::Ran(_) => 1,
        MissNote::Water => 2,
        MissNote::NotReady => 4,
        MissNote::NoDepth => 8,
        MissNote::Bound(_) => 16,
    };
    if FIRST.fetch_or(bit, Relaxed) & bit == 0 {
        let Specular { share, sky } = specular().unwrap_or(Specular { share: 0.0, sky: 0.0 });
        tracing::info!(
            ?note,
            share,
            sky,
            nodepth = nodepth(),
            alpha = alpha_layer(),
            cap = cap(),
            "reflections stand-in status (not an error), first time for this kind of dispatch of the miss program: Ran is an \
             estimate put in, Bound a hold to the room's mean, Water a layer left alone, NotReady no light kept yet or \
             another image, NoDepth a variant with no depth of the picture left as the title wrote it"
        );
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    let layers = s.layers.swap(0, Relaxed);
    let named: Vec<&str> = [(1, "opaque"), (2, "alpha"), (4, "water"), (8, "other")]
        .iter()
        .filter(|(bit, _)| layers & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let Specular { share, sky } = specular().unwrap_or(Specular { share: 0.0, sky: 0.0 });
    tracing::info!(
        "a stand-in for reflections (VICTORY_AMBIENT_SPECULAR={share},{sky}) in the last {:.0} s: \
         {} frames, {} dispatches of the miss program followed (surfaces: {}), each by an estimate along \
         the reflected direction put in right after it (before the screen-space resolve); {} of water or the alpha layer \
         and {} before a frame's light was kept or with another image left as the title had them; \
         {} variants without the picture's depth left as the title wrote them; \
         {} held to the room's mean light without reading depth",
        now.duration_since(since).as_secs_f32(),
        s.frames.swap(0, Relaxed),
        s.ran.swap(0, Relaxed),
        if named.is_empty() { "none".to_owned() } else { named.join(", ") },
        s.water.swap(0, Relaxed),
        s.not_ready.swap(0, Relaxed),
        s.no_depth.swap(0, Relaxed),
        s.bounded.swap(0, Relaxed),
    );
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    // (Before its program, not after: `clear_march`.)
    if role == Role::March {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    // The share of the estimate, and the constant (for reflections: the
    // share of the title's sky kept); the keep runs for either stand-in.
    let miss = matches!(role, Role::Miss | Role::MissBound);
    let (level, constant) = match (role, set(), specular()) {
        (Role::Miss | Role::MissBound, _, Some(s)) => (s.share, s.sky),
        (Role::Miss | Role::MissBound, _, None) => return false,
        (Role::Radiance, Set::Off, Some(_)) => (0.0, 0.0),
        (_, Set::Off, _) => return false,
        (_, Set::Estimate(level), _) => (level, 0.0f32),
        (_, Set::Constant(level), _) => (0.0, level),
    };
    let estimate = miss || constant == 0.0;
    if role != Role::Radiance && estimate && !KEPT.load(Ordering::Relaxed) {
        if miss {
            note_miss(MissNote::NotReady);
        }
        return false;
    }
    if role == Role::Air && air() == 0.0 {
        return false;
    }
    // (The bound's pipeline, and its multiple: the volume's own for the probes.)
    if (role == Role::MissBound && pass.bound.is_none()) || (role == Role::Probes && probes() == 0.0) {
        return false;
    }
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 5 {
            *said += 1;
            tracing::info!(?role, size = ?views.size, level, constant, "a stand-in for the indirect light");
        }
    }
    if role == Role::Probes {
        // the volume was found and followed; this is status like the
        // reflection outcomes, not a failure of the pass.
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            tracing::info!(multiple = probes(), size = ?views.size, slices = views.slices, "stand-in status (not an error): the in-scatter volume of the gather-and-shade program for alpha is held to the light around (VICTORY_AMBIENT_PROBES)");
        });
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    // Four more constants than the 16 only with V2 or ROOM (see `RS`).
    let count = constants();
    let mut words = [0u32; 21];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    // (The mean alone reads this; the clock is asked once at a keeping only, and
    // not at all when both switches are off.)
    let dt_ms = (role == Role::Radiance && (settle().is_some() || decay_ms().is_some())).then(frame_ms);
    words[8] = match (settle(), dt_ms) {
        (Some(constant), Some(ms)) => follow_for(ms, constant),
        _ => 0.04,
    }
    .to_bits();
    words[9] = most().to_bits();
    words[10] = match role {
        Role::MissBound => cap(),
        Role::Probes => probes(),
        _ => air(),
    }
    .to_bits();
    words[12] = trust().to_bits();
    words[13] = v2().map_or(back(), |v| v.back).to_bits();
    if let Some(v) = v2() {
        words[16] = (1.0 / (1.0 - v.bounce)).to_bits();
        words[17] = v.floor.to_bits();
    }
    words[18] = room().to_bits();
    words[19] = match (decay_ms(), dt_ms) {
        (Some(constant), Some(ms)) => follow_for(ms, constant),
        _ => 0.0,
    }
    .to_bits();
    words[20] = min_luma().to_bits();
    words[14] = cut().to_bits();
    // Averaged over the tiles around, unless that is off or there is no room.
    let averaged = (role == Role::Resolve && constant == 0.0 && spread() > 0.0)
        .then(|| lumas(pass, u64::from(views.size[0]) * u64::from(views.size[1])))
        .flatten();
    words[11] = if averaged.is_some() { spread().to_bits() } else { 0 };
    if let Some(buffer) = &averaged {
        list.keep(buffer);
    }
    words[15] = if once() { 1.0f32 } else { 0.0 }.to_bits();
    let l = &list.list;
    // SAFETY: an open list with the image UAV and depth SRV's heap set. The
    // title just used their textures in these states; roles without depth
    // bind a permanent null SRV. The list keeps the buffers.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, count, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.depth);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let averaged_at = averaged.as_ref().unwrap_or(&pass.cells).GetGPUVirtualAddress();
        l.SetComputeRootUnorderedAccessView(5, averaged_at);
        // With `VICTORY_GPU_TIMING_LISTS` (diagnostics builds): the card's
        // clock around each pass, on the direct queue only.
        #[cfg(feature = "diagnostics")]
        let direct = list.engine == crate::host::two_queues::Engine::Direct;
        let launch = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
        };
        let run = |step: Step, pso: &ID3D12PipelineState, x, y, z| {
            #[cfg(feature = "diagnostics")]
            let stamped = crate::host::card_split::begin(l, step.site(), direct);
            launch(pso, x, y, z);
            uav_barrier(l);
            #[cfg(feature = "diagnostics")]
            crate::host::card_split::end(l, stamped);
            #[cfg(not(feature = "diagnostics"))]
            let _ = step;
        };
        // The points: `place`, then `gather`, for all of them or, with
        // `VICTORY_AMBIENT_GATHER_HALF`, half of them (see `gather_half`).
        // `smooth_after`: the pass that follows reads and writes none of what
        // `gather` does, so it goes in the same stretch of the card's time
        // (`VICTORY_AMBIENT_OVERLAP`) and the barrier after it covers both.
        let fast = fast_on();
        let points = |which: usize, then: Option<(&ID3D12PipelineState, u32, u32)>| {
            if fast {
                #[cfg(feature = "diagnostics")]
                let stamped = crate::host::card_split::begin(l, Step::Place.site(), direct);
                launch(&pass.place, 8, 9, 1);
                uav_barrier_of(l, &pass.cells);
                #[cfg(feature = "diagnostics")]
                crate::host::card_split::end(l, stamped);
            } else {
                run(Step::Place, &pass.place, 8, 9, 1);
            }
            let half = pass.gather_half[0].as_ref().zip(pass.gather_half[1].as_ref()).filter(|_| crate::toggled_off!("VICTORY_AMBIENT_GATHER_HALF"));
            // The first call of a role makes every point: there is nothing to keep.
            let parity = half.map(|_| GATHERS[which].fetch_add(1, Ordering::Relaxed)).filter(|&n| n > 0).map(|n| (n & 1) as usize);
            let (pso, rows) = match (half, parity) {
                (Some((even, odd)), Some(odd_call)) => (if odd_call == 1 { odd } else { even }, if odd_call == 1 { 22 } else { 23 }),
                _ if fast && pass.gather_tiled.is_some() => (pass.gather_tiled.as_ref().unwrap(), 12),
                _ => (&pass.gather, 45),
            };
            match then {
                Some((next, x, y)) if crate::toggled!("VICTORY_AMBIENT_OVERLAP") => {
                    #[cfg(feature = "diagnostics")]
                    let stamped = crate::host::card_split::begin(l, Step::Gather.site(), direct);
                    launch(pso, 20, rows, 1);
                    launch(next, x, y, 1);
                    if fast {
                        uav_barrier_of(l, &pass.points);
                        if let Some(ref lumas) = averaged {
                            uav_barrier_of(l, lumas);
                        }
                    } else {
                        uav_barrier(l);
                    }
                    #[cfg(feature = "diagnostics")]
                    crate::host::card_split::end(l, stamped);
                    true
                }
                _ => {
                    if fast {
                        #[cfg(feature = "diagnostics")]
                        let stamped = crate::host::card_split::begin(l, Step::Gather.site(), direct);
                        launch(pso, 20, rows, 1);
                        uav_barrier_of(l, &pass.points);
                        #[cfg(feature = "diagnostics")]
                        crate::host::card_split::end(l, stamped);
                    } else {
                        run(Step::Gather, pso, 20, rows, 1);
                    }
                    false
                }
            }
        };
        match role {
            Role::Radiance => {
                run(Step::Keep, &pass.keep, 8, 9, 1);
                run(Step::Mean, &pass.mean, 1, 1, 1);
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air | Role::Probes => {
                run(Step::Air, &pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2));
            }
            Role::Resolve => {
                let (w, h) = (views.size[0].div_ceil(8), views.size[1].div_ceil(8));
                let mut smoothed = false;
                if constant == 0.0 {
                    smoothed = points(0, averaged.is_some().then_some((&pass.smooth, w, h)));
                }
                if averaged.is_some() && !smoothed {
                    run(Step::Smooth, &pass.smooth, w, h, 1);
                }
                if constant == 0.0 && trust() > 0.0 {
                    run(Step::Typical, &pass.typical, 1, 1, 1);
                }
                run(Step::Raise, &pass.raise, w, h, 1);
            }
            // (Returned above.)
            Role::March => {}
            Role::Miss => {
                // The points afresh, from this frame's depth: the diffuse
                // stand-in makes them later in the frame.
                points(1, None);
                run(Step::Reflect, &pass.reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            Role::MissBound => {
                if let Some(bound) = &pass.bound {
                    run(Step::Reflect, bound, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                }
            }
        }
    }
    true
}

/// Holds `image` (the gathered in-scatter a reconstruct is about to read: to
/// unordered access, clamped, back) to [`march`] times the slow mean's
/// luminance, hue kept. Sets the list's view heap and replaces its compute
/// root signature and pipeline, so the caller must make the draw state set
/// its own again; false if it recorded nothing. Runs on the thread that
/// records the list: no translation or pipeline creation here (the clamp's
/// pipeline is made with the pass), only a one-slot view heap, once per host
/// texture.
pub(crate) fn clear_march(list: &HostList, image: This) -> bool {
    use std::sync::atomic::Ordering;
    let (Some(pass), Some(host)) = (pass(), host()) else {
        return false;
    };
    let Some(clamp) = &pass.march else {
        return false;
    };
    // (The slow mean: none with the constant, none before a keeping.)
    if !matches!(set(), Set::Estimate(_)) || !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    let Some(copy) = crate::resource::host_copy(image) else {
        return false;
    };
    // SAFETY: a live resource (the copy holds it).
    let d = unsafe { copy.texture.GetDesc() };
    // (R16G16B16A16_FLOAT, or its typeless parent: the view names the format.)
    if !matches!(d.Format.0, 9 | 10)
        || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0
    {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(format = d.Format.0, flags = d.Flags.0, width = d.Width, id = "E-AMBIENT-MARCH-IMAGE", "marched in-scatter: an image that cannot be clamped");
        });
        return false;
    }
    let views = match copy.march_uav(&host.device) {
        Ok(views) => views,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, id = "E-AMBIENT-MARCH-NO-VIEW", "no view for the marched in-scatter"));
            return false;
        }
    };
    const WRITTEN: u32 = D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32;
    const READ: u32 =
        (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0) as u32;
    crate::list::ensure_state(list, image, WRITTEN);
    list.keep(&pass.cells);
    list.keep(&pass.points);
    // All the signature's constants are set, as `after` does (16, 20, or 21 with MIN).
    let count = constants();
    let mut words = [0u32; 21];
    words[10] = march().to_bits();
    let l = &list.list;
    // (The title's gathers before it wrote the image through other views.)
    uav_barrier(l);
    // SAFETY: an open list; the list's states hold this copy, and with it
    // the immutable one-slot heap, until the list is reset; the texture is
    // in the unordered-access state; buffers the list keeps.
    unsafe {
        let gpu = views.GetGPUDescriptorHandleForHeapStart();
        l.SetDescriptorHeaps(&[Some(views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, count, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(2, gpu);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(5, pass.cells.GetGPUVirtualAddress());
        l.SetPipelineState(clamp);
        l.Dispatch((d.Width as u32).div_ceil(8), d.Height.div_ceil(8), 1);
    }
    if !fast_on() {
        uav_barrier(l);
    }
    crate::list::ensure_state(list, image, READ);
    #[cfg(feature = "diagnostics")]
    {
        crate::capture::note_target(image);
        list.note_op(|| format!("ambient March target={image:p}"));
    }
    static TOLD: Mutex<u32> = Mutex::new(0);
    let mut said = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if *said < 4 {
        *said += 1;
        tracing::info!(width = d.Width, height = d.Height, most = march(), "the marched in-scatter is held to the light of the room");
    }
    true
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;
    use windows::core::Interface;

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn march_and_settle_settings() {
        assert_eq!(multiple(""), 0.0);
        assert_eq!(multiple("0"), 0.0);
        assert_eq!(multiple("-1"), 0.0);
        assert_eq!(multiple("nan"), 0.0);
        assert_eq!(multiple(" 1.5 "), 1.5);
        assert_eq!(parse_settle(""), None);
        assert_eq!(parse_settle("0"), None);
        assert_eq!(parse_settle("-5"), None);
        assert_eq!(parse_settle("250"), Some(250.0));
        // (the source's jump factor is read as `VICTORY_AMBIENT_CUT` here: ignored)
        assert_eq!(parse_settle("250,3"), Some(250.0));
        // One time constant is 1 - 1/e of the way; a frame of 30 at 250 ms.
        assert!((follow_for(250.0, 250.0) - (1.0 - (-1.0f32).exp())).abs() < 1e-6);
        assert!(follow_for(33.0, 250.0) > 0.12 && follow_for(33.0, 250.0) < 0.13);
        // The same share of the way a second whatever the rate.
        let by_frames = |ms: f32| (1.0 - follow_for(ms, 250.0)).powf(1000.0 / ms);
        assert!((by_frames(33.0) - by_frames(200.0)).abs() < 1e-4);
    }

    /// Made-up names: the real ones are the title's facts.
    fn test_names() -> Names {
        let n = |s: &str| s.as_bytes().to_vec();
        Names {
            resolve: n("Resolve_Pass"),
            radiance: n("Radiance_Pass"),
            air: n("Air_Pass"),
            march: n("March_Pass"),
            probes: n("Probes_Pass"),
            miss: n("Miss_"),
        }
    }

    #[test]
    fn the_marching_programs_are_found() {
        let n = test_names();
        assert_eq!(role_by(&n, b"..March_PassFull_2d384eab_Wrapped.."), Some(Role::March));
        assert_eq!(role_by(&n, b"March_PassNoAlpha_2d384eab"), Some(Role::March));
        // Not the unclassified ones, which read other images.
        assert_eq!(role_by(&n, b"March_High_66f3d2a0"), None);
        assert_eq!(role_by(&n, b"Temporal"), None);
    }

    #[test]
    fn the_clamps_compile_with_and_without_the_march() {
        // (Made only with their switch on, so compiled here by themselves.)
        crate::host::compile(&format!("#define MARCH\n{SOURCE}"), s!("clear_march"), s!("cs_5_1")).expect("the march clamp");
        crate::host::compile(&format!("#define AIR\n{SOURCE}"), s!("clear_air"), s!("cs_5_1")).expect("the air clamp");
        // The air's NaN test is the one `keep` uses, and the constant mode
        // has a cap of its own.
        assert!(SOURCE.contains("(asuint(c) & 0x7f800000u) == 0x7f800000u"));
        assert!(SOURCE.contains("cap = air * constant;"));
    }

    #[test]
    fn only_depth_consumers_require_the_scene_srv() {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DReflect;

        for (part, entry, reads_depth) in [
            ("KEEP", s!("keep"), false),
            ("KEEP", s!("mean"), false),
            ("AIR", s!("clear_air"), false),
            ("MARCH", s!("clear_march"), false),
            ("REFLECT", s!("bound_reflect"), false),
            ("PLACE", s!("place"), true),
            ("GATHER", s!("gather"), true),
            ("REFLECT", s!("reflect_light"), true),
            ("RAISE", s!("typical"), true),
            ("RAISE", s!("raise"), true),
        ] {
            let code = crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1")).unwrap();
            let mut raw = std::ptr::null_mut();
            // SAFETY: the compiled blob lives through reflection; the returned
            // interface owns one reference, consumed by `from_raw`.
            unsafe {
                D3DReflect(code.as_ptr().cast(), code.len(), &ID3D12ShaderReflection::IID, &raw mut raw).unwrap();
                let reflection = ID3D12ShaderReflection::from_raw(raw);
                let mut depth = D3D12_SHADER_INPUT_BIND_DESC::default();
                let found = reflection.GetResourceBindingDescByName(s!("depth"), &raw mut depth).is_ok();
                assert_eq!(found, reads_depth, "{part} {entry:?}");
            }
        }
    }

    /// The march clamp on the card, through the view heap a host texture
    /// keeps: a 4x4 RGBA16F image with a bright texel, a dim one, a NaN and
    /// an infinity, held to `march` times the luma of the room's slow mean.
    #[test]
    fn the_march_clamp_holds_bright_texels_and_zeroes_non_numbers() {
        let Some(host) = host() else {
            return;
        };
        let device = &host.device;
        // R16G16B16A16_FLOAT bit patterns.
        let one: u16 = 0x3c00;
        let (half, quarter, three, tenth) = (0x3800u16, 0x3400u16, 0x4200u16, 0x2e66u16);
        let (nan, inf) = (0x7e00u16, 0x7c00u16);
        let mut texels = [[0u16; 4]; 16];
        texels[0] = [three, three, three, half];
        texels[1] = [tenth, tenth, tenth, quarter];
        texels[2] = [nan, one, one, half];
        texels[3] = [one, inf, one, quarter];
        let mut rows = [0u8; 256 * 4];
        for (i, t) in texels.iter().enumerate() {
            let at = (i / 4) * 256 + (i % 4) * 8;
            for (k, w) in t.iter().enumerate() {
                rows[at + 2 * k..at + 2 * k + 2].copy_from_slice(&w.to_le_bytes());
            }
        }
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 4,
            Height: 4,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut image: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptors and output pointer.
        unsafe {
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut image)
                .unwrap()
        };
        let image = image.unwrap();
        let copy = crate::resource::HostTexture::for_test(image.clone(), D3D12_RESOURCE_STATE_COPY_DEST.0 as u32);
        let views = copy.march_uav(device).unwrap();
        // Made once, and kept: the same heap again.
        assert_eq!(copy.march_uav(device).unwrap().as_raw(), views.as_raw());
        let Some(cells) = host.uav_buffer(cell_bytes()) else {
            return;
        };
        let points = host.uav_buffer(POINT_BYTES).unwrap();
        let (up, at) = host.upload_buffer(4096).unwrap();
        let back = host.read_back_buffer(256 * 4).unwrap();
        // The slow mean (1, 1, 1): its luma is 1, so with a multiple of 1
        // the cap is a luma of 1.
        let mean = [1.0f32, 1.0, 1.0, 1.0];
        // SAFETY: the upload mapping holds 4096 bytes; one list recorded, run
        // and waited for before the read back is read; the views are of a
        // live texture of the clamp's format.
        let out: Vec<[f32; 4]> = unsafe {
            std::ptr::copy_nonoverlapping(rows.as_ptr(), at, rows.len());
            std::ptr::copy_nonoverlapping(mean.as_ptr().cast::<u8>(), at.add(1024), 16);
            let code = crate::host::compile(&format!("#define MARCH\n{SOURCE}"), s!("clear_march"), s!("cs_5_1")).unwrap();
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).unwrap();
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let transition = |r: &ID3D12Resource, from, to| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(r),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: from,
                        StateAfter: to,
                    }),
                },
                ..Default::default()
            };
            let footprint = |buffer: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: desc.Format,
                            Width: 4,
                            Height: 4,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let subresource = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(r),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&subresource(&image), 0, 0, 0, &footprint(&up), None);
            list.CopyBufferRegion(&cells, 16 * CELLS, &up, 1024, 16);
            list.ResourceBarrier(&[
                transition(&image, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&cells, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&points, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
            let mut words = [0u32; 11];
            words[10] = 1.0f32.to_bits();
            list.SetDescriptorHeaps(&[Some(views.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetComputeRoot32BitConstants(0, 11, words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(2, views.GetGPUDescriptorHandleForHeapStart());
            list.SetComputeRootUnorderedAccessView(3, cells.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, points.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(5, cells.GetGPUVirtualAddress());
            list.SetPipelineState(&pso);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(&image, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyTextureRegion(&footprint(&back), 0, 0, 0, &subresource(&image), None);
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            host.queue().ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            host.queue().Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data)).unwrap();
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), 256 * 4);
            let half_at = |at: usize| {
                let bits = u16::from_le_bytes([bytes[at], bytes[at + 1]]);
                let (sign, exponent, fraction) = (bits >> 15, i32::from((bits >> 10) & 31), f32::from(bits & 1023));
                let v = if exponent == 0 {
                    fraction * 2f32.powi(-24)
                } else {
                    (1.0 + fraction / 1024.0) * 2f32.powi(exponent - 15)
                };
                if sign == 1 { -v } else { v }
            };
            (0..16)
                .map(|i| {
                    let at = (i / 4) * 256 + (i % 4) * 8;
                    [half_at(at), half_at(at + 2), half_at(at + 4), half_at(at + 6)]
                })
                .collect()
        };
        let luma = |t: [f32; 4]| 0.2126 * t[0] + 0.7152 * t[1] + 0.0722 * t[2];
        // Bright: held to a luma of 1, hue (equal channels) and alpha kept.
        assert!((luma(out[0]) - 1.0).abs() < 0.01, "{:?}", out[0]);
        assert!((out[0][0] - out[0][1]).abs() < 0.01 && (out[0][3] - 0.5).abs() < 1e-3);
        // Dim: as it was.
        assert!((out[1][0] - 0.1).abs() < 0.001 && (out[1][3] - 0.25).abs() < 1e-3, "{:?}", out[1]);
        // A NaN and an infinity: zero colour, alpha kept.
        assert_eq!(out[2][..3], [0.0, 0.0, 0.0]);
        assert!((out[2][3] - 0.5).abs() < 1e-3);
        assert_eq!(out[3][..3], [0.0, 0.0, 0.0]);
        assert!((out[3][3] - 0.25).abs() < 1e-3);
    }

    #[test]
    fn v2_settings() {
        assert_eq!(parse_v2("", "", "", ""), None);
        assert_eq!(parse_v2("0", "", "", ""), None);
        assert_eq!(parse_v2("1", "", "", ""), Some(V2 { bounce: 0.45, floor: 0.3, back: 0.75 }));
        assert_eq!(parse_v2("1", "5", "x", "0.6"), Some(V2 { bounce: 0.9, floor: 0.3, back: 0.6 }));
    }

    /// All builds of the shader (plain, V2, ROOM_ON + DECAY_ON, + MIN_ON) compile, entry by entry.
    #[test]
    fn both_builds_compile() {
        for defs in [
            "",
            "#define V2\n",
            "#define ROOM_ON\n#define DECAY_ON\n",
            "#define ROOM_ON\n#define DECAY_ON\n#define MIN_ON\n",
        ] {
            for (part, entry) in [("KEEP", s!("keep")), ("KEEP", s!("mean")), ("GATHER", s!("gather")), ("RAISE", s!("raise"))] {
                let source = format!("{defs}#define {part}\n{SOURCE}");
                crate::host::compile(&source, entry, s!("cs_5_1")).unwrap_or_else(|e| panic!("{part} with {defs:?}: {e}"));
            }
        }
    }

    #[test]
    fn specular_settings() {
        assert_eq!(parse_specular(""), None);
        assert_eq!(parse_specular("0"), None);
        assert_eq!(parse_specular("off"), None);
        assert_eq!(parse_specular("1"), Some(Specular { share: 1.0, sky: 0.0 }));
        assert_eq!(parse_specular("0.6, 0.25"), Some(Specular { share: 0.6, sky: 0.25 }));
        assert_eq!(parse_specular("0.6,7"), Some(Specular { share: 0.6, sky: 1.0 }));
        assert_eq!(parse_specular("0.6,x"), Some(Specular { share: 0.6, sky: 0.0 }));
    }

    #[test]
    fn roles_by_name() {
        let n = test_names();
        assert_eq!(role_by(&n, b"..Resolve_Pass_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role_by(&n, b"..Radiance_Pass_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role_by(&n, b"Air_Pass_7e2f5eef"), Some(Role::Air));
        assert_eq!(role_by(&n, b"Temporal"), None);
        assert_eq!(role_by(&n, b"..Miss_de6b91a6_Wrapped.."), Some(Role::Miss));
        assert_eq!(role_by(&n, b"..Miss_Volumes_3c5d8c00_Wrapped.."), None);
        assert_eq!(role_by(&n, b"..Probe_Ray_80a88544_Wrapped.."), None);
    }

    /// The keep and raise as they act on the light, frame after frame, for
    /// surfaces that send out `a` of the light they get and the title's own
    /// light `title` on each (`VICTORY_AMBIENT_ONCE`'s model): the light it
    /// settles at on each surface.
    fn settle(level: f32, a: f32, title: &[f32], once: bool) -> Vec<f32> {
        let mut light = title.to_vec();
        let mut share = vec![1.0f32; title.len()];
        for _ in 0..500 {
            // Keep: what the surfaces sent out (the frame before), counted by
            // the share of the title's own light there with `once`.
            let sent: f32 = light
                .iter()
                .zip(&share)
                .map(|(l, s)| a * l * if once { *s } else { 1.0 })
                .sum::<f32>()
                / title.len() as f32;
            // Raise: never below the title's own light.
            for (i, t) in title.iter().enumerate() {
                light[i] = t.max(level * sent);
                share[i] = t / light[i].max(1e-6);
            }
        }
        light
    }

    /// Without it the stand-in's own light comes back to it: a lit wall and a
    /// dark one settle at `level a t / 2 / (1 - level a / 2)` on the dark one,
    /// a third more than one bounce at walls that send out 0.6, three
    /// quarters more at 0.9. With it, one bounce of the title's light.
    #[test]
    fn once_is_one_bounce_of_the_titles_light() {
        for a in [0.6f32, 0.9] {
            let one_bounce = 0.8 * a * 1.0 / 2.0;
            let fed = settle(0.8, a, &[1.0, 0.0], false)[1];
            let once = settle(0.8, a, &[1.0, 0.0], true)[1];
            assert!(
                (fed - one_bounce / (1.0 - 0.8 * a / 2.0)).abs() < 1e-4,
                "a={a}: fed back {fed}"
            );
            assert!((once - one_bounce).abs() < 1e-4, "a={a}: once {once}");
            assert!(fed > 1.3 * once);
        }
        // Where the title's light is above the estimate nothing changes.
        assert_eq!(settle(0.8, 0.6, &[1.0, 1.0], true), vec![1.0, 1.0]);
    }

    /// The passes compile with the system's compiler and the host takes them.
    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        make(&host.device, |bytes| host.uav_buffer(bytes)).expect("the passes");
    }

    /// `raised` on the card: (what the title left, the estimate, the most
    /// multiple of the estimate it may be; 0: any) in, the light out.
    fn raised_on_card(pairs: &[([f32; 3], [f32; 3], f32)]) -> Option<Vec<[f32; 3]>> {
        let rows: Vec<_> = pairs
            .iter()
            .map(|p| ([p.0[0], p.0[1], p.0[2], p.2], [p.1[0], p.1[1], p.1[2], 0.0]))
            .collect();
        let out = through_on_card("raised_at", &[(9, 4.0)], &rows)?;
        Some(out.iter().map(|c| [c[0], c[1], c[2]]).collect())
    }

    /// One of the test kernels on the card, one thread a row: the rows' first
    /// halves in `cells`, their second in `points`, the root constants named
    /// (word, value) set; `points` out.
    fn through_on_card(entry: &str, constants: &[(u32, f32)], rows: &[([f32; 4], [f32; 4])]) -> Option<Vec<[f32; 4]>> {
        let host = host()?;
        let device = &host.device;
        let pairs = rows;
        let bytes = 16 * pairs.len() as u64;
        let was: Vec<f32> = pairs.iter().flat_map(|p| p.0).collect();
        let found: Vec<f32> = pairs.iter().flat_map(|p| p.1).collect();
        let entry = std::ffi::CString::new(entry).unwrap();
        let code = crate::host::compile(
            &format!("#define RAISED\n{SOURCE}"),
            windows::core::PCSTR(entry.as_ptr().cast()),
            s!("cs_5_1"),
        )
        .unwrap();
        let (cells, points) = (host.uav_buffer(bytes)?, host.uav_buffer(bytes)?);
        let (up, at) = host.upload_buffer(2 * bytes)?;
        let back = host.read_back_buffer(bytes)?;
        // SAFETY: plain creations; the upload mapping holds 2 * bytes; one
        // list recorded, run and waited for before the read back is read.
        unsafe {
            std::ptr::copy_nonoverlapping(was.as_ptr().cast::<u8>(), at, bytes as usize);
            std::ptr::copy_nonoverlapping(found.as_ptr().cast::<u8>(), at.add(bytes as usize), bytes as usize);
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).unwrap();
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let pso: ID3D12PipelineState = device.CreateComputePipelineState(&desc).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let all = |r: &ID3D12Resource, from, to| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(r),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: from,
                        StateAfter: to,
                    }),
                },
                ..Default::default()
            };
            list.CopyBufferRegion(&cells, 0, &up, 0, bytes);
            list.CopyBufferRegion(&points, 0, &up, bytes, bytes);
            let to_uav = [
                all(&cells, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                all(&points, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ];
            list.ResourceBarrier(&to_uav);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            for (word, value) in constants {
                list.SetComputeRoot32BitConstants(0, 1, value.to_bits().to_le_bytes().as_ptr().cast(), *word);
            }
            list.SetComputeRootUnorderedAccessView(3, cells.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, points.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(5, cells.GetGPUVirtualAddress());
            list.Dispatch(pairs.len() as u32, 1, 1);
            list.ResourceBarrier(&[all(&points, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&back, 0, &points, 0, bytes);
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            host.queue().ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            host.queue().Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data)).unwrap();
            let out = std::slice::from_raw_parts(data.cast::<f32>(), 4 * pairs.len());
            Some(out.chunks(4).map(|c| [c[0], c[1], c[2], c[3]]).collect())
        }
    }

    /// The brightness the title left, averaged on the card (`SMOOTHED`): the
    /// image of luma values in, the averages out.
    fn smoothed_on_card(luma: &[f32], width: u32, height: u32, spread: f32) -> Option<Vec<f32>> {
        let host = host()?;
        let device = &host.device;
        let bytes = 16 * u64::from(width) * u64::from(height);
        let floats: Vec<f32> = luma.iter().flat_map(|l| [*l, 0.0, 0.0, 0.0]).collect();
        let code = crate::host::compile(&format!("#define RAISED\n{SOURCE}"), s!("smoothed_at"), s!("cs_5_1")).unwrap();
        let (cells, points) = (host.uav_buffer(bytes)?, host.uav_buffer(bytes)?);
        let (up, at) = host.upload_buffer(bytes)?;
        let back = host.read_back_buffer(bytes)?;
        // SAFETY: plain creations; the upload mapping holds `bytes`; one list
        // recorded, run and waited for before the read back is read.
        unsafe {
            std::ptr::copy_nonoverlapping(floats.as_ptr().cast::<u8>(), at, bytes as usize);
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).unwrap();
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let pso: ID3D12PipelineState = device.CreateComputePipelineState(&desc).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let all = |r: &ID3D12Resource, from, to| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(r),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: from,
                        StateAfter: to,
                    }),
                },
                ..Default::default()
            };
            list.CopyBufferRegion(&cells, 0, &up, 0, bytes);
            list.ResourceBarrier(&[
                all(&cells, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                all(&points, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            list.SetComputeRoot32BitConstants(0, 1, width.to_le_bytes().as_ptr().cast(), 6);
            list.SetComputeRoot32BitConstants(0, 1, height.to_le_bytes().as_ptr().cast(), 7);
            list.SetComputeRoot32BitConstants(0, 1, spread.to_bits().to_le_bytes().as_ptr().cast(), 11);
            list.SetComputeRootUnorderedAccessView(3, cells.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, points.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(5, cells.GetGPUVirtualAddress());
            list.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
            list.ResourceBarrier(&[all(&points, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&back, 0, &points, 0, bytes);
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            host.queue().ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            host.queue().Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data)).unwrap();
            let out = std::slice::from_raw_parts(data.cast::<f32>(), 4 * luma.len());
            Some(out.chunks(4).map(|c| c[0]).collect())
        }
    }

    /// The *production* RAISE::smooth_luma over its actual packed R32_UINT
    /// texture (not the RAISED::smoothed_at test-only float-input kernel).
    /// The optional entry calls production left_at with spread=0, to verify
    /// that the filtered and unfiltered readers agree pixel for pixel.
    fn packed_light_luma_on_card(packed: &[u32], width: u32, height: u32, spread: f32, direct: bool) -> Option<Vec<f32>> {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_UINT, DXGI_SAMPLE_DESC};

        assert!(width > 0 && height > 0);
        assert_eq!(packed.len(), width as usize * height as usize);
        let host = host()?;
        let device = &host.device;
        let row_pitch = (width as usize * 4).div_ceil(256) * 256;
        let upload_bytes = row_pitch * height as usize;
        let result_bytes = (packed.len() * 4) as u64;
        let (up, at) = host.upload_buffer(upload_bytes as u64)?;
        let lumas = host.uav_buffer(result_bytes)?;
        let back = host.read_back_buffer(result_bytes)?;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32_UINT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let mut light = None;
        // SAFETY: the resource has a valid 2D R32_UINT UAV description.
        unsafe {
            device.CreateCommittedResource(
                &properties,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut light,
            ).unwrap();
        }
        let light: ID3D12Resource = light?;
        let heap: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            }).unwrap()
        };
        // SAFETY: the 2D resource is R32_UINT and permits unordered access.
        unsafe {
            device.CreateUnorderedAccessView(
                &light,
                None::<&ID3D12Resource>,
                None::<*const D3D12_UNORDERED_ACCESS_VIEW_DESC>,
                heap.GetCPUDescriptorHandleForHeapStart(),
            );
        }
        let code = crate::host::compile(
            &format!("#define RAISE\n{}{SOURCE}", if direct { "#define TEST_LEFT_AT\n" } else { "" }),
            if direct { s!("left_at_for_test") } else { s!("smooth_luma") },
            s!("cs_5_1"),
        ).unwrap();
        // SAFETY: a valid shader, one list with a live texture, upload and
        // output buffer; the fence completes before the readback is inspected.
        unsafe {
            for (y, row) in packed.chunks(width as usize).enumerate() {
                for (x, &pixel) in row.iter().enumerate() {
                    std::ptr::write_unaligned(at.add(y * row_pitch + x * 4).cast::<u32>(), pixel.to_le());
                }
            }
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).unwrap();
            let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            }).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let image_at = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&light),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let upload_at = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&up),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R32_UINT,
                            Width: width,
                            Height: height,
                            Depth: 1,
                            RowPitch: row_pitch as u32,
                        },
                    },
                },
            };
            let transition = |resource: &ID3D12Resource, before, after| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(resource),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: before,
                        StateAfter: after,
                    }),
                },
                ..Default::default()
            };
            list.CopyTextureRegion(&image_at, 0, 0, 0, &upload_at, None);
            list.ResourceBarrier(&[
                transition(&light, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&lumas, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
            let mut constants = [0u32; 16];
            constants[6] = width;
            constants[7] = height;
            constants[11] = spread.to_bits();
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetComputeRoot32BitConstants(0, 16, constants.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(2, heap.GetGPUDescriptorHandleForHeapStart());
            list.SetComputeRootUnorderedAccessView(3, lumas.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, lumas.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(5, lumas.GetGPUVirtualAddress());
            list.SetPipelineState(&pso);
            list.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
            list.ResourceBarrier(&[transition(
                &lumas,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.CopyBufferRegion(&back, 0, &lumas, 0, result_bytes);
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            host.queue().ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            host.queue().Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data)).unwrap();
            Some(std::slice::from_raw_parts(data.cast::<f32>(), packed.len()).to_vec())
        }
    }

    #[test]
    fn violet_is_rejected_before_smoothing_real_packed_light() {
        // Same 9-bit mantissas and shared exponent as the RAISE pack/unpack.
        let pack = |r: u32, g: u32, b: u32, e: u32| r | (g << 9) | (b << 18) | (e << 27);
        let neutral = pack(256, 256, 256, 14); // (0.25, 0.25, 0.25)
        let sky = pack(154, 205, 307, 16);     // (~0.602, 0.801, 1.199)
        let violet = pack(128, 13, 256, 17);   // (1.0, 0.102, 2.0)
        let magenta = pack(256, 26, 256, 16);  // (1.0, 0.102, 1.0)
        let blue = pack(13, 26, 256, 16);      // (0.051, 0.102, 1.0)
        let (w, h) = (32u32, 32u32);
        let mut image = vec![neutral; (w * h) as usize];
        let at = |x: u32, y: u32| (y * w + x) as usize;
        image[at(16, 16)] = violet;
        image[at(22, 16)] = blue;
        image[at(16, 22)] = magenta;
        image[at(10, 16)] = sky;
        // spread=12 samples a 5x5 box at offsets [-12,-6,0,6,12].
        // Three invalid-colour samples contribute zero BEFORE averaging;
        // the valid sky and 21 neutral samples retain their luminance.
        let Some(smoothed) = packed_light_luma_on_card(&image, w, h, 12.0, false) else {
            return; // No GPU for this test.
        };
        let sky_luma = 0.2126 * (154.0 / 256.0) + 0.7152 * (205.0 / 256.0) + 0.0722 * (307.0 / 256.0);
        let expected = (21.0 * 0.25 + sky_luma) / 25.0;
        assert!((smoothed[at(16, 16)] - expected).abs() < 1e-4, "smoothed box included invalid light: {} instead of {expected}", smoothed[at(16, 16)]);

        // Invoke the production left_at with spread=0, not a Rust imitation
        // of its filter. The production smooth_luma at spread=0 must agree.
        let direct = packed_light_luma_on_card(&image, w, h, 0.0, true).unwrap();
        let zero_spread = packed_light_luma_on_card(&image, w, h, 0.0, false).unwrap();
        for (left, smoothed) in direct.iter().zip(&zero_spread) {
            assert!((left - smoothed).abs() < 1e-5, "spread=0 must equal the existing left_at filter: {left} vs {smoothed}");
        }
        for (x, y) in [(16, 16), (22, 16), (16, 22)] {
            assert_eq!(direct[at(x, y)], 0.0, "invalid packed colour at ({x},{y})");
        }
        assert!((direct[at(10, 16)] - sky_luma).abs() < 1e-4, "valid sky is not rejected");
        assert!((direct[at(0, 0)] - 0.25).abs() < 1e-5, "valid neutral is not rejected");
        // An unchanged, uniformly lit sky or room must be unchanged by the
        // filter and by the 5x5 smoothing pass (interior-lighting protection).
        for (pixel, want) in [(neutral, 0.25), (sky, sky_luma)] {
            let flat = vec![pixel; image.len()];
            let out = packed_light_luma_on_card(&flat, w, h, 12.0, false).unwrap();
            assert!(out.iter().all(|v| (v - want).abs() < 1e-4), "a valid uniform light changed: expected {want}");
        }
    }

    /// A tile of stale memory (four times as bright as the rest, as the
    /// title leaves them) is not a square of another brightness after the
    /// averaging: the staircase it drew on walls becomes a ramp that peaks
    /// well under the tile's value, while light that is the same all around
    /// (the sky's, outdoors) keeps its value.
    #[test]
    fn a_stale_tile_fades_and_the_same_light_all_around_stays() {
        let (w, h) = (64u32, 40u32);
        let mut image = vec![1.0f32; (w * h) as usize];
        for y in 16..24 {
            for x in 24..32 {
                image[(y * w + x) as usize] = 4.0;
            }
        }
        let Some(out) = smoothed_on_card(&image, w, h, 12.0) else {
            return;
        };
        let at = |x: u32, y: u32| out[(y * w + x) as usize];
        assert!(at(27, 19) < 2.0, "the tile's middle: {}", at(27, 19));
        assert!((at(4, 4) - 1.0).abs() < 1e-5, "away from it: {}", at(4, 4));
        assert!(at(27, 19) > 1.0, "it is not gone: {}", at(27, 19));
        let sky = vec![4.0f32; (w * h) as usize];
        let out = smoothed_on_card(&sky, w, h, 12.0).unwrap();
        assert!(out.iter().all(|v| (v - 4.0).abs() < 1e-5), "the same light all around");
        // Off: the taps all read the texel itself.
        let out = smoothed_on_card(&image, w, h, 0.0).unwrap();
        assert_eq!(out, image);
    }

    /// Memory the title's program left in a room, of a saturated colour,
    /// does not colour the light: it is the estimate's colour (once a purple
    /// on the papers of a cell's wall). Brighter light it left (the sky's,
    /// outdoors) keeps how bright it is, up to four times the estimate.
    #[test]
    fn what_the_title_left_is_light_of_the_estimates_colour() {
        let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let warm = [0.30, 0.24, 0.15];
        let pairs = [
            ([1.0, 0.1, 2.0], warm, 0.0),    // a purple, little luma
            ([0.6, 0.8, 1.2], warm, 0.0),    // the sky's light
            ([0.0, 0.0, 0.0], warm, 0.0),    // nothing indoors
            ([90.0, 90.0, 90.0], warm, 0.0), // far brighter
        ];
        let Some(out) = raised_on_card(&pairs) else {
            return;
        };
        for ((was, found, _), got) in pairs.iter().zip(&out) {
            let k = (luma(*was) / luma(*found)).clamp(1.0, 4.0);
            for c in 0..3 {
                assert!((got[c] - found[c] * k).abs() < 1e-4, "{was:?} over {found:?}: {got:?}");
            }
        }
    }

    /// Someone against a bright doorway: the light varies so much with
    /// direction that the side that faces away from it would get none, and it
    /// still gets the share `back` of the room's light (a fifth of it left a
    /// silhouette), while a surface that faces the light gets more than the
    /// mean and no more than two and a half times it.
    #[test]
    fn the_side_away_from_a_bright_doorway_still_gets_a_share_of_the_rooms_light() {
        let all = [0.20, 0.20, 0.20, 0.0];
        let rows = [
            (all, [-0.50, -0.50, -0.50, 0.0]), // away from the doorway, strongly
            (all, [0.00, 0.00, 0.00, 0.0]),    // no variation: the mean
            (all, [0.50, 0.50, 0.50, 0.0]),    // towards it, strongly
        ];
        let Some(out) = through_on_card("faced_at", &[(13, 0.5)], &rows) else {
            return;
        };
        let got: Vec<f32> = out.iter().map(|c| c[0]).collect();
        let want = [0.10, 0.20, 0.50];
        for (got, want) in got.iter().zip(want) {
            assert!((got - want).abs() < 1e-5, "{got} not {want}");
        }
    }

    /// A cut of the camera to another place replaces the room's slow mean at
    /// once (it took some seconds to build up again); the frame to frame
    /// change of one place does not, and with the cut set to 0 nothing does.
    #[test]
    fn a_cut_replaces_the_rooms_slow_mean_at_once() {
        let rows = [
            ([0.10, 0.40, 0.0, 0.0], [0.0; 4]),  // four times brighter: a cut
            ([0.40, 0.10, 0.0, 0.0], [0.0; 4]),  // four times dimmer: a cut
            ([0.10, 0.11, 0.0, 0.0], [0.0; 4]),  // a tenth more: the same place
        ];
        let Some(out) = through_on_card("followed_at", &[(8, 0.04), (14, 1.6)], &rows) else {
            return;
        };
        let got: Vec<f32> = out.iter().map(|c| c[0]).collect();
        assert_eq!(got, [1.0, 1.0, 0.04]);
        let Some(off) = through_on_card("followed_at", &[(8, 0.04), (14, 0.0)], &rows) else {
            return;
        };
        assert!(off.iter().all(|c| (c[0] - 0.04).abs() < 1e-6), "{off:?}");
    }

    /// A cloud of stale memory on a room's floor is no brighter than the
    /// frame's typical multiple of the estimate times the trust (1.5 times 1
    /// indoors), while the sky's light outdoors, where the typical multiple
    /// is that high, passes (the white blotches of a canteen's floor were
    /// four times the light around).
    #[test]
    fn a_cloud_of_stale_light_is_no_brighter_than_the_frames_typical_multiple() {
        let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let grey = [0.10, 0.10, 0.10];
        let pairs = [
            ([0.40, 0.40, 0.40], grey, 1.5), // a cloud four times it, in a room
            ([0.12, 0.12, 0.12], grey, 1.5), // a little over it: kept
            ([0.00, 0.00, 0.00], grey, 1.5), // nothing: the estimate
            ([0.40, 0.40, 0.40], grey, 4.5), // outdoors, where the sky is 3 times: kept
            ([0.40, 0.40, 0.40], grey, 0.0), // no cap: as before
        ];
        let Some(out) = raised_on_card(&pairs) else {
            return;
        };
        let k = [1.5, 1.2, 1.0, 4.0, 4.0];
        for (((was, found, cap), got), k) in pairs.iter().zip(&out).zip(k) {
            let got = luma(*got) / luma(*found);
            assert!((got - k).abs() < 1e-3, "{was:?} over {found:?} capped at {cap}: {got} times it, not {k}");
        }
    }
}
