#![allow(dead_code)]

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct AtomId(pub u32);

impl AtomId {
    pub const INVALID: Self = Self(u32::MAX);

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != u32::MAX
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct GcRef(pub u32);

impl GcRef {
    pub const INVALID: Self = Self(u32::MAX);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct ShapeId(pub u32);

impl ShapeId {
    pub const ROOT: Self = Self(0);
    pub const DICTIONARY: Self = Self(u32::MAX);
}

const CANON_NAN_BITS: u64 = 0x7ff8_0000_0000_0000;
const TAG_MASK: u64 = 0xffff_0000_0000_0000;
const PAYLOAD_MASK: u64 = 0x0000_ffff_ffff_ffff;
const TAG_SPECIAL: u64 = 0xfff9_0000_0000_0000;
const TAG_INT32: u64 = 0xfffa_0000_0000_0000;
const TAG_SYMBOL: u64 = 0xfffb_0000_0000_0000;
const TAG_NODE: u64 = 0xfffc_0000_0000_0000;
const TAG_GCREF: u64 = 0xfffd_0000_0000_0000;
const TAG_ATOM: u64 = 0xfffe_0000_0000_0000;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Value(u64);

impl Value {
    #[inline]
    const fn tag(self) -> u64 {
        self.0 & TAG_MASK
    }

    #[inline]
    const fn is_tagged(self) -> bool {
        let t = self.tag();
        t >= TAG_SPECIAL && t <= TAG_ATOM
    }
}

impl Value {
    pub const UNDEFINED: Self = Self(TAG_SPECIAL);
    pub const NULL: Self = Self(TAG_SPECIAL | 1);
    pub const FALSE: Self = Self(TAG_SPECIAL | 2);
    pub const TRUE: Self = Self(TAG_SPECIAL | 3);
    pub const HOLE: Self = Self(TAG_SPECIAL | 4);
    pub const NAN: Self = Self(CANON_NAN_BITS);

    #[inline]
    pub const fn from_bool(b: bool) -> Self {
        if b {
            Self::TRUE
        } else {
            Self::FALSE
        }
    }

    #[inline]
    pub const fn from_i32(v: i32) -> Self {
        Self(TAG_INT32 | (v as u32 as u64))
    }

    #[inline]
    pub fn from_f64(v: f64) -> Self {
        if v.is_nan() {
            Self::NAN
        } else {
            Self(v.to_bits())
        }
    }

    #[inline]
    pub fn from_number(v: f64) -> Self {
        if !v.is_nan()
            && v.fract() == 0.0
            && v >= i32::MIN as f64
            && v <= i32::MAX as f64
            && !(v == 0.0 && v.is_sign_negative())
        {
            Self::from_i32(v as i32)
        } else {
            Self::from_f64(v)
        }
    }

    #[inline]
    pub const fn from_gc(r: GcRef) -> Self {
        Self(TAG_GCREF | (r.0 as u64))
    }

    #[inline]
    pub const fn from_atom(a: AtomId) -> Self {
        Self(TAG_ATOM | (a.0 as u64))
    }

    #[inline]
    pub const fn from_symbol(id: u32) -> Self {
        Self(TAG_SYMBOL | (id as u64))
    }

    #[inline]
    pub const fn from_node(id: u32) -> Self {
        Self(TAG_NODE | (id as u64))
    }

    #[inline]
    pub const fn raw_bits(self) -> u64 {
        self.0
    }

    #[inline]
    pub const fn is_undefined(self) -> bool {
        self.0 == Self::UNDEFINED.0
    }

    #[inline]
    pub const fn is_null(self) -> bool {
        self.0 == Self::NULL.0
    }

    #[inline]
    pub const fn is_nullish(self) -> bool {
        self.0 == Self::UNDEFINED.0 || self.0 == Self::NULL.0
    }

    #[inline]
    pub const fn is_hole(self) -> bool {
        self.0 == Self::HOLE.0
    }

    #[inline]
    pub const fn is_bool(self) -> bool {
        self.0 == Self::FALSE.0 || self.0 == Self::TRUE.0
    }

    #[inline]
    pub const fn as_bool(self) -> Option<bool> {
        if self.0 == Self::TRUE.0 {
            Some(true)
        } else if self.0 == Self::FALSE.0 {
            Some(false)
        } else {
            None
        }
    }

    #[inline]
    pub const fn is_i32(self) -> bool {
        self.tag() == TAG_INT32
    }

    #[inline]
    pub const fn as_i32(self) -> Option<i32> {
        if self.is_i32() {
            Some((self.0 & PAYLOAD_MASK) as u32 as i32)
        } else {
            None
        }
    }

    #[inline]
    pub const fn is_f64(self) -> bool {
        !self.is_tagged()
    }

    #[inline]
    pub const fn is_number(self) -> bool {
        self.is_i32() || self.is_f64()
    }

    #[inline]
    pub fn as_f64(self) -> Option<f64> {
        if let Some(i) = self.as_i32() {
            Some(i as f64)
        } else if self.is_f64() {
            Some(f64::from_bits(self.0))
        } else {
            None
        }
    }

    #[inline]
    pub const fn is_gc(self) -> bool {
        self.tag() == TAG_GCREF
    }

    #[inline]
    pub const fn as_gc(self) -> Option<GcRef> {
        if self.is_gc() {
            Some(GcRef((self.0 & PAYLOAD_MASK) as u32))
        } else {
            None
        }
    }

    #[inline]
    pub const fn is_atom(self) -> bool {
        self.tag() == TAG_ATOM
    }

    #[inline]
    pub const fn as_atom(self) -> Option<AtomId> {
        if self.is_atom() {
            Some(AtomId((self.0 & PAYLOAD_MASK) as u32))
        } else {
            None
        }
    }

    #[inline]
    pub const fn is_symbol(self) -> bool {
        self.tag() == TAG_SYMBOL
    }

    #[inline]
    pub const fn as_symbol(self) -> Option<u32> {
        if self.is_symbol() {
            Some((self.0 & PAYLOAD_MASK) as u32)
        } else {
            None
        }
    }

    #[inline]
    pub const fn is_node(self) -> bool {
        self.tag() == TAG_NODE
    }

    #[inline]
    pub const fn as_node(self) -> Option<u32> {
        if self.is_node() {
            Some((self.0 & PAYLOAD_MASK) as u32)
        } else {
            None
        }
    }

    #[inline]
    pub fn is_truthy_fast(self) -> Option<bool> {
        match self.tag() {
            TAG_SPECIAL => Some(self.0 == Self::TRUE.0),
            TAG_INT32 => Some(((self.0 & PAYLOAD_MASK) as u32) != 0),
            TAG_SYMBOL | TAG_NODE => Some(true),
            TAG_GCREF | TAG_ATOM => None,
            _ => {
                let n = f64::from_bits(self.0);
                Some(n != 0.0 && !n.is_nan())
            }
        }
    }

    #[inline]
    pub fn same_value_zero(self, other: Self) -> bool {
        if self.0 == other.0 {
            return true;
        }
        match (self.as_f64(), other.as_f64()) {
            (Some(a), Some(b)) => a == b || (a.is_nan() && b.is_nan()),
            _ => false,
        }
    }
}

impl Default for Value {
    #[inline]
    fn default() -> Self {
        Self::UNDEFINED
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_undefined() {
            f.write_str("Value(undefined)")
        } else if self.is_null() {
            f.write_str("Value(null)")
        } else if let Some(b) = self.as_bool() {
            write!(f, "Value({b})")
        } else if self.is_hole() {
            f.write_str("Value(<hole>)")
        } else if let Some(i) = self.as_i32() {
            write!(f, "Value(i32:{i})")
        } else if let Some(n) = self.as_f64() {
            write!(f, "Value(f64:{n:?})")
        } else if let Some(r) = self.as_gc() {
            write!(f, "Value(gc:{})", r.0)
        } else if let Some(a) = self.as_atom() {
            write!(f, "Value(atom:{})", a.0)
        } else if let Some(s) = self.as_symbol() {
            write!(f, "Value(sym:{s})")
        } else if let Some(n) = self.as_node() {
            write!(f, "Value(node:{n})")
        } else {
            write!(f, "Value(raw:0x{:016x})", self.0)
        }
    }
}

#[derive(Debug, Default)]
pub struct StringInterner {
    strings: Vec<Arc<str>>,
    map: HashMap<Arc<str>, AtomId>,
}

impl StringInterner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern(&mut self, s: &str) -> AtomId {
        if let Some(&id) = self.map.get(s) {
            return id;
        }
        assert!(
            self.strings.len() < AtomId::INVALID.0 as usize,
            "StringInterner capacity exhausted"
        );
        let id = AtomId(self.strings.len() as u32);
        let arc: Arc<str> = Arc::from(s);
        self.strings.push(Arc::clone(&arc));
        self.map.insert(arc, id);
        id
    }

    #[inline]
    pub fn lookup(&self, s: &str) -> Option<AtomId> {
        self.map.get(s).copied()
    }

    #[inline]
    pub fn get(&self, id: AtomId) -> &str {
        self.strings
            .get(id.0 as usize)
            .map_or("", |s| &**s)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.strings.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase3a_nan_boxed_value_and_interner() {
        assert_eq!(std::mem::size_of::<Value>(), 8);

        assert!(Value::UNDEFINED.is_undefined());
        assert!(Value::UNDEFINED.is_nullish());
        assert!(!Value::UNDEFINED.is_null());
        assert!(Value::NULL.is_null());
        assert!(Value::NULL.is_nullish());
        assert!(Value::HOLE.is_hole());
        assert_eq!(Value::from_bool(false), Value::FALSE);
        assert_eq!(Value::from_bool(true), Value::TRUE);
        assert!(Value::TRUE.is_bool());
        assert_eq!(Value::TRUE.as_bool(), Some(true));
        assert_eq!(Value::FALSE.as_bool(), Some(false));
        assert_eq!(Value::UNDEFINED.as_bool(), None);

        let neg_zero = Value::from_number(-0.0);
        assert!(neg_zero.is_f64());
        assert!(!neg_zero.is_i32());
        assert!(neg_zero.is_number());
        let neg_zero_f = neg_zero.as_f64().unwrap();
        assert_eq!(neg_zero_f, 0.0);
        assert!(neg_zero_f.is_sign_negative());
        assert_eq!(neg_zero.raw_bits(), (-0.0_f64).to_bits());

        let pos_zero = Value::from_number(0.0);
        assert!(pos_zero.is_i32());
        assert_eq!(pos_zero.as_i32(), Some(0));
        assert_eq!(pos_zero.as_f64(), Some(0.0));
        assert!(pos_zero.same_value_zero(neg_zero));
        assert!(neg_zero.same_value_zero(pos_zero));

        let quiet_nan = Value::from_f64(f64::NAN);
        let neg_nan = Value::from_f64(-f64::NAN);
        let spoof_nan = Value::from_f64(f64::from_bits(TAG_GCREF | 42));
        assert_eq!(quiet_nan, Value::NAN);
        assert_eq!(neg_nan, Value::NAN);
        assert_eq!(spoof_nan, Value::NAN);
        assert!(quiet_nan.is_f64());
        assert!(quiet_nan.is_number());
        assert!(!quiet_nan.is_gc());
        assert!(quiet_nan.as_f64().unwrap().is_nan());
        assert!(quiet_nan.same_value_zero(Value::NAN));

        for &n in &[
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::MIN_POSITIVE,
            5e-324,
            -5e-324,
            1.5,
            -1e200,
            (i32::MAX as f64) + 1.0,
            (i32::MIN as f64) - 1.0,
        ] {
            let v = Value::from_number(n);
            assert!(v.is_f64());
            assert!(v.is_number());
            assert_eq!(v.as_f64().unwrap().to_bits(), n.to_bits());
        }

        for &i in &[i32::MIN, -1, 0, 1, 42, i32::MAX] {
            let v = Value::from_i32(i);
            assert!(v.is_i32());
            assert!(v.is_number());
            assert!(!v.is_f64());
            assert_eq!(v.as_i32(), Some(i));
            assert_eq!(v.as_f64(), Some(i as f64));
            assert_eq!(Value::from_number(i as f64), v);
            assert!(v.same_value_zero(Value::from_f64(i as f64)));
        }

        let gc = Value::from_gc(GcRef(123_456));
        assert!(gc.is_gc());
        assert!(!gc.is_number());
        assert_eq!(gc.as_gc(), Some(GcRef(123_456)));
        assert!(gc.same_value_zero(Value::from_gc(GcRef(123_456))));
        assert!(!gc.same_value_zero(Value::from_gc(GcRef(123_457))));

        let atom = Value::from_atom(AtomId(77));
        assert!(atom.is_atom());
        assert_eq!(atom.as_atom(), Some(AtomId(77)));
        assert!(atom.as_atom().unwrap().is_valid());
        assert!(!AtomId::INVALID.is_valid());

        let sym = Value::from_symbol(999);
        assert!(sym.is_symbol());
        assert_eq!(sym.as_symbol(), Some(999));

        let node = Value::from_node(0xdead_beef);
        assert!(node.is_node());
        assert_eq!(node.as_node(), Some(0xdead_beef));
        assert!(!sym.same_value_zero(node));

        assert_eq!(Value::UNDEFINED.is_truthy_fast(), Some(false));
        assert_eq!(Value::NULL.is_truthy_fast(), Some(false));
        assert_eq!(Value::FALSE.is_truthy_fast(), Some(false));
        assert_eq!(Value::HOLE.is_truthy_fast(), Some(false));
        assert_eq!(Value::from_i32(0).is_truthy_fast(), Some(false));
        assert_eq!(neg_zero.is_truthy_fast(), Some(false));
        assert_eq!(Value::NAN.is_truthy_fast(), Some(false));
        assert_eq!(Value::TRUE.is_truthy_fast(), Some(true));
        assert_eq!(Value::from_i32(-7).is_truthy_fast(), Some(true));
        assert_eq!(Value::from_f64(5e-324).is_truthy_fast(), Some(true));
        assert_eq!(sym.is_truthy_fast(), Some(true));
        assert_eq!(node.is_truthy_fast(), Some(true));
        assert_eq!(gc.is_truthy_fast(), None);
        assert_eq!(atom.is_truthy_fast(), None);

        let mut interner = StringInterner::new();
        assert!(interner.is_empty());
        assert_eq!(interner.lookup("length"), None);
        let a1 = interner.intern("length");
        let a2 = interner.intern("prototype");
        let a1_dup = interner.intern("length");
        assert_eq!(a1, a1_dup);
        assert_ne!(a1, a2);
        assert_eq!(interner.len(), 2);
        assert!(!interner.is_empty());
        assert_eq!(interner.lookup("length"), Some(a1));
        assert_eq!(interner.get(a1), "length");
        assert_eq!(interner.get(a2), "prototype");
        assert_eq!(interner.get(AtomId::INVALID), "");
    }
}
