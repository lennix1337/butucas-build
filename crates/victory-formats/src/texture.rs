//! Texture layouts of the console GPU (RDNA2, GFX10.3): a texture's size and
//! alignment, where each mip and array slice starts, the address of each
//! element, and copies between tiled memory and linear rows.
//!
//! Units: an element is a texel, or a 4x4 block of a block-compressed
//! format. Mips of one array slice (or one depth slab of a thick 3D texture)
//! are stored together, smallest first: the mip tail (the small mips sharing
//! one block) at offset 0, mip 0 last.
//!
//! The algorithm follows AMD's address library (addrlib), as shipped in Mesa
//! under `src/amd/addrlib`: block dimensions, mip placement and mip tails
//! from `gfx10addrlib.cpp` and `addrlib2.cpp`
//! (`ComputeSurfaceInfoMacroTiled`, `ComputeThinBlockDimension`,
//! `GetMipTailDim`, `GetMaxNumMipsInTail`, `HwlComputeSurfaceInfoLinear`,
//! `ComputeSurfaceAddrFromCoordMacroTiled`), and the 256-byte micro tile
//! patterns in `MICRO` from `gfx10SwizzlePattern.h` (the RB+ tables, as on
//! RDNA2). addrlib carries this notice:
//!
//! Copyright (C) 2007-2026 Advanced Micro Devices, Inc. All rights reserved.
//! SPDX-License-Identifier: MIT
//!
//! Permission is hereby granted, free of charge, to any person obtaining a
//! copy of this software and associated documentation files (the
//! "Software"), to deal in the Software without restriction, including
//! without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to permit
//! persons to whom the Software is furnished to do so, subject to the
//! following conditions: the above copyright notice and this permission
//! notice shall be included in all copies or substantial portions of the
//! Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! EXPRESS OR IMPLIED.

use std::sync::OnceLock;

/// A swizzle mode, by its hardware number (addrlib's `ADDR_SW_*` order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Swizzle(pub u32);

impl Swizzle {
    pub const LINEAR: Swizzle = Swizzle(0);
    pub const SW_256B_S: Swizzle = Swizzle(1);
    pub const SW_256B_D: Swizzle = Swizzle(2);
    pub const SW_4KB_S: Swizzle = Swizzle(5);
    pub const SW_4KB_D: Swizzle = Swizzle(6);
    pub const SW_64KB_S: Swizzle = Swizzle(9);
    pub const SW_64KB_D: Swizzle = Swizzle(10);
    pub const SW_64KB_S_T: Swizzle = Swizzle(17);
    pub const SW_64KB_D_T: Swizzle = Swizzle(18);
    pub const SW_4KB_S_X: Swizzle = Swizzle(21);
    pub const SW_4KB_D_X: Swizzle = Swizzle(22);
    pub const SW_4KB_R_X: Swizzle = Swizzle(23);
    pub const SW_64KB_Z_X: Swizzle = Swizzle(24);
    pub const SW_64KB_S_X: Swizzle = Swizzle(25);
    pub const SW_64KB_D_X: Swizzle = Swizzle(26);
    pub const SW_64KB_R_X: Swizzle = Swizzle(27);

    /// log2 of the block size in bytes (0 for linear); `None` for modes
    /// GFX10 does not have.
    pub fn block_log2(self) -> Option<u32> {
        Some(match self.0 {
            0 => 0,
            1 | 2 => 8,
            5 | 6 | 21..=23 => 12,
            9 | 10 | 17 | 18 | 24..=27 => 16,
            _ => return None,
        })
    }

    fn standard(self) -> bool {
        matches!(self.0, 1 | 5 | 9 | 17 | 21 | 25)
    }

    fn display(self) -> bool {
        matches!(self.0, 2 | 6 | 10 | 18 | 22 | 26)
    }

    fn z_order(self) -> bool {
        self.0 == 24
    }

    /// Pipe and bank XOR modes (`_T`, `_X`): their addresses depend on the
    /// GPU's pipe configuration.
    pub fn xor(self) -> bool {
        self.0 >= 16
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dimension {
    Tex1d,
    Tex2d,
    Tex3d,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The description makes no texture (zero size, bad element size, a
    /// mode this dimension cannot use, too many mips).
    Invalid,
    /// A valid layout whose addressing is not implemented here.
    Unsupported,
    /// A buffer is smaller than the layout or the rows need.
    TooSmall,
}

/// One plane of a texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desc {
    pub dimension: Dimension,
    /// In texels.
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture, else the array size.
    pub depth: u32,
    pub mips: u32,
    /// 1, 2, 4, 8 or 16.
    pub element_bytes: u32,
    /// Texels per element side: 1, or 4 for block compression.
    pub block: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

/// Elements along one side of mip `mip`, as data and copies see it: texels
/// halve rounding down (to at least 1), then round up to whole elements.
fn dim(texels: u32, mip: u32, block: u32) -> u32 {
    (texels >> mip).max(1).div_ceil(block)
}

/// Elements along one side of mip `mip` for placement (padding, tail,
/// offsets): addrlib halves mip 0's elements rounding up, which can be one
/// more than [`dim`] for odd sizes.
fn padded_dim(texels: u32, mip: u32, block: u32) -> u32 {
    texels.max(1).div_ceil(block).div_ceil(1 << mip)
}

/// Where one mip lives inside a slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mip {
    /// Size in elements (depth 1 unless the texture is 3D).
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// Padded size in elements: whole blocks, or the tail's share of one.
    pub pitch: u32,
    pub rows: u32,
    pub depth_pitch: u32,
    /// Byte offset of its first block in the slice (0 in the tail).
    pub offset: u64,
    /// In the mip tail: byte offset inside the tail block and the element
    /// position the mip starts at.
    pub tail: Option<Tail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tail {
    pub offset: u32,
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub desc: Desc,
    /// Block dimensions in elements (linear: the pitch alignment, 1, 1).
    pub block: [u32; 3],
    /// 3D blocks span `block[2]` depth slices (GFX10 3D `S` and `D` modes).
    pub thick: bool,
    /// Array slices, depth slabs of `block[2]` slices (thick), or depth
    /// slices (thin and linear 3D).
    pub slices: u32,
    /// Bytes of one slice: its whole mip chain.
    pub slice_size: u64,
    pub size: u64,
    pub alignment: u64,
    /// The first mip in the tail; `mips.len()` without one.
    pub first_tail_mip: u32,
    pub mips: Vec<Mip>,
    /// Byte offsets inside a block for each coordinate, per axis.
    /// Empty for linear and unsupported modes.
    pattern: &'static SwizzlePattern,
    /// Pipe and bank XOR terms of the `_T` and `_X` modes; `None` for the
    /// others (and for XOR layouts not addressed here).
    xor: Option<&'static XorTables>,
}

type SwizzlePattern = [Vec<u32>; 3];
static EMPTY_PATTERN: SwizzlePattern = [const { Vec::new() }; 3];

/// Micro tile (256 bytes) patterns by log2 of the element size: for each
/// address bit, the element coordinate bit it takes (`x0`, `y1`, `z0`...),
/// `--` for the bits inside an element. Thin `S`, thin `D`, thick `S`
/// (also the `D` 3D modes). From addrlib's `GFX10_SW_256_S_RBPLUS`,
/// `GFX10_SW_256_D_RBPLUS` and `GFX10_SW_4K_S3_RBPLUS` patterns; the larger
/// blocks add bits Y, X (thin) or Y, X, Z (thick) in turn.
const MICRO: [[&[u8; 16]; 5]; 3] = [
    [
        b"x0x1x2x3y0y1y2y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1y2x2",
        b"------x0y0y1x1x2",
        b"--------y0y1x0x1",
    ],
    [
        b"x0x1x2y1y0y2x3y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1x2y2",
        b"------x0y0x1x2y1",
        b"--------x0y0x1y1",
    ],
    [
        b"x0x1z0y0z1y1x2z2",
        b"--x0z0y0z1y1x1z2",
        b"----x0y0z0y1x1z1",
        b"------x0z0y0x1z1",
        b"--------z0y0x0z1",
    ],
];

/// For each axis, the address bit each coordinate bit lands on.
fn pattern(kind: usize, element_log2: u32, block_log2: u32) -> [Vec<u32>; 3] {
    let mut axes: [Vec<u32>; 3] = Default::default();
    let micro = MICRO[kind][element_log2 as usize];
    for bit in 0..8u32 {
        let (axis, index) = (micro[2 * bit as usize], micro[2 * bit as usize + 1]);
        let axis = match axis {
            b'x' => 0,
            b'y' => 1,
            b'z' => 2,
            _ => continue,
        };
        let index = usize::from(index - b'0');
        let to = &mut axes[axis];
        if to.len() <= index {
            to.resize(index + 1, 0);
        }
        to[index] = bit;
    }
    let order: &[usize] = if kind == 2 { &[1, 0, 2] } else { &[1, 0] };
    for (bit, axis) in (8..block_log2).zip(order.iter().cycle()) {
        axes[*axis].push(bit);
    }
    axes
}

/// Byte offsets inside a block for coordinates 0..2^bits of one axis.
fn spread(bits: &[u32]) -> Vec<u32> {
    (0..1u32 << bits.len())
        .map(|c| {
            bits.iter()
                .enumerate()
                .map(|(i, &to)| ((c >> i) & 1) << to)
                .sum()
        })
        .collect()
}

/// Tables depend only on the micro-tile kind, block size and element size.
/// Texture extents, mip placement and array slices only affect the base
/// address, so layouts with the same key can share these immutable tables.
fn shared_pattern(kind: usize, element_log2: u32, block_log2: u32) -> &'static SwizzlePattern {
    // Indexed by MICRO kind, block size (256 B, 4 KiB, 64 KiB), then element size.
    static PATTERNS: [[[OnceLock<SwizzlePattern>; 5]; 3]; 3] =
        [const { [const { [const { OnceLock::new() }; 5] }; 3] }; 3];
    let block_index = ((block_log2 - 8) / 4) as usize;
    PATTERNS[kind][block_index][element_log2 as usize]
        .get_or_init(|| pattern(kind, element_log2, block_log2).map(|bits| spread(&bits)))
}

/// Address XOR of the pipe and bank modes (`_T`, `_X`) of 2D and 1D
/// textures. Every address bit inside a block is the XOR of coordinate bits,
/// so an offset inside a block is the XOR of one term per coordinate bit. The
/// terms of the bits inside the block are folded into [`Layout`]'s pattern
/// tables; those of the block coordinate (the bits above the block's width
/// and height, which pick the pipe and bank) are in `bank`, and those of the
/// array slice in `slice`.
///
/// Worked out from the element offset of each coordinate bit of each mode
/// and element size. For the standard and display modes the terms
/// follow one rule, written in `xor_rule`. The depth and render target modes
/// (`64KB_Z_X`, `64KB_R_X`) follow no rule found, so their terms are kept as
/// the library gives them in `Z_X_TERMS` and `R_X_TERMS`. Series X is the
/// library's default hardware; Series S has other pipe counts and is not
/// told apart.
#[derive(Debug, PartialEq, Eq)]
struct XorTables {
    pattern: SwizzlePattern,
    /// Terms of the block's x and y, indexed by the low 4 bits of the block
    /// coordinate (a mode uses at most the low 4).
    bank: [Vec<u32>; 2],
    /// Terms of array slice bits 0..2.
    slice: [u32; 3],
}

impl XorTables {
    fn slice(&self, slice: u32) -> u32 {
        (0..3).filter(|b| (slice >> b) & 1 != 0).fold(0, |a, b| a ^ self.slice[b])
    }
}

/// Address bits one coordinate bit lands on, for x and y bits 0..15, and
/// those array slice bits 0..2 land on.
type Terms = ([u32; 16], [u32; 16], [u32; 3]);

/// The terms of the depth mode, by log2 of the element size (16-byte
/// elements are refused by the library).
const Z_X_TERMS: [([u32; 9], [u32; 9]); 4] = [
    ([0x1, 0x4, 0x10, 0x40, 0x200, 0x800, 0x1400, 0x4100, 0x8000], [0x2, 0x8, 0x20, 0x80, 0x300, 0x400, 0x3800, 0x8100, 0]),
    ([0x2, 0x8, 0x20, 0x80, 0x200, 0x800, 0x1400, 0x8100, 0], [0x4, 0x10, 0x40, 0x2000, 0x300, 0x400, 0x5800, 0x8100, 0]),
    ([0x4, 0x10, 0x40, 0x2000, 0x200, 0x800, 0x1400, 0x8100, 0], [0x8, 0x20, 0x80, 0x4000, 0x300, 0x400, 0x9800, 0x100, 0]),
    ([0x8, 0x20, 0x80, 0x4000, 0x200, 0x800, 0x1400, 0x8100, 0], [0x10, 0x40, 0x2000, 0x8000, 0x300, 0x400, 0x1800, 0x100, 0]),
];

/// The terms of the render target mode.
const R_X_TERMS: [([u32; 9], [u32; 9]); 5] = [
    ([0x1, 0x2, 0x4, 0x8, 0x200, 0x800, 0x1400, 0x4100, 0x9000], [0x10, 0x20, 0x40, 0x80, 0x300, 0x400, 0x2800, 0x8100, 0x1000]),
    ([0x2, 0x4, 0x8, 0x80, 0x200, 0x800, 0x1400, 0x8100, 0x1000], [0x10, 0x20, 0x40, 0x2000, 0x300, 0x400, 0x4800, 0x8100, 0x1000]),
    ([0x4, 0x8, 0x40, 0x2000, 0x200, 0x800, 0x1400, 0x8100, 0x1000], [0x10, 0x20, 0x80, 0x4000, 0x300, 0x400, 0x8800, 0x100, 0x1000]),
    ([0x8, 0x20, 0x40, 0x4000, 0x200, 0x800, 0x1400, 0x8100, 0x1000], [0x10, 0x80, 0x2000, 0x8000, 0x300, 0x400, 0x800, 0x100, 0x1000]),
    ([0x10, 0x40, 0x2000, 0x1000, 0x200, 0x800, 0x8400, 0x100, 0x1000], [0x20, 0x80, 0x4000, 0x8000, 0x300, 0x400, 0x800, 0x100, 0x1000]),
];

/// The rule of the standard and display modes: the plain pattern of the
/// mode, then each address bit from `first` to `last` XORed with the bit
/// `sum - bit`, which carries a coordinate bit of the block (or, past the
/// block, of the block coordinate: the pattern goes on alternating y and x).
/// The first `slices` array slice bits go to address bits 12, 11, 10 (the
/// lowest slice bit first).
fn xor_rule(display: bool, element_log2: u32, block_log2: u32, first: u32, last: u32, sum: u32, slices: u32) -> Terms {
    let axes = pattern(usize::from(display), element_log2, block_log2);
    let mut x = [0u32; 16];
    let mut y = [0u32; 16];
    for (terms, bits) in [(&mut x, &axes[0]), (&mut y, &axes[1])] {
        for (i, &bit) in bits.iter().enumerate() {
            terms[i] = 1 << bit;
        }
    }
    for bit in first..=last {
        let from = sum - bit;
        let (axis, index) = if from < block_log2 {
            let axis = usize::from(!axes[0].contains(&from));
            (axis, axes[axis].iter().position(|&b| b == from).unwrap_or(0))
        } else {
            // Past the block: y, x, y, x...
            let t = from - block_log2;
            let axis = usize::from(t.is_multiple_of(2));
            (axis, axes[axis].len() + (t / 2) as usize)
        };
        [&mut x, &mut y][axis][index] |= 1 << bit;
    }
    let mut slice = [0u32; 3];
    for (i, to) in slice.iter_mut().enumerate().take(slices as usize) {
        let bit = 12 - i as u32;
        // A slice bit that would land past the block does nothing.
        if bit < block_log2 {
            *to = 1 << bit;
        }
    }
    (x, y, slice)
}

/// Whether a thick (3D standard) texture in an XOR mode has the plain
/// pattern's addresses: the library gives them for one mip of the standard
/// modes, and adds terms that depend on where a mip lies in the slice once
/// there are more (not worked out here), and for the display modes.
fn thick_without_xor(d: &Desc) -> bool {
    d.mips == 1 && d.swizzle.standard()
}

/// The terms of a mode and element size, or `None` for a mode without any.
fn xor_terms(swizzle: Swizzle, element_log2: u32, block_log2: u32) -> Option<Terms> {
    let e = element_log2 as usize;
    let widen = |t: ([u32; 9], [u32; 9]), slice| {
        let (mut x, mut y) = ([0; 16], [0; 16]);
        x[..9].copy_from_slice(&t.0);
        y[..9].copy_from_slice(&t.1);
        (x, y, slice)
    };
    Some(match swizzle.0 {
        17 | 18 => xor_rule(swizzle.0 == 18, element_log2, block_log2, 10, 12, 25, 0),
        21 | 22 => xor_rule(swizzle.0 == 22, element_log2, block_log2, 8, 11, 23, 3),
        25 | 26 => xor_rule(swizzle.0 == 26, element_log2, block_log2, 8, 12, 25, 3),
        24 => widen(*Z_X_TERMS.get(e)?, if e == 3 { [1 << 11, 1 << 10, 1 << 9] } else { [1 << 10, 1 << 9, 0] }),
        27 => widen(*R_X_TERMS.get(e)?, [1 << 11, 1 << 10, 1 << 9]),
        _ => return None,
    })
}

/// The tables of a mode and element size for blocks of `block` elements
/// (they depend on nothing else, as for [`shared_pattern`]).
fn shared_xor(swizzle: Swizzle, element_log2: u32, block_log2: u32, block: [u32; 2]) -> Option<&'static XorTables> {
    // Indexed by mode (17, 18, 21, 22, 24, 25, 26, 27), then element size.
    static TABLES: [[OnceLock<Option<XorTables>>; 5]; 8] = [const { [const { OnceLock::new() }; 5] }; 8];
    let mode = match swizzle.0 {
        17 | 18 => swizzle.0 - 17,
        21 | 22 => swizzle.0 - 19,
        24..=27 => swizzle.0 - 20,
        _ => return None,
    } as usize;
    TABLES[mode][element_log2 as usize]
        .get_or_init(|| {
            let (x, y, slice) = xor_terms(swizzle, element_log2, block_log2)?;
            let fold = |terms: &[u32; 16], first: usize, bits: usize| -> Vec<u32> {
                (0..1usize << bits)
                    .map(|c| (0..bits).filter(|b| (c >> b) & 1 != 0).fold(0, |a, b| a ^ terms[first + b]))
                    .collect()
            };
            let bits = [block[0].trailing_zeros() as usize, block[1].trailing_zeros() as usize];
            Some(XorTables {
                pattern: [fold(&x, 0, bits[0]), fold(&y, 0, bits[1]), vec![0]],
                bank: [fold(&x, bits[0], 4), fold(&y, bits[1], 4)],
                slice,
            })
        })
        .as_ref()
}

const MAX_MIPS: u32 = 16;

/// The largest width, height and depth (or array size) accepted, in texels.
/// GFX10's image descriptors hold at most 16384 texels per side, so no
/// texture the GPU can use is refused. The bound also keeps every size
/// computed below within `u64` (and its `u32` steps), which unchecked
/// values from a title would otherwise overflow.
const MAX_EXTENT: u32 = 1 << 14;

/// 256-byte micro tile dimensions by log2 element size, 2D and 3D.
const BLOCK_256_2D: [[u32; 2]; 5] = [[16, 16], [16, 8], [8, 8], [8, 4], [4, 4]];
const BLOCK_256_3D: [[u32; 3]; 5] = [[8, 4, 8], [4, 4, 8], [4, 4, 4], [4, 2, 4], [2, 2, 4]];
const BLOCK_1K_3D: [[u32; 3]; 5] = [[16, 8, 8], [8, 8, 8], [8, 8, 4], [8, 4, 4], [4, 4, 4]];

impl Layout {
    pub fn new(desc: &Desc) -> Result<Layout, Error> {
        let d = *desc;
        let block_log2 = d.swizzle.block_log2().ok_or(Error::Invalid)?;
        let valid = (1..=MAX_EXTENT).contains(&d.width)
            && (1..=MAX_EXTENT).contains(&d.height)
            && (1..=MAX_EXTENT).contains(&d.depth)
            && (1..=MAX_MIPS).contains(&d.mips)
            && d.element_bytes.is_power_of_two()
            && d.element_bytes <= 16
            && matches!(d.block, 1 | 4)
            && d.samples.is_power_of_two()
            && d.samples <= 8
            && (d.samples == 1
                || (d.dimension == Dimension::Tex2d && d.mips == 1 && d.swizzle != Swizzle::LINEAR))
            && (d.dimension != Dimension::Tex1d || d.height == 1)
            && (d.dimension != Dimension::Tex3d
                || matches!(d.swizzle.0, 0 | 5 | 9 | 17 | 21 | 24..=27));
        if !valid {
            return Err(Error::Invalid);
        }
        if block_log2 == 0 {
            Ok(Layout::linear(d))
        } else {
            Ok(Layout::tiled(d, block_log2))
        }
    }

    /// `HwlComputeSurfaceInfoLinear`: rows aligned to 256 bytes, mips packed
    /// smallest first, a 3D texture's depth slices each hold the chain.
    fn linear(d: Desc) -> Layout {
        let bpe = u64::from(d.element_bytes);
        let align = 256 / d.element_bytes;
        let three_d = d.dimension == Dimension::Tex3d;
        let mut mips = vec![];
        let mut offset = 0;
        for i in (0..d.mips).rev() {
            let h = padded_dim(d.height, i, d.block);
            let pitch = padded_dim(d.width, i, d.block).next_multiple_of(align);
            mips.push(Mip {
                width: dim(d.width, i, d.block),
                height: dim(d.height, i, d.block),
                depth: if three_d { dim(d.depth, i, 1) } else { 1 },
                pitch,
                rows: h,
                depth_pitch: if three_d { d.depth } else { 1 },
                offset,
                tail: None,
            });
            offset += u64::from(pitch) * u64::from(h) * bpe;
        }
        mips.reverse();
        Layout {
            desc: d,
            block: [align, 1, 1],
            thick: false,
            slices: d.depth,
            slice_size: offset,
            size: offset * u64::from(d.depth),
            alignment: 256,
            first_tail_mip: d.mips,
            mips,
            pattern: &EMPTY_PATTERN,
            xor: None,
        }
    }

    fn tiled(d: Desc, block_log2: u32) -> Layout {
        let element_log2 = d.element_bytes.trailing_zeros();
        let bpe = u64::from(d.element_bytes);
        let block_bytes = 1u64 << block_log2;
        let thick = d.dimension == Dimension::Tex3d && (d.swizzle.standard() || d.swizzle.display());
        let block = if thick {
            // ComputeThickBlockDimension
            let amp = (block_log2 - 10) / 3;
            let rest = (block_log2 - 10) % 3;
            let b = BLOCK_1K_3D[element_log2 as usize];
            [b[0] << amp, b[1] << (amp + rest / 2), b[2] << (amp + u32::from(rest != 0))]
        } else {
            // ComputeThinBlockDimension
            let samples_log2 = d.samples.trailing_zeros();
            let elements_log2 = block_log2 - element_log2 - samples_log2;
            let wide = samples_log2 & 1 == 0 || block_log2 & 1 != 0;
            let w = (elements_log2 + u32::from(wide)) / 2;
            [1 << w, 1 << (elements_log2 - w), 1]
        };
        let slices = d.depth.next_multiple_of(block[2]);
        let three_d = d.dimension == Dimension::Tex3d;
        // Mip depths placed by a thick layout (thin ones store depth as
        // slices).
        let mip_depth = |i: u32| if thick { padded_dim(d.depth, i, 1) } else { 1 };
        let depth_of = |i: u32| if three_d { dim(d.depth, i, 1) } else { 1 };
        let (width, height) = (|i| dim(d.width, i, d.block), |i| dim(d.height, i, d.block));
        let padded = |i| (padded_dim(d.width, i, d.block), padded_dim(d.height, i, d.block));
        let mut mips = Vec::with_capacity(d.mips as usize);
        let mut first_tail_mip = d.mips;
        let mut slice_size = 0u64;
        if d.mips == 1 {
            mips.push(Mip {
                width: width(0),
                height: height(0),
                depth: depth_of(0),
                pitch: width(0).next_multiple_of(block[0]),
                rows: height(0).next_multiple_of(block[1]),
                depth_pitch: if three_d { slices } else { 1 },
                offset: 0,
                tail: None,
            });
            slice_size = u64::from(mips[0].pitch)
                * u64::from(mips[0].rows)
                * bpe
                * u64::from(d.samples);
        } else {
            // GetMipTailDim: the largest mip the tail takes.
            let mut tail_max = block;
            if thick {
                match block_log2 % 3 {
                    0 => tail_max[1] >>= 1,
                    1 => tail_max[0] >>= 1,
                    _ => tail_max[2] >>= 1,
                }
            } else {
                tail_max[0] >>= 1;
            }
            // GetMaxNumMipsInTail; 256-byte blocks have no tail
            // (`ComputeSurfaceInfoMicroTiled`).
            let effective = if thick {
                block_log2 - (block_log2 - 8) / 3
            } else {
                block_log2
            };
            let max_in_tail = match effective {
                8 => 0,
                9..=11 => 1 + (1 << (effective - 9)),
                _ => effective - 4,
            };
            // dsMipmapHtileFix: 8- and 16-bit depth enter the tail as 32-bit.
            let mut fixed = tail_max;
            if d.swizzle.z_order() && element_log2 <= 1 {
                let b = BLOCK_256_2D[element_log2 as usize];
                fixed[0] /= b[0] / BLOCK_256_2D[2][0];
                fixed[1] /= b[1] / BLOCK_256_2D[2][1];
            }
            let mut sizes = vec![];
            for i in 0..d.mips {
                let (w, h) = padded(i);
                if w <= fixed[0] && h <= fixed[1] && d.mips - i <= max_in_tail {
                    first_tail_mip = i;
                    slice_size += block_bytes / u64::from(block[2]);
                    break;
                }
                let pitch = w.next_multiple_of(block[0]);
                let rows = h.next_multiple_of(block[1]);
                let depth = mip_depth(i).next_multiple_of(block[2]);
                let one = u64::from(pitch) * u64::from(rows) * bpe;
                slice_size += one;
                sizes.push(one * u64::from(block[2]));
                mips.push(Mip {
                    width: width(i),
                    height: height(i),
                    depth: depth_of(i),
                    pitch,
                    rows,
                    depth_pitch: if three_d { depth } else { 1 },
                    offset: 0,
                    tail: None,
                });
            }
            // Standard mips from the smallest up, after the tail block.
            let mut offset = if first_tail_mip < d.mips {
                block_bytes
            } else {
                0
            };
            for i in (0..first_tail_mip as usize).rev() {
                mips[i].offset = offset;
                offset += sizes[i];
            }
            let micro = if thick {
                let b = BLOCK_256_3D[element_log2 as usize];
                [b[0], b[1]]
            } else {
                BLOCK_256_2D[element_log2 as usize]
            };
            let (mut pitch, mut rows) = (tail_max[0], tail_max[1]);
            for i in first_tail_mip..d.mips {
                let m = max_in_tail - 1 - (i - first_tail_mip);
                let offset = if m > 6 { 16 << m } else { m << 8 };
                // Address bits 8.. of the offset, odd ones x, even ones y.
                let bits = |from: u32| (0..6).map(|b| ((offset >> (from + 2 * b)) & 1) << b).sum();
                let (mut x, mut y): (u32, u32) = (bits(9), bits(8));
                if block_log2 & 1 != 0 {
                    std::mem::swap(&mut x, &mut y);
                    if element_log2 & 1 != 0 {
                        y = (y << 1) | (x & 1);
                        x >>= 1;
                    }
                }
                mips.push(Mip {
                    width: width(i),
                    height: height(i),
                    depth: depth_of(i),
                    pitch,
                    rows,
                    depth_pitch: if thick {
                        mip_depth(i).next_multiple_of(BLOCK_256_3D[element_log2 as usize][2])
                    } else {
                        1
                    },
                    offset: 0,
                    tail: Some(Tail {
                        offset,
                        x: x * micro[0],
                        y: y * micro[1],
                    }),
                });
                pitch = (pitch >> 1).max(micro[0]);
                rows = (rows >> 1).max(micro[1]);
            }
        }
        // Thick layouts store each depth slab's chain together.
        let slab = if thick { u64::from(block[2]) } else { 1 };
        let slice_size = slice_size * slab;
        let slices = slices / block[2];
        // XOR modes are addressed for 2D and 1D single-sampled textures.
        let xor = if d.swizzle.xor() && !thick && d.samples == 1 {
            shared_xor(d.swizzle, element_log2, block_log2, [block[0], block[1]])
        } else {
            None
        };
        let pattern = if let Some(xor) = xor {
            &xor.pattern
        } else if d.samples == 1 && (!d.swizzle.xor() || thick && thick_without_xor(&d)) {
            let kind = if thick {
                2
            } else {
                usize::from(d.swizzle.display())
            };
            shared_pattern(kind, element_log2, block_log2)
        } else {
            &EMPTY_PATTERN
        };
        Layout {
            desc: d,
            block,
            thick,
            slices,
            slice_size,
            size: slice_size * u64::from(slices),
            alignment: block_bytes,
            first_tail_mip,
            mips,
            pattern,
            xor,
        }
    }

    /// Whether [`Layout::offset`] and the copies work for this layout:
    /// linear, the modes without pipe or bank XOR, and the XOR modes of 2D
    /// and 1D textures (Series X's pipe and bank configuration), all
    /// single-sampled.
    ///
    /// shortcut: no addressing for MSAA, 3D textures in the XOR modes, and
    /// `4KB_R_X` (which the console's library refuses); a title copies into
    /// or out of those only when it reads a target on the CPU, which the
    /// water maps are not.
    pub fn addressable(&self) -> bool {
        self.desc.swizzle == Swizzle::LINEAR || !self.pattern[0].is_empty()
    }

    /// The slice and the depth inside it for `z` (an array slice or a 3D
    /// depth slice).
    fn split(&self, z: u32) -> (u32, u32) {
        if self.thick {
            (z / self.block[2], z % self.block[2])
        } else {
            (z, 0)
        }
    }

    /// Byte offset of element (`x`, `y`) of mip `mip` in array slice or
    /// depth slice `z`. Coordinates must lie inside the mip.
    pub fn offset(&self, mip: u32, x: u32, y: u32, z: u32) -> Result<u64, Error> {
        let m = self.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = if self.desc.dimension == Dimension::Tex3d {
            m.depth
        } else {
            self.slices
        };
        let inside = x < m.width && y < m.height && z < depth;
        if !inside || !self.addressable() {
            return Err(if inside {
                Error::Unsupported
            } else {
                Error::Invalid
            });
        }
        let (slice, z) = self.split(z);
        let base = u64::from(slice) * self.slice_size + m.offset;
        if self.desc.swizzle == Swizzle::LINEAR {
            let row = u64::from(y) * u64::from(m.pitch) + u64::from(x);
            return Ok(base + row * u64::from(self.desc.element_bytes));
        }
        Ok(base + self.join(self.row(m, y, z), self.column(m, x), slice))
    }

    /// An address from its row and column parts. Both carry their block in
    /// the bits from the block size up and the offset inside it below; the
    /// offsets are XORed in the XOR modes (the terms of the column's and the
    /// row's block coordinates may land on the same bits), else they never
    /// share a bit and the sum is the same.
    fn join(&self, row: u64, column: u64, slice: u32) -> u64 {
        let Some(xor) = self.xor else {
            return row + column;
        };
        let inside = self.alignment - 1;
        ((row | inside) ^ inside) + ((column | inside) ^ inside)
            + ((row ^ column ^ u64::from(xor.slice(slice))) & inside)
    }

    /// The part of an address that depends on the row (and depth in a
    /// thick block).
    fn row(&self, m: &Mip, y: u32, z: u32) -> u64 {
        let [bw, bh, _] = self.block;
        let log2 = self.alignment.trailing_zeros();
        // In the tail the pattern of the shifted position gives the mip's
        // offset inside the tail block.
        let y = y + m.tail.map_or(0, |t| t.y);
        let blocks = u64::from(y / bh) * u64::from(m.pitch / bw);
        let bank = self.xor.map_or(0, |xor| xor.bank[1][((y / bh) & 15) as usize]);
        (blocks << log2)
            + u64::from((self.pattern[1][(y % bh) as usize] | self.pattern[2][z as usize]) ^ bank)
    }

    /// The part of an address that depends on the column.
    fn column(&self, m: &Mip, x: u32) -> u64 {
        let bw = self.block[0];
        let x = x + m.tail.map_or(0, |t| t.x);
        let bank = self.xor.map_or(0, |xor| xor.bank[0][((x / bw) & 15) as usize]);
        (u64::from(x / bw) << self.alignment.trailing_zeros())
            + u64::from(self.pattern[0][(x % bw) as usize] ^ bank)
    }

    /// Depth slices a subresource of mip `mip` covers: the mip's depth for
    /// 3D textures, else 1 (one array slice).
    pub fn subresource_depth(&self, mip: u32) -> u32 {
        self.mips.get(mip as usize).map_or(0, |m| m.depth)
    }

    /// The bytes from the texture's start that mip `first` and the smaller
    /// ones take: the smaller a mip, the nearer the start it lies, so a
    /// title that streams textures has memory for the smaller mips only and
    /// another texture right behind them. All of the layout where slices
    /// follow each other (each holds its whole chain).
    pub fn bytes_from(&self, first: u32) -> u64 {
        let whole = first == 0
            || self.slices != 1
            || self.thick
            || self.desc.dimension == Dimension::Tex3d
            || self.desc.samples != 1
            || first >= self.desc.mips;
        if whole {
            return self.size;
        }
        self.mips[first as usize..]
            .iter()
            .map(|m| match m.tail {
                Some(_) => self.alignment,
                None => m.offset + u64::from(m.pitch) * u64::from(m.rows) * u64::from(self.desc.element_bytes),
            })
            .max()
            .unwrap_or(self.size)
            .min(self.size)
    }

    /// Copies one subresource out of tiled memory (the whole texture,
    /// [`Layout::size`] bytes, or the [`Layout::bytes_from`] of the mip)
    /// into linear rows: mip `mip` of array slice
    /// `slice` (3D: every depth slice of the mip, `slice` 0). Rows are
    /// `row_pitch` bytes apart, depth slices `depth_pitch`.
    pub fn detile(
        &self,
        tiled: &[u8],
        mip: u32,
        slice: u32,
        linear: &mut [u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk::<true>(tiled, linear, mip, slice, row_pitch, depth_pitch)
    }

    /// The reverse of [`Layout::detile`]: linear rows into tiled memory.
    pub fn tile(
        &self,
        tiled: &mut [u8],
        mip: u32,
        slice: u32,
        linear: &[u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk::<false>(linear, tiled, mip, slice, row_pitch, depth_pitch)
    }

    /// Copies contiguous runs in one direction between the two layouts.
    #[allow(clippy::too_many_arguments)]
    fn walk<const DETILE: bool>(
        &self,
        src: &[u8],
        dst: &mut [u8],
        mip: u32,
        slice: u32,
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        // VICTORY_TEXTURE_MACRO_WALK=1: visit thin non-XOR macro blocks in
        // cache-line strips. Off by default until the copy throughput is measured.
        static MACRO: OnceLock<bool> = OnceLock::new();
        let macro_walk = *MACRO.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_MACRO_WALK").is_some_and(|v| v == "1"));
        self.walk_with::<DETILE>(src, dst, mip, slice, row_pitch, depth_pitch, macro_walk)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_with<const DETILE: bool>(
        &self,
        src: &[u8],
        dst: &mut [u8],
        mip: u32,
        slice: u32,
        row_pitch: usize,
        depth_pitch: usize,
        macro_walk: bool,
    ) -> Result<(), Error> {
        let m = self.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = m.depth;
        let first = if self.desc.dimension == Dimension::Tex3d {
            if slice != 0 {
                return Err(Error::Invalid);
            }
            0
        } else {
            slice
        };
        if first >= self.slices {
            return Err(Error::Invalid);
        }
        if !self.addressable() {
            return Err(Error::Unsupported);
        }
        let n = self.desc.element_bytes as usize;
        let bytes = m.width as usize * n;
        let slice_bytes = (m.height as usize - 1)
            .checked_mul(row_pitch)
            .and_then(|offset| offset.checked_add(bytes))
            .ok_or(Error::TooSmall)?;

        // Multiple depth slices must not overwrite each other.
        if depth > 1 && depth_pitch < slice_bytes {
            return Err(Error::TooSmall);
        }

        let need = (depth as usize - 1)
            .checked_mul(depth_pitch)
            .and_then(|offset| offset.checked_add(slice_bytes))
            .ok_or(Error::TooSmall)?;
        let (tiled_len, linear_len) = if DETILE {
            (src.len(), dst.len())
        } else {
            (dst.len(), src.len())
        };
        let tiled_need = if DETILE { self.bytes_from(mip) } else { self.size };
        if tiled_len < tiled_need as usize || linear_len < need || row_pitch < bytes {
            return Err(Error::TooSmall);
        }
        if self.xor.is_some() {
            // The XOR terms of the block coordinates make a row's runs
            // depend on the row, so each element goes to its own address.
            let columns: Vec<u64> = (0..m.width).map(|x| self.column(m, x)).collect();
            for z in 0..depth {
                let (s, inner) = self.split(first + z);
                let base = u64::from(s) * self.slice_size + m.offset;
                for y in 0..m.height {
                    let linear_row = z as usize * depth_pitch + y as usize * row_pitch;
                    let row = self.row(m, y, inner);
                    for (x, &column) in columns.iter().enumerate() {
                        let tiled = base + self.join(row, column, s);
                        copy_run::<DETILE>(src, dst, tiled as usize, linear_row + x * n, n);
                    }
                }
            }
            return Ok(());
        }
        let linear = self.desc.swizzle == Swizzle::LINEAR;
        if macro_walk && !linear && self.strip_walk::<DETILE>(src, dst, m, first, row_pitch) {
            return Ok(());
        }
        // The row and depth contribute one common base to every column, so
        // the same contiguous runs repeat on every row, including mip tails.
        let mut runs = Vec::new();
        if !linear {
            let mut first_linear = 0;
            let mut first_tiled = self.column(m, 0) as usize;
            for x in 1..m.width {
                let offset = self.column(m, x) as usize;
                let at = x as usize * n;
                if offset != first_tiled + (at - first_linear) {
                    runs.push((first_tiled, first_linear, at - first_linear));
                    first_tiled = offset;
                    first_linear = at;
                }
            }
            runs.push((first_tiled, first_linear, bytes - first_linear));
        }
        // A mip can end partway through the last run. Check the other runs
        // once so each row can copy them as fixed-size chunks.
        let (body, last) = runs.split_at(runs.len().saturating_sub(1));
        let chunk_size = body.first().map(|run| run.2).filter(|&size| {
            body.iter()
                .all(|&(offset, _, len)| len == size && offset.is_multiple_of(size))
        });
        // Rows `y0..y1` of depth slice `z`; `dst` starts at byte `at` of the linear image.
        let rows = |dst: &mut [u8], at: usize, z: u32, y0: u32, y1: u32| {
            let (s, inner) = self.split(first + z);
            let base = u64::from(s) * self.slice_size + m.offset;
            for y in y0..y1 {
                let linear_row = z as usize * depth_pitch + y as usize * row_pitch - at;
                if linear {
                    let tiled_row = base + u64::from(y) * u64::from(m.pitch) * n as u64;
                    copy_run::<DETILE>(src, dst, tiled_row as usize, linear_row, bytes);
                } else {
                    let tiled_row = (base + self.row(m, y, inner)) as usize;
                    match chunk_size {
                        Some(8) if tiled_row.is_multiple_of(8) => {
                            copy_runs::<8, DETILE>(src, dst, body, tiled_row, linear_row)
                        }
                        Some(16) if tiled_row.is_multiple_of(16) => {
                            copy_runs::<16, DETILE>(src, dst, body, tiled_row, linear_row)
                        }
                        Some(32) if tiled_row.is_multiple_of(32) => {
                            copy_runs::<32, DETILE>(src, dst, body, tiled_row, linear_row)
                        }
                        _ => copy_runs::<0, DETILE>(src, dst, body, tiled_row, linear_row),
                    }
                    copy_runs::<0, DETILE>(src, dst, last, tiled_row, linear_row);
                }
            }
        };
        // Large levels are detiled in row bands on helper threads (from VODKA bcda79b,
        // GPL-3.0-or-later; larpcity/larp#3635). Only the plain walk: `tile`, the XOR walk, the
        // macro strips and the mip tails stay serial. The bands are disjoint pieces of `dst`
        // carved by `split_at_mut` (a row of a band starts at or after the end of the one before:
        // `row_pitch >= bytes` and, past one slice, `depth_pitch >= slice_bytes`, both checked
        // above), each is only written, and the bytes are those the serial walk writes.
        let wanted = if DETILE && detile_threads() > 1 {
            let total = depth as usize * m.height as usize * bytes;
            let cap = detile_threads()
                .min(total / DETILE_PER_THREAD)
                .min(m.height as usize * depth as usize / 8);
            if total >= DETILE_MIN_BYTES { cap } else { 1 }
        } else {
            1
        };
        let helpers = if wanted > 1 { Helpers::take(wanted - 1) } else { Helpers(0) };
        let threads = helpers.0 + 1;
        if threads == 1 {
            for z in 0..depth {
                rows(&mut *dst, 0, z, 0, m.height);
            }
            return Ok(());
        }
        // Units in destination order: (z, y0, y1) with its byte range in `dst`.
        let band = (m.height as usize).div_ceil(threads) as u32;
        let mut units = Vec::new();
        let mut rest = &mut *dst;
        let mut used = 0usize;
        for z in 0..depth {
            let mut y0 = 0;
            while y0 < m.height {
                let y1 = (y0 + band).min(m.height);
                let from = z as usize * depth_pitch + y0 as usize * row_pitch;
                let to = z as usize * depth_pitch + (y1 as usize - 1) * row_pitch + bytes;
                debug_assert!(from >= used && to > from);
                let (skip, tail) = std::mem::take(&mut rest).split_at_mut(from - used);
                let _ = skip;
                let (piece, tail) = tail.split_at_mut(to - from);
                rest = tail;
                used = to;
                units.push((piece, from, z, y0, y1));
                y0 = y1;
            }
        }
        // The threads draw bands from one list, and the caller draws until it is empty: a helper that
        // Windows refuses to start (no commit left) costs time, not a band and not a panic.
        let units = std::sync::Mutex::new(units.into_iter());
        let work = || {
            loop {
                let unit = units.lock().unwrap_or_else(|e| e.into_inner()).next();
                let Some((piece, at, z, y0, y1)) = unit else { break };
                rows(piece, at, z, y0, y1);
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..threads {
                if std::thread::Builder::new().name("victory-detile".into()).spawn_scoped(scope, work).is_err() {
                    break;
                }
            }
            work();
        });
        drop(helpers);
        Ok(())
    }

    /// The thin patterns whose four 16-byte rows occupy a single cache
    /// line, as in LARP bc0ba8de. Prove the strip from the shared pattern,
    /// not the swizzle number; other patterns, edges, tails and volumes use
    /// the original walk. No extra hop: move the same bytes between the
    /// caller's tiled and linear buffers, only in a different order.
    fn strip_walk<const DETILE: bool>(&self, src: &[u8], dst: &mut [u8], m: &Mip, slice: u32, row_pitch: usize) -> bool {
        let [bw, bh, _] = self.block;
        let n = self.desc.element_bytes as usize;
        if self.xor.is_some() || self.thick || self.desc.dimension == Dimension::Tex3d || self.desc.samples != 1
            || m.tail.is_some() || m.width < bw * 2 || !m.width.is_multiple_of(bw)
            || !m.height.is_multiple_of(4) || !bh.is_multiple_of(4)
        {
            return false;
        }
        let run = 16 / n;
        let [xs, ys, _] = self.pattern;
        if xs.len() != bw as usize || ys.len() != bh as usize || !xs.len().is_multiple_of(run)
            || !xs.chunks_exact(run).all(|x| x[0].is_multiple_of(64)
                && x.iter().enumerate().all(|(i, &at)| at == x[0] + (i * n) as u32))
            || !ys.as_chunks::<4>().0.iter().all(|y| y[0].is_multiple_of(64)
                && y.iter().enumerate().all(|(i, &at)| at == y[0] + (i * 16) as u32))
        {
            return false;
        }
        let base = u64::from(slice) * self.slice_size + m.offset;
        if !base.is_multiple_of(64) {
            return false;
        }
        let block_row = m.pitch / bw;
        let width = bw as usize * n;
        for by in (0..m.height).step_by(bh as usize) {
            let height = (m.height - by).min(bh);
            for bx in 0..m.width / bw {
                let block = base + (u64::from(by / bh) * u64::from(block_row) + u64::from(bx)) * self.alignment;
                let linear_x = bx as usize * width;
                for y in (0..height as usize).step_by(4) {
                    let linear = (by as usize + y) * row_pitch + linear_x;
                    copy_strip_4x16::<DETILE>(src, dst, (block + u64::from(ys[y])) as usize, linear, row_pitch, width, xs, run);
                }
            }
        }
        true
    }
}

/// Levels below this many bytes of linear output are detiled on the calling thread.
const DETILE_MIN_BYTES: usize = 16 << 20;
/// Each helper must have at least this much to do (a spawn costs some 50-100 us).
const DETILE_PER_THREAD: usize = 2 << 20;
/// Helper threads running across the whole process at once.
const DETILE_HELPERS: usize = 3;
static DETILE_HELPERS_BUSY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Threads one large detile may use, itself included (`VICTORY_DETILE_THREADS`: on by default at
/// up to 4; `0` or `1` detiles on the calling thread, as before; another number is the cap).
fn detile_threads() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| match std::env::var("VICTORY_DETILE_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(n) => n.min(8),
        None => std::thread::available_parallelism().map_or(1, |n| n.get()).min(4),
    })
}

/// Helper threads taken from the process-wide budget; given back on drop.
struct Helpers(usize);

impl Helpers {
    fn take(want: usize) -> Helpers {
        use std::sync::atomic::Ordering::Relaxed;
        let mut now = DETILE_HELPERS_BUSY.load(Relaxed);
        loop {
            let n = want.min(DETILE_HELPERS.saturating_sub(now));
            if n == 0 {
                return Helpers(0);
            }
            match DETILE_HELPERS_BUSY.compare_exchange_weak(now, now + n, Relaxed, Relaxed) {
                Ok(_) => return Helpers(n),
                Err(seen) => now = seen,
            }
        }
    }
}

impl Drop for Helpers {
    fn drop(&mut self) {
        DETILE_HELPERS_BUSY.fetch_sub(self.0, std::sync::atomic::Ordering::Relaxed);
    }
}

/// One tiled cache line per column run, directly scattered/gathered into
/// four linear rows. A short final row needs only its active bytes.
#[allow(clippy::too_many_arguments)]
fn copy_strip_4x16<const DETILE: bool>(
    src: &[u8], dst: &mut [u8], tiled: usize, linear: usize, pitch: usize, width: usize, xs: &[u32], run: usize,
) {
    let lines = xs.iter().step_by(run).map(|&x| (tiled + x as usize) / 64);
    if DETILE {
        let tile = src.as_chunks::<64>().0;
        let (r0, rest) = dst[linear..].split_at_mut(pitch);
        let (r1, rest) = rest.split_at_mut(pitch);
        let (r2, r3) = rest.split_at_mut(pitch);
        let d0 = r0[..width].as_chunks_mut::<16>().0;
        let d1 = r1[..width].as_chunks_mut::<16>().0;
        let d2 = r2[..width].as_chunks_mut::<16>().0;
        let d3 = r3[..width].as_chunks_mut::<16>().0;
        for (i, line) in lines.enumerate() {
            let chunks = tile[line].as_chunks::<16>().0;
            (d0[i], d1[i], d2[i], d3[i]) = (chunks[0], chunks[1], chunks[2], chunks[3]);
        }
    } else {
        let tile = dst.as_chunks_mut::<64>().0;
        let s0 = src[linear..][..width].as_chunks::<16>().0;
        let s1 = src[linear + pitch..][..width].as_chunks::<16>().0;
        let s2 = src[linear + 2 * pitch..][..width].as_chunks::<16>().0;
        let s3 = src[linear + 3 * pitch..][..width].as_chunks::<16>().0;
        for (i, line) in lines.enumerate() {
            let chunks = tile[line].as_chunks_mut::<16>().0;
            (chunks[0], chunks[1], chunks[2], chunks[3]) = (s0[i], s1[i], s2[i], s3[i]);
        }
    }
}

fn copy_run<const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    tiled: usize,
    linear: usize,
    len: usize,
) {
    let (from, to) = if DETILE {
        (tiled, linear)
    } else {
        (linear, tiled)
    };
    dst[to..][..len].copy_from_slice(&src[from..][..len]);
}

/// A row of equal runs is contiguous in linear memory. Treat it as a
/// slice of arrays so only the tiled chunk needs a bounds check per copy.
/// Use the byte ranges for irregular runs and the last run of each row.
fn copy_runs<const N: usize, const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    runs: &[(usize, usize, usize)],
    tiled_row: usize,
    linear_row: usize,
) {
    if N == 0 {
        for &(tiled, linear, len) in runs {
            copy_run::<DETILE>(src, dst, tiled_row + tiled, linear_row + linear, len);
        }
    } else if DETILE {
        let tiled = src.as_chunks::<N>().0;
        let linear = dst[linear_row..][..runs.len() * N].as_chunks_mut::<N>().0;
        for (out, &(offset, ..)) in linear.iter_mut().zip(runs) {
            *out = tiled[(tiled_row + offset) / N];
        }
    } else {
        let tiled = dst.as_chunks_mut::<N>().0;
        let linear = src[linear_row..][..runs.len() * N].as_chunks::<N>().0;
        for (input, &(offset, ..)) in linear.iter().zip(runs) {
            tiled[(tiled_row + offset) / N] = *input;
        }
    }
}

/// What a DXGI format stores per element: bytes, texels per element side
/// (4 for block compression), and whether its stencil is a second plane
/// (the GPU keeps depth and stencil apart).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub bytes: u32,
    pub block: u32,
    pub stencil: bool,
}

/// By DXGI format number. `None` for 96-bit, 1-bit, packed 4:2:2 and video
/// formats.
///
/// The console-only colour formats lay out as the PC format of their
/// element size: 116 and 117 (10-bit floats with 2-bit alpha), 189 (signed
/// 10-bit colour with 2-bit alpha) and 191 (24 and 8 bits) as R10G10B10A2
/// (24), one plane of 4 bytes; 190 (two 4-bit channels) as R8 (61). The
/// console's layout library gave each of them the
/// very layout of that format in all 9,620 2D descriptions both accepted
/// (sizes 1 to 4096, every swizzle mode, mips, arrays, target and unordered
/// flags), except R4G4 as a render target (680 cases): there R8 has more
/// bytes, the library's metadata for a compressible target, which our
/// layouts do not model for any format (2026-11-28, probe `fmts` of the
/// xglayout harness, outside the repository). Before, these three had no
/// layout and their textures no upload.
///
/// shortcut: those formats have no layout here; add them when a title uses
/// one.
pub fn format(dxgi: u32) -> Option<Format> {
    let (bytes, block, stencil) = match dxgi {
        1..=4 => (16, 1, false),
        9..=18 => (8, 1, false),
        19..=22 | 44..=47 => (4, 1, true),
        23..=43 | 67 | 87..=93 | 116 | 117 | 189 | 191 => (4, 1, false),
        48..=59 | 85 | 86 | 115 => (2, 1, false),
        118..=120 => (2, 1, true),
        60..=65 | 190 => (1, 1, false),
        70..=72 | 79..=81 => (8, 4, false),
        73..=78 | 82..=84 | 94..=99 => (16, 4, false),
        _ => return None,
    };
    Some(Format {
        bytes,
        block,
        stencil,
    })
}

/// D3D12 resource flags the console's layout library weighs when it picks a
/// swizzle mode (the others, such as denying compression, change nothing in
/// the pick).
pub const ALLOW_RENDER_TARGET: u32 = 0x1;
pub const ALLOW_DEPTH_STENCIL: u32 = 0x2;
pub const ALLOW_UNORDERED_ACCESS: u32 = 0x4;
/// The console's flag that allows colour compression (DCC).
pub const ALLOW_DCC: u32 = 0x40_0000;

/// What a caller asks of [`suggest`] besides the texture's shape and use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Ask {
    /// The description's layout is the "64 KiB undefined swizzle" one (a
    /// reserved or tiled resource).
    pub tiled: bool,
    /// The caller asked to save memory rather than for speed.
    pub small: bool,
}

/// The swizzle mode the console's layout library suggests for a texture
/// (`XGSuggestSwizzleMode`, and what a description with layout 0 gets).
///
/// Worked out over some 760k descriptions: it
/// does not weigh padded sizes the way addrlib's preferred-mode search
/// does, it follows the use, in this order:
/// - depth: `64KB_Z_X`, whatever else is asked, 1D included;
/// - DCC allowed on a render target or UAV: `64KB_R_X`, even 1D, tiled or
///   asked to save memory;
/// - any other 1D: linear;
/// - tiled: `64KB_D`;
/// - a 3D render target: `64KB_R_X`, even asked to save memory;
/// - asked to save memory, or any other 3D texture: `4KB_S`;
/// - a render target: `64KB_R_X`;
/// - a UAV: `64KB_R_X` once its first mip holds more than 64 KiB of
///   elements, else `4KB_S_X`;
/// - anything else: `4KB_S`, at any size.
///
/// Array size, mip count, samples and the description's own layout field
/// (other than tiled) do not move it.
pub fn suggest(
    dimension: Dimension,
    width: u32,
    height: u32,
    dxgi: u32,
    flags: u32,
    ask: Ask,
) -> Swizzle {
    let target = flags & ALLOW_RENDER_TARGET != 0;
    let uav = flags & ALLOW_UNORDERED_ACCESS != 0;
    let three_d = dimension == Dimension::Tex3d;
    if flags & ALLOW_DEPTH_STENCIL != 0 {
        Swizzle::SW_64KB_Z_X
    } else if flags & ALLOW_DCC != 0 && (target || uav) {
        Swizzle::SW_64KB_R_X
    } else if dimension == Dimension::Tex1d {
        Swizzle::LINEAR
    } else if ask.tiled {
        Swizzle::SW_64KB_D
    } else if three_d && target {
        Swizzle::SW_64KB_R_X
    } else if ask.small || three_d {
        Swizzle::SW_4KB_S
    } else if target {
        Swizzle::SW_64KB_R_X
    } else if uav {
        // The size of an element as the DXGI format has it: the 32-bit
        // depth with 8-bit stencil family counts 8 bytes here, though its
        // depth plane holds 4.
        let (bytes, block) = match dxgi {
            19..=22 => (8, 1),
            // The 96-bit formats, which `format` has no layout for.
            5..=8 => (12, 1),
            _ => format(dxgi).map_or((0, 1), |f| (f.bytes, f.block)),
        };
        // Block-compressed sizes count texels at the format's bits per
        // texel, not whole blocks (28/11, a random sample of 480k).
        let size = u64::from(width) * u64::from(height) * u64::from(bytes)
            / (u64::from(block) * u64::from(block));
        if size > 64 << 10 {
            Swizzle::SW_64KB_R_X
        } else {
            Swizzle::SW_4KB_S_X
        }
    } else {
        Swizzle::SW_4KB_S
    }
}

/// Whether the console's layout library makes a texture of this
/// description and use (`flags` as for [`suggest`]); `tiled` for the 64 KiB
/// undefined layout. It refuses more than [`Texture::new`], which places
/// any texture the GPU could address:
/// - 1D only linear, `64KB_Z_X` or `64KB_R_X`, and no block compression;
/// - `4KB_R_X` never;
/// - `64KB_Z_X` only for elements of 8 bytes or less, not block-compressed;
/// - multisampled only in `64KB_Z_X` or `64KB_R_X`;
/// - 2D depth allowed as depth, with one mip, only in `64KB_Z_X` (with
///   more mips, or 1D or 3D, it takes any mode the rest allows);
/// - a 2D or 3D depth-stencil format (two planes) not in the tiled layout.
///
/// Only refusals seen on uses the title makes are here: refusing what the
/// console makes would fail the title, letting through what it refuses
/// costs nothing. The VAR modes (12-15, 28-31), which the library takes
/// for some descriptions, have no layout here and stay refused.
pub fn accepts(desc: &TextureDesc, flags: u32, tiled: bool) -> bool {
    let Some(f) = format(desc.format) else {
        return false;
    };
    let mode = desc.swizzle;
    let line_modes = [Swizzle::LINEAR, Swizzle::SW_64KB_Z_X, Swizzle::SW_64KB_R_X];
    if desc.dimension == Dimension::Tex1d && (!line_modes.contains(&mode) || f.block != 1) {
        return false;
    }
    if mode == Swizzle::SW_4KB_R_X {
        return false;
    }
    if mode == Swizzle::SW_64KB_Z_X && (f.bytes > 8 || f.block != 1) {
        return false;
    }
    if desc.samples > 1 && !matches!(mode, Swizzle::SW_64KB_Z_X | Swizzle::SW_64KB_R_X) {
        return false;
    }
    let one_mip = desc.mips == 1 || desc.mips == 0 && desc.width.max(desc.height) <= 1;
    let depth = flags & ALLOW_DEPTH_STENCIL != 0 && desc.dimension == Dimension::Tex2d;
    if depth && one_mip && mode != Swizzle::SW_64KB_Z_X {
        return false;
    }
    !(tiled && f.stencil && desc.dimension != Dimension::Tex1d)
}

/// A texture as the console allocates it: a D3D12-style description with
/// a swizzle mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureDesc {
    pub dimension: Dimension,
    /// In texels.
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture, else the array size.
    pub depth_or_array: u32,
    /// 0: the full chain.
    pub mips: u32,
    /// DXGI format number.
    pub format: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    /// From the start of the texture.
    pub offset: u64,
    pub stencil: bool,
    pub layout: Layout,
}

/// Every data plane of a texture (depth, then stencil), placed one after
/// the other.
///
/// shortcut: no compression metadata planes (HTILE, CMASK, FMASK, DCC);
/// the console adds them to render targets and depth buffers unless the
/// description denies them, so those are smaller here than on the console.
/// The host GPU renders them, so nothing reads that memory; add the planes
/// if a title sizes a pool from console sizes and runs out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Texture {
    pub planes: Vec<Plane>,
    pub size: u64,
    pub alignment: u64,
}

impl Texture {
    pub fn new(desc: &TextureDesc) -> Result<Texture, Error> {
        let f = format(desc.format).ok_or(Error::Invalid)?;
        let depth3d = if desc.dimension == Dimension::Tex3d {
            desc.depth_or_array
        } else {
            1
        };
        let mips = match desc.mips {
            0 => 32 - desc.width.max(desc.height).max(depth3d).max(1).leading_zeros(),
            n => n,
        };
        let plane = |bytes| Desc {
            dimension: desc.dimension,
            width: desc.width,
            height: desc.height,
            depth: desc.depth_or_array,
            mips,
            element_bytes: bytes,
            block: f.block,
            samples: desc.samples.max(1),
            swizzle: desc.swizzle,
        };
        let mut planes = vec![Plane {
            offset: 0,
            stencil: false,
            layout: Layout::new(&plane(f.bytes))?,
        }];
        if f.stencil {
            let layout = Layout::new(&plane(1))?;
            let offset = planes[0].layout.size.next_multiple_of(layout.alignment);
            planes.push(Plane {
                offset,
                stencil: true,
                layout,
            });
        }
        let last = &planes[planes.len() - 1];
        let size = last.offset + last.layout.size;
        let alignment = planes.iter().map(|p| p.layout.alignment).max().unwrap_or(1);
        Ok(Texture {
            planes,
            size,
            alignment,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(w: u32, h: u32, mips: u32, bpe: u32, swizzle: Swizzle) -> Desc {
        Desc {
            dimension: Dimension::Tex2d,
            width: w,
            height: h,
            depth: 1,
            mips,
            element_bytes: bpe,
            block: 1,
            samples: 1,
            swizzle,
        }
    }

    #[test]
    fn linear_layouts_require_one_sample() {
        let linear = desc(256, 256, 1, 4, Swizzle::LINEAR);
        let single = Layout::new(&linear).unwrap();
        assert!(single.addressable());
        assert_eq!(single.size, 256 * 256 * 4);

        for samples in [2, 4, 8] {
            let multisampled = Desc { samples, ..linear };
            assert_eq!(Layout::new(&multisampled), Err(Error::Invalid));

            let tiled = Layout::new(&Desc {
                swizzle: Swizzle::SW_64KB_R_X,
                ..multisampled
            })
            .unwrap();
            assert_eq!(tiled.size, single.size * u64::from(samples));
        }
    }

    /// Sizes past the hardware's 16384 texels per side are refused instead
    /// of overflowing the size arithmetic (found by random-input testing).
    #[test]
    fn extents_past_the_hardware_limit_are_invalid() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_64KB_D_X] {
            let largest = Layout::new(&desc(MAX_EXTENT, MAX_EXTENT, 15, 16, swizzle)).unwrap();
            assert!(largest.size >= u64::from(MAX_EXTENT) * u64::from(MAX_EXTENT) * 16);
            for (w, h) in [
                (MAX_EXTENT + 1, 1),
                (1, MAX_EXTENT + 1),
                (u32::MAX, u32::MAX),
            ] {
                let result = Layout::new(&desc(w, h, 1, 16, swizzle));
                assert_eq!(result, Err(Error::Invalid), "{w}x{h}");
            }
            let mut deep = desc(1, 1, 1, 16, swizzle);
            deep.depth = u32::MAX;
            assert_eq!(Layout::new(&deep), Err(Error::Invalid));
        }
    }

    #[test]
    fn blocks_hold_their_size_in_elements() {
        for log2 in [8u32, 12, 16] {
            let swizzle = match log2 {
                8 => Swizzle::SW_256B_S,
                12 => Swizzle::SW_4KB_S,
                _ => Swizzle::SW_64KB_D,
            };
            for e in 0..5 {
                let l = Layout::new(&desc(1, 1, 1, 1 << e, swizzle)).unwrap();
                let [w, h, d] = l.block;
                assert_eq!(u64::from(w * h * d) << e, 1 << log2, "{log2} {e}");
                // The pattern covers exactly the block's coordinates.
                assert_eq!(l.pattern[0].len() as u32, w);
                assert_eq!(l.pattern[1].len() as u32, h);
            }
        }
        // 64 KiB, 16-byte elements: 64x64 (a 256x256 BC7 texture).
        let l = Layout::new(&desc(64, 64, 1, 16, Swizzle::SW_64KB_D)).unwrap();
        assert_eq!(l.block, [64, 64, 1]);
        assert_eq!((l.size, l.alignment), (65536, 65536));
    }

    /// Every element of every mip and slice lands on its own address, inside
    /// the texture, and tiling then detiling gives the rows back.
    #[test]
    fn addresses_are_a_bijection_and_copies_round_trip() {
        let cases = [
            desc(64, 64, 7, 16, Swizzle::SW_64KB_D),
            desc(100, 60, 7, 4, Swizzle::SW_64KB_D),
            desc(250, 175, 8, 8, Swizzle::SW_4KB_S),
            desc(33, 17, 6, 1, Swizzle::SW_4KB_D),
            desc(40, 9, 3, 2, Swizzle::SW_64KB_S),
            desc(30, 20, 5, 4, Swizzle::LINEAR),
            desc(83, 31, 6, 1, Swizzle::SW_256B_S),
            Desc {
                block: 4,
                ..desc(109, 71, 6, 16, Swizzle::SW_256B_D)
            },
            Desc {
                depth: 3,
                ..desc(70, 70, 4, 16, Swizzle::SW_4KB_S)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 16,
                ..desc(64, 32, 7, 4, Swizzle::SW_4KB_S)
            },
        ];
        for d in cases {
            let l = Layout::new(&d).unwrap();
            let mut seen = vec![false; l.size as usize];
            let mut tiled = vec![0u8; l.size as usize];
            let n = d.element_bytes as usize;
            let slices = if d.dimension == Dimension::Tex3d { 1 } else { d.depth };
            for slice in 0..slices {
                for mip in 0..d.mips {
                    let m = l.mips[mip as usize];
                    let active = m.width as usize * n;
                    let row = active + 13;
                    let plane = row * m.height as usize + 11;
                    let linear: Vec<u8> = (0..plane * m.depth as usize)
                        .map(|i| (i * 7 + mip as usize * 13 + slice as usize) as u8)
                        .collect();
                    l.tile(&mut tiled, mip, slice, &linear, row, plane).unwrap();
                    let mut back = vec![0xcc; linear.len()];
                    l.detile(&tiled, mip, slice, &mut back, row, plane).unwrap();
                    for z in 0..m.depth {
                        let base = z as usize * plane;
                        for y in 0..m.height {
                            let start = base + y as usize * row;
                            assert_eq!(back[start..start + active], linear[start..start + active]);
                            assert!(back[start + active..start + row].iter().all(|&b| b == 0xcc));
                            for x in 0..m.width {
                                let at = l.offset(mip, x, y, slice + z).unwrap() as usize;
                                let source = start + x as usize * n;
                                assert_eq!(tiled[at..at + n], linear[source..source + n]);
                                assert!(at + n <= seen.len(), "{d:?} mip {mip} outside");
                                assert!(at.is_multiple_of(n));
                                assert!(!seen[at], "{d:?} mip {mip} ({x},{y},{z}) twice");
                                seen[at] = true;
                            }
                        }
                        assert!(back[base + plane - 11..base + plane].iter().all(|&b| b == 0xcc));
                    }
                }
            }
        }
    }

    #[test]
    fn macro_strip_walk_matches_original_full_buffers() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_256B_S, Swizzle::SW_256B_D,
            Swizzle::SW_4KB_S, Swizzle::SW_4KB_D, Swizzle::SW_64KB_S, Swizzle::SW_64KB_D,
            Swizzle::SW_64KB_S_T, Swizzle::SW_64KB_D_T, Swizzle::SW_4KB_S_X, Swizzle::SW_4KB_D_X,
            Swizzle::SW_4KB_R_X, Swizzle::SW_64KB_S_X, Swizzle::SW_64KB_D_X, Swizzle::SW_64KB_Z_X, Swizzle::SW_64KB_R_X,
        ] {
            for n in [1, 2, 4, 8, 16] {
                let probe = Layout::new(&desc(64, 64, 1, n, swizzle)).unwrap();
                let [bw, bh, _] = probe.block;
                for (w, h, mips, block, dimension, depth, samples) in [
                    (bw * 3, bh * 2, 1, 1, Dimension::Tex2d, 2, 1),
                    (bw * 2, bh + 4, 1, 1, Dimension::Tex2d, 1, 1),
                    (bw * 2 + 1, bh + 1, 5, 1, Dimension::Tex2d, 1, 1),
                    (bw * 8, bh * 4, 4, 4, Dimension::Tex2d, 1, 1),
                    (33, 17, 4, 1, Dimension::Tex3d, 9, 1),
                    (64, 64, 1, 1, Dimension::Tex2d, 1, 4),
                ] {
                    let d = Desc { dimension, depth, block, samples, ..desc(w, h, mips, n, swizzle) };
                    let Ok(l) = Layout::new(&d) else { continue };
                    let tiled: Vec<_> = (0..l.size).map(|i| (i.wrapping_mul(0x9e37_79b9) >> 24) as u8).collect();
                    for (mip, m) in l.mips.iter().enumerate() {
                        let mip = mip as u32;
                        let active = m.width as usize * n as usize;
                        let pitch = active + 3;
                        let plane = pitch * m.height as usize + 5;
                        let len = (m.depth as usize - 1) * plane + (m.height as usize - 1) * pitch + active;
                        let slice = if dimension == Dimension::Tex3d { 0 } else { depth - 1 };
                        let from = l.bytes_from(mip) as usize;
                        let linear: Vec<_> = (0..len).map(|i| (i.wrapping_mul(131) ^ (i >> 8)) as u8).collect();
                        for (level, layer, row, dp, linear_len, tiled_len) in [
                            (mip, slice, pitch, plane, len, tiled.len()),
                            (mip, slice, pitch, plane, len, from),
                            (mip, slice, pitch, plane, len - 1, tiled.len()),
                            (mip, slice, pitch, plane, len, from - 1),
                            (mip, slice, active - 1, plane, len, tiled.len()),
                            (mip, slice, usize::MAX, plane, len, tiled.len()),
                            (mip, slice, pitch, 0, len, tiled.len()),
                            (mip, l.slices, pitch, plane, len, tiled.len()),
                            (d.mips, slice, pitch, plane, len, tiled.len()),
                        ] {
                            let mut want = vec![0xcc; linear_len];
                            let mut got = want.clone();
                            let old = l.walk_with::<true>(&tiled[..tiled_len], &mut want, level, layer, row, dp, false);
                            let new = l.walk_with::<true>(&tiled[..tiled_len], &mut got, level, layer, row, dp, true);
                            assert_eq!(new, old, "detile {d:?} mip {level} slice {layer}");
                            assert_eq!(got, want, "detile bytes {d:?} mip {level}");
                            let mut want = vec![0xbb; tiled_len];
                            let mut got = want.clone();
                            let old = l.walk_with::<false>(&linear[..linear_len], &mut want, level, layer, row, dp, false);
                            let new = l.walk_with::<false>(&linear[..linear_len], &mut got, level, layer, row, dp, true);
                            assert_eq!(new, old, "tile {d:?} mip {level} slice {layer}");
                            assert_eq!(got, want, "tile bytes {d:?} mip {level}");
                        }
                    }
                }
            }
        }
        // Prove the comparison includes the new branch, rather than just
        // comparing two fallback walks. Standard thin blocks use 4x16 strips.
        let l = Layout::new(&desc(512, 256, 1, 4, Swizzle::SW_64KB_S)).unwrap();
        let tiled: Vec<_> = (0..l.size).map(|i| (i.wrapping_mul(0x9e37_79b9) >> 24) as u8).collect();
        let pitch = 512 * 4 + 3;
        let len = 255 * pitch + 512 * 4;
        let mut got = vec![0xcc; len];
        let mut want = got.clone();
        assert!(l.strip_walk::<true>(&tiled, &mut got, &l.mips[0], 0, pitch));
        l.walk_with::<true>(&tiled, &mut want, 0, 0, pitch, len, false).unwrap();
        assert_eq!(got, want);
    }

    #[test]
    #[ignore = "offline copy throughput benchmark; run alone in release mode"]
    fn benchmark_macro_strip_walk() {
        use std::{hint::black_box, time::Instant};
        let l = Layout::new(&desc(2048, 1024, 1, 4, Swizzle::SW_64KB_S)).unwrap();
        let pitch = 2048 * 4;
        let len = pitch * 1024;
        let mut tiled = vec![0x42; l.size as usize];
        let mut linear = vec![0; len];
        for enabled in [false, true, true, false] {
            let mut samples = Vec::new();
            for _ in 0..17 {
                let start = Instant::now();
                l.walk_with::<true>(black_box(&tiled), black_box(&mut linear), 0, 0, pitch, len, enabled).unwrap();
                let detile = start.elapsed();
                let start = Instant::now();
                l.walk_with::<false>(black_box(&linear), black_box(&mut tiled), 0, 0, pitch, len, enabled).unwrap();
                samples.push((detile, start.elapsed()));
            }
            let mut detile: Vec<_> = samples[2..].iter().map(|s| s.0).collect();
            let mut tile: Vec<_> = samples[2..].iter().map(|s| s.1).collect();
            detile.sort_unstable();
            tile.sort_unstable();
            eprintln!("macro={enabled}: 8 MiB detile median {:?}, tile median {:?}", detile[7], tile[7]);
        }
    }

    #[test]
    fn tiled_chunks_match_element_offsets_with_odd_row_pitches() {
        for swizzle in [
            Swizzle::SW_256B_S,
            Swizzle::SW_256B_D,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
        ] {
            for n in [1, 2, 4, 8, 16] {
                let l = Layout::new(&Desc {
                    depth: 2,
                    ..desc(73, 39, 7, n, swizzle)
                })
                .unwrap();
                let n = n as usize;
                let tiled: Vec<_> = (0..l.size)
                    .map(|i| (i.wrapping_mul(0x9e37_79b9) >> 24) as u8)
                    .collect();
                let mut retiled = vec![0xbb; tiled.len()];
                let mut expected_tiled = retiled.clone();
                for slice in 0..l.slices {
                    for (mip, m) in l.mips.iter().enumerate() {
                        let mip = mip as u32;
                        let bytes = m.width as usize * n;
                        let pitch = bytes + 3;
                        // Keep padding between rows, with exactly the active
                        // bytes in the last row.
                        let len = (m.height as usize - 1) * pitch + bytes;
                        let mut linear = vec![0xcc; len];
                        let mut expected = linear.clone();
                        for y in 0..m.height {
                            for x in 0..m.width {
                                let src = l.offset(mip, x, y, slice).unwrap() as usize;
                                let dst = y as usize * pitch + x as usize * n;
                                expected[dst..][..n].copy_from_slice(&tiled[src..][..n]);
                                expected_tiled[src..][..n].copy_from_slice(&tiled[src..][..n]);
                            }
                        }
                        l.detile(&tiled, mip, slice, &mut linear, pitch, len)
                            .unwrap();
                        assert_eq!(linear, expected, "{swizzle:?} {n} mip {mip} slice {slice}");
                        l.tile(&mut retiled, mip, slice, &expected, pitch, len)
                            .unwrap();
                    }
                }
                assert_eq!(retiled, expected_tiled, "{swizzle:?} {n}");
            }
        }
    }

    /// Hand-checked: in a 64 KiB `D` block of 4-byte elements, x bits go to
    /// address bits 2, 3, 6, 9, 11, 13, 15 and y bits to 4, 5, 7, 8, 10, 12,
    /// 14; a 4 KiB `S` block of 16-byte elements is 16x16 with y first.
    #[test]
    fn hand_checked_addresses() {
        let l = Layout::new(&desc(128, 128, 1, 4, Swizzle::SW_64KB_D)).unwrap();
        assert_eq!(l.offset(0, 1, 0, 0), Ok(1 << 2));
        assert_eq!(l.offset(0, 4, 0, 0), Ok(1 << 6));
        assert_eq!(l.offset(0, 0, 4, 0), Ok(1 << 7));
        assert_eq!(l.offset(0, 0, 8, 0), Ok(1 << 8));
        assert_eq!(l.offset(0, 64, 64, 0), Ok((1 << 15) | (1 << 14)));
        let l = Layout::new(&desc(32, 32, 1, 16, Swizzle::SW_4KB_S)).unwrap();
        assert_eq!(l.block, [16, 16, 1]);
        assert_eq!(l.offset(0, 0, 1, 0), Ok(1 << 4));
        assert_eq!(l.offset(0, 1, 0, 0), Ok(1 << 6));
        // Blocks row by row: (16, 0) is the second block, (0, 16) the third.
        assert_eq!(l.offset(0, 16, 0, 0), Ok(4096));
        assert_eq!(l.offset(0, 0, 16, 0), Ok(8192));
    }

    #[test]
    fn layouts_share_identical_swizzle_tables() {
        for (swizzle, kind, dimension, block_log2) in [
            (Swizzle::SW_256B_S, 0, Dimension::Tex2d, 8),
            (Swizzle::SW_256B_D, 1, Dimension::Tex2d, 8),
            (Swizzle::SW_4KB_S, 0, Dimension::Tex2d, 12),
            (Swizzle::SW_4KB_D, 1, Dimension::Tex2d, 12),
            (Swizzle::SW_64KB_S, 0, Dimension::Tex2d, 16),
            (Swizzle::SW_64KB_D, 1, Dimension::Tex2d, 16),
            (Swizzle::SW_4KB_S, 2, Dimension::Tex3d, 12),
            (Swizzle::SW_64KB_S, 2, Dimension::Tex3d, 16),
        ] {
            for element_log2 in 0..5 {
                let d = Desc {
                    dimension,
                    depth: 8,
                    ..desc(128, 96, 7, 1 << element_log2, swizzle)
                };
                let first = Layout::new(&d).unwrap();
                let second = Layout::new(&Desc {
                    width: 32,
                    height: 24,
                    mips: 3,
                    depth: 1,
                    ..d
                })
                .unwrap();
                let expected = pattern(kind, element_log2, block_log2).map(|bits| spread(&bits));
                assert_eq!(first.pattern, &expected);
                assert!(std::ptr::eq(first.pattern, second.pattern));
                assert!(std::ptr::eq(first.pattern, first.clone().pattern));
            }
        }
    }

    /// A 256x256 BC7 chain in 64 KiB `D`: one tail block holding mips 1-8,
    /// then mip 0; mip 1 sits at x = 32 elements, 32 KiB into the tail.
    #[test]
    fn mip_tail_comes_first() {
        let l = Layout::new(&desc(64, 64, 9, 16, Swizzle::SW_64KB_D)).unwrap();
        assert_eq!(l.first_tail_mip, 1);
        assert_eq!(l.size, 2 * 65536);
        assert_eq!(l.mips[0].offset, 65536);
        assert_eq!(
            l.mips[1].tail,
            Some(Tail {
                offset: 32768,
                x: 32,
                y: 0
            })
        );
        assert_eq!(l.offset(1, 0, 0, 0), Ok(32768));
        // 4 KiB blocks hold fewer tail mips: 16x16 BC7 mips stay outside.
        let l = Layout::new(&desc(64, 64, 9, 16, Swizzle::SW_4KB_S)).unwrap();
        assert_eq!(l.first_tail_mip, 3);
        assert_eq!(l.mips[2].offset, 4096);
        assert_eq!(l.mips[1].offset, 8192);
        assert_eq!(l.mips[0].offset, 8192 + 16384);
    }

    /// A volume deeper than its block keeps its whole chain in the tail when
    /// every mip's width and height fit it (addrlib's `mipChainInTail`): each
    /// depth slab has its own tail block, holding that slab's slices of
    /// every mip. 16x16x64 in 64 KiB `S` blocks of 32x32x16 is four slabs
    /// of one block; mip 1's 32 slices span the first two. Addresses from
    /// addrlib, as in [`layouts_match_addrlib`].
    #[test]
    fn deep_volumes_keep_their_chain_in_each_slabs_tail() {
        let l = Layout::new(&Desc {
            dimension: Dimension::Tex3d,
            depth: 64,
            ..desc(16, 16, 4, 4, Swizzle::SW_64KB_S)
        })
        .unwrap();
        assert_eq!(l.block, [32, 32, 16]);
        assert_eq!((l.first_tail_mip, l.size), (0, 4 * 65536));
        for (mip, x, y, z, address) in [
            (0, 0, 0, 0, 32768),
            (0, 0, 0, 15, 42128),
            (0, 0, 0, 16, 65536 + 32768),
            (0, 15, 15, 63, 3 * 65536 + 49148),
            (1, 0, 0, 0, 16384),
            (1, 0, 0, 16, 65536 + 16384),
            (1, 0, 0, 31, 65536 + 25744),
            (2, 0, 0, 0, 4096),
            (3, 1, 1, 7, 3740),
        ] {
            let at = l.offset(mip, x, y, z);
            assert_eq!(at, Ok(address), "mip {mip} ({x},{y},{z})");
        }
    }

    /// Layouts as AMD's addrlib computes them (Mesa `src/amd/addrlib` at ed09d38,
    /// `Addr2ComputeSurfaceInfo` and `Addr2ComputeSurfaceAddrFromCoord`,
    /// Navi 21 settings, no pipe-bank XOR): its surface size, its first mip
    /// in the tail (`mipChainInTail` is 0; linear has no tail) and an
    /// FNV-1a hash of the address of every element (mips in order, then
    /// slices, rows and columns; 8 little-endian bytes each). Element sizes
    /// 1-16 bytes, block compression, arrays, mip tails and deep volumes, in
    /// every mode [`Layout::offset`] addresses.
    #[test]
    fn layouts_match_addrlib() {
        use Dimension::{Tex1d, Tex2d, Tex3d};
        #[rustfmt::skip]
        let cases = [
            // mode, dimension, element bytes, texels per element side,
            // [width, height, depth or array], mips,
            //     (size, first tail mip, hash)
            (Swizzle::SW_256B_S, Tex2d, 1, 1, [83, 31, 1], 6,
                (5120, 6, 0x435e_9cad_96ff_dd81)),
            (Swizzle::SW_256B_D, Tex2d, 16, 4, [109, 71, 1], 6,
                (13824, 6, 0xbc2b_b84f_c528_7cb3)),
            (Swizzle::SW_4KB_S, Tex2d, 8, 1, [250, 175, 1], 8,
                (495616, 4, 0x1e87_7240_4dcd_c56e)),
            (Swizzle::SW_4KB_S, Tex2d, 16, 1, [70, 70, 3], 4,
                (479232, 4, 0xf948_6d1d_511c_d75c)),
            (Swizzle::SW_4KB_D, Tex2d, 1, 1, [33, 17, 1], 6,
                (8192, 1, 0xaae1_0e3f_15a1_892e)),
            (Swizzle::SW_64KB_S, Tex2d, 2, 1, [40, 9, 1], 3,
                (65536, 0, 0xf7a3_7fe6_41c2_d565)),
            (Swizzle::SW_64KB_S, Tex2d, 4, 1, [100, 60, 6], 7,
                (786432, 1, 0xe6b7_50a0_b65e_09a3)),
            (Swizzle::SW_64KB_S, Tex2d, 8, 1, [65, 33, 1], 7,
                (131072, 1, 0xdf0a_7ddb_9b93_41ee)),
            (Swizzle::SW_64KB_D, Tex2d, 16, 4, [256, 256, 1], 9,
                (131072, 1, 0xe569_7630_03d8_3e28)),
            (Swizzle::SW_64KB_D, Tex2d, 4, 1, [100, 60, 1], 7,
                (131072, 1, 0xb1db_1641_adaf_77a6)),
            (Swizzle::SW_64KB_D, Tex2d, 1, 1, [255, 129, 2], 8,
                (262144, 1, 0xd706_42f5_9a01_5115)),
            (Swizzle::LINEAR, Tex2d, 4, 1, [30, 20, 1], 5,
                (10240, 5, 0x819a_9c12_81e6_40f2)),
            (Swizzle::LINEAR, Tex2d, 2, 1, [17, 9, 3], 5,
                (15360, 5, 0xbf1a_74f1_7803_df62)),
            (Swizzle::LINEAR, Tex1d, 4, 1, [1000, 1, 1], 10,
                (9216, 10, 0xd37e_f9ac_a5de_cab4)),
            (Swizzle::SW_4KB_S, Tex3d, 4, 1, [64, 32, 16], 7,
                (188416, 3, 0xf06b_d42a_7183_90e6)),
            (Swizzle::SW_4KB_S, Tex3d, 4, 1, [4, 4, 16], 5,
                (8192, 0, 0xbf87_001b_ad72_d375)),
            (Swizzle::SW_4KB_S, Tex3d, 1, 1, [1, 1, 17], 2,
                (8192, 0, 0xcdf4_4ee3_33e5_e03d)),
            (Swizzle::SW_64KB_S, Tex3d, 4, 1, [16, 16, 64], 4,
                (262144, 0, 0x5d1a_a7af_c371_e8e5)),
            (Swizzle::SW_64KB_S, Tex3d, 1, 1, [8, 8, 128], 4,
                (262144, 0, 0x8fec_f010_6542_6225)),
            (Swizzle::SW_64KB_S, Tex3d, 16, 1, [33, 17, 40], 6,
                (1966080, 3, 0xec9c_fd44_b89c_2fd5)),
            (Swizzle::LINEAR, Tex3d, 4, 1, [9, 7, 5], 3,
                (16640, 3, 0x6d5b_351d_4a3d_7b5a)),
        ];
        for (swizzle, dimension, element_bytes, block, extent, mips, expected) in cases {
            let [width, height, depth] = extent;
            let d = Desc {
                dimension,
                width,
                height,
                depth,
                mips,
                element_bytes,
                block,
                samples: 1,
                swizzle,
            };
            let l = Layout::new(&d).unwrap();
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            for (mip, m) in (0..).zip(&l.mips) {
                let slices = if dimension == Tex3d { m.depth } else { depth };
                for z in 0..slices {
                    for y in 0..m.height {
                        for x in 0..m.width {
                            for byte in l.offset(mip, x, y, z).unwrap().to_le_bytes() {
                                h = (h ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
                            }
                        }
                    }
                }
            }
            assert_eq!((l.size, l.first_tail_mip, h), expected, "{d:?}");
        }
    }

    /// The smaller mips lie first: they are read from the memory that holds
    /// them alone, as from the whole texture's.
    #[test]
    fn smaller_mips_need_only_the_start_of_the_texture() {
        for swizzle in [Swizzle::SW_4KB_S, Swizzle(9)] {
            let l = Layout::new(&Desc { block: 4, ..desc(1024, 1024, 9, 8, swizzle) }).unwrap();
            assert_eq!(l.bytes_from(0), l.size);
            let needs: Vec<u64> = (0..9).map(|mip| l.bytes_from(mip)).collect();
            assert!(needs.windows(2).all(|w| w[0] >= w[1]), "{needs:?}");
            assert!(needs[3] * 4 < l.size, "{needs:?}");
            let tiled: Vec<u8> = (0..l.size).map(|i| ((i * 7) >> 3) as u8).collect();
            for mip in 1..9 {
                let m = l.mips[mip as usize];
                let pitch = m.width as usize * 8;
                let read = |tiled: &[u8]| {
                    let mut linear = vec![0; pitch * m.height as usize];
                    l.detile(tiled, mip, 0, &mut linear, pitch, pitch * m.height as usize).map(|()| linear)
                };
                let len = l.bytes_from(mip) as usize;
                assert_eq!(read(&tiled[..len]), read(&tiled));
                assert_eq!(read(&tiled[..len - 1]), Err(Error::TooSmall));
            }
        }
        // Slices each hold their chain: the whole texture.
        let l = Layout::new(&Desc { depth: 2, block: 4, ..desc(1024, 1024, 9, 8, Swizzle::SW_4KB_S) }).unwrap();
        assert_eq!(l.bytes_from(4), l.size);
    }

    #[test]
    fn depth_stencil_is_two_planes() {
        let t = Texture::new(&TextureDesc {
            dimension: Dimension::Tex2d,
            width: 1920,
            height: 1080,
            depth_or_array: 1,
            mips: 1,
            format: 20,
            samples: 1,
            swizzle: Swizzle::SW_64KB_Z_X,
        })
        .unwrap();
        assert_eq!(t.planes.len(), 2);
        // 4-byte depth in 128x128 blocks, 1-byte stencil in 256x256 blocks.
        assert_eq!(t.planes[0].layout.size, 1920 * 1152 * 4);
        assert_eq!(t.planes[1].offset, t.planes[0].layout.size);
        assert_eq!(t.planes[1].layout.size, 2048 * 1280);
        assert!(t.planes.iter().all(|p| p.layout.addressable()));
    }

    #[test]
    fn texture_copies_reject_overflowing_pitches() {
        let layout = Layout::new(&desc(4, 2, 1, 4, Swizzle::LINEAR)).unwrap();
        let mut tiled = vec![0; layout.size as usize];
        let mut linear = [0; 32];
        assert_eq!(
            layout.detile(&tiled, 0, 0, &mut linear, usize::MAX, 0),
            Err(Error::TooSmall)
        );
        assert_eq!(
            layout.tile(&mut tiled, 0, 0, &linear, usize::MAX, 0),
            Err(Error::TooSmall)
        );
    }

    fn volume_pitch_layout(swizzle: Swizzle) -> Layout {
        Layout::new(&Desc {
            dimension: Dimension::Tex3d,
            depth: 2,
            ..desc(4, 2, 1, 4, swizzle)
        })
        .unwrap()
    }

    #[test]
    fn depth_pitch_rejects_overlapping_detile() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S] {
            let l = volume_pitch_layout(swizzle);
            let tiled = vec![0x42; l.size as usize];
            let mut linear = [0xcc; 72];

            for pitch in [0, 16, 35] {
                assert_eq!(
                    l.detile(&tiled, 0, 0, &mut linear, 20, pitch),
                    Err(Error::TooSmall),
                    "{swizzle:?}, pitch {pitch}"
                );

                assert_eq!(linear, [0xcc; 72]);
            }
        }
    }

    #[test]
    fn depth_pitch_rejects_overlapping_tile() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S] {
            let l = volume_pitch_layout(swizzle);
            let mut tiled = vec![0xcc; l.size as usize];
            let linear = [0x42; 72];

            for pitch in [0, 16, 35] {
                assert_eq!(
                    l.tile(&mut tiled, 0, 0, &linear, 20, pitch),
                    Err(Error::TooSmall),
                    "{swizzle:?}, pitch {pitch}"
                );

                assert!(tiled.iter().all(|&b| b == 0xcc));
            }
        }
    }

    #[test]
    fn depth_pitch_accepts_exact_and_padded_slices() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S] {
            let l = volume_pitch_layout(swizzle);

            for pitch in [36usize, 40, 64] {
                let len = pitch + 36;
                let mut tiled = vec![0; l.size as usize];

                let linear: Vec<u8> = (0..len).map(|i| i as u8).collect();

                let mut back = vec![0xcc; len];

                l.tile(&mut tiled, 0, 0, &linear, 20, pitch).unwrap();

                l.detile(&tiled, 0, 0, &mut back, 20, pitch).unwrap();

                for z in 0..2 {
                    for y in 0..2 {
                        let start = z * pitch + y * 20;

                        assert_eq!(back[start..start + 16], linear[start..start + 16]);
                    }
                }
            }
        }
    }

    #[test]
    fn volume_copy_rejects_overflowing_depth_pitch() {
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex3d,
            depth: 3,
            ..desc(4, 2, 1, 4, Swizzle::LINEAR)
        })
        .unwrap();
        let tiled = vec![0; layout.size as usize];
        let mut linear = [0; 96];
        assert_eq!(
            layout.detile(&tiled, 0, 0, &mut linear, 16, usize::MAX),
            Err(Error::TooSmall)
        );
    }

    #[test]
    fn bad_descriptions_and_buffers_are_refused() {
        assert_eq!(
            Layout::new(&desc(0, 4, 1, 4, Swizzle::SW_4KB_S)),
            Err(Error::Invalid)
        );
        assert_eq!(
            Layout::new(&desc(4, 4, 1, 12, Swizzle::SW_4KB_S)),
            Err(Error::Invalid)
        );
        assert_eq!(
            Layout::new(&desc(4, 4, 1, 4, Swizzle(3))),
            Err(Error::Invalid)
        );
        let l = Layout::new(&desc(64, 64, 1, 4, Swizzle::SW_4KB_S)).unwrap();
        let mut out = vec![0; 64 * 64 * 4];
        assert_eq!(
            l.detile(&[0; 100], 0, 0, &mut out, 256, 0),
            Err(Error::TooSmall)
        );
        assert_eq!(l.offset(0, 64, 0, 0), Err(Error::Invalid));
    }

    /// Console-only colour formats and the PC format of their element size
    /// ([`format`]).
    const CONSOLE_ONLY: [(u32, u32); 5] = [(116, 24), (117, 24), (189, 24), (190, 61), (191, 24)];

    /// Sizes, mip counts (0: the whole chain) and array sizes the two tests
    /// below lay out.
    const SHAPES: [(u32, u32, u32, u32); 6] =
        [(1, 1, 1, 1), (7, 7, 0, 1), (100, 60, 0, 1), (256, 256, 0, 6), (1024, 512, 3, 1), (2048, 2048, 0, 1)];

    #[test]
    fn console_only_formats_lay_out_as_their_element_size() {
        for (f, like) in CONSOLE_ONLY {
            assert_eq!(format(f), format(like), "format {f}");
            for mode in 0..32 {
                for (width, height, mips, layers) in SHAPES {
                    let desc = |format| TextureDesc {
                        dimension: Dimension::Tex2d,
                        width,
                        height,
                        depth_or_array: layers,
                        mips,
                        format,
                        samples: 1,
                        swizzle: Swizzle(mode),
                    };
                    assert_eq!(
                        Texture::new(&desc(f)),
                        Texture::new(&desc(like)),
                        "format {f} as {like}, mode {mode}, {width}x{height}, mips {mips}, layers {layers}"
                    );
                }
            }
        }
    }

    /// Picks of the console's library for a few uses: the order of the rules matters where uses meet.
    #[test]
    fn suggestions_follow_the_console_library() {
        use Dimension::{Tex1d, Tex2d, Tex3d};
        const RT: u32 = ALLOW_RENDER_TARGET;
        const DS: u32 = ALLOW_DEPTH_STENCIL;
        const UAV: u32 = ALLOW_UNORDERED_ACCESS;
        let plain = Ask::default();
        let small = Ask {
            small: true,
            ..plain
        };
        let tiled = Ask {
            tiled: true,
            ..plain
        };
        let s = |dim, w, h, fmt, flags, ask| suggest(dim, w, h, fmt, flags, ask);
        // R8G8B8A8 (28), R16G16B16A16_FLOAT (10), D32_FLOAT (40), BC7 (98).
        assert_eq!(s(Tex2d, 4096, 4096, 98, 0, plain), Swizzle::SW_4KB_S);
        assert_eq!(s(Tex1d, 256, 1, 28, RT, plain), Swizzle::LINEAR);
        assert_eq!(s(Tex1d, 256, 1, 28, UAV, tiled), Swizzle::LINEAR);
        assert_eq!(s(Tex1d, 256, 1, 40, DS, plain), Swizzle::SW_64KB_Z_X);
        assert_eq!(s(Tex1d, 256, 1, 28, RT | ALLOW_DCC, small), Swizzle::SW_64KB_R_X);
        assert_eq!(s(Tex2d, 256, 256, 40, DS | RT, small), Swizzle::SW_64KB_Z_X);
        assert_eq!(s(Tex2d, 256, 256, 28, RT, plain), Swizzle::SW_64KB_R_X);
        assert_eq!(s(Tex2d, 256, 256, 28, RT, small), Swizzle::SW_4KB_S);
        assert_eq!(s(Tex2d, 256, 256, 28, RT, tiled), Swizzle::SW_64KB_D);
        assert_eq!(s(Tex2d, 256, 256, 28, 0, tiled), Swizzle::SW_64KB_D);
        let dcc = RT | ALLOW_DCC;
        assert_eq!(s(Tex2d, 256, 256, 28, dcc, tiled), Swizzle::SW_64KB_R_X);
        assert_eq!(s(Tex2d, 8, 8, 28, UAV | ALLOW_DCC, small), Swizzle::SW_64KB_R_X);
        // DCC alone, without a use it applies to, moves nothing.
        assert_eq!(s(Tex2d, 256, 256, 28, ALLOW_DCC, plain), Swizzle::SW_4KB_S);
        assert_eq!(s(Tex3d, 64, 64, 28, RT, small), Swizzle::SW_64KB_R_X);
        assert_eq!(s(Tex3d, 64, 64, 28, UAV, plain), Swizzle::SW_4KB_S);
        // A UAV: 128x128 of 4 bytes is exactly 64 KiB, one more row is past
        // it; 100x100 of 8 bytes is 80,000 bytes.
        assert_eq!(s(Tex2d, 128, 128, 28, UAV, plain), Swizzle::SW_4KB_S_X);
        assert_eq!(s(Tex2d, 128, 129, 28, UAV, plain), Swizzle::SW_64KB_R_X);
        assert_eq!(s(Tex2d, 100, 100, 10, UAV, plain), Swizzle::SW_64KB_R_X);
        assert_eq!(s(Tex2d, 100, 100, 10, UAV, small), Swizzle::SW_4KB_S);
        // The 32-bit depth with stencil family counts 8 bytes (20:
        // D32_FLOAT_S8X24_UINT): 91x91 is 66,248 bytes at 8, 33,124 at 4.
        assert_eq!(s(Tex2d, 91, 91, 20, UAV, plain), Swizzle::SW_64KB_R_X);
        // 96-bit formats are 12 bytes: 100x100 is 120,000. Block formats count
        // texels, not blocks: BC3 78x817 is 63,726 texels at one byte, though
        // its 20x205 blocks of 16 bytes are 65,600.
        assert_eq!(s(Tex2d, 100, 100, 6, UAV, plain), Swizzle::SW_64KB_R_X);
        assert_eq!(s(Tex2d, 78, 817, 74, UAV, plain), Swizzle::SW_4KB_S_X);
        assert_eq!(s(Tex2d, 256, 257, 74, UAV, plain), Swizzle::SW_64KB_R_X);
    }

    #[test]
    fn refusals_follow_the_console_library() {
        let ok = |dimension, format, samples, swizzle, flags, tiled| {
            accepts(
                &TextureDesc {
                    dimension,
                    width: 64,
                    height: if dimension == Dimension::Tex1d { 1 } else { 64 },
                    depth_or_array: 1,
                    mips: 1,
                    format,
                    samples,
                    swizzle,
                },
                flags,
                tiled,
            )
        };
        use Dimension::{Tex1d, Tex2d};
        assert!(ok(Tex2d, 28, 1, Swizzle::SW_64KB_S, 0, false));
        assert!(ok(Tex1d, 28, 1, Swizzle::LINEAR, 0, false));
        assert!(!ok(Tex1d, 28, 1, Swizzle::SW_4KB_S, 0, false));
        assert!(ok(Tex1d, 28, 1, Swizzle::SW_64KB_R_X, 0, false));
        assert!(!ok(Tex1d, 71, 1, Swizzle::LINEAR, 0, false));
        assert!(!ok(Tex2d, 28, 1, Swizzle::SW_4KB_R_X, 0, false));
        // 64KB_Z_X: R32G32B32A32 (2, 16 bytes) and BC1 (71) refused.
        assert!(ok(Tex2d, 10, 1, Swizzle::SW_64KB_Z_X, 0, false));
        assert!(!ok(Tex2d, 2, 1, Swizzle::SW_64KB_Z_X, 0, false));
        assert!(!ok(Tex2d, 71, 1, Swizzle::SW_64KB_Z_X, 0, false));
        assert!(ok(Tex2d, 28, 4, Swizzle::SW_64KB_R_X, 0, false));
        assert!(!ok(Tex2d, 28, 4, Swizzle::SW_64KB_S, 0, false));
        assert!(ok(Tex2d, 40, 1, Swizzle::SW_64KB_Z_X, ALLOW_DEPTH_STENCIL, false));
        assert!(!ok(Tex2d, 40, 1, Swizzle::SW_64KB_D, ALLOW_DEPTH_STENCIL, false));
        // With more than one mip the library does not hold depth to its
        // mode.
        let chain = TextureDesc {
            dimension: Tex2d,
            width: 64,
            height: 64,
            depth_or_array: 1,
            mips: 7,
            format: 40,
            samples: 1,
            swizzle: Swizzle::LINEAR,
        };
        assert!(accepts(&chain, ALLOW_DEPTH_STENCIL, false));
        assert!(ok(Tex1d, 40, 1, Swizzle::LINEAR, ALLOW_DEPTH_STENCIL, false));
        // D24_UNORM_S8_UINT (45) has a stencil plane: not tiled.
        assert!(ok(Tex2d, 45, 1, Swizzle::SW_64KB_D, 0, false));
        assert!(!ok(Tex2d, 45, 1, Swizzle::SW_64KB_D, 0, true));
        assert!(!ok(Tex2d, 0, 1, Swizzle::SW_64KB_D, 0, false));
    }
}
