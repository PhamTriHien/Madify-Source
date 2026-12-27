#![allow(dead_code)]

use super::shape::{
    ShapeTable, OBJ_FLAG_EXOTIC, OBJ_FLAG_FROZEN, OBJ_FLAG_HAS_ACCESSORS,
    OBJ_FLAG_NON_EXTENSIBLE, OBJ_FLAG_SEALED, PROP_CONFIGURABLE, PROP_DEFAULT, PROP_WRITABLE,
};
use super::value::{AtomId, GcRef, ShapeId, StringInterner, Value};
use std::collections::{HashMap, HashSet};

pub const OBJ_FLAG_IS_PROTO: u32 = 1 << 11;
pub const OBJ_FLAG_IS_ARGUMENTS: u32 = 1 << 12;

const INITIAL_GC_THRESHOLD: usize = 1024;
const INITIAL_GC_BYTES: usize = 16 * 1024 * 1024;
const MAX_PROTO_HOPS: usize = 64;
const DICT_COMPACT_MIN_LEN: usize = 64;

#[inline]
fn hash_str_canonical(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ 0x5354_5231_0000_0001;
    for &b in s.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h
}

#[inline]
fn hash_f64_canonical(f: f64) -> u64 {
    let bits = if f.is_nan() {
        0x7ff8_0000_0000_0000u64
    } else if f == 0.0 {
        0u64
    } else {
        f.to_bits()
    };
    let mut h = bits ^ 0x4e55_4d42_5f54_4147u64;
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h
}

#[inline]
fn hash_raw_bits(bits: u64) -> u64 {
    let mut h = bits ^ 0x5241_575f_5441_4731u64;
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h
}

#[inline]
fn normalize_key_zero(val: Value) -> Value {
    if let Some(f) = val.as_f64() {
        if f == 0.0 && f.is_sign_negative() {
            return Value::from_i32(0);
        }
    }
    val
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpvalueLoc {
    Open(usize),
    Closed(Value),
}

#[derive(Clone, Debug)]
pub struct GcUpvalue {
    pub location: UpvalueLoc,
}

#[derive(Clone, Debug)]
pub struct GcClosure {
    pub chunk_id: u32,
    pub upvalues: Vec<GcRef>,
    pub name: AtomId,
    pub arity: u16,
    pub is_arrow: bool,
    pub is_strict: bool,
    pub props: Option<GcRef>,
}

#[derive(Clone, Debug, Default)]
pub struct DictProps {
    entries: Vec<Option<(AtomId, Value, u8)>>,
    index: HashMap<AtomId, usize>,
}

impl DictProps {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.index.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    #[inline]
    pub fn contains_key(&self, key: AtomId) -> bool {
        self.index.contains_key(&key)
    }

    #[inline]
    pub fn get(&self, key: AtomId) -> Option<(Value, u8)> {
        let &idx = self.index.get(&key)?;
        self.entries[idx].map(|(_, val, attrs)| (val, attrs))
    }

    pub fn set(&mut self, key: AtomId, val: Value, attrs: u8) -> bool {
        if let Some(&idx) = self.index.get(&key) {
            if let Some((_, slot_val, slot_attrs)) = self.entries[idx].as_mut() {
                if (*slot_attrs & PROP_WRITABLE) == 0 {
                    return false;
                }
                *slot_val = val;
                return true;
            }
        }
        let idx = self.entries.len();
        self.entries.push(Some((key, val, attrs)));
        self.index.insert(key, idx);
        true
    }

    fn insert_preserved(&mut self, key: AtomId, val: Value, attrs: u8) {
        let idx = self.entries.len();
        self.entries.push(Some((key, val, attrs)));
        self.index.insert(key, idx);
    }

    pub fn delete(&mut self, key: AtomId) -> bool {
        let Some(&idx) = self.index.get(&key) else {
            return false;
        };
        let Some((_, _, attrs)) = self.entries[idx] else {
            self.index.remove(&key);
            return false;
        };
        if (attrs & PROP_CONFIGURABLE) == 0 {
            return false;
        }
        self.entries[idx] = None;
        self.index.remove(&key);
        if self.entries.len() > DICT_COMPACT_MIN_LEN && self.entries.len() > self.index.len() * 2 {
            self.compact();
        }
        true
    }

    fn compact(&mut self) {
        let mut compacted = Vec::with_capacity(self.index.len());
        self.index.clear();
        for entry in self.entries.drain(..) {
            if let Some((k, v, a)) = entry {
                let new_idx = compacted.len();
                compacted.push(Some((k, v, a)));
                self.index.insert(k, new_idx);
            }
        }
        self.entries = compacted;
    }

    pub fn iter_live(&self) -> impl Iterator<Item = (AtomId, Value, u8)> + '_ {
        self.entries.iter().filter_map(|e| *e)
    }
}

#[derive(Clone, Debug)]
pub struct GcObject {
    pub shape: ShapeId,
    pub proto: Option<GcRef>,
    pub flags: u32,
    pub slots: Vec<Value>,
    pub dict: Option<Box<DictProps>>,
    pub elements: Vec<Value>,
    pub host_tag: u32,
}

impl GcObject {
    pub fn new(proto: Option<GcRef>) -> Self {
        Self {
            shape: ShapeId::ROOT,
            proto,
            flags: 0,
            slots: Vec::new(),
            dict: None,
            elements: Vec::new(),
            host_tag: 0,
        }
    }

    #[inline]
    pub fn is_fast_plain(&self) -> bool {
        self.dict.is_none() && (self.flags & (OBJ_FLAG_HAS_ACCESSORS | OBJ_FLAG_EXOTIC)) == 0
    }
}

#[derive(Clone, Debug, Default)]
pub struct GcMap {
    entries: Vec<Option<(Value, Value)>>,
    buckets: HashMap<u64, Vec<usize>>,
    live_len: usize,
}

impl GcMap {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.live_len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_len == 0
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.buckets.clear();
        self.live_len = 0;
    }

    pub fn iter(&self) -> impl Iterator<Item = (Value, Value)> + '_ {
        self.entries.iter().filter_map(|e| *e)
    }

    fn compact(&mut self) {
        let mut new_entries = Vec::with_capacity(self.live_len);
        let mut index_map = vec![usize::MAX; self.entries.len()];
        for (old_idx, slot) in self.entries.drain(..).enumerate() {
            if let Some(kv) = slot {
                index_map[old_idx] = new_entries.len();
                new_entries.push(Some(kv));
            }
        }
        self.entries = new_entries;
        for bucket in self.buckets.values_mut() {
            for idx in bucket.iter_mut() {
                *idx = index_map[*idx];
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct GcSet {
    entries: Vec<Option<Value>>,
    buckets: HashMap<u64, Vec<usize>>,
    live_len: usize,
}

impl GcSet {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.live_len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_len == 0
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.buckets.clear();
        self.live_len = 0;
    }

    pub fn iter(&self) -> impl Iterator<Item = Value> + '_ {
        self.entries.iter().filter_map(|e| *e)
    }

    fn compact(&mut self) {
        let mut new_entries = Vec::with_capacity(self.live_len);
        let mut index_map = vec![usize::MAX; self.entries.len()];
        for (old_idx, slot) in self.entries.drain(..).enumerate() {
            if let Some(v) = slot {
                index_map[old_idx] = new_entries.len();
                new_entries.push(Some(v));
            }
        }
        self.entries = new_entries;
        for bucket in self.buckets.values_mut() {
            for idx in bucket.iter_mut() {
                *idx = index_map[*idx];
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct GcWeakMap {
    pub entries: HashMap<GcRef, Value>,
}

impl GcWeakMap {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WellKnownAtoms {
    pub empty: AtomId,
    pub length: AtomId,
    pub prototype: AtomId,
    pub constructor: AtomId,
    pub name: AtomId,
    pub size: AtomId,
    pub push: AtomId,
    pub pop: AtomId,
    pub slice: AtomId,
    pub index_of: AtomId,
    pub includes: AtomId,
    pub join: AtomId,
    pub shift: AtomId,
    pub unshift: AtomId,
    pub for_each: AtomId,
    pub map: AtomId,
    pub filter: AtomId,
    pub substring: AtomId,
    pub starts_with: AtomId,
    pub ends_with: AtomId,
    pub char_code_at: AtomId,
    pub char_at: AtomId,
    pub split: AtomId,
    pub trim: AtomId,
    pub to_lower_case: AtomId,
    pub call: AtomId,
    pub apply: AtomId,
    pub proto: AtomId,
    pub to_string: AtomId,
    pub value_of: AtomId,
    pub typeof_undefined: AtomId,
    pub typeof_object: AtomId,
    pub typeof_boolean: AtomId,
    pub typeof_number: AtomId,
    pub typeof_string: AtomId,
    pub typeof_function: AtomId,
    pub typeof_symbol: AtomId,
    pub typeof_bigint: AtomId,
}

impl WellKnownAtoms {
    fn intern_all(interner: &mut StringInterner) -> Self {
        Self {
            empty: interner.intern(""),
            length: interner.intern("length"),
            prototype: interner.intern("prototype"),
            constructor: interner.intern("constructor"),
            name: interner.intern("name"),
            size: interner.intern("size"),
            push: interner.intern("push"),
            pop: interner.intern("pop"),
            slice: interner.intern("slice"),
            index_of: interner.intern("indexOf"),
            includes: interner.intern("includes"),
            join: interner.intern("join"),
            shift: interner.intern("shift"),
            unshift: interner.intern("unshift"),
            for_each: interner.intern("forEach"),
            map: interner.intern("map"),
            filter: interner.intern("filter"),
            substring: interner.intern("substring"),
            starts_with: interner.intern("startsWith"),
            ends_with: interner.intern("endsWith"),
            char_code_at: interner.intern("charCodeAt"),
            char_at: interner.intern("charAt"),
            split: interner.intern("split"),
            trim: interner.intern("trim"),
            to_lower_case: interner.intern("toLowerCase"),
            call: interner.intern("call"),
            apply: interner.intern("apply"),
            proto: interner.intern("__proto__"),
            to_string: interner.intern("toString"),
            value_of: interner.intern("valueOf"),
            typeof_undefined: interner.intern("undefined"),
            typeof_object: interner.intern("object"),
            typeof_boolean: interner.intern("boolean"),
            typeof_number: interner.intern("number"),
            typeof_string: interner.intern("string"),
            typeof_function: interner.intern("function"),
            typeof_symbol: interner.intern("symbol"),
            typeof_bigint: interner.intern("bigint"),
        }
    }

    #[inline]
    pub fn typeof_atom(&self, s: &str) -> Option<AtomId> {
        Some(match s {
            "undefined" => self.typeof_undefined,
            "object" => self.typeof_object,
            "boolean" => self.typeof_boolean,
            "number" => self.typeof_number,
            "string" => self.typeof_string,
            "function" => self.typeof_function,
            "symbol" => self.typeof_symbol,
            "bigint" => self.typeof_bigint,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub enum GcKind {
    String(Box<str>),
    Object(Box<GcObject>),
    Array(Vec<Value>),
    Closure(Box<GcClosure>),
    Upvalue(GcUpvalue),
    Map(Box<GcMap>),
    Set(Box<GcSet>),
    WeakMap(Box<GcWeakMap>),
    HostBridge(u32),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GcStats {
    pub live_objects: usize,
    pub total_allocated: u64,
    pub total_collected: u64,
    pub collections: u64,
    pub next_gc_threshold: usize,
}

#[derive(Clone, Debug)]
struct GcCell {
    kind: GcKind,
    marked: bool,
    age: u8,
}

#[derive(Debug)]
pub struct GcHeap {
    pub shapes: ShapeTable,
    pub interner: StringInterner,
    pub atoms: WellKnownAtoms,
    slots: Vec<Option<GcCell>>,
    free_list: Vec<u32>,
    roots: Vec<GcRef>,
    last_collect_dropped_proto: bool,
    live_objects: usize,
    next_gc_threshold: usize,
    string_bytes: usize,
    next_gc_bytes: usize,
    total_allocated: u64,
    total_collected: u64,
    collections: u64,
}

impl Default for GcHeap {
    fn default() -> Self {
        Self::new()
    }
}

impl GcHeap {
    pub fn new() -> Self {
        let mut interner = StringInterner::new();
        let atoms = WellKnownAtoms::intern_all(&mut interner);
        Self {
            shapes: ShapeTable::new(),
            interner,
            atoms,
            slots: Vec::new(),
            free_list: Vec::new(),
            roots: Vec::new(),
            last_collect_dropped_proto: false,
            live_objects: 0,
            next_gc_threshold: INITIAL_GC_THRESHOLD,
            string_bytes: 0,
            next_gc_bytes: INITIAL_GC_BYTES,
            total_allocated: 0,
            total_collected: 0,
            collections: 0,
        }
    }

    pub fn alloc(&mut self, kind: GcKind) -> GcRef {
        let mark_proto = match &kind {
            GcKind::String(s) => {
                self.string_bytes = self.string_bytes.saturating_add(s.len());
                None
            }
            GcKind::Object(obj) => obj.proto.filter(|&p| p != GcRef::INVALID),
            _ => None,
        };
        if let Some(proto) = mark_proto {
            if let Some(proto_obj) = self.get_object_mut(proto) {
                proto_obj.flags |= OBJ_FLAG_IS_PROTO;
            }
        }
        let cell = GcCell {
            kind,
            marked: false,
            age: 0,
        };
        let idx = if let Some(free_idx) = self.free_list.pop() {
            self.slots[free_idx as usize] = Some(cell);
            free_idx
        } else {
            let mut id = self.slots.len() as u32;
            if GcRef(id) == GcRef::INVALID {
                self.slots.push(None);
                id = self.slots.len() as u32;
            }
            self.slots.push(Some(cell));
            id
        };
        self.live_objects += 1;
        self.total_allocated += 1;
        GcRef(idx)
    }

    #[inline]
    pub fn alloc_object(&mut self, proto: Option<GcRef>) -> GcRef {
        self.alloc(GcKind::Object(Box::new(GcObject::new(proto))))
    }

    #[inline]
    pub fn alloc_array(&mut self, elems: Vec<Value>) -> GcRef {
        self.alloc(GcKind::Array(elems))
    }

    #[inline]
    pub fn alloc_string(&mut self, s: &str) -> GcRef {
        self.alloc(GcKind::String(Box::from(s)))
    }

    #[inline]
    pub fn alloc_string_boxed(&mut self, s: Box<str>) -> GcRef {
        self.alloc(GcKind::String(s))
    }

    #[inline]
    pub fn alloc_closure(&mut self, closure: GcClosure) -> GcRef {
        self.alloc(GcKind::Closure(Box::new(closure)))
    }

    #[inline]
    pub fn alloc_upvalue(&mut self, loc: UpvalueLoc) -> GcRef {
        self.alloc(GcKind::Upvalue(GcUpvalue { location: loc }))
    }

    #[inline]
    pub fn alloc_map(&mut self) -> GcRef {
        self.alloc(GcKind::Map(Box::new(GcMap::new())))
    }

    #[inline]
    pub fn alloc_set(&mut self) -> GcRef {
        self.alloc(GcKind::Set(Box::new(GcSet::new())))
    }

    #[inline]
    pub fn alloc_weak_map(&mut self) -> GcRef {
        self.alloc(GcKind::WeakMap(Box::new(GcWeakMap::new())))
    }

    #[inline]
    pub fn get(&self, r: GcRef) -> Option<&GcKind> {
        if r == GcRef::INVALID {
            return None;
        }
        self.slots
            .get(r.0 as usize)
            .and_then(|s| s.as_ref())
            .map(|c| &c.kind)
    }

    #[inline]
    pub fn get_mut(&mut self, r: GcRef) -> Option<&mut GcKind> {
        if r == GcRef::INVALID {
            return None;
        }
        self.slots
            .get_mut(r.0 as usize)
            .and_then(|s| s.as_mut())
            .map(|c| &mut c.kind)
    }

    #[inline]
    pub fn get_object(&self, r: GcRef) -> Option<&GcObject> {
        match self.get(r) {
            Some(GcKind::Object(obj)) => Some(obj),
            _ => None,
        }
    }

    #[inline]
    pub fn get_object_mut(&mut self, r: GcRef) -> Option<&mut GcObject> {
        match self.get_mut(r) {
            Some(GcKind::Object(obj)) => Some(obj),
            _ => None,
        }
    }

    #[inline]
    pub fn get_str(&self, val: Value) -> Option<&str> {
        if let Some(atom) = val.as_atom() {
            if atom.is_valid() {
                return Some(self.interner.get(atom));
            }
            return None;
        }
        if let Some(r) = val.as_gc() {
            if let Some(GcKind::String(s)) = self.get(r) {
                return Some(s.as_ref());
            }
        }
        None
    }

    #[inline]
    pub fn is_live(&self, r: GcRef) -> bool {
        if r == GcRef::INVALID {
            return false;
        }
        self.slots
            .get(r.0 as usize)
            .is_some_and(|slot| slot.is_some())
    }

    #[inline]
    pub(crate) fn is_proto(&self, r: GcRef) -> bool {
        self.get_object(r)
            .is_some_and(|o| (o.flags & OBJ_FLAG_IS_PROTO) != 0)
    }

    #[inline]
    pub fn last_collect_dropped_proto(&self) -> bool {
        self.last_collect_dropped_proto
    }

    pub fn trim(&mut self) {
        let mut popped = false;
        while matches!(self.slots.last(), Some(None)) {
            self.slots.pop();
            popped = true;
        }
        let slots_len = self.slots.len();
        if popped {
            self.free_list.retain(|&idx| (idx as usize) < slots_len);
        }
        let desired_slots_cap = slots_len.saturating_mul(2).saturating_add(4096);
        if self.slots.capacity() > desired_slots_cap {
            self.slots.shrink_to(desired_slots_cap);
        }
        let desired_free_cap = self.free_list.len().saturating_mul(2).saturating_add(4096);
        if self.free_list.capacity() > desired_free_cap {
            self.free_list.shrink_to(desired_free_cap);
        }
    }

    pub fn add_root(&mut self, r: GcRef) {
        if r != GcRef::INVALID {
            self.roots.push(r);
        }
    }

    pub fn remove_root(&mut self, r: GcRef) {
        if let Some(pos) = self.roots.iter().rposition(|&x| x == r) {
            self.roots.swap_remove(pos);
        }
    }

    pub fn remove_roots_set(&mut self, dead: &HashSet<GcRef>) {
        if !dead.is_empty() {
            self.roots.retain(|r| !dead.contains(r));
        }
    }

    #[inline]
    pub fn string_bytes(&self) -> usize {
        self.string_bytes
    }

    pub fn live_host_bridge_indices(&self, out: &mut HashSet<u32>) {
        for cell in self.slots.iter().flatten() {
            if let GcKind::HostBridge(idx) = &cell.kind {
                out.insert(*idx);
            }
        }
    }

    #[inline]
    pub fn should_collect(&self) -> bool {
        self.live_objects >= self.next_gc_threshold || self.string_bytes >= self.next_gc_bytes
    }

    pub fn collect(&mut self, extra_roots: &[Value]) -> usize {
        #[inline]
        fn mark_ref(slots: &mut [Option<GcCell>], gray: &mut Vec<GcRef>, r: GcRef) {
            if r == GcRef::INVALID {
                return;
            }
            if let Some(Some(cell)) = slots.get_mut(r.0 as usize) {
                if !cell.marked {
                    cell.marked = true;
                    gray.push(r);
                }
            }
        }

        #[inline]
        fn mark_val(slots: &mut [Option<GcCell>], gray: &mut Vec<GcRef>, v: Value) {
            if let Some(r) = v.as_gc() {
                mark_ref(slots, gray, r);
            }
        }

        let mut gray: Vec<GcRef> = Vec::with_capacity(self.roots.len() + extra_roots.len());
        let mut marked_weak_maps: Vec<GcRef> = Vec::new();

        for &r in &self.roots {
            mark_ref(&mut self.slots, &mut gray, r);
        }
        for &v in extra_roots {
            mark_val(&mut self.slots, &mut gray, v);
        }

        loop {
            while let Some(r) = gray.pop() {
                let idx = r.0 as usize;
                let Some(cell) = self.slots[idx].take() else {
                    continue;
                };
                match &cell.kind {
                    GcKind::String(_) | GcKind::HostBridge(_) => {}
                    GcKind::Object(obj) => {
                        if let Some(proto) = obj.proto {
                            mark_ref(&mut self.slots, &mut gray, proto);
                        }
                        for &v in &obj.slots {
                            mark_val(&mut self.slots, &mut gray, v);
                        }
                        if let Some(dict) = &obj.dict {
                            for (_, v, _) in dict.iter_live() {
                                mark_val(&mut self.slots, &mut gray, v);
                            }
                        }
                        for &v in &obj.elements {
                            mark_val(&mut self.slots, &mut gray, v);
                        }
                    }
                    GcKind::Array(elems) => {
                        for &v in elems {
                            mark_val(&mut self.slots, &mut gray, v);
                        }
                    }
                    GcKind::Closure(cl) => {
                        for &uv in &cl.upvalues {
                            mark_ref(&mut self.slots, &mut gray, uv);
                        }
                        if let Some(props) = cl.props {
                            mark_ref(&mut self.slots, &mut gray, props);
                        }
                    }
                    GcKind::Upvalue(uv) => {
                        if let UpvalueLoc::Closed(v) = uv.location {
                            mark_val(&mut self.slots, &mut gray, v);
                        }
                    }
                    GcKind::Map(map) => {
                        for (k, v) in map.iter() {
                            mark_val(&mut self.slots, &mut gray, k);
                            mark_val(&mut self.slots, &mut gray, v);
                        }
                    }
                    GcKind::Set(set) => {
                        for v in set.iter() {
                            mark_val(&mut self.slots, &mut gray, v);
                        }
                    }
                    GcKind::WeakMap(_) => {
                        marked_weak_maps.push(r);
                    }
                }
                self.slots[idx] = Some(cell);
            }

            let mut marked_any = false;
            for &wm_ref in &marked_weak_maps {
                let idx = wm_ref.0 as usize;
                let Some(cell) = self.slots[idx].take() else {
                    continue;
                };
                if let GcKind::WeakMap(wm) = &cell.kind {
                    for (&key_ref, &val) in &wm.entries {
                        let key_live = key_ref == wm_ref
                            || (key_ref != GcRef::INVALID
                                && self
                                    .slots
                                    .get(key_ref.0 as usize)
                                    .and_then(|s| s.as_ref())
                                    .is_some_and(|c| c.marked));
                        if key_live {
                            if let Some(val_ref) = val.as_gc() {
                                if val_ref != wm_ref && val_ref != GcRef::INVALID {
                                    if let Some(Some(vc)) = self.slots.get_mut(val_ref.0 as usize) {
                                        if !vc.marked {
                                            vc.marked = true;
                                            gray.push(val_ref);
                                            marked_any = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                self.slots[idx] = Some(cell);
            }

            if !marked_any {
                break;
            }
        }

        // Prune dead ephemeron entries before clearing mark bits.
        for &wm_ref in &marked_weak_maps {
            let idx = wm_ref.0 as usize;
            let Some(mut cell) = self.slots[idx].take() else {
                continue;
            };
            if let GcKind::WeakMap(wm) = &mut cell.kind {
                wm.entries.retain(|&key_ref, _| {
                    key_ref == wm_ref
                        || (key_ref != GcRef::INVALID
                            && self
                                .slots
                                .get(key_ref.0 as usize)
                                .and_then(|s| s.as_ref())
                                .is_some_and(|c| c.marked))
                });
            }
            self.slots[idx] = Some(cell);
        }

        let mut collected = 0usize;
        let mut dropped_proto = false;
        let mut surviving_string_bytes = 0usize;
        for (idx, slot) in self.slots.iter_mut().enumerate() {
            if let Some(cell) = slot.as_mut() {
                if cell.marked {
                    cell.marked = false;
                    cell.age = cell.age.saturating_add(1);
                    if let GcKind::String(s) = &cell.kind {
                        surviving_string_bytes = surviving_string_bytes.saturating_add(s.len());
                    }
                } else {
                    if matches!(&cell.kind, GcKind::Object(o) if (o.flags & OBJ_FLAG_IS_PROTO) != 0) {
                        dropped_proto = true;
                    }
                    *slot = None;
                    self.free_list.push(idx as u32);
                    collected += 1;
                }
            }
        }

        self.last_collect_dropped_proto = dropped_proto;
        self.live_objects = self.live_objects.saturating_sub(collected);
        self.string_bytes = surviving_string_bytes;
        self.total_collected += collected as u64;
        self.collections += 1;
        self.next_gc_threshold = self.live_objects.saturating_mul(2).max(INITIAL_GC_THRESHOLD);
        self.next_gc_bytes = self.string_bytes.saturating_mul(2).max(INITIAL_GC_BYTES);
        self.trim();
        collected
    }

    #[inline]
    pub fn stats(&self) -> GcStats {
        GcStats {
            live_objects: self.live_objects,
            total_allocated: self.total_allocated,
            total_collected: self.total_collected,
            collections: self.collections,
            next_gc_threshold: self.next_gc_threshold,
        }
    }

    pub fn get_prop_with_meta(
        &self,
        obj_ref: GcRef,
        key: AtomId,
    ) -> Option<(Value, Option<(ShapeId, u32, GcRef)>)> {
        if !key.is_valid() {
            return None;
        }
        let mut cur = obj_ref;
        for _ in 0..MAX_PROTO_HOPS {
            let obj = self.get_object(cur)?;
            if let Some(ref dict) = obj.dict {
                if let Some((val, _)) = dict.get(key) {
                    return Some((val, None));
                }
            } else if let Some(slot) = self.shapes.lookup(obj.shape, key) {
                let val = obj
                    .slots
                    .get(slot.offset as usize)
                    .copied()
                    .unwrap_or(Value::UNDEFINED);
                let meta = if obj.is_fast_plain() {
                    Some((obj.shape, slot.offset, cur))
                } else {
                    None
                };
                return Some((val, meta));
            }
            cur = obj.proto?;
        }
        None
    }

    #[inline]
    pub fn get_prop(&self, obj_ref: GcRef, key: AtomId) -> Option<Value> {
        self.get_prop_with_meta(obj_ref, key).map(|(v, _)| v)
    }

    pub(crate) fn set_prop_detailed(
        &mut self,
        obj_ref: GcRef,
        key: AtomId,
        val: Value,
    ) -> (bool, Option<(ShapeId, ShapeId, u32)>) {
        self.set_prop_detailed_attrs(obj_ref, key, val, PROP_DEFAULT)
    }

    pub(crate) fn set_prop_detailed_attrs(
        &mut self,
        obj_ref: GcRef,
        key: AtomId,
        val: Value,
        attrs: u8,
    ) -> (bool, Option<(ShapeId, ShapeId, u32)>) {
        if !key.is_valid() {
            return (false, None);
        }
        let Some((flags, old_shape, is_dict, is_fast_plain)) = self
            .get_object(obj_ref)
            .map(|o| (o.flags, o.shape, o.dict.is_some(), o.is_fast_plain()))
        else {
            return (false, None);
        };
        if (flags & OBJ_FLAG_FROZEN) != 0 {
            return (false, None);
        }

        let is_proto = self.is_proto(obj_ref);

        if is_dict || old_shape == ShapeId::DICTIONARY {
            let Some(obj) = self.get_object_mut(obj_ref) else {
                return (false, None);
            };
            let dict = match obj.dict.as_mut() {
                Some(d) => d,
                None => {
                    if (flags & (OBJ_FLAG_NON_EXTENSIBLE | OBJ_FLAG_SEALED)) != 0 {
                        return (false, None);
                    }
                    obj.dict.get_or_insert_with(|| Box::new(DictProps::new()))
                }
            };
            if !dict.contains_key(key)
                && (flags & (OBJ_FLAG_NON_EXTENSIBLE | OBJ_FLAG_SEALED)) != 0
            {
                return (false, None);
            }
            let ok = dict.set(key, val, attrs);
            if ok && is_proto {
                self.shapes.bump_epoch();
            }
            return (ok, None);
        }

        if let Some(slot) = self.shapes.lookup(old_shape, key) {
            if (slot.attrs & PROP_WRITABLE) == 0 {
                return (false, None);
            }
            let Some(obj) = self.get_object_mut(obj_ref) else {
                return (false, None);
            };
            let off = slot.offset as usize;
            if off < obj.slots.len() {
                obj.slots[off] = val;
            } else {
                obj.slots.resize(off + 1, Value::UNDEFINED);
                obj.slots[off] = val;
            }
            if is_proto {
                self.shapes.bump_epoch();
            }
            let meta = if is_fast_plain {
                Some((old_shape, old_shape, slot.offset))
            } else {
                None
            };
            return (true, meta);
        }

        if (flags & (OBJ_FLAG_NON_EXTENSIBLE | OBJ_FLAG_SEALED)) != 0 {
            return (false, None);
        }

        if let Some((new_shape, offset)) = self.shapes.transition(old_shape, key, attrs) {
            let Some(obj) = self.get_object_mut(obj_ref) else {
                return (false, None);
            };
            obj.shape = new_shape;
            let off = offset as usize;
            if obj.slots.len() == off {
                obj.slots.push(val);
            } else if off < obj.slots.len() {
                obj.slots[off] = val;
            } else {
                obj.slots.resize(off + 1, Value::UNDEFINED);
                obj.slots[off] = val;
            }
            if is_proto {
                self.shapes.bump_epoch();
            }
            let meta = if is_fast_plain {
                Some((old_shape, new_shape, offset))
            } else {
                None
            };
            return (true, meta);
        }

        // Transition cap exceeded: convert object to insertion-ordered dictionary mode.
        let ordered = self.shapes.keys_in_order(old_shape);
        let Some(obj) = self.get_object_mut(obj_ref) else {
            return (false, None);
        };
        let mut dict = DictProps::new();
        for (k, slot) in ordered {
            let v = obj
                .slots
                .get(slot.offset as usize)
                .copied()
                .unwrap_or(Value::UNDEFINED);
            dict.insert_preserved(k, v, slot.attrs);
        }
        dict.insert_preserved(key, val, attrs);
        obj.slots.clear();
        obj.shape = ShapeId::DICTIONARY;
        obj.dict = Some(Box::new(dict));
        self.shapes.bump_epoch();
        (true, None)
    }

    #[inline]
    pub fn set_prop_with_meta(
        &mut self,
        obj_ref: GcRef,
        key: AtomId,
        val: Value,
    ) -> Option<(ShapeId, ShapeId, u32)> {
        self.set_prop_detailed(obj_ref, key, val).1
    }

    pub fn delete_prop(&mut self, obj_ref: GcRef, key: AtomId) -> bool {
        if !key.is_valid() {
            return false;
        }
        let Some((flags, old_shape, is_dict)) = self
            .get_object(obj_ref)
            .map(|o| (o.flags, o.shape, o.dict.is_some()))
        else {
            return false;
        };

        if is_dict {
            let Some(obj) = self.get_object_mut(obj_ref) else {
                return false;
            };
            let Some(dict) = obj.dict.as_mut() else {
                return true;
            };
            let Some((_, attrs)) = dict.get(key) else {
                return true;
            };
            if (attrs & PROP_CONFIGURABLE) == 0
                || (flags & (OBJ_FLAG_FROZEN | OBJ_FLAG_SEALED)) != 0
            {
                return false;
            }
            if dict.delete(key) {
                self.shapes.bump_epoch();
                return true;
            }
            return false;
        }

        let Some(slot) = self.shapes.lookup(old_shape, key) else {
            return true;
        };
        if (slot.attrs & PROP_CONFIGURABLE) == 0
            || (flags & (OBJ_FLAG_FROZEN | OBJ_FLAG_SEALED)) != 0
        {
            return false;
        }

        let ordered = self.shapes.keys_in_order(old_shape);
        let Some(obj) = self.get_object_mut(obj_ref) else {
            return false;
        };
        let mut dict = DictProps::new();
        for (k, prop_slot) in ordered {
            if k == key {
                continue;
            }
            let v = obj
                .slots
                .get(prop_slot.offset as usize)
                .copied()
                .unwrap_or(Value::UNDEFINED);
            dict.insert_preserved(k, v, prop_slot.attrs);
        }
        obj.slots.clear();
        obj.shape = ShapeId::DICTIONARY;
        obj.dict = Some(Box::new(dict));
        self.shapes.bump_epoch();
        true
    }

    pub fn set_proto(&mut self, obj_ref: GcRef, proto: Option<GcRef>) -> bool {
        let Some((flags, cur_proto)) = self
            .get_object(obj_ref)
            .map(|o| (o.flags, o.proto))
        else {
            return false;
        };
        if cur_proto == proto {
            return true;
        }
        if (flags & (OBJ_FLAG_FROZEN | OBJ_FLAG_SEALED | OBJ_FLAG_NON_EXTENSIBLE)) != 0 {
            return false;
        }
        if let Some(p) = proto {
            if p != GcRef::INVALID {
                if let Some(proto_obj) = self.get_object_mut(p) {
                    proto_obj.flags |= OBJ_FLAG_IS_PROTO;
                }
            }
        }
        if let Some(obj) = self.get_object_mut(obj_ref) {
            obj.proto = proto;
            self.shapes.bump_epoch();
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn hash_val_key(&self, val: Value) -> u64 {
        if let Some(s) = self.get_str(val) {
            return hash_str_canonical(s);
        }
        if let Some(f) = val.as_f64() {
            return hash_f64_canonical(f);
        }
        hash_raw_bits(val.raw_bits())
    }

    #[inline]
    pub fn eq_val_key(&self, a: Value, b: Value) -> bool {
        if a.raw_bits() == b.raw_bits() {
            return true;
        }
        if let (Some(sa), Some(sb)) = (self.get_str(a), self.get_str(b)) {
            return sa == sb;
        }
        a.same_value_zero(b)
    }

    fn find_map_entry(&self, map_ref: GcRef, hash: u64, key: Value) -> Option<(usize, usize)> {
        let GcKind::Map(map) = self.get(map_ref)? else {
            return None;
        };
        let bucket = map.buckets.get(&hash)?;
        for (bucket_pos, &entry_idx) in bucket.iter().enumerate() {
            if let Some((existing_key, _)) = map.entries[entry_idx] {
                if self.eq_val_key(existing_key, key) {
                    return Some((bucket_pos, entry_idx));
                }
            }
        }
        None
    }

    pub fn map_get(&self, map_ref: GcRef, key: Value) -> Option<Value> {
        let hash = self.hash_val_key(key);
        let (_, entry_idx) = self.find_map_entry(map_ref, hash, key)?;
        if let Some(GcKind::Map(map)) = self.get(map_ref) {
            map.entries[entry_idx].map(|(_, v)| v)
        } else {
            None
        }
    }

    #[inline]
    pub fn map_has(&self, map_ref: GcRef, key: Value) -> bool {
        let hash = self.hash_val_key(key);
        self.find_map_entry(map_ref, hash, key).is_some()
    }

    pub fn map_set(&mut self, map_ref: GcRef, key: Value, val: Value) -> bool {
        if !matches!(self.get(map_ref), Some(GcKind::Map(_))) {
            return false;
        }
        let hash = self.hash_val_key(key);
        let found = self.find_map_entry(map_ref, hash, key);
        let Some(GcKind::Map(map)) = self.get_mut(map_ref) else {
            return false;
        };
        if let Some((_, entry_idx)) = found {
            if let Some((_, slot_val)) = map.entries[entry_idx].as_mut() {
                *slot_val = val;
            }
        } else {
            let norm_key = normalize_key_zero(key);
            let entry_idx = map.entries.len();
            map.entries.push(Some((norm_key, val)));
            map.buckets.entry(hash).or_default().push(entry_idx);
            map.live_len += 1;
        }
        true
    }

    pub fn map_delete(&mut self, map_ref: GcRef, key: Value) -> bool {
        let hash = self.hash_val_key(key);
        let Some((bucket_pos, entry_idx)) = self.find_map_entry(map_ref, hash, key) else {
            return false;
        };
        let Some(GcKind::Map(map)) = self.get_mut(map_ref) else {
            return false;
        };
        map.entries[entry_idx] = None;
        if let Some(bucket) = map.buckets.get_mut(&hash) {
            bucket.swap_remove(bucket_pos);
            if bucket.is_empty() {
                map.buckets.remove(&hash);
            }
        }
        map.live_len = map.live_len.saturating_sub(1);
        if map.entries.len() > DICT_COMPACT_MIN_LEN && map.entries.len() > map.live_len * 2 {
            map.compact();
        }
        true
    }

    pub fn map_clear(&mut self, map_ref: GcRef) -> bool {
        let Some(GcKind::Map(map)) = self.get_mut(map_ref) else {
            return false;
        };
        map.clear();
        true
    }

    fn find_set_entry(&self, set_ref: GcRef, hash: u64, val: Value) -> Option<(usize, usize)> {
        let GcKind::Set(set) = self.get(set_ref)? else {
            return None;
        };
        let bucket = set.buckets.get(&hash)?;
        for (bucket_pos, &entry_idx) in bucket.iter().enumerate() {
            if let Some(existing_val) = set.entries[entry_idx] {
                if self.eq_val_key(existing_val, val) {
                    return Some((bucket_pos, entry_idx));
                }
            }
        }
        None
    }

    #[inline]
    pub fn set_has(&self, set_ref: GcRef, val: Value) -> bool {
        let hash = self.hash_val_key(val);
        self.find_set_entry(set_ref, hash, val).is_some()
    }

    pub fn set_add(&mut self, set_ref: GcRef, val: Value) -> bool {
        if !matches!(self.get(set_ref), Some(GcKind::Set(_))) {
            return false;
        }
        let hash = self.hash_val_key(val);
        if self.find_set_entry(set_ref, hash, val).is_some() {
            return true;
        }
        let Some(GcKind::Set(set)) = self.get_mut(set_ref) else {
            return false;
        };
        let norm_val = normalize_key_zero(val);
        let entry_idx = set.entries.len();
        set.entries.push(Some(norm_val));
        set.buckets.entry(hash).or_default().push(entry_idx);
        set.live_len += 1;
        true
    }

    pub fn set_delete(&mut self, set_ref: GcRef, val: Value) -> bool {
        let hash = self.hash_val_key(val);
        let Some((bucket_pos, entry_idx)) = self.find_set_entry(set_ref, hash, val) else {
            return false;
        };
        let Some(GcKind::Set(set)) = self.get_mut(set_ref) else {
            return false;
        };
        set.entries[entry_idx] = None;
        if let Some(bucket) = set.buckets.get_mut(&hash) {
            bucket.swap_remove(bucket_pos);
            if bucket.is_empty() {
                set.buckets.remove(&hash);
            }
        }
        set.live_len = set.live_len.saturating_sub(1);
        if set.entries.len() > DICT_COMPACT_MIN_LEN && set.entries.len() > set.live_len * 2 {
            set.compact();
        }
        true
    }

    pub fn set_clear(&mut self, set_ref: GcRef) -> bool {
        let Some(GcKind::Set(set)) = self.get_mut(set_ref) else {
            return false;
        };
        set.clear();
        true
    }

    pub fn weak_map_set(&mut self, wm_ref: GcRef, key: GcRef, val: Value) -> bool {
        if key == GcRef::INVALID || !self.is_live(key) {
            return false;
        }
        let Some(GcKind::WeakMap(wm)) = self.get_mut(wm_ref) else {
            return false;
        };
        wm.entries.insert(key, val);
        true
    }

    #[inline]
    pub fn weak_map_get(&self, wm_ref: GcRef, key: GcRef) -> Option<Value> {
        let GcKind::WeakMap(wm) = self.get(wm_ref)? else {
            return None;
        };
        wm.entries.get(&key).copied()
    }

    #[inline]
    pub fn weak_map_has(&self, wm_ref: GcRef, key: GcRef) -> bool {
        matches!(self.get(wm_ref), Some(GcKind::WeakMap(wm)) if wm.entries.contains_key(&key))
    }

    pub fn weak_map_delete(&mut self, wm_ref: GcRef, key: GcRef) -> bool {
        let Some(GcKind::WeakMap(wm)) = self.get_mut(wm_ref) else {
            return false;
        };
        wm.entries.remove(&key).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase3a_gc_reclaims_cyclic_objects_and_closures_with_zero_leak() {
        let mut heap = GcHeap::new();
        let peer_key = heap.interner.intern("peer");
        let fn_name = heap.interner.intern("cycleFn");

        const OBJ_PAIRS: usize = 10_000;
        const CLOSURE_CYCLES: usize = 2_000;

        for _ in 0..OBJ_PAIRS {
            let a = heap.alloc_object(None);
            let b = heap.alloc_object(None);
            heap.set_prop_with_meta(a, peer_key, Value::from_gc(b));
            heap.set_prop_with_meta(b, peer_key, Value::from_gc(a));
        }

        for i in 0..CLOSURE_CYCLES {
            let uv = heap.alloc_upvalue(UpvalueLoc::Open(i));
            let cl = heap.alloc_closure(GcClosure {
                chunk_id: i as u32,
                upvalues: vec![uv],
                name: fn_name,
                arity: 1,
                is_arrow: false,
                is_strict: true,
                props: None,
            });
            if let Some(GcKind::Upvalue(u)) = heap.get_mut(uv) {
                u.location = UpvalueLoc::Closed(Value::from_gc(cl));
            }
        }

        let expected_total = OBJ_PAIRS * 2 + CLOSURE_CYCLES * 2;
        assert_eq!(heap.stats().live_objects, expected_total);
        assert!(heap.should_collect());

        let collected = heap.collect(&[]);
        assert_eq!(collected, expected_total);
        assert_eq!(heap.stats().live_objects, 0);
        assert_eq!(heap.stats().total_collected, expected_total as u64);
        assert_eq!(heap.stats().collections, 1);

        // Verify freed arena slots are reused rather than growing unboundedly.
        let mut reused = HashSet::with_capacity(64);
        for _ in 0..64 {
            let r = heap.alloc_object(None);
            assert!((r.0 as usize) < expected_total);
            assert!(reused.insert(r));
        }
        assert_eq!(reused.len(), 64);
        assert_eq!(heap.stats().live_objects, 64);

        // Deep unrooted chain verifies iterative marking avoids stack overflow.
        let next_key = heap.interner.intern("next");
        let mut head = heap.alloc_object(None);
        for _ in 0..5_000 {
            let node = heap.alloc_object(None);
            heap.set_prop_with_meta(node, next_key, Value::from_gc(head));
            head = node;
        }
        let collected_rooted = heap.collect(&[Value::from_gc(head)]);
        assert_eq!(collected_rooted, 64);
        assert_eq!(heap.stats().live_objects, 5_001);

        let collected_chain = heap.collect(&[]);
        assert_eq!(collected_chain, 5_001);
        assert_eq!(heap.stats().live_objects, 0);
    }

    #[test]
    fn phase3a_gc_ephemeron_weakmap_and_o1_map_set() {
        let mut heap = GcHeap::new();
        let back_key = heap.interner.intern("back");

        // Ephemeron WeakMap semantics, including value->key cycle & transitive chain.
        let wm = heap.alloc_weak_map();
        heap.add_root(wm);

        let k1 = heap.alloc_object(None);
        let v1 = heap.alloc_object(None);
        let k2 = heap.alloc_object(None);
        let v2 = heap.alloc_object(None);
        let k3 = heap.alloc_object(None);
        let v3 = heap.alloc_object(None);

        // Classic ephemeron cycle: unrooted k2 -> v2 -> k2 must still be collected.
        heap.set_prop_with_meta(v2, back_key, Value::from_gc(k2));

        assert!(heap.weak_map_set(wm, k1, Value::from_gc(k3)));
        assert!(heap.weak_map_set(wm, k3, Value::from_gc(v3)));
        assert!(heap.weak_map_set(wm, k2, Value::from_gc(v2)));
        // Also hold v1 directly from k1's slot to check normal retention alongside ephemeron.
        heap.set_prop_with_meta(k1, back_key, Value::from_gc(v1));

        heap.add_root(k1);
        let collected_first = heap.collect(&[]);
        assert_eq!(collected_first, 2);
        assert!(heap.is_live(k1));
        assert!(heap.is_live(v1));
        assert!(heap.is_live(k3));
        assert!(heap.is_live(v3));
        assert!(!heap.is_live(k2));
        assert!(!heap.is_live(v2));
        assert!(heap.weak_map_has(wm, k1));
        assert!(heap.weak_map_has(wm, k3));
        assert!(!heap.weak_map_has(wm, k2));
        assert_eq!(heap.weak_map_get(wm, k3), Some(Value::from_gc(v3)));

        heap.remove_root(k1);
        let collected_second = heap.collect(&[]);
        assert_eq!(collected_second, 4);
        assert!(!heap.is_live(k1));
        assert!(!heap.is_live(v1));
        assert!(!heap.is_live(k3));
        assert!(!heap.is_live(v3));
        assert!(heap.is_live(wm));
        match heap.get(wm) {
            Some(GcKind::WeakMap(inner)) => assert!(inner.is_empty()),
            other => panic!("expected WeakMap, got {other:?}"),
        }

        // O(1) insertion-ordered GcMap with SameValueZero and string equality.
        let map_ref = heap.alloc_map();
        heap.add_root(map_ref);

        let neg_zero = Value::from_f64(-0.0);
        let pos_zero = Value::from_f64(0.0);
        let int_zero = Value::from_i32(0);
        assert!(heap.map_set(map_ref, neg_zero, Value::from_i32(100)));
        assert_eq!(heap.map_get(map_ref, pos_zero), Some(Value::from_i32(100)));
        assert_eq!(heap.map_get(map_ref, int_zero), Some(Value::from_i32(100)));
        assert!(heap.map_set(map_ref, int_zero, Value::from_i32(101)));

        assert!(heap.map_set(map_ref, Value::NAN, Value::from_i32(200)));
        assert_eq!(
            heap.map_get(map_ref, Value::from_f64(f64::NAN)),
            Some(Value::from_i32(200))
        );

        let atom_hello = heap.interner.intern("hello");
        let gc_hello = heap.alloc_string("hello");
        assert!(heap.map_set(
            map_ref,
            Value::from_atom(atom_hello),
            Value::from_i32(300)
        ));
        assert_eq!(
            heap.map_get(map_ref, Value::from_gc(gc_hello)),
            Some(Value::from_i32(300))
        );
        assert!(heap.map_set(
            map_ref,
            Value::from_gc(gc_hello),
            Value::from_i32(301)
        ));

        assert!(heap.map_set(map_ref, Value::from_i32(42), Value::from_i32(400)));
        assert_eq!(
            heap.map_get(map_ref, Value::from_f64(42.0)),
            Some(Value::from_i32(400))
        );

        // Exact insertion order: 0, NaN, "hello", 42 (updates keep original position).
        let ordered_vals: Vec<Value> = match heap.get(map_ref) {
            Some(GcKind::Map(m)) => {
                assert_eq!(m.len(), 4);
                m.iter().map(|(_, v)| v).collect()
            }
            other => panic!("expected Map, got {other:?}"),
        };
        assert_eq!(
            ordered_vals,
            vec![
                Value::from_i32(101),
                Value::from_i32(200),
                Value::from_i32(301),
                Value::from_i32(400),
            ]
        );

        // Scale test: 5,000 entries + deletions + compaction.
        assert!(heap.map_clear(map_ref));
        for i in 0..5_000i32 {
            assert!(heap.map_set(map_ref, Value::from_i32(i), Value::from_i32(i * 3)));
        }
        for i in 0..5_000i32 {
            assert_eq!(
                heap.map_get(map_ref, Value::from_i32(i)),
                Some(Value::from_i32(i * 3))
            );
        }
        for i in (0..5_000i32).step_by(2) {
            assert!(heap.map_delete(map_ref, Value::from_i32(i)));
        }
        match heap.get(map_ref) {
            Some(GcKind::Map(m)) => {
                assert_eq!(m.len(), 2_500);
                let first_five: Vec<Value> = m.iter().take(5).map(|(k, _)| k).collect();
                assert_eq!(
                    first_five,
                    vec![
                        Value::from_i32(1),
                        Value::from_i32(3),
                        Value::from_i32(5),
                        Value::from_i32(7),
                        Value::from_i32(9),
                    ]
                );
            }
            other => panic!("expected Map, got {other:?}"),
        }

        // O(1) insertion-ordered GcSet with SameValueZero and string equality.
        let set_ref = heap.alloc_set();
        heap.add_root(set_ref);

        assert!(heap.set_add(set_ref, neg_zero));
        assert!(heap.set_has(set_ref, int_zero));
        assert!(heap.set_add(set_ref, pos_zero));
        assert!(heap.set_add(set_ref, Value::NAN));
        assert!(heap.set_has(set_ref, Value::from_f64(f64::NAN)));
        assert!(heap.set_add(set_ref, Value::from_atom(atom_hello)));
        assert!(heap.set_has(set_ref, Value::from_gc(gc_hello)));
        assert!(heap.set_add(set_ref, Value::from_gc(gc_hello)));
        match heap.get(set_ref) {
            Some(GcKind::Set(s)) => assert_eq!(s.len(), 3),
            other => panic!("expected Set, got {other:?}"),
        }

        assert!(heap.set_clear(set_ref));
        for i in 0..5_000i32 {
            assert!(heap.set_add(set_ref, Value::from_i32(i)));
        }
        for i in 0..5_000i32 {
            assert!(heap.set_has(set_ref, Value::from_i32(i)));
        }
        assert!(heap.set_delete(set_ref, Value::from_i32(1234)));
        assert!(!heap.set_has(set_ref, Value::from_i32(1234)));
        match heap.get(set_ref) {
            Some(GcKind::Set(s)) => assert_eq!(s.len(), 4_999),
            other => panic!("expected Set, got {other:?}"),
        }
    }

    #[test]
    fn phase9_gc_byte_pressure_reclaims_transient_strings_and_reports_live_host_bridges() {
        let mut heap = GcHeap::new();
        assert_eq!(heap.string_bytes(), 0);
        assert!(!heap.should_collect());

        let live_payload = "L".repeat(512 * 1024);
        let live_str = heap.alloc_string(&live_payload);
        heap.add_root(live_str);

        let dead_bridge_a = heap.alloc(GcKind::HostBridge(10));
        let dead_bridge_b = heap.alloc(GcKind::HostBridge(20));
        let live_bridge_direct = heap.alloc(GcKind::HostBridge(30));
        let live_bridge_indirect = heap.alloc(GcKind::HostBridge(40));
        let holder = heap.alloc_object(None);
        let prop = heap.interner.intern("bridge");
        heap.set_prop_with_meta(holder, prop, Value::from_gc(live_bridge_indirect));
        heap.add_root(live_bridge_direct);
        heap.add_root(holder);

        let transient_chunk = "T".repeat(1024 * 1024);
        const TRANSIENT_COUNT: usize = 24;
        for _ in 0..TRANSIENT_COUNT {
            let _ = heap.alloc_string(&transient_chunk);
        }

        assert!(heap.stats().live_objects < INITIAL_GC_THRESHOLD);
        let expected_total_bytes = live_payload.len() + TRANSIENT_COUNT * transient_chunk.len();
        assert_eq!(heap.string_bytes(), expected_total_bytes);
        assert!(heap.should_collect());

        let collected = heap.collect(&[]);
        assert_eq!(collected, TRANSIENT_COUNT + 2);
        assert_eq!(heap.string_bytes(), live_payload.len());
        assert!(!heap.should_collect());
        assert!(!heap.is_live(dead_bridge_a));
        assert!(!heap.is_live(dead_bridge_b));
        assert!(heap.is_live(live_str));
        assert!(heap.is_live(live_bridge_direct));
        assert!(heap.is_live(live_bridge_indirect));

        let mut live_bridges = HashSet::new();
        heap.live_host_bridge_indices(&mut live_bridges);
        assert_eq!(live_bridges.len(), 2);
        assert!(live_bridges.contains(&30));
        assert!(live_bridges.contains(&40));
        assert!(!live_bridges.contains(&10));
        assert!(!live_bridges.contains(&20));

        heap.remove_root(live_str);
        heap.remove_root(live_bridge_direct);
        heap.remove_root(holder);
        let collected_rest = heap.collect(&[]);
        assert_eq!(collected_rest, 4);
        assert_eq!(heap.string_bytes(), 0);
        live_bridges.clear();
        heap.live_host_bridge_indices(&mut live_bridges);
        assert!(live_bridges.is_empty());
    }

    #[test]
    fn phase10b_gc_cell_size_proto_flag_and_trim() {
        let cell_opt_size = std::mem::size_of::<Option<GcCell>>();
        assert!(
            cell_opt_size <= 40,
            "Option<GcCell> size regressed to {cell_opt_size} bytes (expected <= 40)"
        );

        let mut heap = GcHeap::new();
        let proto = heap.alloc_object(None);
        assert!(!heap.is_proto(proto));
        let child = heap.alloc_object(Some(proto));
        assert!(heap.is_proto(proto));
        assert!(!heap.is_proto(child));

        // Collecting non-prototype garbage must not set last_collect_dropped_proto.
        heap.add_root(child);
        let _tmp = heap.alloc_object(None);
        let _ = heap.collect(&[]);
        assert!(!heap.last_collect_dropped_proto());

        // Collecting a prototype object must set last_collect_dropped_proto.
        heap.remove_root(child);
        let _ = heap.collect(&[]);
        assert!(heap.last_collect_dropped_proto());
        assert_eq!(heap.stats().live_objects, 0);

        // Allocate many objects and collect -> trailing None slots popped by trim().
        for _ in 0..5_000 {
            let _ = heap.alloc_object(None);
        }
        let slots_before = heap.slots.len();
        assert!(slots_before >= 5_000);
        let _ = heap.collect(&[]);
        assert_eq!(heap.slots.len(), 0);
        assert!(heap.free_list.is_empty());
    }
}
