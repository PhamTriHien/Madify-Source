#![allow(dead_code)]

use super::value::{AtomId, ShapeId};
use std::collections::HashMap;

pub const PROP_WRITABLE: u8 = 1 << 0;
pub const PROP_ENUMERABLE: u8 = 1 << 1;
pub const PROP_CONFIGURABLE: u8 = 1 << 2;
pub const PROP_ACCESSOR: u8 = 1 << 3;
pub const PROP_DEFAULT: u8 = PROP_WRITABLE | PROP_ENUMERABLE | PROP_CONFIGURABLE;
pub const MAX_SHAPE_SLOTS: usize = 64;

pub const OBJ_FLAG_GLOBAL: u32 = 1 << 0;
pub const OBJ_FLAG_DOC: u32 = 1 << 1;
pub const OBJ_FLAG_STYLE: u32 = 1 << 2;
pub const OBJ_FLAG_DATASET: u32 = 1 << 3;
pub const OBJ_FLAG_TYPED_ARRAY: u32 = 1 << 4;
pub const OBJ_FLAG_FROZEN: u32 = 1 << 5;
pub const OBJ_FLAG_SEALED: u32 = 1 << 6;
pub const OBJ_FLAG_NON_EXTENSIBLE: u32 = 1 << 7;
pub const OBJ_FLAG_HAS_ACCESSORS: u32 = 1 << 8;
pub const OBJ_FLAG_EXOTIC: u32 = 1 << 9;
pub const OBJ_FLAG_ARRAY: u32 = 1 << 10;

const INLINE_TRANSITION_LIMIT: usize = 8;
const PROP_MAP_THRESHOLD: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PropSlot {
    pub offset: u32,
    pub attrs: u8,
}

#[derive(Clone, Debug)]
enum SmallTransitionMap {
    Empty,
    Small(Vec<(AtomId, u8, ShapeId)>),
    Large(HashMap<(AtomId, u8), ShapeId>),
}

impl SmallTransitionMap {
    #[inline]
    fn get(&self, key: AtomId, attrs: u8) -> Option<ShapeId> {
        match self {
            Self::Empty => None,
            Self::Small(entries) => entries
                .iter()
                .find(|&&(k, a, _)| k == key && a == attrs)
                .map(|&(_, _, s)| s),
            Self::Large(map) => map.get(&(key, attrs)).copied(),
        }
    }

    fn insert(&mut self, key: AtomId, attrs: u8, target: ShapeId) {
        match self {
            Self::Empty => {
                *self = Self::Small(vec![(key, attrs, target)]);
            }
            Self::Small(entries) => {
                for entry in entries.iter_mut() {
                    if entry.0 == key && entry.1 == attrs {
                        entry.2 = target;
                        return;
                    }
                }
                if entries.len() < INLINE_TRANSITION_LIMIT {
                    entries.push((key, attrs, target));
                } else {
                    let mut map = HashMap::with_capacity(entries.len() + 1);
                    for (k, a, s) in entries.drain(..) {
                        map.insert((k, a), s);
                    }
                    map.insert((key, attrs), target);
                    *self = Self::Large(map);
                }
            }
            Self::Large(map) => {
                map.insert((key, attrs), target);
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ShapeNode {
    parent: Option<ShapeId>,
    key: AtomId,
    slot: PropSlot,
    slot_count: u32,
    transitions: SmallTransitionMap,
    prop_map: Option<HashMap<AtomId, PropSlot>>,
}

#[derive(Debug)]
pub struct ShapeTable {
    shapes: Vec<ShapeNode>,
    epoch: u64,
}

impl Default for ShapeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ShapeTable {
    pub fn new() -> Self {
        let root = ShapeNode {
            parent: None,
            key: AtomId::INVALID,
            slot: PropSlot { offset: 0, attrs: 0 },
            slot_count: 0,
            transitions: SmallTransitionMap::Empty,
            prop_map: None,
        };
        Self {
            shapes: vec![root],
            epoch: 1,
        }
    }

    #[inline]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    #[inline]
    pub fn bump_epoch(&mut self) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.epoch = 1;
        }
        self.epoch
    }

    #[inline]
    pub fn is_valid(&self, shape: ShapeId) -> bool {
        shape != ShapeId::DICTIONARY && (shape.0 as usize) < self.shapes.len()
    }

    #[inline]
    pub fn slot_count(&self, shape: ShapeId) -> usize {
        if shape == ShapeId::DICTIONARY {
            return 0;
        }
        self.shapes
            .get(shape.0 as usize)
            .map_or(0, |n| n.slot_count as usize)
    }

    #[inline]
    pub fn lookup(&self, shape: ShapeId, key: AtomId) -> Option<PropSlot> {
        if !key.is_valid() || shape == ShapeId::DICTIONARY {
            return None;
        }
        let node = self.shapes.get(shape.0 as usize)?;
        if node.slot_count == 0 {
            return None;
        }
        if let Some(ref map) = node.prop_map {
            return map.get(&key).copied();
        }
        let mut cur = shape;
        while let Some(n) = self.shapes.get(cur.0 as usize) {
            if n.slot_count == 0 {
                break;
            }
            if n.key == key {
                return Some(n.slot);
            }
            match n.parent {
                Some(p) => cur = p,
                None => break,
            }
        }
        None
    }

    pub fn transition(&mut self, shape: ShapeId, key: AtomId, attrs: u8) -> Option<(ShapeId, u32)> {
        if !key.is_valid() || shape == ShapeId::DICTIONARY {
            return None;
        }
        let idx = shape.0 as usize;
        if idx >= self.shapes.len() {
            return None;
        }
        if let Some(next_id) = self.shapes[idx].transitions.get(key, attrs) {
            let offset = self.shapes[next_id.0 as usize].slot.offset;
            return Some((next_id, offset));
        }
        let parent_slots = self.shapes[idx].slot_count;
        if parent_slots as usize >= MAX_SHAPE_SLOTS {
            return None;
        }
        if self.lookup(shape, key).is_some() {
            return None;
        }
        if self.shapes.len() >= ShapeId::DICTIONARY.0 as usize {
            return None;
        }

        let new_id = ShapeId(self.shapes.len() as u32);
        let offset = parent_slots;
        let new_slot = PropSlot { offset, attrs };
        let new_slot_count = parent_slots + 1;

        let prop_map = if new_slot_count > PROP_MAP_THRESHOLD {
            let mut map = if let Some(ref parent_map) = self.shapes[idx].prop_map {
                let mut cloned = HashMap::with_capacity(new_slot_count as usize);
                cloned.extend(parent_map.iter().map(|(&k, &v)| (k, v)));
                cloned
            } else {
                let mut built = HashMap::with_capacity(new_slot_count as usize);
                let mut cur = shape;
                while let Some(n) = self.shapes.get(cur.0 as usize) {
                    if n.slot_count == 0 {
                        break;
                    }
                    built.insert(n.key, n.slot);
                    match n.parent {
                        Some(p) => cur = p,
                        None => break,
                    }
                }
                built
            };
            map.insert(key, new_slot);
            Some(map)
        } else {
            None
        };

        self.shapes.push(ShapeNode {
            parent: Some(shape),
            key,
            slot: new_slot,
            slot_count: new_slot_count,
            transitions: SmallTransitionMap::Empty,
            prop_map,
        });
        self.shapes[idx].transitions.insert(key, attrs, new_id);
        Some((new_id, offset))
    }

    pub fn keys_in_order(&self, shape: ShapeId) -> Vec<(AtomId, PropSlot)> {
        if !self.is_valid(shape) {
            return Vec::new();
        }
        let count = self.shapes[shape.0 as usize].slot_count as usize;
        let mut out = Vec::with_capacity(count);
        let mut cur = shape;
        while let Some(n) = self.shapes.get(cur.0 as usize) {
            if n.slot_count == 0 {
                break;
            }
            out.push((n.key, n.slot));
            match n.parent {
                Some(p) => cur = p,
                None => break,
            }
        }
        out.reverse();
        out
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.shapes.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.shapes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::super::value::StringInterner;
    use super::*;

    #[test]
    fn phase3a_shape_transitions_sharing_and_dict_cap() {
        let mut interner = StringInterner::new();
        let kx = interner.intern("x");
        let ky = interner.intern("y");
        let kz = interner.intern("z");

        let mut table = ShapeTable::new();
        assert_eq!(table.len(), 1);
        assert!(!table.is_empty());
        assert!(table.is_valid(ShapeId::ROOT));
        assert!(!table.is_valid(ShapeId::DICTIONARY));
        assert_eq!(table.slot_count(ShapeId::ROOT), 0);
        assert_eq!(table.epoch(), 1);
        assert_eq!(table.bump_epoch(), 2);
        assert_eq!(table.epoch(), 2);

        let (a1, ox1) = table.transition(ShapeId::ROOT, kx, PROP_DEFAULT).unwrap();
        let (a2, oy1) = table.transition(a1, ky, PROP_DEFAULT).unwrap();
        let (a3, oz1) = table.transition(a2, kz, PROP_DEFAULT).unwrap();
        assert_eq!((ox1, oy1, oz1), (0, 1, 2));
        let count_after_first = table.len();

        let (b1, ox2) = table.transition(ShapeId::ROOT, kx, PROP_DEFAULT).unwrap();
        let (b2, oy2) = table.transition(b1, ky, PROP_DEFAULT).unwrap();
        let (b3, oz2) = table.transition(b2, kz, PROP_DEFAULT).unwrap();
        assert_eq!((a1, a2, a3), (b1, b2, b3));
        assert_eq!((ox2, oy2, oz2), (0, 1, 2));
        assert_eq!(table.len(), count_after_first);

        assert_eq!(table.transition(a3, kx, PROP_DEFAULT), None);
        assert_eq!(table.transition(a3, kx, PROP_ENUMERABLE), None);
        assert_eq!(table.transition(ShapeId::DICTIONARY, kx, PROP_DEFAULT), None);
        assert_eq!(table.transition(ShapeId(9999), kx, PROP_DEFAULT), None);

        let (c1, _) = table.transition(ShapeId::ROOT, ky, PROP_DEFAULT).unwrap();
        let (c2, _) = table.transition(c1, kx, PROP_DEFAULT).unwrap();
        let (c3, _) = table.transition(c2, kz, PROP_DEFAULT).unwrap();
        assert_ne!(c3, a3);

        assert_eq!(
            table.keys_in_order(a3),
            vec![
                (kx, PropSlot { offset: 0, attrs: PROP_DEFAULT }),
                (ky, PropSlot { offset: 1, attrs: PROP_DEFAULT }),
                (kz, PropSlot { offset: 2, attrs: PROP_DEFAULT }),
            ]
        );
        assert_eq!(
            table.keys_in_order(c3),
            vec![
                (ky, PropSlot { offset: 0, attrs: PROP_DEFAULT }),
                (kx, PropSlot { offset: 1, attrs: PROP_DEFAULT }),
                (kz, PropSlot { offset: 2, attrs: PROP_DEFAULT }),
            ]
        );

        let mut cur = ShapeId::ROOT;
        let mut keys = Vec::with_capacity(MAX_SHAPE_SLOTS);
        for i in 0..MAX_SHAPE_SLOTS {
            let k = interner.intern(&format!("p{i}"));
            let (next, off) = table.transition(cur, k, PROP_DEFAULT).unwrap();
            assert_eq!(off as usize, i);
            keys.push(k);
            cur = next;
        }
        assert_eq!(table.slot_count(cur), MAX_SHAPE_SLOTS);
        for (i, &k) in keys.iter().enumerate() {
            assert_eq!(
                table.lookup(cur, k),
                Some(PropSlot {
                    offset: i as u32,
                    attrs: PROP_DEFAULT,
                })
            );
        }
        let ordered = table.keys_in_order(cur);
        assert_eq!(ordered.len(), MAX_SHAPE_SLOTS);
        for (i, (k, slot)) in ordered.into_iter().enumerate() {
            assert_eq!(k, keys[i]);
            assert_eq!(slot.offset as usize, i);
        }

        let k_overflow = interner.intern("p_overflow");
        assert_eq!(table.transition(cur, k_overflow, PROP_DEFAULT), None);

        for i in 0..12 {
            let k = interner.intern(&format!("branch_{i}"));
            let (s_first, off_first) = table.transition(ShapeId::ROOT, k, PROP_DEFAULT).unwrap();
            let (s_second, off_second) = table.transition(ShapeId::ROOT, k, PROP_DEFAULT).unwrap();
            assert_eq!(s_first, s_second);
            assert_eq!((off_first, off_second), (0, 0));
        }
    }
}
