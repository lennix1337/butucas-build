//! The camera's view of this frame and the last, found in the title's own memory, for frame generation.
//!
//! The title's upscale dispatch carries no matrices, but the title keeps its camera matrices in a window of
//! its memory (`camera.window.rva` and `camera.window.len` of `title.toml`: the global matrices and the
//! per-view arrays that its camera update writes and its scene passes copy into their constants). The
//! layout inside that window is not a fact this file relies on: it is looked for, and a match is only
//! taken when it proves itself.
//!
//! - The projection is the block that equals the one made from the dispatch's own field of view, aspect,
//!   planes and depth direction ([`super::fg::projection`]); that also says whether the title stores its
//!   matrices as rows (a point as a row) or as columns, and the block's own jitter terms are kept.
//! - A view-projection is a block `W` for which `W * P^-1` is a rigid transform (an orthonormal rotation
//!   and a translation): that is the view, and nothing else in the window passes (a block that is not a
//!   view-projection of this projection gives a skewed matrix).
//! - Which of those views is this frame's and which the last frame's is learned from time: the slot that
//!   holds this frame's view holds the next frame's previous view. Until that is seen (the camera has
//!   not moved, or it is the first frame) both are the same view, which is correct for a camera that
//!   has not moved and is no worse than the identity for the first frame, which is a cut.
//!
//! Thread: the title's thread that dispatches the upscale (state behind a lock, small work: a window of a
//! few hundred bytes).

use std::sync::Mutex;

/// A 4x4 matrix as 4 rows, a point as a row (what `sl::Constants` takes).
pub type Mat = [[f32; 4]; 4];

pub const IDENTITY: Mat = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

pub fn mul(a: &Mat, b: &Mat) -> Mat {
    let mut r = [[0.0f32; 4]; 4];
    for (i, row) in r.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (0..4).map(|k| f64::from(a[i][k]) * f64::from(b[k][j])).sum::<f64>() as f32;
        }
    }
    r
}

fn transpose(m: &Mat) -> Mat {
    std::array::from_fn(|i| std::array::from_fn(|j| m[j][i]))
}

/// The inverse (Gauss-Jordan with pivoting, in double precision); `None` for a singular matrix.
pub fn invert(m: &Mat) -> Option<Mat> {
    let mut a = [[0.0f64; 8]; 4];
    for i in 0..4 {
        for j in 0..4 {
            a[i][j] = f64::from(m[i][j]);
        }
        a[i][4 + i] = 1.0;
    }
    for c in 0..4 {
        let p = (c..4).max_by(|&x, &y| a[x][c].abs().total_cmp(&a[y][c].abs()))?;
        if a[p][c].abs() < 1e-12 || !a[p][c].is_finite() {
            return None;
        }
        a.swap(c, p);
        let d = a[c][c];
        a[c].iter_mut().for_each(|v| *v /= d);
        for r in 0..4 {
            if r != c {
                let f = a[r][c];
                let pivot = a[c];
                a[r].iter_mut().zip(pivot).for_each(|(v, s)| *v -= f * s);
            }
        }
    }
    Some(std::array::from_fn(|i| std::array::from_fn(|j| a[i][4 + j] as f32)))
}

fn close(a: f32, b: f32, rel: f32) -> bool {
    (a - b).abs() <= rel * a.abs().max(b.abs()).max(1e-3)
}

fn same(a: &Mat, b: &Mat) -> bool {
    a.iter().flatten().zip(b.iter().flatten()).all(|(x, y)| (x - y).abs() <= 1e-4 * x.abs().max(y.abs()).max(1.0))
}

/// Whether `m` is the projection `want` (made from the dispatch's numbers), apart from jitter: the scales,
/// the depth terms and the divide by depth.
fn is_projection(m: &Mat, want: &Mat) -> bool {
    close(m[0][0], want[0][0], 0.01)
        && close(m[1][1], want[1][1], 0.01)
        && close(m[2][2], want[2][2], 0.02)
        && close(m[3][2], want[3][2], 0.02)
        && (m[2][3] - 1.0).abs() < 0.01
        && m[3][3].abs() < 1e-3
        && m[0][1].abs() < 1e-3
        && m[1][0].abs() < 1e-3
        && m[0][3].abs() < 1e-3
        && m[1][3].abs() < 1e-3
}

/// Whether `v` is a rigid transform of a point as a row: three orthonormal axes in the rows, the
/// translation in the last, nothing in the last column.
fn is_view(v: &Mat) -> bool {
    let dot = |a: usize, b: usize| (0..3).map(|k| v[a][k] * v[b][k]).sum::<f32>();
    (0..3).all(|i| (dot(i, i) - 1.0).abs() < 2e-3 && v[i][3].abs() < 1e-3 && (0..i).all(|j| dot(i, j).abs() < 2e-3))
        && (v[3][3] - 1.0).abs() < 1e-3
        && v[3].iter().all(|t| t.is_finite())
}

/// The window's 4x4 blocks (a block every 16 bytes: the arrays are of 16-byte rows), by byte offset.
fn blocks(window: &[u8]) -> impl Iterator<Item = (usize, Mat)> + '_ {
    (0..=window.len().saturating_sub(64)).step_by(16).filter_map(move |at| {
        let f = |i: usize| f32::from_le_bytes(window[at + 4 * i..at + 4 * i + 4].try_into().unwrap());
        let m: Mat = std::array::from_fn(|r| std::array::from_fn(|c| f(4 * r + c)));
        (m.iter().flatten().all(|v| v.is_finite() && v.abs() < 1e7) && m.iter().flatten().any(|&v| v != 0.0)).then_some((at, m))
    })
}

/// The views in `window` that go with the projection `want`: (byte offset of the view-projection, view).
/// Empty when no block is that projection.
pub fn views(window: &[u8], want: &Mat) -> Vec<(usize, Mat)> {
    for transposed in [false, true] {
        let read = |m: Mat| if transposed { transpose(&m) } else { m };
        let Some(p) = blocks(window).map(|(at, m)| (at, read(m))).find(|(_, m)| is_projection(m, want)) else { continue };
        let Some(p_inv) = invert(&p.1) else { continue };
        let found: Vec<_> = blocks(window)
            .map(|(at, m)| (at, read(m)))
            .filter(|(at, m)| *at != p.0 && !same(m, &p.1))
            .map(|(at, m)| (at, mul(&m, &p_inv)))
            .filter(|(_, v)| is_view(v) && !same(v, &IDENTITY))
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// This frame's view and the last frame's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Views {
    pub current: Mat,
    pub previous: Mat,
    /// Whether the two slots were told apart (otherwise they are the same view: the camera has not moved
    /// since the slots were seen, or this is the first frame).
    pub told_apart: bool,
}

/// What was seen last frame and which slot is which.
#[derive(Default)]
pub struct Tracker {
    last: Vec<(usize, Mat)>,
    roles: Option<(usize, usize)>,
    /// Frames in a row in which a slot changed against the last frame and no pair of slots was told
    /// apart (the camera moves, but which slot is the last frame's was not learned).
    untold: u32,
}

impl Tracker {
    /// The views of this frame from the views `found` in the window.
    pub fn resolve(&mut self, found: &[(usize, Mat)]) -> Option<Views> {
        let at = |list: &[(usize, Mat)], slot: usize| list.iter().find(|(a, _)| *a == slot).map(|(_, m)| *m);
        if let Some((cur, prev)) = self.roles {
            // The slot that is "previous" now must hold what the "current" one held a frame ago, or the
            // same (a camera that stands still); if not, what was learned does not hold.
            let held = match (at(found, cur), at(found, prev)) {
                (Some(c), Some(p)) if self.last.is_empty() || at(&self.last, cur).is_some_and(|l| same(&p, &l) || same(&p, &c)) => Some((c, p)),
                _ => None,
            };
            if let Some((current, previous)) = held {
                self.last = found.to_vec();
                return Some(Views { current, previous, told_apart: true });
            }
            self.roles = None;
        }
        // Learn: a slot that now holds what another held a frame ago, while that other changed.
        for (i, mi) in found {
            for (j, mj) in &self.last {
                if i != j && same(mi, mj) && at(found, *j).is_some_and(|now| !same(&now, mj)) {
                    self.roles = Some((*j, *i));
                }
            }
        }
        let moved = self.last.iter().any(|(a, old)| at(found, *a).is_some_and(|now| !same(&now, old)));
        self.untold = if self.roles.is_none() && moved { self.untold + 1 } else { 0 };
        let first = found.first().map(|(_, m)| *m);
        let views = match self.roles {
            Some((cur, prev)) => at(found, cur).zip(at(found, prev)).map(|(current, previous)| Views { current, previous, told_apart: true }),
            None => first.map(|m| Views { current: m, previous: m, told_apart: false }),
        };
        self.last = found.to_vec();
        views
    }

    /// The last frame has no connection to this one (a cut, a load): what was seen is let go.
    pub fn forget(&mut self) {
        self.last.clear();
        self.untold = 0;
    }

    /// Frames in a row in which the views moved and the last frame's slot was not learned.
    pub fn untold_frames(&self) -> u32 {
        self.untold
    }
}

pub static TRACKER: Mutex<Option<Tracker>> = Mutex::new(None);

/// `clipToPrevClip` and `prevClipToClip` of `Views`, for the projection `p` (and its inverse `p_inv`) that
/// is the one `sl::Constants` carries, without jitter: a point of this clip space goes back to the world by
/// the inverse of the current view and the projection, then to the last frame's clip space.
pub fn clip_matrices(v: &Views, p: &Mat, p_inv: &Mat) -> Option<(Mat, Mat)> {
    let (vc_inv, vp_inv) = (invert(&v.current)?, invert(&v.previous)?);
    let to_prev = mul(&mul(p_inv, &mul(&vc_inv, &v.previous)), p);
    let from_prev = mul(&mul(p_inv, &mul(&vp_inv, &v.current)), p);
    Some((to_prev, from_prev))
}

/// The camera's world position and axes (right, up, forward) from the current view.
pub fn pose(view: &Mat) -> Option<([f32; 3], [f32; 3], [f32; 3], [f32; 3])> {
    let w = invert(view)?;
    let row = |i: usize| [w[i][0], w[i][1], w[i][2]];
    Some((row(3), row(0), row(1), row(2)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rotation_y(a: f32, t: [f32; 3]) -> Mat {
        let (s, c) = a.sin_cos();
        [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [t[0], t[1], t[2], 1.0]]
    }

    fn put(window: &mut [u8], at: usize, m: &Mat, transposed: bool) {
        let m = if transposed { transpose(m) } else { *m };
        for (i, v) in m.iter().flatten().enumerate() {
            window[at + 4 * i..at + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
    }

    fn window(transposed: bool, now: &Mat, before: &Mat, p: &Mat, cur_at: usize, prev_at: usize) -> Vec<u8> {
        let mut w = vec![0u8; 0x300];
        // other things of the window: a few floats that are not matrices
        for (i, b) in w.iter_mut().enumerate() {
            *b = (i * 7 % 13) as u8;
        }
        put(&mut w, 0x40, p, transposed);
        put(&mut w, cur_at, &mul(now, p), transposed);
        put(&mut w, prev_at, &mul(before, p), transposed);
        w
    }

    #[test]
    fn the_views_are_found_whichever_way_the_title_stores_its_matrices() {
        let (p, _) = crate::fg::projection(0.9, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        let (a, b) = (rotation_y(0.30, [1.0, 2.0, 3.0]), rotation_y(0.28, [1.0, 2.0, 2.9]));
        for transposed in [false, true] {
            let w = window(transposed, &a, &b, &p, 0x100, 0x180);
            let found = views(&w, &p);
            assert!(found.iter().any(|(at, v)| *at == 0x100 && same(v, &a)), "{found:?}");
            assert!(found.iter().any(|(at, v)| *at == 0x180 && same(v, &b)));
        }
    }

    #[test]
    fn a_window_without_the_projection_gives_no_views() {
        let (p, _) = crate::fg::projection(0.9, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        let (other, _) = crate::fg::projection(0.5, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        let w = window(false, &rotation_y(0.3, [0.0; 3]), &rotation_y(0.2, [0.0; 3]), &other, 0x100, 0x180);
        assert!(views(&w, &p).is_empty());
    }

    #[test]
    fn current_and_previous_are_told_apart_by_time_and_the_matrices_follow() {
        let (p, p_inv) = crate::fg::projection(0.9, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        let cams: Vec<Mat> = (0..5).map(|i| rotation_y(0.1 * i as f32, [0.0, 0.0, 0.2 * i as f32])).collect();
        let mut tracker = Tracker::default();
        let mut last = None;
        for t in 1..cams.len() {
            // the slot at 0x100 holds this frame's view-projection, the one at 0x180 the last frame's
            let w = window(false, &cams[t], &cams[t - 1], &p, 0x100, 0x180);
            last = tracker.resolve(&views(&w, &p));
        }
        let v = last.unwrap();
        assert!(v.told_apart);
        assert!(same(&v.current, &cams[4]) && same(&v.previous, &cams[3]));
        // a point seen by both frames: its clip position this frame maps to its clip position before
        let (to_prev, from_prev) = clip_matrices(&v, &p, &p_inv).unwrap();
        let world = [0.5f32, -0.2, 6.0, 1.0];
        let clip = |view: &Mat| -> [f32; 4] {
            let m = mul(view, &p);
            std::array::from_fn(|j| (0..4).map(|k| world[k] * m[k][j]).sum())
        };
        let (now, before) = (clip(&cams[4]), clip(&cams[3]));
        let mapped: [f32; 4] = std::array::from_fn(|j| (0..4).map(|k| now[k] * to_prev[k][j]).sum());
        for j in 0..4 {
            assert!((mapped[j] - before[j]).abs() < 1e-3 * before[j].abs().max(1.0), "{mapped:?} {before:?}");
        }
        assert!(same(&mul(&to_prev, &from_prev), &IDENTITY));
    }

    /// The layout the title's camera update writes (read from its code: the global matrix at +0x70 is
    /// rewritten by each view's update, after its old value was copied to the per-view slot at
    /// +0xf0 + 64 a view, and the new one to +0x170 + 64 a view): the slot learned is a copy of the
    /// global one a frame ago, whatever the number of views updated in a frame.
    #[test]
    fn the_title_layout_of_a_global_matrix_and_per_view_copies_of_its_old_value_is_told_apart() {
        let (p, p_inv) = crate::fg::projection(0.9, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        for count in [1usize, 2] {
            let mut w = vec![0u8; 0x350];
            put(&mut w, 0x300, &p, false);
            let mut global = IDENTITY;
            let mut tracker = Tracker::default();
            let mut last = None;
            for t in 0..6 {
                for v in 0..count {
                    // the update of view v: old global to the view's slot, then the new global
                    put(&mut w, 0xf0 + 64 * v, &global, false);
                    global = mul(&rotation_y(0.1 * t as f32 + 0.01 * v as f32, [0.0, 0.0, 0.2 * t as f32]), &p);
                    put(&mut w, 0x70, &global, false);
                    put(&mut w, 0x170 + 64 * v, &global, false);
                }
                last = tracker.resolve(&views(&w, &p));
            }
            let v = last.unwrap();
            assert!(v.told_apart, "{count} views a frame");
            assert!(!same(&v.current, &v.previous));
            let (to_prev, _) = clip_matrices(&v, &p, &p_inv).unwrap();
            assert!(!same(&to_prev, &IDENTITY));
        }
    }

    #[test]
    fn a_camera_that_stands_still_needs_no_roles() {
        let (p, _) = crate::fg::projection(0.9, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        let a = rotation_y(0.3, [1.0, 2.0, 3.0]);
        let mut tracker = Tracker::default();
        let w = window(false, &a, &a, &p, 0x100, 0x180);
        let v = tracker.resolve(&views(&w, &p)).unwrap();
        assert!(!v.told_apart && same(&v.current, &v.previous));
    }
}
