// Original, procedural VI monogram. Build output only; no proprietary art or
// binary resources are stored in the source tree.
use std::{env, fs, path::PathBuf};

fn inside(x: f64, y: f64, points: &[(f64, f64)]) -> bool {
    let mut hit = false;
    let mut j = points.len() - 1;
    for i in 0..points.len() {
        let (a, b) = points[i];
        let (c, d) = points[j];
        if (b > y) != (d > y) && x < (c - a) * (y - b) / (d - b) + a {
            hit = !hit;
        }
        j = i;
    }
    hit
}
fn pixel(x: f64, y: f64) -> [u8; 4] {
    let dx = (x - 0.5).abs().max(0.37) - 0.37;
    let dy = (y - 0.5).abs().max(0.37) - 0.37;
    if dx * dx + dy * dy > 0.13 * 0.13 {
        return [0; 4];
    }
    let v = [
        (0.13, 0.22),
        (0.32, 0.22),
        (0.46, 0.60),
        (0.60, 0.22),
        (0.78, 0.22),
        (0.55, 0.78),
        (0.37, 0.78),
    ];
    let mark = inside(x, y, &v) || ((0.80..=0.90).contains(&x) && (0.22..=0.78).contains(&y));
    let color = if mark {
        let t = ((y - 0.22) / 0.56).clamp(0.0, 1.0);
        [
            (255.0) as u8,
            (173.0 - 105.0 * t) as u8,
            (89.0 + 70.0 * t) as u8,
        ]
    } else {
        [
            (28.0 + 14.0 * y) as u8,
            (12.0 + 7.0 * y) as u8,
            (51.0 + 26.0 * y) as u8,
        ]
    };
    [color[2], color[1], color[0], 255]
}
fn u16le(out: &mut Vec<u8>, n: u16) {
    out.extend(n.to_le_bytes());
}
fn u32le(out: &mut Vec<u8>, n: u32) {
    out.extend(n.to_le_bytes());
}
fn image(n: usize) -> Vec<u8> {
    let stride = n.div_ceil(32) * 4;
    let mut out = Vec::new();
    for k in [40, n as u32, (n * 2) as u32] {
        u32le(&mut out, k);
    }
    u16le(&mut out, 1);
    u16le(&mut out, 32);
    for k in [0, (n * n * 4) as u32, 0, 0, 0, 0] {
        u32le(&mut out, k);
    }
    for y in (0..n).rev() {
        for x in 0..n {
            let mut sum = [0u32; 4];
            for sy in 0..4 {
                for sx in 0..4 {
                    let p = pixel(
                        (x as f64 + (sx as f64 + 0.5) / 4.0) / n as f64,
                        (y as f64 + (sy as f64 + 0.5) / 4.0) / n as f64,
                    );
                    for i in 0..4 {
                        sum[i] += u32::from(p[i]);
                    }
                }
            }
            let a = sum[3];
            for c in &sum[..3] {
                out.push((c * 255).checked_div(a).unwrap_or(0) as u8);
            }
            out.push((a / 16) as u8);
        }
    }
    out.resize(out.len() + stride * n, 0);
    out
}
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let sizes = [16usize, 24, 32, 48, 64, 128, 256];
    let images: Vec<_> = sizes.iter().map(|&n| image(n)).collect();
    let mut ico = Vec::new();
    u16le(&mut ico, 0);
    u16le(&mut ico, 1);
    u16le(&mut ico, sizes.len() as u16);
    let mut offset = 6 + sizes.len() * 16;
    for (&n, img) in sizes.iter().zip(&images) {
        ico.extend([n as u8, n as u8, 0, 0]);
        u16le(&mut ico, 1);
        u16le(&mut ico, 32);
        u32le(&mut ico, img.len() as u32);
        u32le(&mut ico, offset as u32);
        offset += img.len();
    }
    for img in images {
        ico.extend(img);
    }
    let dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let path = dir.join("victory.ico");
    fs::write(&path, ico).unwrap();
    let rc = dir.join("victory.rc");
    fs::write(
        &rc,
        format!(
            "1 ICON \"{}\"\n",
            path.to_string_lossy().replace('\\', "\\\\")
        ),
    )
    .unwrap();
    embed_resource::compile(rc, embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
