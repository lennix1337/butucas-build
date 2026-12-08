//! CPU-only registry backing: canonical records stay under the sharded
//! views lock. The compact index stores IDs, never a second full key.

use super::{Shape, SHAPES};
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

enum Bucket {
    Single(u32),
    Collision(Box<[u32]>),
}

pub(super) struct HashIndex(BTreeMap<u64, Bucket>);

fn hash<T: Hash>(value: &T) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

impl HashIndex {
    fn new() -> Self {
        Self(BTreeMap::new())
    }

    fn get(&self, hash: u64, mut same: impl FnMut(u32) -> bool) -> Option<u32> {
        match self.0.get(&hash)? {
            Bucket::Single(i) => same(*i).then_some(*i),
            Bucket::Collision(ids) => ids.iter().copied().find(|&i| same(i)),
        }
    }

    fn insert(&mut self, hash: u64, i: u32) {
        use std::collections::btree_map::Entry;
        match self.0.entry(hash) {
            Entry::Vacant(e) => { e.insert(Bucket::Single(i)); }
            Entry::Occupied(mut e) => {
                let ids = match e.get() {
                    Bucket::Single(old) => vec![*old, i],
                    Bucket::Collision(old) => {
                        let mut ids = old.to_vec();
                        ids.push(i);
                        ids
                    }
                };
                e.insert(Bucket::Collision(ids.into_boxed_slice()));
            }
        }
    }

    fn remove(&mut self, hash: u64, i: u32) {
        use std::collections::btree_map::Entry;
        let Entry::Occupied(mut e) = self.0.entry(hash) else { return };
        match e.get_mut() {
            Bucket::Single(old) if *old == i => { e.remove(); }
            Bucket::Collision(ids) => {
                if let Some(at) = ids.iter().position(|&old| old == i) {
                    let mut remaining = ids.to_vec();
                    remaining.swap_remove(at);
                    if remaining.len() == 1 {
                        e.insert(Bucket::Single(remaining[0]));
                    } else {
                        *ids = remaining.into_boxed_slice();
                    }
                }
            }
            _ => {}
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.values().map(|b| match b {
            Bucket::Single(_) => 1,
            Bucket::Collision(ids) => ids.len(),
        }).sum()
    }

#[cfg(all(windows, feature = "diagnostics"))]
    fn bytes(&self) -> u64 {
        (self.0.len() * size_of::<(u64, Bucket)>() * 3 / 2
            + self.0.values().map(|b| match b {
                Bucket::Single(_) => 0,
                Bucket::Collision(ids) => std::mem::size_of_val(ids.as_ref()),
            }).sum::<usize>()) as u64
    }
}

pub(super) enum Index<T> {
    Full(BTreeMap<T, u32>),
    Compact(HashIndex),
}

impl<T: Ord + Hash> Index<T> {
    pub(super) fn new(compact: bool) -> Self {
        if compact { Self::Compact(HashIndex::new()) } else { Self::Full(BTreeMap::new()) }
    }

    pub(super) fn get(&self, key: &T, same: impl FnMut(u32) -> bool) -> Option<u32> {
        match self {
            Self::Full(map) => map.get(key).copied(),
            Self::Compact(map) => map.get(hash(key), same),
        }
    }

    /// Caller has already checked exact identity under the write lock.
    pub(super) fn insert(&mut self, key: T, i: u32) {
        match self {
            Self::Full(map) => { map.insert(key, i); }
            Self::Compact(map) => map.insert(hash(&key), i),
        }
    }

    pub(super) fn remove(&mut self, key: &T, i: u32) {
        match self {
            Self::Full(map) => { map.remove(key); }
            Self::Compact(map) => map.remove(hash(key), i),
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Full(map) => map.len(),
            Self::Compact(map) => map.len(),
        }
    }

    #[cfg(all(windows, feature = "diagnostics"))]
    pub(super) fn bytes(&self) -> u64 {
        match self {
            Self::Full(map) => (map.len() * size_of::<(T, u32)>() * 3 / 2) as u64,
            Self::Compact(map) => map.bytes(),
        }
    }
}

// The seven high-cardinality words from the upstream layout. The two
// booleans are flags, not interned words. All other words retain all 32
// bits in per-position byte dictionaries.
const RAW: [usize; 7] = [0, 3, 12, 16, 17, 19, 22];
const CODES: usize = 28 - RAW.len();
const WIDE: u8 = 4;

#[repr(C)]
struct StoredShape {
    raw: [u32; 7],
    codes: [u8; CODES],
    flags: u8,
}
const _: () = assert!(size_of::<StoredShape>() == 52);

struct Dictionary {
    values: Vec<u32>,
    codes: BTreeMap<u32, u8>,
}

impl Dictionary {
    fn new() -> Self {
        Self { values: Vec::new(), codes: BTreeMap::new() }
    }
}

pub(super) struct CompactShapes {
    records: Vec<StoredShape>,
    wide: Vec<Shape>,
    dictionaries: Box<[Dictionary; CODES]>,
}

impl CompactShapes {
    fn new() -> Self {
        Self { records: Vec::new(), wide: Vec::new(), dictionaries: Box::new(std::array::from_fn(|_| Dictionary::new())) }
    }

    fn push(&mut self, shape: Shape) {
        let (unordered, is_handle, resource, rest) = shape;
        let mut stored = StoredShape { raw: [0; 7], codes: [0; CODES], flags: u8::from(unordered) | (u8::from(is_handle) << 1) };
        let (mut raw, mut code) = (0, 0);
        // First check all dictionaries before publishing any new code.
        // A saturated dictionary uses a full inline shape instead, so
        // a persistent mip-handle record never joins the ownerless FIFO.
        for (at, value) in resource.into_iter().chain(rest).enumerate() {
            if RAW.contains(&at) {
                raw += 1;
            } else {
                let dictionary = &self.dictionaries[code];
                if dictionary.values.len() == 256 && !dictionary.codes.contains_key(&value) {
                    stored.flags = WIDE;
                    stored.raw[0] = self.wide.len() as u32;
                    self.wide.push(shape);
                    self.records.push(stored);
                    return;
                }
                code += 1;
            }
        }
        debug_assert_eq!((raw, code), (RAW.len(), CODES));
        (raw, code) = (0, 0);
        for (at, value) in resource.into_iter().chain(rest).enumerate() {
            if RAW.contains(&at) {
                stored.raw[raw] = value;
                raw += 1;
            } else {
                let dictionary = &mut self.dictionaries[code];
                let id = match dictionary.codes.get(&value) {
                    Some(&id) => id,
                    None => {
                        let id = dictionary.values.len() as u8;
                        dictionary.values.push(value);
                        dictionary.codes.insert(value, id);
                        id
                    }
                };
                stored.codes[code] = id;
                code += 1;
            }
        }
        self.records.push(stored);
    }

    fn get(&self, i: usize) -> Option<Shape> {
        let stored = self.records.get(i)?;
        if stored.flags == WIDE {
            return self.wide.get(stored.raw[0] as usize).copied();
        }
        let (mut resource, mut rest) = ([0; 14], [0; 14]);
        let (mut raw, mut code) = (0, 0);
        for (at, value) in resource.iter_mut().chain(rest.iter_mut()).enumerate() {
            *value = if RAW.contains(&at) {
                let value = stored.raw[raw];
                raw += 1;
                value
            } else {
                let value = *self.dictionaries[code].values.get(stored.codes[code] as usize)?;
                code += 1;
                value
            };
        }
        Some((stored.flags & 1 != 0, stored.flags & 2 != 0, resource, rest))
    }

    #[cfg(all(windows, feature = "diagnostics"))]
    fn bytes(&self) -> u64 {
        (self.records.capacity() * size_of::<StoredShape>()
            + self.wide.capacity() * size_of::<Shape>()
            + size_of::<[Dictionary; CODES]>()
            + self.dictionaries.iter().map(|d| d.values.capacity() * size_of::<u32>()
                + d.codes.len() * size_of::<(u32, u8)>() * 3 / 2).sum::<usize>()) as u64
    }
}

pub(super) enum Shapes {
    Full(Vec<Shape>),
    Compact(CompactShapes),
}

impl Shapes {
    pub(super) fn new(compact: bool) -> Self {
        if compact { Self::Compact(CompactShapes::new()) } else { Self::Full(Vec::new()) }
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Full(shapes) => shapes.len(),
            Self::Compact(shapes) => shapes.records.len(),
        }
    }

    pub(super) fn push(&mut self, shape: Shape) {
        debug_assert!(self.len() < SHAPES);
        match self {
            Self::Full(shapes) => shapes.push(shape),
            Self::Compact(shapes) => shapes.push(shape),
        }
    }

    pub(super) fn get(&self, i: usize) -> Option<Shape> {
        match self {
            Self::Full(shapes) => shapes.get(i).copied(),
            Self::Compact(shapes) => shapes.get(i),
        }
    }

    #[cfg(all(windows, feature = "diagnostics"))]
    pub(super) fn bytes(&self) -> u64 {
        match self {
            Self::Full(shapes) => (shapes.capacity() * size_of::<Shape>()) as u64,
            Self::Compact(shapes) => shapes.bytes(),
        }
    }

    /// Counts and backing capacities for the existing periodic census.
    #[cfg(any(test, all(windows, feature = "diagnostics")))]
    pub(super) fn compact_backing(&self) -> Option<(usize, usize, usize, usize)> {
        match self {
            Self::Full(_) => None,
            Self::Compact(shapes) => Some((
                shapes.records.len(),
                shapes.wide.len(),
                shapes.records.capacity() * size_of::<StoredShape>(),
                shapes.wide.capacity() * size_of::<Shape>(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collisions_are_exact_and_removal_preserves_other_ids() {
        use super::super::View;
        let views = [View::Constant(0x1000, 256), View::Constant(0x2000, 512), View::Shader(0x1000, None)];
        let mut index = HashIndex::new();
        for i in 0..3 {
            index.insert(42, i);
        }
        assert_eq!(index.len(), 3);
        assert_eq!(index.get(42, |i| views[i as usize] == views[1]), Some(1));
        assert_eq!(index.get(42, |i| views[i as usize] == View::Constant(0x1000, 512)), None);
        index.remove(42, 1);
        assert_eq!(index.get(42, |i| i == 1), None);
        index.remove(42, 0);
        assert_eq!(index.get(42, |i| i == 2), Some(2));
        index.remove(42, 2);
        assert_eq!(index.len(), 0);
    }

    #[test]
    fn compact_record_size() {
        assert_eq!(size_of::<StoredShape>(), 52);
        assert!(size_of::<StoredShape>() < size_of::<Shape>());
    }
}
