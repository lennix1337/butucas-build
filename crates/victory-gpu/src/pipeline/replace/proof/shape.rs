//! What a program's inputs hold: random words, shaped by rules. A rule comes from the console code (a number that
//! picks a descriptor from the heap names one of the right kind), from a program's shape file, or from the search
//! ([`super::search`]), which writes the file.
//!
//! A shape file, one rule a line (`#` comments). `<view>` is `view <p>:<b>` (root parameter and byte in its
//! table, as the run prints them) or `pool raw|typed|tex1d|tex2d|tex3d|tex2darray` (every heap descriptor of the
//! kind); a value is `u <lo>[..<hi>] [<<<k> <lo>..<hi>]`, `f <lo>[..<hi>]`, or one that no two places of its run
//! share, as a list the title builds has it: `index` (the place's number in the run), `pixel` (that number as
//! `x | y << 16` of a row of 64) or `tile <n>` (the entry of a tile of `n` pixels: its first one, and `n` in the
//! high bits). A texture's bytes are its texels in row order, 16 each:
//!
//! ```text
//! groups <n>
//! const <p> <dword> <value>
//! <view> fill <value>
//! <view> at <offset>[x<count>+<step>] <value>
//! <view> format r32u|r32f|rg32u|rg32f|rgba32u|rgba32f
//! <view> stride <bytes>
//! ```

use std::collections::BTreeMap;
use std::fmt;

use windows::Win32::Graphics::Dxgi::Common::*;

use super::Random;
use super::inputs::{Kind, Place};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Value {
    U { low: u32, high: u32, more: Option<(u32, u32, u32)> },
    F { low: f32, high: f32 },
    Index,
    Pixel,
    Tile(u32),
}

impl Value {
    pub(super) fn parse(words: &[&str]) -> Result<Value, String> {
        fn range<T: std::str::FromStr + Copy>(w: &str) -> Result<(T, T), String> {
            let (a, b) = w.split_once("..").unwrap_or((w, w));
            let n = |x: &str| x.parse::<T>().map_err(|_| format!("'{x}' is not a number"));
            Ok((n(a)?, n(b)?))
        }
        match words {
            ["index"] => Ok(Value::Index),
            ["pixel"] => Ok(Value::Pixel),
            ["tile", n] => n.parse().map(Value::Tile).map_err(|_| format!("'{n}' is not a number")),
            ["f", v] => range(v).map(|(low, high)| Value::F { low, high }),
            ["u", v, more @ ..] => {
                let (low, high) = range(v)?;
                let more = match more {
                    [] => None,
                    [shift, v] if shift.starts_with("<<") => {
                        let shift = shift[2..].parse().map_err(|_| format!("'{shift}' is not a shift"))?;
                        let (a, b) = range(v)?;
                        Some((shift, a, b))
                    }
                    _ => return Err(format!("a value '{}'", words.join(" "))),
                };
                Ok(Value::U { low, high, more })
            }
            _ => Err(format!("a value '{}'", words.join(" "))),
        }
    }

    /// The word of the `k`-th place of a run.
    pub(super) fn pick(&self, random: &mut Random, k: u32) -> u32 {
        match *self {
            Value::Index => k,
            Value::Pixel => (k % 64) | ((k / 64) << 16),
            Value::Tile(n) => (k.wrapping_mul(n) & 0x07FF_FFFF) | ((n & 31) << 27),
            Value::F { low, high } => {
                let v = random.between(low, high);
                random.float(v)
            }
            Value::U { low, high, more } => {
                let mut among = |a: u32, b: u32| {
                    a.wrapping_add((random.next() % (u64::from(b.saturating_sub(a)) + 1)) as u32)
                };
                let base = among(low, high);
                more.map_or(base, |(shift, a, b)| base | among(a, b) << shift)
            }
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Value::Index => write!(f, "index"),
            Value::Pixel => write!(f, "pixel"),
            Value::Tile(n) => write!(f, "tile {n}"),
            Value::F { low, high } => write!(f, "f {low}..{high}"),
            Value::U { low, high, more } => {
                write!(f, "u {low}..{high}")?;
                more.map_or(Ok(()), |(shift, a, b)| write!(f, " <<{shift} {a}..{b}"))
            }
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct ViewShape {
    pub(super) fill: Option<Value>,
    /// By (offset, count, step).
    pub(super) at: BTreeMap<(u32, u32, u32), Value>,
    pub(super) format: Option<DXGI_FORMAT>,
    pub(super) stride: Option<u32>,
}

#[derive(Debug, Default, Clone)]
pub(super) struct Shape {
    pub(super) groups: Option<u32>,
    pub(super) constants: BTreeMap<(u8, u32), Value>,
    pub(super) views: BTreeMap<Place, ViewShape>,
}

const FORMATS: [(&str, DXGI_FORMAT); 6] = [
    ("r32u", DXGI_FORMAT_R32_UINT),
    ("r32f", DXGI_FORMAT_R32_FLOAT),
    ("rg32u", DXGI_FORMAT_R32G32_UINT),
    ("rg32f", DXGI_FORMAT_R32G32_FLOAT),
    ("rgba32u", DXGI_FORMAT_R32G32B32A32_UINT),
    ("rgba32f", DXGI_FORMAT_R32G32B32A32_FLOAT),
];

impl Shape {
    pub(super) fn parse(text: &str) -> Result<Shape, String> {
        let mut out = Shape::default();
        let number = |w: &str| {
            w.strip_prefix("0x")
                .map_or_else(|| w.parse(), |h| u32::from_str_radix(h, 16))
                .map_err(|_| format!("'{w}' is not a number"))
        };
        for line in text.lines() {
            let words: Vec<&str> = line.split('#').next().unwrap_or_default().split_whitespace().collect();
            let (place, rest) = match words.as_slice() {
                [] => continue,
                ["groups", n] => {
                    out.groups = Some(number(n)?);
                    continue;
                }
                ["const", p, dword, value @ ..] => {
                    out.constants.insert((number(p)? as u8, number(dword)?), Value::parse(value)?);
                    continue;
                }
                ["view", name, rest @ ..] => {
                    let (p, b) = name.split_once(':').ok_or("a view is named <parameter>:<byte>")?;
                    (Place::Table(number(p)? as u8, number(b)?), rest)
                }
                ["pool", name, rest @ ..] => {
                    let kind = Kind::ALL.into_iter().find(|k| k.name() == *name).ok_or("no pool of that name")?;
                    (Place::Pool(kind), rest)
                }
                _ => return Err(format!("a rule '{line}'")),
            };
            let view = out.views.entry(place).or_default();
            match rest {
                ["fill", value @ ..] => view.fill = Some(Value::parse(value)?),
                // (the first `x` starts the run: `0x128+512` is 128 dwords from byte 0, offsets are decimal)
                ["at", at, value @ ..] => {
                    let (offset, run) = at.split_once('x').map_or((*at, None), |(a, b)| (a, Some(b)));
                    let (count, step) = match run {
                        Some(run) => {
                            let (c, s) = run.split_once('+').ok_or("a run is x<count>+<step>")?;
                            (number(c)?, number(s)?)
                        }
                        None => (1, 0),
                    };
                    view.at.insert((number(offset)?, count, step), Value::parse(value)?);
                }
                ["format", f] => {
                    let format = FORMATS.iter().find(|(name, _)| name == f).ok_or_else(|| format!("format '{f}'"))?;
                    view.format = Some(format.1);
                }
                ["stride", n] => view.stride = Some(number(n)?),
                _ => return Err(format!("a view rule '{line}'")),
            }
        }
        Ok(out)
    }

    pub(super) fn write(&self) -> String {
        let mut out = String::new();
        if let Some(n) = self.groups {
            out += &format!("groups {n}\n");
        }
        for ((p, dword), value) in &self.constants {
            out += &format!("const {p} {dword} {value}\n");
        }
        for (place, view) in &self.views {
            let name = match *place {
                Place::Table(p, b) => format!("view {p}:{b:#x}"),
                Place::Pool(kind) => format!("pool {}", kind.name()),
            };
            if let Some(value) = &view.fill {
                out += &format!("{name} fill {value}\n");
            }
            for (&(offset, count, step), value) in &view.at {
                if count > 1 {
                    out += &format!("{name} at {offset}x{count}+{step} {value}\n");
                } else {
                    out += &format!("{name} at {offset} {value}\n");
                }
            }
            if let Some(format) = view.format
                && let Some((f, _)) = FORMATS.iter().find(|(_, x)| *x == format)
            {
                out += &format!("{name} format {f}\n");
            }
            if let Some(stride) = view.stride {
                out += &format!("{name} stride {stride}\n");
            }
        }
        out
    }
}

/// Writes `value` at every place of a run.
pub(super) fn put(words: &mut [u32], (offset, count, step): (u32, u32, u32), value: &Value, random: &mut Random) {
    for k in 0..count {
        if let Some(word) = words.get_mut(((offset + k * step) / 4) as usize) {
            *word = value.pick(random, k);
        }
    }
}
