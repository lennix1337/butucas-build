//! The proof of a walking program's translation against its replacement, without the title: both dispatched on the
//! card over one made-up scene, the same view heap, constants and root views, and every buffer they can write
//! compared dword for dword, with the card's time of each.
//!
//! The replacement is taken as the game takes it (its files, [`super::rt_interface`], [`super::unfit`]); the
//! translation is the translator's own of the console container. What the program reads and writes is found from
//! the console code ([`inputs`]: the descriptors of its tables and of the heap, raw, typed, constants or
//! textures, loaded or stored), so a program needs no code here; what its resources hold is random, shaped by a
//! per-program file ([`shape`]) where a random one would send no ray anywhere, and the search ([`search`]) writes
//! that file. A run that could not tell a right program from a wrong one is a failure, not a pass: the
//! translation is also run over an empty scene and has to answer differently. A program whose translation keeps
//! its walks is not proven; its replacement alone is run, so that its inputs are known to reach something.
//!
//! Run by hand, with the switches of the game being proved (`VICTORY_RT_HOST=1` and the player's, and
//! `VICTORY_RT_AUTO=1` for the programs the recogniser reads):
//!
//! ```text
//! VICTORY_RT_PROOF_CONTAINERS=<folder of console containers, `...<hash>.cdxil`>
//! VICTORY_RT_PROOF_PACK=<folder that holds `rt\<hash>.compute.dxil` and its files>
//! VICTORY_RT_PROOF_SHAPES=<folder of `<hash>.shape`, optional>
//! VICTORY_RT_PROOF_HASH=<hash,...; optional, else every program with a container and a replacement>
//! VICTORY_RT_PROOF_SEARCH=<runs a program; optional: looks for a better shape and writes it to the shapes folder>
//! VICTORY_RT_PROOF_SEARCH_SECONDS=<the most one program's search takes, 120>
//! VICTORY_RT_PROOF_SEEDS=<n, 4> VICTORY_RT_PROOF_ROUNDS=<timing rounds, 9> VICTORY_RT_PROOF_DUMP=<folder>
//! VICTORY_RT_PROOF_TIME_GROUPS=<groups of a timed dispatch at least, 1024>
//! VICTORY_RT_PROOF_SCENE=<seed of the made-up scene, 1>
//! VICTORY_RT_PROOF_EDGE=<n; optional: one float in n of the inputs is NaN, an infinity, -0, a denormal or the
//! largest number>
//! VICTORY_RT_PROOF_EDGE_SET=<places in `EDGES`, comma separated; optional: only those edge values>
//! VICTORY_RT_PROOF_TRANSLATION=<folder; optional: a `<hash>.dxil` there runs in the translation's place, an
//! edited copy of it with the same bindings, to place a difference>
//! VICTORY_RT_PROOF_AGAIN=<runs of each arm besides the first that find the dwords no two runs agree on, 3>
//! VICTORY_RT_PROOF_EMPTY=1 <optional, to place a difference: both run over the empty scene>
//! VICTORY_RT_PROOF_SOLID=1 <optional, to place a difference: every triangle of the scene opaque, no instance flag>
//! cargo test -p victory-gpu --lib -- --ignored --exact --nocapture pipeline::replace::proof::replacements_and_translations_agree
//! ```
//!
//! What it cannot see is printed by the run ([`BLIND`]).

mod card;
mod hostdata;
mod inputs;
mod search;
mod shaky;
mod shape;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use card::{Buffer, Card, RootView, Scene, ViewAs};
use inputs::{Inputs, Place, Use};
use shape::{Shape, Value};
use victory_shader::emit::{
    self, HostShader, SLOT_FAULTS, SLOT_MEMORY, SLOT_RT_MARKS, SLOT_STRIDES, SLOT_STRIDES_BYTES, SLOT_TABLE_STRIDES,
    USER_DISPATCH_THREADS_X, USER_MARK_ELEMENT, USER_MARK_ORIGIN, USER_MARK_SLOT, USER_MEMORY_BASE, USER_VIEW_ADDRESS,
    USER_VIEW_BIAS, VIEW_INTEGER, VIEW_NOT_CONSTANT, sites,
};
use victory_shader::native::RootType;
use victory_shader::Container;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{Files, bindings, rt_interface, unfit};

const BLIND: &str = "\
what a pass here does not show:
 - agreement with the console: both sides are compared with each other. A fact both took from one reading of the
   console code (a flag, a mask, a ray register, a cap) passes. The walking translation is not run: that needs a
   structure in the console's format in title memory
 - the layer's own structures: the scene is built here with D3D12 as given, not by the layer from the title's
   builds (its formats, transforms, instance pass, compactions, stale or empty views)
 - title memory: programs that use it are refused by name
 - a structure picked from the heap is one of four the harness made, and the positions and instance arrays are
   those of its own scene, not copies the layer made of a title's
 - inputs the shapes do not reach: rays, loop counts and branches no made-up buffer produces (denormals, NaN,
   infinities among them); textures hold noise and one mip level, and a sampler's address mode sees little of them
 - descriptors: a heap number the harness could not trace names a null view, so what would be read through it
   reads zero on both sides
 - store marks, the diagnostics counters, the descriptor paths of the running layer, other wave placements
 - time: these scenes are not the game's, so only the ratio of the two programs means anything, and it holds no
   card clock";

/// Words of every buffer.
const WORDS: usize = 16 * 1024;

/// NaN of both signs, both infinities, -0, a denormal of each sign, the largest and the smallest normal.
const EDGES: [u32; 9] =
    [0x7fc0_0000, 0xffc0_0001, 0x7f80_0000, 0xff80_0000, 0x8000_0000, 1, 0x807f_ffff, 0x7f7f_ffff, 0x0080_0000];

/// A small xorshift: the same inputs for both programs and for every run of one seed. The second word picks which
/// floats are edge values, apart from the first so that asking for them leaves every other word as it was.
struct Random(u64, u64);

impl Random {
    fn new(seed: u64) -> Self {
        let state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        Random(state, state.rotate_left(29) | 1)
    }

    /// The word of a float: the float's bits, or with `VICTORY_RT_PROOF_EDGE` one time in that many a value a
    /// compare or a conversion can treat on its own.
    fn float(&mut self, value: f32) -> u32 {
        static EDGE: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| {
            std::env::var("VICTORY_RT_PROOF_EDGE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
        });
        if *EDGE == 0 {
            return value.to_bits();
        }
        self.1 ^= self.1 << 13;
        self.1 ^= self.1 >> 7;
        self.1 ^= self.1 << 17;
        let pick = self.1 >> 11;
        if !pick.is_multiple_of(*EDGE) {
            return value.to_bits();
        }
        static SET: std::sync::LazyLock<Vec<u32>> = std::sync::LazyLock::new(|| {
            let only: Vec<usize> = std::env::var("VICTORY_RT_PROOF_EDGE_SET")
                .map(|v| v.split(',').filter_map(|n| n.trim().parse().ok()).collect())
                .unwrap_or_default();
            EDGES.iter().enumerate().filter(|(k, _)| only.is_empty() || only.contains(k)).map(|(_, &w)| w).collect()
        });
        SET[(pick / *EDGE) as usize % SET.len()]
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 >> 11
    }

    fn between(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * ((self.next() % (1 << 24)) as f32 / (1 << 24) as f32)
    }

    /// A dword no shape asked for: small counts, round floats and ordinary floats.
    fn word(&mut self) -> u32 {
        match self.next() % 6 {
            0 => (self.next() % 5) as u32,
            1 => [8u32, 16, 32, 64][self.next() as usize % 4],
            2 => {
                let v = [0.5f32, 1.0, -1.0, 2.0][self.next() as usize % 4];
                self.float(v)
            }
            3 => {
                let v = self.between(0.0, 1.0);
                self.float(v)
            }
            _ => {
                let v = self.between(-8.0, 8.0);
                self.float(v)
            }
        }
    }
}

/// The first view-heap slot of the table of root parameter `p`.
fn table_slot(p: u8) -> u32 {
    1024 + u32::from(p) * 4096
}

/// The heap slot of the buffer the store marks of a translation go to.
const MARKS_SLOT: u32 = 900_000;

/// A texel's word nothing asked for: small floats for a float view, small counts and a few large for an integer one.
fn texel(random: &mut Random, integer: bool) -> u32 {
    if integer {
        match random.next() % 4 {
            0 => 0,
            1 => (random.next() % 8) as u32,
            2 => (random.next() % 256) as u32,
            _ => random.next() as u32,
        }
    } else {
        let v = match random.next() % 8 {
            0 => 0.0f32,
            1 => 1.0f32,
            2 => random.between(-1.0, 1.0),
            3 => random.between(1.0, 32.0),
            _ => random.between(0.0, 1.0),
        };
        random.float(v)
    }
}

/// The words of one resource: random (zero where the program writes it), then the shape's fill, then the numbers
/// that pick heap descriptors, then the shape's places.
fn words(inputs: &Inputs, shape: &Shape, place: Place, view: ViewAs, stored: bool, seed: u64) -> Vec<u32> {
    let mut random = Random::new(seed);
    let own = shape.views.get(&place);
    let texture = matches!(view, ViewAs::Texture { .. });
    let count = if texture { view.size().iter().product::<u32>() as usize * 4 } else { WORDS };
    let mut words: Vec<u32> = match own.and_then(|v| v.fill.as_ref()) {
        Some(value) => (0..count as u32).map(|k| value.pick(&mut random, k)).collect(),
        None if stored => vec![0; count],
        None if texture => {
            let integer = matches!(view, ViewAs::Texture { format: DXGI_FORMAT_R32G32B32A32_UINT, .. });
            (0..count).map(|_| texel(&mut random, integer)).collect()
        }
        None => (0..count).map(|_| random.word()).collect(),
    };
    for index in inputs.indices.iter().filter(|i| i.field.place == place) {
        let value = Value::U { low: 0, high: 0, more: Some((index.shift, index.low, index.high)) };
        shape::put(&mut words, (index.field.offset, index.field.count, index.field.step), &value, &mut random);
    }
    for (&at, value) in own.map(|v| &v.at).into_iter().flatten() {
        shape::put(&mut words, at, value, &mut random);
    }
    words
}

/// What a resource's words are made from, besides the shape.
#[derive(Clone, Copy)]
struct Recipe {
    place: Place,
    view: ViewAs,
    stored: bool,
    /// Which of the resources of its place and table it is, for its own random words.
    own: u64,
}

impl Recipe {
    fn words(&self, inputs: &Inputs, shape: &Shape, seed: u64) -> Vec<u32> {
        words(inputs, shape, self.place, self.view, self.stored, seed ^ self.own << 8)
    }
}

/// The resources of a program under `shape`: its tables' and every heap descriptor it may pick, each named by its
/// place.
fn resources(inputs: &Inputs, shape: &Shape, seed: u64) -> Result<(Vec<Recipe>, Vec<Buffer>), String> {
    let mut names = Vec::new();
    let mut out = Vec::new();
    for (&(p, byte), d) in &inputs.tables {
        let place = Place::Table(p, byte);
        let format = shape.views.get(&place).and_then(|v| v.format);
        let view = match d.used {
            Use::Constants if !d.unordered => ViewAs::Constants,
            Use::Raw | Use::Constants => ViewAs::Raw { uav: d.unordered },
            // (the title's lists are integers; what a program writes through a typed view here is a float, of as
            // many channels as the list's stride says)
            Use::Typed => ViewAs::Typed {
                uav: d.unordered,
                format: format.unwrap_or(match (d.stored, d.stride) {
                    (false, _) => DXGI_FORMAT_R32_UINT,
                    (true, 16) => DXGI_FORMAT_R32G32B32A32_FLOAT,
                    (true, 8) => DXGI_FORMAT_R32G32_FLOAT,
                    (true, _) => DXGI_FORMAT_R32_FLOAT,
                }),
            },
            Use::Texture(dim) => ViewAs::Texture {
                dim,
                uav: d.unordered,
                format: format.unwrap_or(if d.integer > 0 {
                    DXGI_FORMAT_R32G32B32A32_UINT
                } else {
                    DXGI_FORMAT_R32G32B32A32_FLOAT
                }),
            },
        };
        let slot = table_slot(p) + byte / 32;
        if slot >= inputs::Kind::Raw.first_slot() {
            return Err(format!("table {p} byte {byte:#x} lies past the harness's table slots"));
        }
        let recipe = Recipe { place, view, stored: d.stored, own: u64::from(p) << 32 | u64::from(byte) };
        names.push(recipe);
        out.push(Buffer { slot, view, words: recipe.words(inputs, shape, seed) });
    }
    // (the structures the heap shows are no buffers: `Card::show_structures`)
    for &kind in inputs.heap.iter().filter(|&&k| k != inputs::Kind::Structure) {
        let place = Place::Pool(kind);
        for i in 0..inputs::POOL {
            let view = match kind {
                inputs::Kind::Raw => ViewAs::Raw { uav: false },
                inputs::Kind::Typed => ViewAs::Typed {
                    uav: false,
                    format: shape.views.get(&place).and_then(|v| v.format).unwrap_or(DXGI_FORMAT_R32_UINT),
                },
                inputs::Kind::Texture(dim) => {
                    ViewAs::Texture { dim, uav: false, format: DXGI_FORMAT_R32G32B32A32_FLOAT }
                }
                inputs::Kind::Structure => unreachable!("filtered out above"),
            };
            let own = (0x100 + u64::from(kind.first_slot())) << 32 | u64::from(i);
            let recipe = Recipe { place, view, stored: false, own };
            names.push(recipe);
            out.push(Buffer { slot: kind.first_slot() + i, view, words: recipe.words(inputs, shape, seed) });
        }
    }
    Ok((names, out))
}

/// The dword of the host's strides for each buffer's slot, as `SLOT_STRIDES` holds them.
fn strides(
    card: &Card,
    inputs: &Inputs,
    names: &[Place],
    buffers: &[Buffer],
    shape: &Shape,
) -> Result<ID3D12Resource, String> {
    let mut words = vec![VIEW_NOT_CONSTANT; card::VIEWS as usize];
    for (place, b) in names.iter().zip(buffers) {
        let listed = match *place {
            Place::Table(p, byte) => inputs.tables.get(&(p, byte)).map(|d| d.stride).filter(|&s| s != 0),
            Place::Pool(_) => None,
        };
        let stride = shape.views.get(place).and_then(|v| v.stride).or(listed);
        words[b.slot as usize] = match b.view {
            ViewAs::Constants => 0,
            ViewAs::Raw { .. } => stride.unwrap_or(16),
            ViewAs::Typed { format, .. } => match format {
                DXGI_FORMAT_R32_UINT => stride.unwrap_or(4) | VIEW_INTEGER,
                DXGI_FORMAT_R32_FLOAT => stride.unwrap_or(4),
                DXGI_FORMAT_R32G32_UINT => stride.unwrap_or(8) | VIEW_INTEGER,
                DXGI_FORMAT_R32G32_FLOAT => stride.unwrap_or(8),
                DXGI_FORMAT_R32G32B32A32_UINT => stride.unwrap_or(16) | VIEW_INTEGER,
                _ => stride.unwrap_or(16),
            },
            ViewAs::Texture { .. } => continue,
        };
    }
    words[MARKS_SLOT as usize] = 16;
    // (the second table, of views' title addresses, reads zero)
    card.upload(&words, u64::from(SLOT_STRIDES_BYTES))
}

/// The root constants of `shader` over the made-up tables.
fn user_data(shader: &HostShader, inputs: &Inputs, shape: &Shape, seed: u64) -> Result<Vec<u32>, String> {
    let mut words = vec![0u32; shader.user_data_dwords().max(1) as usize];
    for u in &shader.user_data {
        let fake = 0x1_0000_0000u64 + (u64::from(u.slot) << 20) + (u64::from(u.dword) << 8);
        words[u.index as usize] = match u.root {
            // (a sampler's place in its heap is the table's address over 16, and the heap holds 2048)
            RootType::Table if inputs.sampler_tables.contains(&u.slot) => u32::from(u.slot) * 64 * 16,
            RootType::Table => table_slot(u.slot) * 32,
            RootType::Constants => {
                let mut random = Random::new(seed ^ u64::from(u.slot) << 40 ^ u64::from(u.dword) << 48);
                match shape.constants.get(&(u.slot, u.dword)) {
                    Some(value) => value.pick(&mut random, 0),
                    None => (random.next() % 4) as u32,
                }
            }
            RootType::Other(k) if k == USER_VIEW_ADDRESS => fake as u32,
            RootType::Other(k) if k == USER_VIEW_ADDRESS + 1 => (fake >> 32) as u32,
            RootType::Other(k) if k == USER_MARK_SLOT => MARKS_SLOT,
            RootType::Other(k) if k == USER_MARK_ELEMENT => 4,
            RootType::Other(k)
                if [USER_MEMORY_BASE, USER_VIEW_BIAS, USER_DISPATCH_THREADS_X, USER_MARK_ORIGIN, USER_MARK_ORIGIN + 1]
                    .contains(&k)
                    || (sites::USER_RTAS..sites::USER_RTAS + u32::from(sites::RTAS_VIEWS)).contains(&k) =>
            {
                0
            }
            other => return Err(format!("a user-data dword the harness does not know: {other:?}")),
        };
    }
    Ok(words)
}

/// One program of the pair with what its root signature asks for.
struct Arm<'a> {
    who: &'static str,
    shader: &'a HostShader,
    pipeline: (ID3D12RootSignature, ID3D12PipelineState),
}

/// One program's resources under one shape and seed.
struct Program<'a> {
    card: &'a Card,
    scene: &'a Scene,
    inputs: &'a Inputs,
    bound: card::Bound,
    names: Vec<Place>,
    recipes: Vec<Recipe>,
    words: Vec<Vec<u32>>,
    writable: Vec<bool>,
    strides: ID3D12Resource,
    shape: Shape,
    seed: u64,
    threads: u32,
}

/// What a run leaves behind, per resource of the program (`None`: no shader writes it).
type After = Vec<Option<Vec<u32>>>;

impl<'a> Program<'a> {
    fn new(card: &'a Card, scene: &'a Scene, inputs: &'a Inputs, shape: &Shape, seed: u64, threads: u32) -> Result<Self, String> {
        let (recipes, initial) = resources(inputs, shape, seed)?;
        let names: Vec<Place> = recipes.iter().map(|r| r.place).collect();
        Ok(Program {
            card,
            scene,
            inputs,
            bound: card.bind(&initial)?,
            strides: strides(card, inputs, &names, &initial, shape)?,
            writable: initial.iter().map(|b| b.view.writable()).collect(),
            words: initial.into_iter().map(|b| b.words).collect(),
            names,
            recipes,
            shape: shape.clone(),
            seed,
            threads,
        })
    }

    /// Takes another shape of the same formats and strides, or another seed's words: only what differs is written
    /// anew.
    fn reshape(&mut self, shape: &Shape, seed: u64) -> Result<(), String> {
        for (n, recipe) in self.recipes.iter().enumerate() {
            if seed == self.seed && self.shape.views.get(&recipe.place) == shape.views.get(&recipe.place) {
                continue;
            }
            let words = recipe.words(self.inputs, shape, seed);
            if words != self.words[n] {
                self.card.refill(&self.bound, n, &words)?;
                self.words[n] = words;
            }
        }
        self.shape = shape.clone();
        self.seed = seed;
        Ok(())
    }

    /// Dwords the program could have written and that differ from what it started with.
    fn written(&self, after: &After) -> usize {
        let start: After =
            self.words.iter().zip(&self.writable).map(|(w, &written)| written.then(|| w.clone())).collect();
        difference(&self.names, after, &start).0
    }

    fn groups(&self) -> u32 {
        self.shape.groups.unwrap_or(64)
    }

    /// The root views of `shader` in the order `Host::root_signature_for` declares them.
    fn roots(&self, shader: &HostShader, empty: bool) -> Result<Vec<RootView>, String> {
        let mut views: Vec<(u8, u8)> = shader
            .root_cbvs
            .iter()
            .map(|&r| (r, 0))
            .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
            .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
            .collect();
        views.sort_unstable();
        views.dedup();
        let own = |bytes: u64| {
            self.card.buffer(
                bytes,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COMMON,
            )
        };
        let mut out = Vec::new();
        for (slot, kind) in views {
            out.push(match (kind, slot) {
                (1, s) if sites::is_rtas_slot(s) => {
                    let k = usize::from(s - sites::SLOT_RTAS);
                    let structure = if empty { &self.scene.empty } else { &self.scene.views[k] };
                    RootView::Structure(self.card.structure_address(structure))
                }
                (1, SLOT_STRIDES | SLOT_TABLE_STRIDES) => RootView::Srv(self.strides.clone()),
                (1, SLOT_MEMORY) => return Err("it reads title memory, which the harness does not hold".into()),
                (2, SLOT_FAULTS | SLOT_RT_MARKS | sites::SLOT_RT_COUNTS) => RootView::Uav(own(1 << 20)?),
                (2, sites::SLOT_POOL) => RootView::Held(self.scene.pool.clone()),
                (2, s) if (sites::SLOT_INSTANCES..sites::SLOT_INSTANCES + sites::RTAS_VIEWS).contains(&s) => {
                    RootView::Held(self.scene.instances.clone())
                }
                (_, s) => return Err(format!("a root view the harness does not make: kind {kind}, slot {s}")),
            });
        }
        for &(slot, dwords, _) in &shader.table_cbvs {
            let n = self
                .names
                .iter()
                .position(|&place| place == Place::Table(slot, 4 * dwords))
                .ok_or_else(|| format!("a root constant buffer of table {slot} at {dwords} with no buffer"))?;
            out.push(RootView::Address(self.card.address(&self.bound, n)));
        }
        Ok(out)
    }

    fn run(&self, arm: &Arm, empty: bool, repeat: u32) -> Result<(f64, After), String> {
        // (`VICTORY_RT_PROOF_EMPTY`: no ray hits, so what still differs is not in what a hit gives)
        let empty = empty || std::env::var_os("VICTORY_RT_PROOF_EMPTY").is_some();
        let constants = user_data(arm.shader, self.inputs, &self.shape, self.seed)?;
        let roots = self.roots(arm.shader, empty)?;
        if self.inputs.heap.contains(&inputs::Kind::Structure) {
            self.card.show_structures(self.scene, empty, inputs::Kind::Structure.first_slot(), inputs::POOL);
        }
        let groups = [self.groups(), 1, 1];
        self.card.dispatch(&arm.pipeline.0, &arm.pipeline.1, &self.bound, &constants, &roots, groups, repeat)
    }
}

/// The steps between two floats' bits (dwords that hold no float give a large number, which says as much).
fn steps(a: u32, b: u32) -> u32 {
    // (sign and magnitude to one ordered line)
    let line = |x: u32| if x >> 31 == 0 { i64::from(x) } else { -i64::from(x & 0x7fff_ffff) };
    u32::try_from((line(a) - line(b)).unsigned_abs()).unwrap_or(u32::MAX)
}

/// The dwords where two runs differ, the largest of the differences as floats, and the first few in words.
fn difference(names: &[Place], a: &[Option<Vec<u32>>], b: &[Option<Vec<u32>>]) -> (usize, u32, Vec<String>) {
    let mut count = 0;
    let mut apart = 0;
    let mut first = Vec::new();
    for (name, (a, b)) in names.iter().zip(a.iter().zip(b)) {
        let (Some(a), Some(b)) = (a, b) else { continue };
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            if x != y {
                count += 1;
                apart = apart.max(steps(*x, *y));
                if first.len() < 4 {
                    let name = match *name {
                        Place::Table(p, byte) => format!("view {p}:{byte:#x}"),
                        Place::Pool(kind) => format!("pool {}", kind.name()),
                    };
                    first.push(format!(
                        "{name} dword {i}: {x:#010x} ({}) against {y:#010x} ({})",
                        f32::from_bits(*x),
                        f32::from_bits(*y)
                    ));
                }
            }
        }
    }
    (count, apart, first)
}

/// The middle, the least and the most of some times.
fn spread(mut all: Vec<f64>) -> (f64, f64, f64) {
    all.sort_by(f64::total_cmp);
    let at = |i: usize| all.get(i).copied().unwrap_or(0.0);
    (at(all.len() / 2), at(0), at(all.len().saturating_sub(1)))
}

struct Settings {
    pack: PathBuf,
    shapes: Option<PathBuf>,
    seeds: u64,
    rounds: usize,
    search: usize,
    search_seconds: u64,
    time_groups: u32,
    /// Where both containers and the written words go, outside the tree.
    dump: Option<PathBuf>,
}

/// Milliseconds a timed list is made to take, so that the card's clock tells two programs apart.
const TIMED_MS: f64 = 8.0;

/// One program: translated, its replacement taken, both run. The line of its verdict, or why it was not compared.
fn prove(card: &Card, scene: &Scene, settings: &Settings, hash: &str, container: &[u8]) -> Result<String, String> {
    let parsed = Container::parse(container).map_err(|e| e.to_string())?;
    let native = victory_shader::native::container_programs(container, &parsed)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|p| p.stage == victory_shader::HwStage::Cs)
        .ok_or("no compute program in the container")?;
    let mut translation = emit::with_shader(hash, || emit::translate(container)).map_err(|e| format!("translation: {e}"))?;
    if let Some(dir) = std::env::var_os("VICTORY_RT_PROOF_TRANSLATION")
        && let Ok(edited) = std::fs::read(Path::new(&dir).join(format!("{hash}.dxil")))
    {
        println!("  {hash}: the translation is the edited one");
        translation.dxil = edited;
    }
    let covered = translation.root_srvs.iter().any(|&s| sites::is_rtas_slot(s));
    let source = if sites::auto() != sites::Auto::Only && sites::listed(sites::hash(container)) {
        "facts"
    } else {
        "recognised"
    };
    let dxil = settings.pack.join("rt").join(format!("{hash}.compute.dxil"));
    let mut files = Files::beside(&dxil);
    let dwords: u32 = files.text("dwords").and_then(|t| t.trim().parse().ok()).ok_or("no .dwords file")?;
    let code = files.take("dxil").ok_or("no replacement container")?;
    let mut replacement = translation.clone();
    rt_interface(&mut replacement, &files, &bindings(&code).unwrap_or_default(), dwords)
        .map_err(|why| format!("replacement refused: {why}"))?;
    if let Some(why) = unfit(&replacement, &files, &code, dwords, true) {
        return Err(format!("replacement refused: {why}"));
    }
    // (a walking translation reads the console's structures in title memory; its replacement does not)
    let bound = bindings(&code).unwrap_or_default();
    replacement.root_srvs.retain(|&s| {
        s != SLOT_MEMORY || bound.iter().any(|b| b.kind == 4 && b.lower == u32::from(SLOT_MEMORY) && b.space != 0)
    });
    replacement.dxil = code;
    let inputs = inputs::inputs(&native)?;
    if !inputs.refused.is_empty() {
        let all: Vec<&str> = inputs.refused.iter().map(String::as_str).collect();
        return Err(format!("the harness does not make: {}", all.join(", ")));
    }
    let file = settings.shapes.as_ref().map(|d| d.join(format!("{hash}.shape")));
    let mut shape = match file.as_ref().map(std::fs::read_to_string) {
        Some(Ok(text)) => Shape::parse(&text).map_err(|why| format!("shape file: {why}"))?,
        _ => Shape::default(),
    };
    for (&(p, byte), d) in &inputs.tables {
        println!(
            "  view {p}:{byte:#x}  {:?}{}{}{}{}",
            d.used,
            if d.unordered { " unordered" } else { "" },
            if d.stored { " written" } else { "" },
            if d.integer > 0 { " integer" } else { "" },
            if d.listed { "" } else { " (not in the used-resource list)" }
        );
    }
    if !inputs.heap.is_empty() {
        println!(
            "  heap: {:?}; {} dwords pick from it, {} of its loads untraced",
            inputs.heap,
            inputs.indices.len(),
            inputs.unplaced
        );
    }
    // (to look into a disagreement: both containers and the console's used-resource list, outside the tree)
    if let Some(dir) = &settings.dump {
        victory_core::ensure_outside_repo(dir).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        for (name, bytes) in [("translation", &translation.dxil), ("replacement", &replacement.dxil)] {
            std::fs::write(dir.join(format!("{hash}.{name}.dxil")), bytes).map_err(|e| e.to_string())?;
        }
        let used: String = native.used.iter().map(|u| format!("{u:?}\n")).collect();
        std::fs::write(dir.join(format!("{hash}.used.txt")), used).map_err(|e| e.to_string())?;
    }
    let threads = match &native.io {
        victory_shader::native::StageIo::Cs(io) => io.threads.iter().product::<u32>(),
        _ => return Err("not a compute program".into()),
    };
    fn arm<'a>(card: &Card, who: &'static str, shader: &'a HostShader) -> Result<Arm<'a>, String> {
        Ok(Arm { who, shader, pipeline: card.pipeline(shader).map_err(|e| format!("{who}: {e}"))? })
    }
    let mut arms = Vec::new();
    if covered {
        arms.push(arm(card, "translation", &translation)?);
    }
    arms.push(arm(card, "replacement", &replacement)?);

    if settings.search > 0 {
        let constants: Vec<(u8, u32)> = arms[0]
            .shader
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Constants)
            .map(|u| (u.slot, u.dword))
            .collect();
        let targets = search::targets(&inputs, &constants);
        // One program's resources, refilled seed by seed: the views are the card's one heap's.
        let mut program = Program::new(card, scene, &inputs, &shape, 1, threads)?;
        let seeds = settings.seeds;
        // (the most a shape that proves has told: one that does not tell more is not taken, so it is not checked
        // on every seed)
        let mut most = (0, 0);
        let mut score = |candidate: &Shape| -> Result<search::Score, String> {
            program.reshape(candidate, 1)?;
            let (_, full) = program.run(&arms[0], false, 1)?;
            let (_, nothing) = program.run(&arms[0], true, 1)?;
            let (depends, written) = (difference(&program.names, &full, &nothing).0, program.written(&full));
            let mut proves = depends > 0 && written > 0 && (depends, written) > most;
            // (every seed of the proof: a shape whose lanes collide only on some seeds' words proves nothing)
            for seed in 1..=seeds {
                if !proves {
                    break;
                }
                program.reshape(candidate, seed)?;
                let (_, a) = program.run(&arms[0], false, 1)?;
                let (_, b) = program.run(&arms[0], false, 1)?;
                proves = difference(&program.names, &a, &b).0 == 0;
            }
            if proves {
                most = (depends, written);
            }
            Ok(search::Score { proves, depends, written })
        };
        let before = score(&shape)?;
        let (found, reached) = {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(settings.search_seconds);
            search::search((&shape, before), &targets, &inputs.literals, (settings.search, until), score)?
        };
        println!(
            "  search: {} rules to choose from; {before:?} -> {reached:?}",
            targets.len()
        );
        if reached > before
            && reached.written > 0
            && let Some(file) = &file
        {
            victory_core::ensure_outside_repo(file).map_err(|e| e.to_string())?;
            let text = format!(
                "# found by the search (replace/proof/search.rs): {} dwords depend on the scene, {} written\n{}",
                reached.depends,
                reached.written,
                found.write()
            );
            std::fs::write(file, text).map_err(|e| e.to_string())?;
            shape = found;
        }
    }

    // (the written resources of the first seed, to look into a disagreement dword by dword)
    let dump_words = |who: &str, names: &[Place], after: &After| -> Result<(), String> {
        let Some(dir) = &settings.dump else { return Ok(()) };
        for (place, words) in names.iter().zip(after) {
            let (&Place::Table(p, byte), Some(words)) = (place, words) else { continue };
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            std::fs::write(dir.join(format!("{hash}.{who}.{p}-{byte:#x}.bin")), bytes).map_err(|e| e.to_string())?;
        }
        Ok(())
    };
    let mut times = vec![Vec::new(); arms.len()];
    let (mut written, mut differs, mut apart, mut missed, mut unstable) = (0, 0, 0, 0, 0);
    // (the replacement's dwords that waver)
    let mut shared = 0;
    let mut examples = Vec::new();
    let mut lanes = 0;
    for seed in 1..=settings.seeds {
        let program = Program::new(card, scene, &inputs, &shape, seed, threads)?;
        lanes = program.groups() * program.threads;
        // (each arm again, for the dwords no two runs of it agree on: `shaky.rs`)
        let asked = |arm: &_| -> Result<(After, Vec<After>), String> {
            let first = program.run(arm, false, 1)?.1;
            let others = (0..shaky::again()).map(|_| Ok(program.run(arm, false, 1)?.1)).collect::<Result<_, String>>()?;
            Ok((first, others))
        };
        let (a, again) = asked(&arms[0])?;
        let (_, nothing) = program.run(&arms[0], true, 1)?;
        let replacement = arms.get(1).map(asked).transpose()?;
        let wavers = shaky::of(&a, &again);
        let theirs = replacement.as_ref().map_or_else(Vec::new, |(b, again)| shaky::of(b, again));
        let out: Vec<(usize, usize)> = wavers.iter().chain(&theirs).copied().collect();
        if seed == 1 {
            dump_words("translation", &program.names, &a)?;
        }
        written += program.written(&a);
        unstable += wavers.len();
        shared += theirs.len();
        let a = shaky::without(&a, &out);
        missed += difference(&program.names, &a, &shaky::without(&nothing, &out)).0;
        if let Some((b, _)) = replacement {
            if seed == 1 {
                dump_words("replacement", &program.names, &b)?;
            }
            let (n, far, first) = difference(&program.names, &a, &shaky::without(&b, &out));
            differs += n;
            apart = apart.max(far);
            // (the first seed that disagrees is the one named and left in the dump)
            if examples.is_empty() && !first.is_empty() {
                dump_words("translation", &program.names, &a)?;
                dump_words("replacement", &program.names, &b)?;
                examples = first.into_iter().map(|line| format!("seed {seed}: {line}")).collect();
            }
        }
        if seed == 1 && settings.rounds > 0 {
            // (groups enough that the program's own work, not the dispatch, is what the clock sees)
            let mut long = program;
            long.shape.groups = Some(long.groups().max(settings.time_groups));
            let program = long;
            let mut one: f64 = 0.0;
            for arm in &arms {
                one = one.max(program.run(arm, false, 16)?.0);
            }
            let repeat = ((TIMED_MS / one.max(1e-4)) as u32).clamp(16, 4096);
            for _ in 0..settings.rounds {
                for (arm, times) in arms.iter().zip(&mut times) {
                    times.push(program.run(arm, false, repeat)?.0);
                }
            }
        }
    }
    let clock: Vec<String> = arms
        .iter()
        .zip(times)
        .map(|(arm, times)| {
            let (middle, least, most) = spread(times);
            format!("{} {middle:.4} [{least:.4}..{most:.4}]", arm.who)
        })
        .collect();
    let clock = clock.join(", ");
    // (fewer dwords depending on the scene than a hundredth of the lanes: a pass, but of little)
    let weak = if (missed as u64) * 100 < u64::from(lanes) * settings.seeds { " WEAK: search for a shape." } else { "" };
    if !covered {
        return Err(format!(
            "NOT COVERED (the translation keeps its walks). replacement alone: {} seeds of {lanes} lanes; dwords \
             written {written}, changed by an empty scene {missed}, changing run to run {unstable}; card ms \
             {clock}{weak}",
            settings.seeds
        ));
    }
    let line = format!(
        "{hash} ({source}): {} seeds of {lanes} lanes; dwords written {written}, differing {differs} (at most \
         {apart} float steps), changed by an empty scene {missed}, changing run to run {unstable} (the \
         replacement's {shared}); card ms {clock}{weak}",
        settings.seeds
    );
    if unstable > 0 && shared == 0 && covered {
        return Err(format!("UNSTABLE. {line}\n    {}", examples.join("\n    ")));
    }
    if differs > 0 {
        return Err(format!("DIFFERS. {line}\n    {}", examples.join("\n    ")));
    }
    if written == 0 || missed == 0 {
        return Err(format!("BLIND (the inputs reach nothing: search for a shape). {line}"));
    }
    Ok(line)
}

/// The containers of `folder` by hash, a file's bytes being what its name says.
fn containers(folder: &Path) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".cdxil"));
        if let Some(hash) = name.and_then(|n| n.rsplit('.').next()) {
            out.insert(hash.to_owned(), path.clone());
        }
    }
    out
}

#[test]
#[ignore = "needs the card and, outside the tree, console containers and replacements (VICTORY_RT_PROOF_*)"]
fn replacements_and_translations_agree() {
    let folder = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let (Some(from), Some(pack)) = (folder("VICTORY_RT_PROOF_CONTAINERS"), folder("VICTORY_RT_PROOF_PACK")) else {
        println!("skipped: VICTORY_RT_PROOF_CONTAINERS and VICTORY_RT_PROOF_PACK are not set");
        return;
    };
    // the host as the layer sets it on the game's card
    emit::set_view_heap_limit(card::VIEWS - 1);
    emit::set_host_max_wave(32);
    sites::host_binds();
    assert!(sites::enabled(), "run with VICTORY_RT_HOST=1 and the player's switches");
    let number = |name: &str, default: u64| {
        std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
    };
    let settings = Settings {
        pack,
        shapes: folder("VICTORY_RT_PROOF_SHAPES"),
        seeds: number("VICTORY_RT_PROOF_SEEDS", 4).max(1),
        rounds: number("VICTORY_RT_PROOF_ROUNDS", 9) as usize,
        search: number("VICTORY_RT_PROOF_SEARCH", 0) as usize,
        search_seconds: number("VICTORY_RT_PROOF_SEARCH_SECONDS", 120),
        time_groups: number("VICTORY_RT_PROOF_TIME_GROUPS", 1024).clamp(1, 65535) as u32,
        dump: folder("VICTORY_RT_PROOF_DUMP"),
    };
    let containers = containers(&from);
    let asked: Vec<String> = std::env::var("VICTORY_RT_PROOF_HASH")
        .ok()
        .map(|v| v.split(',').map(|h| h.trim().to_owned()).filter(|h| !h.is_empty()).collect())
        .unwrap_or_else(|| {
            containers
                .keys()
                .filter(|h| settings.pack.join("rt").join(format!("{h}.compute.dxil")).is_file())
                .cloned()
                .collect()
        });
    assert!(!asked.is_empty(), "no program has both a container and a replacement");
    let card = Card::new().expect("a card with inline ray tracing");
    let scene = card.scene(number("VICTORY_RT_PROOF_SCENE", 1)).expect("the made-up scene");
    let mut failed = Vec::new();
    for hash in &asked {
        let verdict = match containers.get(hash).map(std::fs::read) {
            Some(Ok(container)) => {
                let named = blake3::hash(&container).to_hex();
                if &named[..16] == hash {
                    prove(&card, &scene, &settings, hash, &container)
                } else {
                    Err("the container's bytes are not the ones its name says".into())
                }
            }
            _ => Err("no container".into()),
        };
        match verdict {
            Ok(line) => println!("{line}"),
            Err(why) => {
                println!("{hash}: {why}");
                failed.push(hash.clone());
            }
        }
    }
    println!("{BLIND}");
    println!("{} programs asked, {} proven, {} not", asked.len(), asked.len() - failed.len(), failed.len());
    assert!(failed.is_empty(), "not proven: {}", failed.join(" "));
}

