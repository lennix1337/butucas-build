//! What a walk reads of the host beside its queries, made for the harness's scene: the pool of
//! the bottom levels' triangle positions and the instance array of a top level, laid out as the
//! layer lays them (`crate::rt`, `rt/pool.rs` `Range`).

/// The pool's words for `bottoms` (each a list of geometries, each three vertices a triangle)
/// and the byte offset of each bottom level's copy in it. A copy: the geometries, the first
/// triangle of each, the triangles, then 36 bytes a triangle.
pub(super) fn pool(bottoms: &[Vec<&[[f32; 3]]>]) -> (Vec<u32>, Vec<u32>) {
    let mut words = Vec::new();
    let mut at = Vec::new();
    for geometries in bottoms {
        at.push(4 * words.len() as u32);
        words.push(geometries.len() as u32);
        let mut triangles = 0;
        for g in geometries {
            words.push(triangles);
            triangles += g.len() as u32 / 3;
        }
        words.push(triangles);
        words.extend(geometries.iter().flat_map(|g| g.iter()).flatten().map(|f| f.to_bits()));
    }
    (words, at)
}
