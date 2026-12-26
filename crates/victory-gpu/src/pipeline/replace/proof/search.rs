//! The search for a program's input shape: it changes one rule at a time and keeps a change that makes the run
//! tell more: nothing that changes from run to run, then something written, then more dwords that depend on the
//! scene. The rules it may set are the ones the console code names: the dwords the
//! program reads of its views, its root constants, its textures and the descriptors it takes from the heap, and
//! the groups of a dispatch. What it finds is written as a shape file ([`super::shape`]).

use std::collections::BTreeSet;
use std::time::Instant;

use super::inputs::{Field, Inputs, Place, Use};
use super::shape::{Shape, Value};
use super::Random;

/// What one rule sets.
#[derive(Debug, Clone, Copy)]
pub(super) enum Target {
    Field(Field),
    /// Every word of a texture or of a kind's heap descriptors.
    Fill(Place),
    Constant(u8, u32),
    Groups,
}

pub(super) fn targets(inputs: &Inputs, constants: &[(u8, u32)]) -> Vec<Target> {
    let mut out: Vec<Target> = inputs.reads.iter().map(|&f| Target::Field(f)).collect();
    for (&(p, b), d) in &inputs.tables {
        if matches!(d.used, Use::Texture(_)) && !d.stored {
            out.push(Target::Fill(Place::Table(p, b)));
        }
    }
    out.extend(inputs.heap.iter().map(|&k| Target::Fill(Place::Pool(k))));
    out.extend(constants.iter().map(|&(p, d)| Target::Constant(p, d)));
    out.push(Target::Groups);
    out
}

fn f(low: f32, high: f32) -> Value {
    Value::F { low, high }
}

fn u(low: u32, high: u32) -> Value {
    Value::U { low, high, more: None }
}

/// The values a rule may take: coordinates, distances, unit vectors, fractions, counts, masks, two half floats in
/// one dword (directions, and a zero with a distance), a pixel as two shorts, and a tile's entry (its first pixel,
/// and how many it has in the high bits).
fn palette() -> Vec<Value> {
    let halves = |low: u32, high: u32, a: u32, b: u32| Value::U { low, high, more: Some((16, a, b)) };
    let tile = |low: u32, high: u32| Value::U { low: 0, high: 4095, more: Some((27, low, high)) };
    vec![
        f(-6.0, 6.0),
        f(0.0, 1.0),
        f(-1.0, 1.0),
        f(2.0, 48.0),
        f(1.0, 8.0),
        f(1000.0, 10000.0),
        f(0.0, 0.0),
        f(1.0, 1.0),
        f(0.999, 1.0),
        f(0.001, 0.02),
        u(0, 0),
        u(1, 1),
        u(0, 3),
        u(4, 16),
        u(64, 64),
        u(4096, 4096),
        u(0, 4095),
        u(u32::MAX, u32::MAX),
        halves(13312, 15360, 46080, 48128),
        halves(0, 0, 16896, 19456),
        halves(15360, 15360, 15360, 15360),
        halves(0, 63, 0, 63),
        tile(8, 31),
        tile(1, 4),
        Value::Index,
        Value::Pixel,
        Value::Tile(8),
        Value::Tile(1),
    ]
}

const GROUPS: [u32; 5] = [1, 4, 16, 64, 128];

/// Sets one of the palette's values (or of the group counts) on `target` of `shape`; `None` takes the rule away.
fn apply(shape: &mut Shape, target: Target, value: Option<usize>, values: &[Value]) {
    let value_of = value.map(|i| values[i % values.len()].clone());
    match target {
        Target::Field(field) => {
            let view = shape.views.entry(field.place).or_default();
            let key = (field.offset, field.count, field.step);
            match value_of {
                Some(v) => _ = view.at.insert(key, v),
                None => _ = view.at.remove(&key),
            }
        }
        Target::Fill(place) => shape.views.entry(place).or_default().fill = value_of,
        Target::Constant(p, d) => match value_of {
            Some(v) => _ = shape.constants.insert((p, d), v),
            None => _ = shape.constants.remove(&(p, d)),
        },
        Target::Groups => shape.groups = value.map(|i| GROUPS[i % GROUPS.len()]),
    }
}

/// What a shape's runs tell, the better the greater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Score {
    /// Two runs gave the same, something was written, and some of it depends on the scene: a run that can prove.
    pub(super) proves: bool,
    pub(super) depends: usize,
    pub(super) written: usize,
}

/// The best shape found in `budget` runs of `score`, starting from `start`, which scored `started` (not asked
/// again: `score` checks a shape only as far as it could be taken), with its score. A third of the budget goes to whole random shapes (a ray needs several dwords right at once), the rest to one rule at a time.
pub(super) fn search(
    (start, started): (&Shape, Score),
    targets: &[Target],
    literals: &BTreeSet<u32>,
    (budget, until): (usize, Instant),
    mut score: impl FnMut(&Shape) -> Result<Score, String>,
) -> Result<(Shape, Score), String> {
    let mut values = palette();
    // The numbers the code tests words against, as they are and with a field below them.
    for &x in literals.iter().take(12) {
        values.push(u(x, x));
        if x & 0xFFFF == 0 {
            values.push(u(x, x | 0xFFFF));
        }
    }
    let mut random = Random::new(0x5EED);
    let mut best = start.clone();
    let mut reached = started;
    let mut used = 1;
    if targets.is_empty() {
        return Ok((best, reached));
    }
    // (a third of whichever runs out first)
    let now = Instant::now();
    let whole = now + until.saturating_duration_since(now) / 3;
    while used < budget / 3 && Instant::now() < whole {
        let mut shape = start.clone();
        // (some shapes rule most dwords, some few: which is right differs from program to program)
        let ruled = 1 + random.next() % 8;
        for &target in targets {
            if random.next() % 8 < ruled {
                apply(&mut shape, target, Some(random.next() as usize % values.len()), &values);
            }
        }
        let got = score(&shape)?;
        used += 1;
        if got > reached {
            (best, reached) = (shape, got);
        }
    }
    while used < budget && Instant::now() < until {
        let before = used;
        // (a new order each pass)
        let mut order: Vec<usize> = (0..targets.len()).collect();
        for i in (1..order.len()).rev() {
            order.swap(i, random.next() as usize % (i + 1));
        }
        for i in order {
            // (four values a rule a pass: every rule gets a turn before any gets all of them)
            for _ in 0..4 {
                if used >= budget || Instant::now() >= until {
                    return Ok((best, reached));
                }
                let mut shape = best.clone();
                let pick = random.next() as usize % (values.len() + 1);
                apply(&mut shape, targets[i], (pick < values.len()).then_some(pick), &values);
                let got = score(&shape)?;
                used += 1;
                if got > reached {
                    (best, reached) = (shape, got);
                }
            }
        }
        if used == before {
            break;
        }
    }
    Ok((best, reached))
}
