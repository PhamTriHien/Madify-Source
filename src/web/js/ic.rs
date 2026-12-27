#![allow(dead_code)]

use super::gc::{GcHeap, OBJ_FLAG_IS_PROTO};
use super::shape::{OBJ_FLAG_FROZEN, OBJ_FLAG_NON_EXTENSIBLE, OBJ_FLAG_SEALED};
use super::value::{AtomId, GcRef, ShapeId, Value};

const IC_POLY_CAP: usize = 4;

#[derive(Clone, Copy, Debug)]
struct GetPropICEntry {
    receiver_shape: ShapeId,
    receiver_proto: Option<GcRef>,
    holder_shape: ShapeId,
    holder: Option<GcRef>,
    offset: u32,
    epoch: u64,
    is_miss: bool,
}

#[derive(Clone, Debug, Default)]
pub struct GetPropIC {
    entries: Vec<GetPropICEntry>,
    megamorphic: bool,
    hits: u64,
    misses: u64,
}

impl GetPropIC {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&mut self, heap: &GcHeap, obj_ref: GcRef, key: AtomId) -> Option<Value> {
        let obj = heap.get_object(obj_ref)?;
        let recv_shape = obj.shape;
        let recv_proto = obj.proto;
        let is_fast_plain = obj.is_fast_plain();

        if !self.megamorphic && is_fast_plain {
            let cur_epoch = heap.shapes.epoch();
            for entry in &self.entries {
                if entry.receiver_shape != recv_shape {
                    continue;
                }
                if entry.is_miss {
                    if recv_proto.is_none() && entry.epoch == cur_epoch {
                        self.hits += 1;
                        return None;
                    }
                    continue;
                }
                match entry.holder {
                    None => {
                        if let Some(&val) = obj.slots.get(entry.offset as usize) {
                            self.hits += 1;
                            return Some(val);
                        }
                    }
                    Some(holder_ref) => {
                        if entry.receiver_proto == recv_proto && entry.epoch == cur_epoch {
                            if let Some(holder_obj) = heap.get_object(holder_ref) {
                                if holder_obj.shape == entry.holder_shape
                                    && holder_obj.is_fast_plain()
                                {
                                    if let Some(&val) = holder_obj.slots.get(entry.offset as usize)
                                    {
                                        self.hits += 1;
                                        return Some(val);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        self.misses += 1;
        let Some((val, meta)) = heap.get_prop_with_meta(obj_ref, key) else {
            if !self.megamorphic {
                let cur_epoch = heap.shapes.epoch();
                self.entries.retain(|e| {
                    !(e.receiver_shape == recv_shape
                        && e.holder.is_some()
                        && (e.epoch != cur_epoch || e.receiver_proto == recv_proto))
                });
                if is_fast_plain && recv_proto.is_none() {
                    let miss_entry = GetPropICEntry {
                        receiver_shape: recv_shape,
                        receiver_proto: None,
                        holder_shape: ShapeId::ROOT,
                        holder: None,
                        offset: 0,
                        epoch: cur_epoch,
                        is_miss: true,
                    };
                    if let Some(existing) = self
                        .entries
                        .iter_mut()
                        .find(|e| e.receiver_shape == recv_shape && e.is_miss)
                    {
                        *existing = miss_entry;
                    } else if self.entries.len() < IC_POLY_CAP {
                        self.entries.push(miss_entry);
                    } else {
                        self.entries.clear();
                        self.megamorphic = true;
                    }
                }
            }
            return None;
        };

        if !self.megamorphic && is_fast_plain {
            if let Some((holder_shape, offset, holder_ref)) = meta {
                let holder = if holder_ref == obj_ref {
                    None
                } else {
                    Some(holder_ref)
                };
                let cur_epoch = heap.shapes.epoch();
                let new_entry = GetPropICEntry {
                    receiver_shape: recv_shape,
                    receiver_proto: recv_proto,
                    holder_shape,
                    holder,
                    offset,
                    epoch: cur_epoch,
                    is_miss: false,
                };
                if let Some(existing) = self.entries.iter_mut().find(|e| {
                    (e.receiver_shape == recv_shape
                        && ((e.holder.is_none() && holder.is_none())
                            || (e.holder.is_some() && e.receiver_proto == recv_proto)))
                        || (e.holder.is_some() && e.epoch != cur_epoch)
                }) {
                    *existing = new_entry;
                } else if self.entries.len() < IC_POLY_CAP {
                    self.entries.push(new_entry);
                } else {
                    self.entries.clear();
                    self.megamorphic = true;
                }
            }
        }

        Some(val)
    }

    #[inline]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    #[inline]
    pub fn misses(&self) -> u64 {
        self.misses
    }

    #[inline]
    pub fn is_megamorphic(&self) -> bool {
        self.megamorphic
    }

    pub fn reset(&mut self) {
        self.entries.clear();
        self.megamorphic = false;
        self.hits = 0;
        self.misses = 0;
    }
}

#[derive(Clone, Copy, Debug)]
struct SetPropICEntry {
    old_shape: ShapeId,
    new_shape: ShapeId,
    offset: u32,
}

#[derive(Clone, Debug, Default)]
pub struct SetPropIC {
    entries: Vec<SetPropICEntry>,
    megamorphic: bool,
    hits: u64,
    misses: u64,
}

impl SetPropIC {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, heap: &mut GcHeap, obj_ref: GcRef, key: AtomId, val: Value) -> bool {
        if !self.megamorphic {
            let mut is_proto = false;
            let fast_hit = if let Some(obj) = heap.get_object_mut(obj_ref) {
                is_proto = (obj.flags & OBJ_FLAG_IS_PROTO) != 0;
                if obj.is_fast_plain()
                    && (obj.flags & (OBJ_FLAG_FROZEN | OBJ_FLAG_SEALED | OBJ_FLAG_NON_EXTENSIBLE))
                        == 0
                {
                    let cur_shape = obj.shape;
                    let mut matched = false;
                    for entry in &self.entries {
                        if entry.old_shape != cur_shape {
                            continue;
                        }
                        let off = entry.offset as usize;
                        if entry.old_shape == entry.new_shape {
                            if off < obj.slots.len() {
                                obj.slots[off] = val;
                                matched = true;
                                break;
                            }
                        } else if obj.slots.len() == off {
                            obj.shape = entry.new_shape;
                            obj.slots.push(val);
                            matched = true;
                            break;
                        }
                    }
                    matched
                } else {
                    false
                }
            } else {
                false
            };

            if fast_hit {
                if is_proto {
                    heap.shapes.bump_epoch();
                }
                self.hits += 1;
                return true;
            }
        }

        self.misses += 1;
        let (ok, meta) = heap.set_prop_detailed(obj_ref, key, val);
        if !self.megamorphic {
            if let Some((old_shape, new_shape, offset)) = meta {
                let new_entry = SetPropICEntry {
                    old_shape,
                    new_shape,
                    offset,
                };
                if let Some(existing) = self.entries.iter_mut().find(|e| e.old_shape == old_shape) {
                    *existing = new_entry;
                } else if self.entries.len() < IC_POLY_CAP {
                    self.entries.push(new_entry);
                } else {
                    self.entries.clear();
                    self.megamorphic = true;
                }
            }
        }
        ok
    }

    #[inline]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    #[inline]
    pub fn misses(&self) -> u64 {
        self.misses
    }

    #[inline]
    pub fn is_megamorphic(&self) -> bool {
        self.megamorphic
    }

    pub fn reset(&mut self) {
        self.entries.clear();
        self.megamorphic = false;
        self.hits = 0;
        self.misses = 0;
    }
}

#[derive(Clone, Copy, Debug)]
struct CallICEntry {
    receiver_shape: ShapeId,
    receiver_proto: Option<GcRef>,
    epoch: u64,
    callee: Value,
    own_offset: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct CallIC {
    entries: Vec<CallICEntry>,
    megamorphic: bool,
    hits: u64,
    misses: u64,
}

impl CallIC {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn lookup(&mut self, heap: &GcHeap, obj_ref: GcRef, method_key: AtomId) -> Option<Value> {
        let obj = heap.get_object(obj_ref)?;
        let recv_shape = obj.shape;
        let recv_proto = obj.proto;
        let is_fast_plain = obj.is_fast_plain();

        if !self.megamorphic && is_fast_plain {
            let cur_epoch = heap.shapes.epoch();
            for entry in &self.entries {
                if entry.receiver_shape != recv_shape {
                    continue;
                }
                match entry.own_offset {
                    Some(off) => {
                        if let Some(&val) = obj.slots.get(off as usize) {
                            self.hits += 1;
                            return Some(val);
                        }
                    }
                    None => {
                        if entry.receiver_proto == recv_proto && entry.epoch == cur_epoch {
                            self.hits += 1;
                            return Some(entry.callee);
                        }
                    }
                }
            }
        }

        self.misses += 1;
        let Some((val, meta)) = heap.get_prop_with_meta(obj_ref, method_key) else {
            if !self.megamorphic {
                let cur_epoch = heap.shapes.epoch();
                self.entries.retain(|e| {
                    !(e.receiver_shape == recv_shape
                        && e.own_offset.is_none()
                        && (e.epoch != cur_epoch || e.receiver_proto == recv_proto))
                });
            }
            return None;
        };

        if !self.megamorphic && is_fast_plain {
            if let Some((_, offset, holder_ref)) = meta {
                let own_offset = if holder_ref == obj_ref {
                    Some(offset)
                } else {
                    None
                };
                let cur_epoch = heap.shapes.epoch();
                let new_entry = CallICEntry {
                    receiver_shape: recv_shape,
                    receiver_proto: recv_proto,
                    epoch: cur_epoch,
                    callee: val,
                    own_offset,
                };
                if let Some(existing) = self.entries.iter_mut().find(|e| {
                    (e.receiver_shape == recv_shape
                        && ((e.own_offset.is_some() && own_offset.is_some())
                            || (e.own_offset.is_none() && e.receiver_proto == recv_proto)))
                        || (e.own_offset.is_none() && e.epoch != cur_epoch)
                }) {
                    *existing = new_entry;
                } else if self.entries.len() < IC_POLY_CAP {
                    self.entries.push(new_entry);
                } else {
                    self.entries.clear();
                    self.megamorphic = true;
                }
            }
        }

        Some(val)
    }

    #[inline]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    #[inline]
    pub fn misses(&self) -> u64 {
        self.misses
    }

    #[inline]
    pub fn is_megamorphic(&self) -> bool {
        self.megamorphic
    }

    pub fn reset(&mut self) {
        self.entries.clear();
        self.megamorphic = false;
        self.hits = 0;
        self.misses = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::super::gc::GcClosure;
    use super::*;

    #[test]
    fn phase3a_inline_caches_monomorphic_polymorphic_and_epoch_invalidation() {
        let mut heap = GcHeap::new();
        let kx = heap.interner.intern("x");
        let ky = heap.interner.intern("y");
        let kz = heap.interner.intern("z");
        let km = heap.interner.intern("run");

        // Monomorphic own-property GetPropIC hit.
        let own_obj = heap.alloc_object(None);
        heap.set_prop_with_meta(own_obj, kx, Value::from_i32(42));

        let mut own_ic = GetPropIC::new();
        assert_eq!(own_ic.get(&heap, own_obj, kx), Some(Value::from_i32(42)));
        assert_eq!((own_ic.hits(), own_ic.misses()), (0, 1));
        assert_eq!(own_ic.get(&heap, own_obj, kx), Some(Value::from_i32(42)));
        assert_eq!(own_ic.get(&heap, own_obj, kx), Some(Value::from_i32(42)));
        assert_eq!((own_ic.hits(), own_ic.misses()), (2, 1));
        assert!(!own_ic.is_megamorphic());

        // Prototype GetPropIC hit + epoch invalidation on set_proto.
        let proto1 = heap.alloc_object(None);
        heap.set_prop_with_meta(proto1, ky, Value::from_i32(10));
        let proto2 = heap.alloc_object(None);
        heap.set_prop_with_meta(proto2, ky, Value::from_i32(99));
        let child = heap.alloc_object(Some(proto1));

        let mut proto_ic = GetPropIC::new();
        assert_eq!(proto_ic.get(&heap, child, ky), Some(Value::from_i32(10)));
        assert_eq!((proto_ic.hits(), proto_ic.misses()), (0, 1));
        assert_eq!(proto_ic.get(&heap, child, ky), Some(Value::from_i32(10)));
        assert_eq!((proto_ic.hits(), proto_ic.misses()), (1, 1));

        let epoch_before = heap.shapes.epoch();
        assert!(heap.set_proto(child, Some(proto2)));
        assert_ne!(heap.shapes.epoch(), epoch_before);

        assert_eq!(proto_ic.get(&heap, child, ky), Some(Value::from_i32(99)));
        assert_eq!((proto_ic.hits(), proto_ic.misses()), (1, 2));
        assert_eq!(proto_ic.get(&heap, child, ky), Some(Value::from_i32(99)));
        assert_eq!((proto_ic.hits(), proto_ic.misses()), (2, 2));
        assert!(!proto_ic.is_megamorphic());

        // Indirect prototype chain invalidation (grandparent swap).
        let grand1 = heap.alloc_object(None);
        heap.set_prop_with_meta(grand1, kz, Value::from_i32(7));
        let grand2 = heap.alloc_object(None);
        heap.set_prop_with_meta(grand2, kz, Value::from_i32(77));
        let mid = heap.alloc_object(Some(grand1));
        let leaf = heap.alloc_object(Some(mid));

        let mut deep_ic = GetPropIC::new();
        assert_eq!(deep_ic.get(&heap, leaf, kz), Some(Value::from_i32(7)));
        assert_eq!(deep_ic.get(&heap, leaf, kz), Some(Value::from_i32(7)));
        assert_eq!((deep_ic.hits(), deep_ic.misses()), (1, 1));

        assert!(heap.set_proto(mid, Some(grand2)));
        assert_eq!(deep_ic.get(&heap, leaf, kz), Some(Value::from_i32(77)));
        assert_eq!((deep_ic.hits(), deep_ic.misses()), (1, 2));
        assert_eq!(deep_ic.get(&heap, leaf, kz), Some(Value::from_i32(77)));
        assert_eq!((deep_ic.hits(), deep_ic.misses()), (2, 2));

        // Polymorphic (up to 4 shapes) -> Megamorphic (>4 shapes).
        let mut poly_ic = GetPropIC::new();
        let mut shaped_objs = Vec::with_capacity(5);
        for i in 0..5 {
            let o = heap.alloc_object(None);
            if i > 0 {
                let extra = heap.interner.intern(&format!("extra_{i}"));
                heap.set_prop_with_meta(o, extra, Value::from_i32(i));
            }
            heap.set_prop_with_meta(o, kx, Value::from_i32(100 + i));
            shaped_objs.push(o);
        }

        for (i, &o) in shaped_objs.iter().take(4).enumerate() {
            assert_eq!(poly_ic.get(&heap, o, kx), Some(Value::from_i32(100 + i as i32)));
            assert!(!poly_ic.is_megamorphic());
        }
        assert_eq!((poly_ic.hits(), poly_ic.misses()), (0, 4));

        for (i, &o) in shaped_objs.iter().take(4).enumerate() {
            assert_eq!(poly_ic.get(&heap, o, kx), Some(Value::from_i32(100 + i as i32)));
        }
        assert_eq!((poly_ic.hits(), poly_ic.misses()), (4, 4));
        assert!(!poly_ic.is_megamorphic());

        // 5th distinct shape transitions to megamorphic.
        assert_eq!(
            poly_ic.get(&heap, shaped_objs[4], kx),
            Some(Value::from_i32(104))
        );
        assert!(poly_ic.is_megamorphic());
        assert_eq!(
            poly_ic.get(&heap, shaped_objs[0], kx),
            Some(Value::from_i32(100))
        );
        poly_ic.reset();
        assert!(!poly_ic.is_megamorphic());
        assert_eq!((poly_ic.hits(), poly_ic.misses()), (0, 0));

        // SetPropIC: shape-transition fast path + overwrite fast path.
        let mut set_ic = SetPropIC::new();
        let o1 = heap.alloc_object(None);
        let o2 = heap.alloc_object(None);

        assert!(set_ic.set(&mut heap, o1, kx, Value::from_i32(1)));
        assert_eq!((set_ic.hits(), set_ic.misses()), (0, 1));
        assert!(set_ic.set(&mut heap, o2, kx, Value::from_i32(2)));
        assert_eq!((set_ic.hits(), set_ic.misses()), (1, 1));
        assert_eq!(
            heap.get_object(o1).unwrap().shape,
            heap.get_object(o2).unwrap().shape
        );
        assert_eq!(heap.get_prop(o2, kx), Some(Value::from_i32(2)));

        // Overwrite fast path on already-transitioned shape.
        assert!(set_ic.set(&mut heap, o1, kx, Value::from_i32(11)));
        assert_eq!((set_ic.hits(), set_ic.misses()), (1, 2));
        assert!(set_ic.set(&mut heap, o2, kx, Value::from_i32(22)));
        assert_eq!((set_ic.hits(), set_ic.misses()), (2, 2));
        assert_eq!(heap.get_prop(o1, kx), Some(Value::from_i32(11)));
        assert_eq!(heap.get_prop(o2, kx), Some(Value::from_i32(22)));

        // Frozen object must reject writes.
        let frozen = heap.alloc_object(None);
        heap.set_prop_with_meta(frozen, kx, Value::from_i32(5));
        heap.get_object_mut(frozen).unwrap().flags |= OBJ_FLAG_FROZEN;
        assert!(!set_ic.set(&mut heap, frozen, kx, Value::from_i32(6)));
        assert_eq!(heap.get_prop(frozen, kx), Some(Value::from_i32(5)));

        // CallIC: prototype method lookup + invalidation on prototype mutation.
        let fn1 = heap.alloc_closure(GcClosure {
            chunk_id: 1,
            upvalues: Vec::new(),
            name: km,
            arity: 0,
            is_arrow: false,
            is_strict: true,
            props: None,
        });
        let fn2 = heap.alloc_closure(GcClosure {
            chunk_id: 2,
            upvalues: Vec::new(),
            name: km,
            arity: 0,
            is_arrow: false,
            is_strict: true,
            props: None,
        });
        let method_proto = heap.alloc_object(None);
        heap.set_prop_with_meta(method_proto, km, Value::from_gc(fn1));
        let inst = heap.alloc_object(Some(method_proto));

        let mut call_ic = CallIC::new();
        assert_eq!(
            call_ic.lookup(&heap, inst, km),
            Some(Value::from_gc(fn1))
        );
        assert_eq!((call_ic.hits(), call_ic.misses()), (0, 1));
        assert_eq!(
            call_ic.lookup(&heap, inst, km),
            Some(Value::from_gc(fn1))
        );
        assert_eq!((call_ic.hits(), call_ic.misses()), (1, 1));

        // Overwriting method on prototype bumps epoch and invalidates CallIC.
        heap.set_prop_with_meta(method_proto, km, Value::from_gc(fn2));
        assert_eq!(
            call_ic.lookup(&heap, inst, km),
            Some(Value::from_gc(fn2))
        );
        assert_eq!((call_ic.hits(), call_ic.misses()), (1, 2));
        assert_eq!(
            call_ic.lookup(&heap, inst, km),
            Some(Value::from_gc(fn2))
        );
        assert_eq!((call_ic.hits(), call_ic.misses()), (2, 2));

        // Negative-lookup cache on proto: None objects guarded by epoch.
        let null_proto_obj = heap.alloc_object(None);
        let k_missing = heap.interner.intern("doesNotExist");
        let mut neg_ic = GetPropIC::new();
        assert_eq!(neg_ic.get(&heap, null_proto_obj, k_missing), None);
        assert_eq!((neg_ic.hits(), neg_ic.misses()), (0, 1));
        assert_eq!(neg_ic.get(&heap, null_proto_obj, k_missing), None);
        assert_eq!((neg_ic.hits(), neg_ic.misses()), (1, 1));
        // Adding the property transitions shape, invalidating the negative cache entry.
        heap.set_prop_with_meta(null_proto_obj, k_missing, Value::from_i32(123));
        assert_eq!(
            neg_ic.get(&heap, null_proto_obj, k_missing),
            Some(Value::from_i32(123))
        );
        assert_eq!((neg_ic.hits(), neg_ic.misses()), (1, 2));
    }
}
