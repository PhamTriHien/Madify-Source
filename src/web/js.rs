use crate::web::css::{self, ComputedStyle};
use crate::web::dom::{CanvasBuffer, Document, DomMutation, NodeId, NodeKind};
use crate::web::ext_runtime::{ExtRuntime, HostCmd};
use crate::web::html;
use crate::web::net::{self, CookieJar, CredentialsMode, HttpRequest, HttpResponse, NetErr, RedirectMode, WsEvent};
use crate::web::regex::{JsRegex, RegexFlags};
use crate::web::url::{b64_decode, b64_encode, encode_uri_component, parse_query, percent_decode, ParsedUrl};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};

const MAX_STEPS: usize = 8_000_000;
const MAX_DEPTH: usize = 256;
const MAX_MICROTASKS: usize = 50_000;
const MAX_JSON_DEPTH: usize = 64;
const WINDOW_NODE_ID: NodeId = NodeId(usize::MAX);

const SYM_ITERATOR: u64 = 1;
const SYM_TO_STRING_TAG: u64 = 2;
const SYM_HAS_INSTANCE: u64 = 3;
const SYM_ASYNC_ITERATOR: u64 = 4;
const SYM_SPECIES: u64 = 5;
const SYM_TO_PRIMITIVE: u64 = 6;

static PRNG_SEQ: AtomicU64 = AtomicU64::new(1);
static PORT_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_HOST_RPC_ID: AtomicU64 = AtomicU64::new(1);
static CLASS_SEQ: AtomicU64 = AtomicU64::new(1);
static SYM_SEQ: AtomicU64 = AtomicU64::new(100);

#[inline]
fn check_budget(ctx: &mut JsCtx) -> Result<(), JsErr> {
    ctx.steps += 1;
    if ctx.steps > MAX_STEPS {
        return Err("script step limit exceeded".into());
    }
    if ctx.steps & 0xFFF == 0 && ctx.deadline.is_some_and(|d| Instant::now() >= d) {
        return Err("script time limit exceeded".into());
    }
    Ok(())
}

#[derive(Clone, Debug)]
enum WeakKey {
    Obj(Weak<RefCell<JsObject>>),
    Arr(Weak<RefCell<JsArray>>),
    Func(Weak<JsFunc>),
    Class(Weak<JsClass>),
    RegExp(Weak<RefCell<JsRegExp>>),
    Map(Weak<RefCell<Vec<(JsVal, JsVal)>>>),
    Set(Weak<RefCell<Vec<JsVal>>>),
    Promise(Weak<RefCell<PromiseInner>>),
    Proxy(Weak<RefCell<JsProxy>>),
    Node(NodeId),
}

impl WeakKey {
    fn is_alive(&self) -> bool {
        match self {
            Self::Obj(w) => w.strong_count() > 0,
            Self::Arr(w) => w.strong_count() > 0,
            Self::Func(w) => w.strong_count() > 0,
            Self::Class(w) => w.strong_count() > 0,
            Self::RegExp(w) => w.strong_count() > 0,
            Self::Map(w) => w.strong_count() > 0,
            Self::Set(w) => w.strong_count() > 0,
            Self::Promise(w) => w.strong_count() > 0,
            Self::Proxy(w) => w.strong_count() > 0,
            Self::Node(_) => true,
        }
    }
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Obj(a), Self::Obj(b)) => Weak::ptr_eq(a, b),
            (Self::Arr(a), Self::Arr(b)) => Weak::ptr_eq(a, b),
            (Self::Func(a), Self::Func(b)) => Weak::ptr_eq(a, b),
            (Self::Class(a), Self::Class(b)) => Weak::ptr_eq(a, b),
            (Self::RegExp(a), Self::RegExp(b)) => Weak::ptr_eq(a, b),
            (Self::Map(a), Self::Map(b)) => Weak::ptr_eq(a, b),
            (Self::Set(a), Self::Set(b)) => Weak::ptr_eq(a, b),
            (Self::Promise(a), Self::Promise(b)) => Weak::ptr_eq(a, b),
            (Self::Proxy(a), Self::Proxy(b)) => Weak::ptr_eq(a, b),
            (Self::Node(a), Self::Node(b)) => a == b,
            _ => false,
        }
    }
}

fn weak_key_of(v: &JsVal) -> Option<WeakKey> {
    match v {
        JsVal::Obj(o) => Some(WeakKey::Obj(Rc::downgrade(o))),
        JsVal::Arr(a) => Some(WeakKey::Arr(Rc::downgrade(a))),
        JsVal::Func(f) => Some(WeakKey::Func(Rc::downgrade(f))),
        JsVal::Class(c) => Some(WeakKey::Class(Rc::downgrade(c))),
        JsVal::RegExp(r) => Some(WeakKey::RegExp(Rc::downgrade(r))),
        JsVal::Map(m) => Some(WeakKey::Map(Rc::downgrade(m))),
        JsVal::Set(s) => Some(WeakKey::Set(Rc::downgrade(s))),
        JsVal::Promise(p) => Some(WeakKey::Promise(Rc::downgrade(&p.0))),
        JsVal::Proxy(p) => Some(WeakKey::Proxy(Rc::downgrade(p))),
        JsVal::Node(id) => Some(WeakKey::Node(*id)),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypedArrayKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
}

impl TypedArrayKind {
    fn elem_size(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }
    fn tag(self) -> &'static str {
        match self {
            Self::Int8 => "Int8Array",
            Self::Uint8 => "Uint8Array",
            Self::Uint8Clamped => "Uint8ClampedArray",
            Self::Int16 => "Int16Array",
            Self::Uint16 => "Uint16Array",
            Self::Int32 => "Int32Array",
            Self::Uint32 => "Uint32Array",
            Self::Float32 => "Float32Array",
            Self::Float64 => "Float64Array",
        }
    }
    fn read(self, bytes: &[u8], off: usize) -> Option<f64> {
        let sz = self.elem_size();
        let slice = bytes.get(off..off.checked_add(sz)?)?;
        Some(match self {
            Self::Int8 => slice[0] as i8 as f64,
            Self::Uint8 | Self::Uint8Clamped => slice[0] as f64,
            Self::Int16 => i16::from_le_bytes([slice[0], slice[1]]) as f64,
            Self::Uint16 => u16::from_le_bytes([slice[0], slice[1]]) as f64,
            Self::Int32 => i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as f64,
            Self::Uint32 => u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as f64,
            Self::Float32 => f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as f64,
            Self::Float64 => f64::from_le_bytes(slice.try_into().ok()?),
        })
    }
    fn write(self, bytes: &mut [u8], off: usize, val: f64) {
        let sz = self.elem_size();
        let Some(end) = off.checked_add(sz) else { return };
        let Some(dst) = bytes.get_mut(off..end) else { return };
        match self {
            Self::Int8 => dst[0] = to_i32_wrap(val) as i8 as u8,
            Self::Uint8 => dst[0] = to_i32_wrap(val) as u8,
            Self::Uint8Clamped => dst[0] = to_u8_clamped(val),
            Self::Int16 => dst.copy_from_slice(&(to_i32_wrap(val) as i16).to_le_bytes()),
            Self::Uint16 => dst.copy_from_slice(&(to_i32_wrap(val) as u16).to_le_bytes()),
            Self::Int32 => dst.copy_from_slice(&to_i32_wrap(val).to_le_bytes()),
            Self::Uint32 => dst.copy_from_slice(&(to_i32_wrap(val) as u32).to_le_bytes()),
            Self::Float32 => dst.copy_from_slice(&(val as f32).to_le_bytes()),
            Self::Float64 => dst.copy_from_slice(&val.to_le_bytes()),
        }
    }
}

fn to_i32_wrap(n: f64) -> i32 {
    if !n.is_finite() || n == 0.0 {
        0
    } else {
        (n.trunc() as i64).rem_euclid(1i64 << 32) as u32 as i32
    }
}

fn to_u8_clamped(n: f64) -> u8 {
    if n.is_nan() || n <= 0.0 {
        0
    } else if n >= 255.0 {
        255
    } else {
        let f = n.floor();
        let diff = n - f;
        if diff < 0.5 {
            f as u8
        } else if diff > 0.5 {
            (f + 1.0) as u8
        } else if (f as u64) % 2 == 0 {
            f as u8
        } else {
            (f + 1.0) as u8
        }
    }
}

#[derive(Default)]
pub struct JsArray {
    pub elems: Vec<JsVal>,
    pub props: Option<Box<HashMap<String, JsVal>>>,
    pub sym_props: Option<Box<HashMap<u64, JsVal>>>,
    pub frozen: bool,
}

impl JsArray {
    pub fn from_vec(elems: Vec<JsVal>) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            elems,
            props: None,
            sym_props: None,
            frozen: false,
        }))
    }
    pub fn get_prop(&self, k: &str) -> Option<&JsVal> {
        self.props.as_ref().and_then(|m| m.get(k))
    }
    pub fn set_prop(&mut self, k: String, v: JsVal) {
        if self.frozen {
            return;
        }
        self.props.get_or_insert_with(|| Box::new(HashMap::new())).insert(k, v);
    }
    pub fn remove_prop(&mut self, k: &str) -> Option<JsVal> {
        if self.frozen {
            return None;
        }
        self.props.as_mut().and_then(|m| m.remove(k))
    }
    pub fn get_sym(&self, sym: u64) -> Option<&JsVal> {
        self.sym_props.as_ref().and_then(|m| m.get(&sym))
    }
    pub fn set_sym(&mut self, sym: u64, v: JsVal) {
        if self.frozen {
            return;
        }
        self.sym_props.get_or_insert_with(|| Box::new(HashMap::new())).insert(sym, v);
    }
    pub fn remove_sym(&mut self, sym: u64) -> Option<JsVal> {
        if self.frozen {
            return None;
        }
        self.sym_props.as_mut().and_then(|m| m.remove(&sym))
    }
}

#[inline]
fn js_arr(elems: Vec<JsVal>) -> JsVal {
    JsVal::Arr(JsArray::from_vec(elems))
}

#[inline]
fn js_arr_empty() -> JsVal {
    JsVal::Arr(JsArray::from_vec(Vec::new()))
}

pub struct JsProxy {
    pub target: JsVal,
    pub handler: Rc<RefCell<JsObject>>,
    pub revoked: bool,
}

#[derive(Clone)]
pub struct Intrinsics {
    pub object_proto: Rc<RefCell<JsObject>>,
    pub array_proto: Rc<RefCell<JsObject>>,
    pub function_proto: Rc<RefCell<JsObject>>,
    pub string_proto: Rc<RefCell<JsObject>>,
    pub number_proto: Rc<RefCell<JsObject>>,
    pub boolean_proto: Rc<RefCell<JsObject>>,
    pub bigint_proto: Rc<RefCell<JsObject>>,
    pub symbol_proto: Rc<RefCell<JsObject>>,
    pub regexp_proto: Rc<RefCell<JsObject>>,
    pub promise_proto: Rc<RefCell<JsObject>>,
    pub error_proto: Rc<RefCell<JsObject>>,
    pub map_proto: Rc<RefCell<JsObject>>,
    pub set_proto: Rc<RefCell<JsObject>>,
    pub weak_map_proto: Rc<RefCell<JsObject>>,
    pub weak_set_proto: Rc<RefCell<JsObject>>,
    pub date_proto: Rc<RefCell<JsObject>>,
    pub array_buffer_proto: Rc<RefCell<JsObject>>,
    pub typed_array_proto: Rc<RefCell<JsObject>>,
    pub data_view_proto: Rc<RefCell<JsObject>>,
    pub blob_proto: Rc<RefCell<JsObject>>,
    pub response_proto: Rc<RefCell<JsObject>>,
    pub request_proto: Rc<RefCell<JsObject>>,
    pub event_proto: Rc<RefCell<JsObject>>,
    pub mouse_event_proto: Rc<RefCell<JsObject>>,
    pub keyboard_event_proto: Rc<RefCell<JsObject>>,
    pub wheel_event_proto: Rc<RefCell<JsObject>>,
    pub focus_event_proto: Rc<RefCell<JsObject>>,
    pub message_event_proto: Rc<RefCell<JsObject>>,
    pub pop_state_event_proto: Rc<RefCell<JsObject>>,
    pub hash_change_event_proto: Rc<RefCell<JsObject>>,
    pub event_target_proto: Rc<RefCell<JsObject>>,
    pub node_proto: Rc<RefCell<JsObject>>,
    pub element_proto: Rc<RefCell<JsObject>>,
    pub html_element_proto: Rc<RefCell<JsObject>>,
}

impl Intrinsics {
    fn new() -> Self {
        let object_proto = JsObject::new();
        let event_proto = JsObject::with_proto(object_proto.clone());
        let mouse_event_proto = JsObject::with_proto(event_proto.clone());
        let keyboard_event_proto = JsObject::with_proto(event_proto.clone());
        let wheel_event_proto = JsObject::with_proto(mouse_event_proto.clone());
        let focus_event_proto = JsObject::with_proto(event_proto.clone());
        let message_event_proto = JsObject::with_proto(event_proto.clone());
        let pop_state_event_proto = JsObject::with_proto(event_proto.clone());
        let hash_change_event_proto = JsObject::with_proto(event_proto.clone());
        let event_target_proto = JsObject::with_proto(object_proto.clone());
        let node_proto = JsObject::with_proto(event_target_proto.clone());
        let element_proto = JsObject::with_proto(node_proto.clone());
        let html_element_proto = JsObject::with_proto(element_proto.clone());
        Self {
            array_proto: JsObject::with_proto(object_proto.clone()),
            function_proto: JsObject::with_proto(object_proto.clone()),
            string_proto: JsObject::with_proto(object_proto.clone()),
            number_proto: JsObject::with_proto(object_proto.clone()),
            boolean_proto: JsObject::with_proto(object_proto.clone()),
            bigint_proto: JsObject::with_proto(object_proto.clone()),
            symbol_proto: JsObject::with_proto(object_proto.clone()),
            regexp_proto: JsObject::with_proto(object_proto.clone()),
            promise_proto: JsObject::with_proto(object_proto.clone()),
            error_proto: JsObject::with_proto(object_proto.clone()),
            map_proto: JsObject::with_proto(object_proto.clone()),
            set_proto: JsObject::with_proto(object_proto.clone()),
            weak_map_proto: JsObject::with_proto(object_proto.clone()),
            weak_set_proto: JsObject::with_proto(object_proto.clone()),
            date_proto: JsObject::with_proto(object_proto.clone()),
            array_buffer_proto: JsObject::with_proto(object_proto.clone()),
            typed_array_proto: JsObject::with_proto(object_proto.clone()),
            data_view_proto: JsObject::with_proto(object_proto.clone()),
            blob_proto: JsObject::with_proto(object_proto.clone()),
            response_proto: JsObject::with_proto(object_proto.clone()),
            request_proto: JsObject::with_proto(object_proto.clone()),
            event_proto,
            mouse_event_proto,
            keyboard_event_proto,
            wheel_event_proto,
            focus_event_proto,
            message_event_proto,
            pop_state_event_proto,
            hash_change_event_proto,
            object_proto,
            event_target_proto,
            node_proto,
            element_proto,
            html_element_proto,
        }
    }
}

fn set_non_enum(obj: &Rc<RefCell<JsObject>>, key: &str, val: JsVal) {
    let mut g = obj.borrow_mut();
    g.props.insert(key.to_string(), val);
    g.non_enum.insert(key.to_string());
}

fn set_non_enum_sym(obj: &Rc<RefCell<JsObject>>, sym: u64, val: JsVal) {
    obj.borrow_mut().sym_props.insert(sym, val);
}

fn set_proto_checked(obj: &Rc<RefCell<JsObject>>, new_proto: Option<Rc<RefCell<JsObject>>>) -> Result<(), JsErr> {
    if let Some(ref np) = new_proto {
        let mut cur = Some(np.clone());
        while let Some(c) = cur {
            if Rc::ptr_eq(&c, obj) {
                return Err(JsErr::Throw(make_error_obj("TypeError", "Cyclic __proto__ value")));
            }
            cur = c.borrow().proto.clone();
        }
    }
    obj.borrow_mut().proto = new_proto;
    Ok(())
}

fn seed_prng() -> u64 {
    let ns = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
    let seq = PRNG_SEQ.fetch_add(1, Ordering::Relaxed);
    let s = ns ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    if s == 0 { 0x9E37_79B9_7F4A_7C15 } else { s }
}

fn os_random_bytes(dst: &mut [u8]) -> Result<(), String> {
    if dst.is_empty() { return Ok(()); }
    let status = unsafe {
        BCryptGenRandom(None, dst, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
    };
    if status.0 == 0 {
        Ok(())
    } else {
        Err(format!("BCryptGenRandom failed: 0x{:08X}", status.0 as u32))
    }
}

fn next_prng_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    if x == 0 { x = 0x9E37_79B9_7F4A_7C15; }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

#[derive(Clone)]
pub enum JsVal {
    Undef,
    Null,
    Bool(bool),
    Num(f64),
    BigInt(i128),
    Str(String),
    Symbol(u64, Option<String>),
    Arr(Rc<RefCell<JsArray>>),
    Obj(Rc<RefCell<JsObject>>),
    Func(Rc<JsFunc>),
    Class(Rc<JsClass>),
    Promise(PromiseHandle),
    RegExp(Rc<RefCell<JsRegExp>>),
    Map(Rc<RefCell<Vec<(JsVal, JsVal)>>>),
    Set(Rc<RefCell<Vec<JsVal>>>),
    Proxy(Rc<RefCell<JsProxy>>),
    Node(NodeId),
}

impl std::fmt::Debug for JsVal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.to_str_val())
    }
}

#[derive(Default)]
pub struct JsObject {
    pub props: HashMap<String, JsVal>,
    pub sym_props: HashMap<u64, JsVal>,
    pub non_enum: HashSet<String>,
    pub proto: Option<Rc<RefCell<JsObject>>>,
    pub getters: HashMap<String, Rc<JsFunc>>,
    pub setters: HashMap<String, Rc<JsFunc>>,
    pub headers_store: Option<Rc<RefCell<Vec<(String, String)>>>>,
    pub buffer: Option<Rc<RefCell<Vec<u8>>>>,
    pub byte_view: Option<(usize, usize)>,
    pub typed_kind: Option<TypedArrayKind>,
    pub data_view: bool,
    pub private_slots: Option<HashMap<(u64, String), JsVal>>,
    weak_map: Option<Rc<RefCell<Vec<(WeakKey, JsVal)>>>>,
    weak_set: Option<Rc<RefCell<Vec<WeakKey>>>>,
    resp_data: Option<Rc<HttpResponse>>,
    form_data_store: Option<Rc<RefCell<Vec<(String, FormEntry)>>>>,
    extra_doc: Option<(Rc<RefCell<Document>>, NodeId)>,
    ev_listeners: Option<HashMap<String, Vec<EventListener>>>,
    ctor_weak: Option<Weak<JsClass>>,
    ctor_fn_weak: Option<Weak<JsFunc>>,
    pub frozen: bool,
}

impl JsObject {
    pub fn new() -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self::default()))
    }
    pub fn with_proto(proto: Rc<RefCell<JsObject>>) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self { proto: Some(proto), ..Self::default() }))
    }
}

pub struct JsClass {
    pub id: u64,
    pub name: String,
    pub ctor: Option<Rc<JsFunc>>,
    pub super_cls: Option<Rc<JsClass>>,
    pub prototype: Rc<RefCell<JsObject>>,
    pub statics: Rc<RefCell<JsObject>>,
    pub fields: Vec<(String, Option<Expr>, bool)>,
    pub field_env: Option<EnvRef>,
    pub private_methods: HashMap<String, Rc<JsFunc>>,
    pub private_getters: HashMap<String, Rc<JsFunc>>,
    pub private_setters: HashMap<String, Rc<JsFunc>>,
    pub private_static_methods: HashMap<String, Rc<JsFunc>>,
}

pub struct JsRegExp {
    pub inner: JsRegex,
    pub last_index: usize,
}

#[derive(Clone)]
pub struct PromiseHandle(pub Rc<RefCell<PromiseInner>>);

pub struct PromiseInner {
    pub state: PromiseState,
}

pub enum PromiseState {
    Pending(Vec<PromiseReaction>),
    Fulfilled(JsVal),
    Rejected(JsVal),
}

pub struct PromiseReaction {
    on_fulfill: Option<ReactionTarget>,
    on_reject: Option<ReactionTarget>,
    next: PromiseHandle,
}

enum ReactionTarget {
    Callback(JsVal),
    ResumeAsync(Rc<RefCell<Option<AsyncTask>>>),
}

#[derive(Debug)]
pub enum JsErr {
    Throw(JsVal),
    Internal(String),
}

impl From<String> for JsErr {
    fn from(s: String) -> Self { Self::Internal(s) }
}
impl From<&str> for JsErr {
    fn from(s: &str) -> Self { Self::Internal(s.to_string()) }
}
impl JsErr {
    pub fn message(&self) -> String {
        match self {
            Self::Throw(v) => match v {
                JsVal::Obj(o) => o.borrow().props.get("message").map(JsVal::to_str_val).unwrap_or_else(|| v.to_str_val()),
                other => other.to_str_val(),
            },
            Self::Internal(s) => s.clone(),
        }
    }
    fn to_js_with_proto(&self, proto: &Rc<RefCell<JsObject>>) -> JsVal {
        match self {
            Self::Throw(v) => v.clone(),
            Self::Internal(s) => make_error_obj_with_proto(proto.clone(), "Error", s),
        }
    }
}

pub enum JsFunc {
    User {
        name: String,
        is_named_expr: bool,
        params: Vec<Param>,
        body: Vec<Stmt>,
        env: EnvRef,
        is_async: bool,
        is_arrow: bool,
        is_gen: bool,
        bound_super: Option<Rc<JsClass>>,
        source: String,
        own: RefCell<Option<Rc<RefCell<JsObject>>>>,
        prototype: RefCell<Option<Rc<RefCell<JsObject>>>>,
    },
    Native(Rc<dyn Fn(&mut JsCtx, JsVal, Vec<JsVal>) -> Result<JsVal, JsErr>>),
}

fn nf(f: impl Fn(&mut JsCtx, JsVal, Vec<JsVal>) -> Result<JsVal, JsErr> + 'static) -> JsVal {
    JsVal::Func(Rc::new(JsFunc::Native(Rc::new(f))))
}

impl JsVal {
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Undef | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Num(n) => *n != 0.0 && !n.is_nan(),
            Self::BigInt(n) => *n != 0,
            Self::Str(s) => !s.is_empty(),
            _ => true,
        }
    }
    pub fn to_num(&self) -> f64 {
        match self {
            Self::Undef => f64::NAN,
            Self::Null => 0.0,
            Self::Bool(b) => if *b { 1.0 } else { 0.0 },
            Self::Num(n) => *n,
            Self::BigInt(n) => *n as f64,
            Self::Str(s) => {
                let t = s.trim();
                if t.is_empty() { 0.0 }
                else if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) { u64::from_str_radix(h, 16).map(|n| n as f64).unwrap_or(f64::NAN) }
                else { t.parse::<f64>().unwrap_or(f64::NAN) }
            }
            _ => f64::NAN,
        }
    }
    pub fn to_str_val(&self) -> String {
        let mut seen = HashSet::new();
        self.to_str_val_seen(&mut seen)
    }
    fn to_str_val_seen(&self, seen: &mut HashSet<usize>) -> String {
        match self {
            Self::Undef => "undefined".into(),
            Self::Null => "null".into(),
            Self::Bool(b) => if *b { "true" } else { "false" }.into(),
            Self::Num(n) => {
                if n.is_nan() { "NaN".into() }
                else if n.is_infinite() { if *n > 0.0 { "Infinity" } else { "-Infinity" }.into() }
                else if *n == 0.0 { "0".into() }
                else if n.fract() == 0.0 && n.abs() < 1e15 { format!("{}", *n as i64) }
                else { format!("{n}") }
            }
            Self::BigInt(n) => format!("{n}"),
            Self::Str(s) => s.clone(),
            Self::Symbol(_, desc) => match desc {
                Some(d) => format!("Symbol({d})"),
                None => "Symbol()".into(),
            },
            Self::Arr(a) => {
                let ptr = Rc::as_ptr(a) as usize;
                if !seen.insert(ptr) { return String::new(); }
                let elems = a.borrow().elems.clone();
                let out = elems.iter().map(|v| match v {
                    Self::Undef | Self::Null => String::new(),
                    x => x.to_str_val_seen(seen),
                }).collect::<Vec<_>>().join(",");
                seen.remove(&ptr);
                out
            }
            Self::Obj(_) => "[object Object]".into(),
            Self::Func(_) | Self::Class(_) => "[Function]".into(),
            Self::Promise(_) => "[object Promise]".into(),
            Self::RegExp(r) => { let g = r.borrow(); format!("/{}/{}", g.inner.pattern, g.inner.flags.as_string()) }
            Self::Map(_) => "[object Map]".into(),
            Self::Set(_) => "[object Set]".into(),
            Self::Proxy(p) => {
                let ptr = Rc::as_ptr(p) as usize;
                if !seen.insert(ptr) { return String::new(); }
                let t = p.borrow().target.clone();
                let out = t.to_str_val_seen(seen);
                seen.remove(&ptr);
                out
            }
            Self::Node(_) => "[object HTMLElement]".into(),
        }
    }
    pub fn type_of(&self) -> &'static str {
        match self {
            Self::Undef => "undefined",
            Self::Bool(_) => "boolean",
            Self::Num(_) => "number",
            Self::BigInt(_) => "bigint",
            Self::Str(_) => "string",
            Self::Symbol(_, _) => "symbol",
            Self::Func(_) | Self::Class(_) => "function",
            Self::Proxy(p) => {
                let t = p.borrow().target.clone();
                if matches!(t, Self::Func(_) | Self::Class(_)) { "function" } else { "object" }
            }
            _ => "object",
        }
    }
    pub fn to_json(&self) -> Value {
        self.to_json_depth(0)
    }
    fn to_json_depth(&self, depth: usize) -> Value {
        if depth > MAX_JSON_DEPTH { return Value::Null; }
        match self {
            Self::Undef | Self::Null | Self::Symbol(_, _) => Value::Null,
            Self::Bool(b) => Value::Bool(*b),
            Self::Num(n) => serde_json::Number::from_f64(*n).map(Value::Number).unwrap_or(Value::Null),
            Self::BigInt(n) => Value::String(n.to_string()),
            Self::Str(s) => Value::String(s.clone()),
            Self::Arr(a) => Value::Array(a.borrow().elems.iter().map(|v| v.to_json_depth(depth + 1)).collect()),
            Self::Obj(o) => {
                let mut m = serde_json::Map::new();
                let g = o.borrow();
                for (k, v) in &g.props {
                    if !matches!(v, Self::Func(_) | Self::Undef | Self::Symbol(_, _)) && !k.starts_with("__madify_") && !g.non_enum.contains(k) {
                        m.insert(k.clone(), v.to_json_depth(depth + 1));
                    }
                }
                Value::Object(m)
            }
            Self::Proxy(p) => p.borrow().target.to_json_depth(depth + 1),
            _ => Value::Null,
        }
    }
    pub fn from_json(v: &Value) -> Self {
        Self::from_json_opt(v, None)
    }
    fn from_json_with_protos(v: &Value, protos: &Intrinsics) -> Self {
        Self::from_json_opt(v, Some(protos))
    }
    fn from_json_opt(v: &Value, protos: Option<&Intrinsics>) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::Number(n) => Self::Num(n.as_f64().unwrap_or(0.0)),
            Value::String(s) => Self::Str(s.clone()),
            Value::Array(a) => js_arr(a.iter().map(|x| Self::from_json_opt(x, protos)).collect()),
            Value::Object(o) => {
                let obj = match protos {
                    Some(p) => JsObject::with_proto(p.object_proto.clone()),
                    None => JsObject::new(),
                };
                for (k, val) in o { obj.borrow_mut().props.insert(k.clone(), Self::from_json_opt(val, protos)); }
                Self::Obj(obj)
            }
        }
    }
}

fn same_value_zero(a: &JsVal, b: &JsVal) -> bool {
    if let (JsVal::Num(x), JsVal::Num(y)) = (a, b) {
        if x.is_nan() && y.is_nan() { return true; }
    }
    strict_eq(a, b)
}

fn strict_eq(a: &JsVal, b: &JsVal) -> bool {
    match (a, b) {
        (JsVal::Undef, JsVal::Undef) | (JsVal::Null, JsVal::Null) => true,
        (JsVal::Bool(x), JsVal::Bool(y)) => x == y,
        (JsVal::Num(x), JsVal::Num(y)) => x == y,
        (JsVal::BigInt(x), JsVal::BigInt(y)) => x == y,
        (JsVal::Str(x), JsVal::Str(y)) => x == y,
        (JsVal::Symbol(x, _), JsVal::Symbol(y, _)) => x == y,
        (JsVal::Node(x), JsVal::Node(y)) => x == y,
        (JsVal::Arr(x), JsVal::Arr(y)) => Rc::ptr_eq(x, y),
        (JsVal::Obj(x), JsVal::Obj(y)) => Rc::ptr_eq(x, y) || match (&x.borrow().extra_doc, &y.borrow().extra_doc) {
            (Some((d1, i1)), Some((d2, i2))) => Rc::ptr_eq(d1, d2) && i1 == i2,
            _ => false,
        },
        (JsVal::Func(x), JsVal::Func(y)) => Rc::ptr_eq(x, y),
        (JsVal::Class(x), JsVal::Class(y)) => Rc::ptr_eq(x, y),
        (JsVal::Promise(x), JsVal::Promise(y)) => Rc::ptr_eq(&x.0, &y.0),
        (JsVal::RegExp(x), JsVal::RegExp(y)) => Rc::ptr_eq(x, y),
        (JsVal::Map(x), JsVal::Map(y)) => Rc::ptr_eq(x, y),
        (JsVal::Set(x), JsVal::Set(y)) => Rc::ptr_eq(x, y),
        (JsVal::Proxy(x), JsVal::Proxy(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

fn bigint_eq_num(b: i128, n: f64) -> bool {
    if !n.is_finite() || n.fract() != 0.0 {
        return false;
    }
    if n < (i128::MIN as f64) || n >= 170141183460469231731687303715884105728.0 {
        return false;
    }
    b == (n as i128)
}

fn loose_eq(a: &JsVal, b: &JsVal) -> bool {
    if matches!((a, b), (JsVal::Null, JsVal::Undef) | (JsVal::Undef, JsVal::Null)) { return true; }
    if std::mem::discriminant(a) == std::mem::discriminant(b) { return strict_eq(a, b); }
    match (a, b) {
        (JsVal::Num(_), JsVal::Str(_)) | (JsVal::Str(_), JsVal::Num(_)) => a.to_num() == b.to_num(),
        (JsVal::BigInt(x), JsVal::Num(y)) | (JsVal::Num(y), JsVal::BigInt(x)) => bigint_eq_num(*x, *y),
        (JsVal::BigInt(x), JsVal::Str(s)) | (JsVal::Str(s), JsVal::BigInt(x)) => parse_bigint_str(s).is_ok_and(|y| y == *x),
        (JsVal::Bool(_), _) => loose_eq(&JsVal::Num(a.to_num()), b),
        (_, JsVal::Bool(_)) => loose_eq(a, &JsVal::Num(b.to_num())),
        _ => false,
    }
}

fn make_obj() -> Rc<RefCell<JsObject>> { JsObject::new() }

fn make_obj_ctx(ctx: &JsCtx) -> Rc<RefCell<JsObject>> {
    JsObject::with_proto(ctx.protos.object_proto.clone())
}

fn error_to_string(this: JsVal) -> Result<JsVal, JsErr> {
    if let JsVal::Obj(obj) = this {
        let g = obj.borrow();
        let n = g.props.get("name").map(JsVal::to_str_val).unwrap_or_else(|| "Error".into());
        let m = g.props.get("message").map(JsVal::to_str_val).unwrap_or_default();
        Ok(JsVal::Str(if m.is_empty() { n } else { format!("{n}: {m}") }))
    } else {
        Ok(JsVal::Str("Error".into()))
    }
}

fn make_error_obj(kind: &str, msg: &str) -> JsVal {
    let o = make_obj();
    {
        let mut g = o.borrow_mut();
        g.props.insert("__madify_err_kind".into(), JsVal::Str(kind.into()));
        g.props.insert("name".into(), JsVal::Str(kind.into()));
        g.props.insert("message".into(), JsVal::Str(msg.into()));
        g.props.insert("toString".into(), nf(|_, this, _| error_to_string(this)));
        g.non_enum.insert("toString".into());
        g.non_enum.insert("name".into());
        g.non_enum.insert("message".into());
    }
    JsVal::Obj(o)
}

fn make_error_obj_with_proto(proto: Rc<RefCell<JsObject>>, kind: &str, msg: &str) -> JsVal {
    let o = JsObject::with_proto(proto);
    {
        let mut g = o.borrow_mut();
        g.props.insert("__madify_err_kind".into(), JsVal::Str(kind.into()));
        g.props.insert("name".into(), JsVal::Str(kind.into()));
        g.props.insert("message".into(), JsVal::Str(msg.into()));
        g.non_enum.insert("name".into());
        g.non_enum.insert("message".into());
    }
    JsVal::Obj(o)
}

#[derive(Clone)]
pub struct Scope {
    vars: HashMap<String, JsVal>,
    consts: HashMap<String, ()>,
    parent: Option<EnvRef>,
    is_fn_scope: bool,
    class_id: Option<u64>,
}
pub type EnvRef = Rc<RefCell<Scope>>;

impl Scope {
    pub fn new(parent: Option<EnvRef>) -> EnvRef {
        let is_fn_scope = parent.is_none();
        Rc::new(RefCell::new(Self { vars: HashMap::new(), consts: HashMap::new(), parent, is_fn_scope, class_id: None }))
    }
    fn new_fn(parent: EnvRef) -> EnvRef {
        Rc::new(RefCell::new(Self { vars: HashMap::new(), consts: HashMap::new(), parent: Some(parent), is_fn_scope: true, class_id: None }))
    }
    fn enclosing_class_id(&self) -> Option<u64> {
        if let Some(id) = self.class_id { return Some(id); }
        self.parent.as_ref().and_then(|p| p.borrow().enclosing_class_id())
    }
    fn get(&self, name: &str) -> Option<JsVal> {
        if let Some(v) = self.vars.get(name) { return Some(v.clone()); }
        self.parent.as_ref().and_then(|p| p.borrow().get(name))
    }
    fn has(&self, name: &str) -> bool {
        self.vars.contains_key(name) || self.parent.as_ref().is_some_and(|p| p.borrow().has(name))
    }
    fn define(&mut self, name: String, val: JsVal, is_const: bool) {
        self.vars.insert(name.clone(), val);
        if is_const { self.consts.insert(name, ()); } else { self.consts.remove(&name); }
    }
    fn set(&mut self, name: &str, val: JsVal) -> Result<(), JsErr> {
        if self.vars.contains_key(name) {
            if self.consts.contains_key(name) { return Err(JsErr::Throw(make_error_obj("TypeError", "Assignment to constant variable"))); }
            self.vars.insert(name.to_string(), val);
            return Ok(());
        }
        if let Some(p) = &self.parent {
            if p.borrow().has(name) { return p.borrow_mut().set(name, val); }
            let mut root = p.clone();
            loop {
                let next = root.borrow().parent.clone();
                match next { Some(np) => root = np, None => break }
            }
            root.borrow_mut().vars.insert(name.to_string(), val);
            return Ok(());
        }
        self.vars.insert(name.to_string(), val);
        Ok(())
    }
}

pub struct PendingFetch {
    pub fetch_id: u64,
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub redirect: RedirectMode,
    pub credentials: CredentialsMode,
}

#[derive(Clone, Debug)]
pub enum RuntimeMsgResult {
    Immediate(Value),
    Deferred,
    NoReply,
}

pub enum OutExtMsg {
    RuntimeSend { ext_id: String, message: Value, reply: PromiseHandle, from_user_script: bool },
    TabSend { ext_id: String, tab_id: u64, message: Value, reply: PromiseHandle },
    TabConnect { ext_id: String, tab_id: u64, name: String, port_id: u64 },
    PortConnect { ext_id: String, port_id: u64, name: String, from_user_script: bool },
    PortMessage { ext_id: String, port_id: u64, message: Value, from_bg: bool },
    PortDisconnect { ext_id: String, port_id: u64, from_bg: bool },
    AsyncReply { reply_id: u64, value: Value },
    ScriptEvalDone { reply_id: u64, res: Result<Value, String> },
}

pub struct OriginStorage {
    data: Mutex<HashMap<String, BTreeMap<String, String>>>,
    file: Option<PathBuf>,
}

impl OriginStorage {
    pub fn new(file: Option<PathBuf>) -> Arc<Self> {
        let loaded = file
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<HashMap<String, BTreeMap<String, String>>>(&s).ok())
            .unwrap_or_default();
        Arc::new(Self {
            data: Mutex::new(loaded),
            file,
        })
    }

    fn save_locked(&self, map: &HashMap<String, BTreeMap<String, String>>) {
        let Some(path) = &self.file else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json_s) = serde_json::to_string(map) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json_s).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }

    pub fn clear(&self) {
        let mut g = self.data.lock().unwrap_or_else(|e| e.into_inner());
        g.clear();
        if let Some(path) = &self.file {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, "{}").is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }

    fn get(&self, origin: &str, key: &str) -> Option<String> {
        self.data.lock().unwrap_or_else(|e| e.into_inner()).get(origin)?.get(key).cloned()
    }

    fn set(&self, origin: &str, key: String, val: String) {
        let mut g = self.data.lock().unwrap_or_else(|e| e.into_inner());
        g.entry(origin.to_string()).or_default().insert(key, val);
        self.save_locked(&g);
    }

    fn remove(&self, origin: &str, key: &str) {
        let mut g = self.data.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = g.get_mut(origin) {
            m.remove(key);
            if m.is_empty() { g.remove(origin); }
            self.save_locked(&g);
        }
    }

    fn clear_origin(&self, origin: &str) {
        let mut g = self.data.lock().unwrap_or_else(|e| e.into_inner());
        if g.remove(origin).is_some() {
            self.save_locked(&g);
        }
    }

    fn key(&self, origin: &str, idx: usize) -> Option<String> {
        self.data.lock().unwrap_or_else(|e| e.into_inner()).get(origin)?.keys().nth(idx).cloned()
    }

    fn len(&self, origin: &str) -> usize {
        self.data.lock().unwrap_or_else(|e| e.into_inner()).get(origin).map_or(0, BTreeMap::len)
    }
}

#[derive(Debug, Clone)]
pub enum OutAction {
    HistoryPush(String),
    HistoryReplace(String),
    HistoryGo(i32),
    OpenTab(String),
    CloseTab,
    Navigate { url: String, replace: bool },
    Reload,
    HashChange(String),
    Focus(Option<NodeId>),
    ScrollIntoView(NodeId),
    SubmitForm(NodeId),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MouseEvInit {
    pub client_x: f32,
    pub client_y: f32,
    pub page_x: f32,
    pub page_y: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub button: i32,
    pub buttons: i32,
    pub detail: i32,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
    pub related_target: Option<NodeId>,
}

#[derive(Clone, Debug, Default)]
pub struct LayoutBridge {
    pub styles: Vec<ComputedStyle>,
    pub node_rects: HashMap<NodeId, crate::web::layout::RectF>,
    pub vw: f32,
    pub vh: f32,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub total_w: f32,
    pub total_h: f32,
    pub dpr: f32,
    pub dark: bool,
    pub pending_scroll: Option<(f32, f32)>,
    pub focused_node: Option<NodeId>,
    pub image_sizes: HashMap<String, (i32, i32)>,
    pub input_selection: HashMap<NodeId, (usize, usize)>,
}

#[derive(Debug, Clone)]
pub enum OutWsCmd {
    Connect { ws_id: u64, url: String, protocols: Vec<String>, origin: Option<String> },
    SendText { ws_id: u64, text: String },
    SendBinary { ws_id: u64, data: Vec<u8> },
    Close { ws_id: u64, code: u16, reason: String },
}

#[derive(Clone, Debug, Default)]
pub struct MediaStateSnapshot {
    pub current_time: f64,
    pub duration: f64,
    pub paused: bool,
    pub ended: bool,
    pub muted: bool,
    pub volume: f32,
    pub playback_rate: f32,
    pub video_width: u32,
    pub video_height: u32,
}

#[derive(Debug, Clone)]
pub enum OutMediaCmd {
    Play(NodeId, String),
    Pause(NodeId),
    Seek(NodeId, f64),
    SetMute(NodeId, bool),
    SetVolume(NodeId, f32),
    SetRate(NodeId, f32),
    RequestFullscreen(NodeId),
    ExitFullscreen,
    RequestPip(NodeId),
    Reload(NodeId, String),
}

#[derive(Clone, Debug)]
pub struct EventListener {
    pub cb: JsVal,
    pub capture: bool,
    pub once: bool,
    pub passive: bool,
}

#[derive(Clone, Debug)]
enum FormEntry {
    Str(String),
    Blob(Vec<u8>, String, String),
}

#[derive(Clone, Default)]
struct MutationObserverInit {
    child_list: bool,
    attributes: bool,
    character_data: bool,
    subtree: bool,
    attribute_old_value: bool,
    character_data_old_value: bool,
    attribute_filter: Option<Vec<String>>,
}

struct MutationObserverEntry {
    cb: JsVal,
    observer: JsVal,
    targets: Vec<(NodeId, MutationObserverInit)>,
    last_ver: u64,
    active: bool,
    pending: Vec<JsVal>,
}

struct CustomElemDef {
    ctor: JsVal,
    observed_attrs: Vec<String>,
}

struct IntersectionObserverEntry {
    cb: JsVal,
    observer: JsVal,
    targets: Vec<NodeId>,
    last_state: HashMap<NodeId, (bool, i32)>,
}

struct ResizeObserverEntry {
    cb: JsVal,
    observer: JsVal,
    targets: Vec<NodeId>,
    last_size: HashMap<NodeId, (i32, i32)>,
}

struct AbortState {
    aborted: bool,
    reason: JsVal,
    listeners: Vec<JsVal>,
    fetch_ids: Vec<u64>,
    signal: JsVal,
}

pub struct JsTimer {
    due: Instant,
    interval_ms: Option<u64>,
    cb: JsVal,
    args: Vec<JsVal>,
}

enum Microtask {
    Call { func: JsVal, this: JsVal, args: Vec<JsVal>, next: Option<PromiseHandle> },
    ResumeAsync { task: AsyncTask, val: JsVal, rejected: bool },
}

pub struct JsCtx {
    pub doc: Option<Rc<RefCell<Document>>>,
    pub page_url: String,
    pub global: EnvRef,
    pub ext: Option<Arc<ExtRuntime>>,
    pub ext_id: Option<String>,
    pub caller_tab_id: Option<u64>,
    pub pending_host_rpcs: HashMap<u64, PromiseHandle>,
    pub canvas_dirty: bool,
    pub is_user_script_world: bool,
    pub jar: Option<Arc<CookieJar>>,
    pub local_storage: Arc<OriginStorage>,
    pub host_cmds: Vec<HostCmd>,
    pub logs: Vec<String>,
    pub nav_request: Option<String>,
    pub out_actions: Vec<OutAction>,
    pub layout_bridge: Option<Rc<RefCell<LayoutBridge>>>,
    pub listeners: HashMap<(NodeId, String), Vec<EventListener>>,
    pub node_expandos: HashMap<NodeId, HashMap<String, JsVal>>,
    pub ext_listeners: HashMap<String, Vec<JsVal>>,
    pub ext_ports: HashMap<u64, JsVal>,
    mutation_observers: HashMap<u64, MutationObserverEntry>,
    next_observer_id: u64,
    intersection_observers: HashMap<u64, IntersectionObserverEntry>,
    resize_observers: HashMap<u64, ResizeObserverEntry>,
    abort_states: HashMap<u64, AbortState>,
    next_abort_id: u64,
    pub pending_fetches: Vec<PendingFetch>,
    pending_fetch_promises: HashMap<u64, PromiseHandle>,
    pending_xhr: HashMap<u64, Rc<RefCell<JsObject>>>,
    next_fetch_id: u64,
    pub out_ws_cmds: Vec<OutWsCmd>,
    ws_sockets: HashMap<u64, Rc<RefCell<JsObject>>>,
    next_ws_id: u64,
    pub media_states: Rc<RefCell<HashMap<NodeId, MediaStateSnapshot>>>,
    pub out_media_cmds: Vec<OutMediaCmd>,
    pub out_ext_msgs: Vec<OutExtMsg>,
    pub pending_mod_imports: Vec<(String, PromiseHandle)>,
    microtasks: VecDeque<Microtask>,
    timers: BTreeMap<u64, JsTimer>,
    next_timer_id: u64,
    pub last_error: Option<String>,
    ev_prevent: bool,
    ev_stop: bool,
    steps: usize,
    depth: usize,
    start_instant: Instant,
    rng_state: u64,
    pub deadline: Option<Instant>,
    pub protos: Intrinsics,
    sym_registry: HashMap<String, u64>,
    eval_fn: Option<Rc<JsFunc>>,
    active_classes: HashMap<u64, Rc<JsClass>>,
    history_stack: Vec<(String, JsVal)>,
    history_idx: usize,
    custom_elements: HashMap<String, CustomElemDef>,
    custom_elem_waiters: HashMap<String, Vec<PromiseHandle>>,
    fullscreen_el: Option<NodeId>,
    pip_el: Option<NodeId>,
    canvas_ctxs: HashMap<NodeId, Rc<RefCell<JsObject>>>,
    pub adblock: bool,
    pub in_user_gesture: bool,
    pub opened_by_script: bool,
    input_selection_fallback: HashMap<NodeId, (usize, usize)>,
    ready_state: String,
    blob_urls: HashMap<String, JsVal>,
    perf_entries: Vec<(String, String, f64, f64)>,
    console_timers: HashMap<String, Instant>,
    console_counts: HashMap<String, u64>,
}

impl JsCtx {
    fn clear_cycles(&mut self) {
        self.global.borrow_mut().vars.clear();
        self.global.borrow_mut().consts.clear();
        self.active_classes.clear();
        self.listeners.clear();
        self.node_expandos.clear();
        self.ext_listeners.clear();
        self.ext_ports.clear();
        self.pending_host_rpcs.clear();
        self.mutation_observers.clear();
        self.intersection_observers.clear();
        self.resize_observers.clear();
        self.abort_states.clear();
        self.pending_fetches.clear();
        self.pending_fetch_promises.clear();
        self.pending_xhr.clear();
        self.pending_mod_imports.clear();
        self.timers.clear();
        self.microtasks.clear();
        self.ws_sockets.clear();
        self.custom_elements.clear();
        self.custom_elem_waiters.clear();
        self.canvas_ctxs.clear();
        self.blob_urls.clear();
        self.history_stack.clear();
        self.eval_fn = None;
    }
    fn new_promise(&self) -> PromiseHandle {
        PromiseHandle(Rc::new(RefCell::new(PromiseInner { state: PromiseState::Pending(Vec::new()) })))
    }
    fn resolve_promise(&mut self, p: &PromiseHandle, val: JsVal) {
        if let JsVal::Promise(inner) = val {
            if Rc::ptr_eq(&p.0, &inner.0) {
                self.reject_promise(p, make_error_obj("TypeError", "Chaining cycle detected"));
                return;
            }
            let p1 = p.clone();
            let p2 = p.clone();
            self.promise_then_raw(
                &inner,
                Some(ReactionTarget::Callback(nf(move |c, _, a| { c.resolve_promise(&p1, a.into_iter().next().unwrap_or(JsVal::Undef)); Ok(JsVal::Undef) }))),
                Some(ReactionTarget::Callback(nf(move |c, _, a| { c.reject_promise(&p2, a.into_iter().next().unwrap_or(JsVal::Undef)); Ok(JsVal::Undef) }))),
                self.new_promise(),
            );
            return;
        }
        if matches!(val, JsVal::Obj(_) | JsVal::Func(_) | JsVal::Class(_) | JsVal::Proxy(_)) {
            let then_res = get_prop(self, &val, "then");
            match then_res {
                Ok(then_fn) if matches!(then_fn, JsVal::Func(_) | JsVal::Class(_) | JsVal::Proxy(_)) => {
                    let called = Rc::new(Cell::new(false));
                    let c1 = called.clone();
                    let p1 = p.clone();
                    let res_cb = nf(move |c, _, a| {
                        if c1.replace(true) { return Ok(JsVal::Undef); }
                        c.resolve_promise(&p1, a.into_iter().next().unwrap_or(JsVal::Undef));
                        Ok(JsVal::Undef)
                    });
                    let c2 = called.clone();
                    let p2 = p.clone();
                    let rej_cb = nf(move |c, _, a| {
                        if c2.replace(true) { return Ok(JsVal::Undef); }
                        c.reject_promise(&p2, a.into_iter().next().unwrap_or(JsVal::Undef));
                        Ok(JsVal::Undef)
                    });
                    let p_err = p.clone();
                    self.microtasks.push_back(Microtask::Call {
                        func: nf(move |c, _, _| {
                            if let Err(e) = call_val(c, &then_fn, val.clone(), vec![res_cb.clone(), rej_cb.clone()]) {
                                if !called.replace(true) {
                                    let err = e.to_js_with_proto(&c.protos.error_proto);
                                    c.reject_promise(&p_err, err);
                                }
                            }
                            Ok(JsVal::Undef)
                        }),
                        this: JsVal::Undef,
                        args: Vec::new(),
                        next: None,
                    });
                    return;
                }
                Err(e) => {
                    let err = e.to_js_with_proto(&self.protos.error_proto);
                    self.reject_promise(p, err);
                    return;
                }
                _ => {}
            }
        }
        let reactions = {
            let mut g = p.0.borrow_mut();
            match &mut g.state {
                PromiseState::Pending(r) => {
                    let old = std::mem::take(r);
                    g.state = PromiseState::Fulfilled(val.clone());
                    old
                }
                _ => return,
            }
        };
        for r in reactions { self.enqueue_reaction(r, val.clone(), false); }
    }
    fn reject_promise(&mut self, p: &PromiseHandle, reason: JsVal) {
        let reactions = {
            let mut g = p.0.borrow_mut();
            match &mut g.state {
                PromiseState::Pending(r) => {
                    let old = std::mem::take(r);
                    g.state = PromiseState::Rejected(reason.clone());
                    old
                }
                _ => return,
            }
        };
        for r in reactions { self.enqueue_reaction(r, reason.clone(), true); }
    }
    fn enqueue_reaction(&mut self, r: PromiseReaction, val: JsVal, rejected: bool) {
        let target = if rejected { r.on_reject } else { r.on_fulfill };
        match target {
            Some(ReactionTarget::Callback(func)) => {
                self.microtasks.push_back(Microtask::Call { func, this: JsVal::Undef, args: vec![val], next: Some(r.next) });
            }
            Some(ReactionTarget::ResumeAsync(slot)) => {
                if let Some(task) = slot.borrow_mut().take() {
                    self.microtasks.push_back(Microtask::ResumeAsync { task, val, rejected });
                }
            }
            None => {
                if rejected { self.reject_promise(&r.next, val); } else { self.resolve_promise(&r.next, val); }
            }
        }
    }
    fn promise_then_raw(&mut self, p: &PromiseHandle, on_fulfill: Option<ReactionTarget>, on_reject: Option<ReactionTarget>, next: PromiseHandle) {
        let settled = {
            let mut g = p.0.borrow_mut();
            match &mut g.state {
                PromiseState::Pending(list) => {
                    list.push(PromiseReaction { on_fulfill, on_reject, next });
                    return;
                }
                PromiseState::Fulfilled(v) => (v.clone(), false),
                PromiseState::Rejected(v) => (v.clone(), true),
            }
        };
        self.enqueue_reaction(PromiseReaction { on_fulfill, on_reject, next }, settled.0, settled.1);
    }
    fn promise_then(&mut self, p: &PromiseHandle, on_f: Option<JsVal>, on_r: Option<JsVal>) -> PromiseHandle {
        let next = self.new_promise();
        let rf = on_f.filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))).map(ReactionTarget::Callback);
        let rr = on_r.filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))).map(ReactionTarget::Callback);
        self.promise_then_raw(p, rf, rr, next.clone());
        next
    }
}

pub struct JsEngine {
    pub global: EnvRef,
    pub ctx: JsCtx,
}

impl JsEngine {
    pub fn new(doc: Option<Rc<RefCell<Document>>>, page_url: &str, ext: Option<Arc<ExtRuntime>>, ext_id: Option<&str>) -> Self {
        let global = Scope::new(None);
        let protos = Intrinsics::new();
        let mut ctx = JsCtx {
            doc,
            page_url: page_url.to_string(),
            global: global.clone(),
            ext: ext.clone(),
            ext_id: ext_id.map(String::from),
            caller_tab_id: None,
            pending_host_rpcs: HashMap::new(),
            canvas_dirty: false,
            is_user_script_world: false,
            jar: None,
            local_storage: OriginStorage::new(None),
            host_cmds: Vec::new(),
            logs: Vec::new(),
            nav_request: None,
            out_actions: Vec::new(),
            layout_bridge: None,
            listeners: HashMap::new(),
            node_expandos: HashMap::new(),
            ext_listeners: HashMap::new(),
            ext_ports: HashMap::new(),
            mutation_observers: HashMap::new(),
            next_observer_id: 1,
            intersection_observers: HashMap::new(),
            resize_observers: HashMap::new(),
            abort_states: HashMap::new(),
            next_abort_id: 1,
            pending_fetches: Vec::new(),
            pending_fetch_promises: HashMap::new(),
            pending_xhr: HashMap::new(),
            next_fetch_id: 1,
            out_ws_cmds: Vec::new(),
            ws_sockets: HashMap::new(),
            next_ws_id: 1,
            media_states: Rc::new(RefCell::new(HashMap::new())),
            out_media_cmds: Vec::new(),
            out_ext_msgs: Vec::new(),
            pending_mod_imports: Vec::new(),
            microtasks: VecDeque::new(),
            timers: BTreeMap::new(),
            next_timer_id: 1,
            last_error: None,
            ev_prevent: false,
            ev_stop: false,
            steps: 0,
            depth: 0,
            start_instant: Instant::now(),
            rng_state: seed_prng(),
            deadline: None,
            protos,
            sym_registry: HashMap::new(),
            eval_fn: None,
            active_classes: HashMap::new(),
            history_stack: vec![(page_url.to_string(), JsVal::Null)],
            history_idx: 0,
            custom_elements: HashMap::new(),
            custom_elem_waiters: HashMap::new(),
            fullscreen_el: None,
            pip_el: None,
            canvas_ctxs: HashMap::new(),
            adblock: true,
            in_user_gesture: false,
            opened_by_script: false,
            input_selection_fallback: HashMap::new(),
            ready_state: "complete".into(),
            blob_urls: HashMap::new(),
            perf_entries: Vec::new(),
            console_timers: HashMap::new(),
            console_counts: HashMap::new(),
        };
        install_builtins(&global, &mut ctx);
        if let (Some(rt), Some(eid)) = (ext, ext_id) {
            build_chrome_api(&global, rt, eid);
        }
        Self { global, ctx }
    }

    pub fn set_cookie_jar(&mut self, jar: Arc<CookieJar>) { self.ctx.jar = Some(jar); }
    pub fn set_local_storage(&mut self, store: Arc<OriginStorage>) { self.ctx.local_storage = store; }
    pub fn set_layout_bridge(&mut self, bridge: Rc<RefCell<LayoutBridge>>) { self.ctx.layout_bridge = Some(bridge); }
    pub fn new_user_script_world(doc: Option<Rc<RefCell<Document>>>, url: &str, ext_id: &str, allow_messaging: bool) -> Self {
        let mut engine = Self::new(doc, url, None, Some(ext_id));
        engine.ctx.is_user_script_world = true;
        if allow_messaging {
            build_user_script_messaging_api(&engine.global, ext_id);
        }
        engine
    }
    pub fn set_caller_tab_id(&mut self, id: Option<u64>) { self.ctx.caller_tab_id = id; }
    pub fn set_adblock(&mut self, on: bool) { self.ctx.adblock = on; }
    pub fn set_user_gesture(&mut self, on: bool) { self.ctx.in_user_gesture = on; }
    pub fn set_opened_by_script(&mut self, on: bool) { self.ctx.opened_by_script = on; }
    pub fn set_url(&mut self, url: &str) { self.ctx.page_url = url.to_string(); }
    pub fn take_canvas_dirty(&mut self) -> bool { std::mem::take(&mut self.ctx.canvas_dirty) }
    pub fn resolve_blob_url(&self, url: &str) -> Option<(Vec<u8>, String)> { resolve_blob_url_from_ctx(&self.ctx, url) }
    pub fn set_media_states(&mut self, m: Rc<RefCell<HashMap<NodeId, MediaStateSnapshot>>>) { self.ctx.media_states = m; }

    pub fn eval(&mut self, source: &str) -> Result<JsVal, String> {
        self.ctx.steps = 0;
        self.ctx.depth = 0;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() {
            self.ctx.deadline = Some(Instant::now() + Duration::from_millis(2500));
        }
        let run = (|| -> Result<JsVal, String> {
            let tokens = lex_spanned_at(source, 0)?;
            let stmts = Parser::with_source(tokens, source).parse_program()?;
            hoist_decls(&self.global, &stmts, None);
            let res = exec_block(&mut self.ctx, &self.global, &stmts, None).map(|f| match f {
                Flow::Return(v) | Flow::None(v) => v,
                _ => JsVal::Undef,
            });
            self.drain_microtasks();
            self.flush_mutations();
            res.map_err(|e| e.message())
        })();
        self.ctx.deadline = prev_dl;
        run
    }

    pub fn eval_module(&mut self, url: &str, source: &str, deps: &HashMap<String, JsVal>) -> Result<JsVal, String> {
        self.ctx.steps = 0;
        self.ctx.depth = 0;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() {
            self.ctx.deadline = Some(Instant::now() + Duration::from_millis(2500));
        }
        let run = (|| -> Result<JsVal, String> {
            let tokens = lex_spanned_at(source, 0)?;
            let stmts = Parser::with_source(tokens, source).parse_program()?;
            let mod_env = Scope::new_fn(self.global.clone());
            hoist_decls(&mod_env, &stmts, None);
            let base = ParsedUrl::parse(url);
            let ns = make_obj_ctx(&self.ctx);
            let mut exports: Vec<(String, String)> = Vec::new();
            let mut def_export: Option<String> = None;

            for stmt in &stmts {
                match stmt {
                    Stmt::Import { spec, items } => {
                        let resolved = base.as_ref().and_then(|b| b.resolve(spec)).map(|u| u.raw).unwrap_or_else(|| spec.clone());
                        let dep_ns = deps.get(&resolved).or_else(|| deps.get(spec)).cloned().unwrap_or_else(|| JsVal::Obj(make_obj_ctx(&self.ctx)));
                        for it in items {
                            match it {
                                ImportItem::Default(local) => {
                                    let v = get_prop(&mut self.ctx, &dep_ns, "default").unwrap_or(JsVal::Undef);
                                    mod_env.borrow_mut().define(local.clone(), v, true);
                                }
                                ImportItem::Namespace(local) => {
                                    mod_env.borrow_mut().define(local.clone(), dep_ns.clone(), true);
                                }
                                ImportItem::Named(imported, local) => {
                                    let v = get_prop(&mut self.ctx, &dep_ns, imported).unwrap_or(JsVal::Undef);
                                    mod_env.borrow_mut().define(local.clone(), v, true);
                                }
                            }
                        }
                    }
                    Stmt::ExportReexport { spec, all, names } => {
                        let resolved = base.as_ref().and_then(|b| b.resolve(spec)).map(|u| u.raw).unwrap_or_else(|| spec.clone());
                        let dep_ns = deps.get(&resolved).or_else(|| deps.get(spec)).cloned().unwrap_or_else(|| JsVal::Obj(make_obj_ctx(&self.ctx)));
                        if *all {
                            if let JsVal::Obj(o) = dep_ns {
                                for (k, v) in &o.borrow().props {
                                    if k != "default" { ns.borrow_mut().props.insert(k.clone(), v.clone()); }
                                }
                            }
                        } else {
                            for (src_n, dst_n) in names {
                                let v = get_prop(&mut self.ctx, &dep_ns, src_n).unwrap_or(JsVal::Undef);
                                ns.borrow_mut().props.insert(dst_n.clone(), v);
                            }
                        }
                    }
                    Stmt::ExportDefault(expr) => {
                        let v = eval_expr(&mut self.ctx, &mod_env, expr, JsVal::Undef, None).map_err(|e| e.message())?;
                        ns.borrow_mut().props.insert("default".into(), v.clone());
                        def_export = Some("__default__".into());
                        mod_env.borrow_mut().define("__default__".into(), v, true);
                    }
                    Stmt::ExportNamed(names) => {
                        exports.extend(names.iter().cloned());
                    }
                    Stmt::ExportDecl(inner) => {
                        exec_stmt(&mut self.ctx, &mod_env, inner, JsVal::Undef, None).map_err(|e| e.message())?;
                        collect_export_decl_names(inner, &mut exports);
                    }
                    other => {
                        exec_stmt(&mut self.ctx, &mod_env, other, JsVal::Undef, None).map_err(|e| e.message())?;
                    }
                }
            }
            for (local, exported) in exports {
                let v = mod_env.borrow().get(&local).unwrap_or(JsVal::Undef);
                ns.borrow_mut().props.insert(exported, v);
            }
            if let Some(d) = def_export {
                if let Some(v) = mod_env.borrow().get(&d) { ns.borrow_mut().props.entry("default".into()).or_insert(v); }
            }
            self.drain_microtasks();
            Ok(JsVal::Obj(ns))
        })();
        self.ctx.deadline = prev_dl;
        run
    }

    pub fn drain_microtasks(&mut self) {
        drain_microtasks_ctx(&mut self.ctx);
    }

    pub fn tick_timers(&mut self, now: Instant) -> bool {
        let due_ids: Vec<u64> = self.ctx.timers.iter().filter(|(_, t)| t.due <= now).map(|(id, _)| *id).collect();
        if due_ids.is_empty() { return false; }
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() {
            self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350));
        }
        for id in due_ids {
            let Some(mut t) = self.ctx.timers.remove(&id) else { continue };
            let cb = t.cb.clone();
            let args = t.args.clone();
            if let Some(iv) = t.interval_ms {
                t.due = now + Duration::from_millis(iv.max(4));
                self.ctx.timers.insert(id, t);
            }
            self.ctx.steps = 0;
            self.ctx.depth = 0;
            let _ = call_val(&mut self.ctx, &cb, JsVal::Undef, args);
            self.drain_microtasks();
        }
        self.ctx.deadline = prev_dl;
        true
    }

    pub fn next_timer_deadline(&self) -> Option<Instant> {
        self.ctx.timers.values().map(|t| t.due).min()
    }

    pub fn resolve_fetch(&mut self, fetch_id: u64, res: Result<HttpResponse, NetErr>) {
        if let Some(xhr) = self.ctx.pending_xhr.remove(&fetch_id) {
            self.ctx.steps = 0;
            self.ctx.depth = 0;
            let prev_dl = self.ctx.deadline;
            if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
            apply_xhr_response(&mut self.ctx, &xhr, res);
            self.drain_microtasks();
            self.flush_mutations();
            self.ctx.deadline = prev_dl;
            return;
        }
        let Some(p) = self.ctx.pending_fetch_promises.remove(&fetch_id) else { return };
        self.ctx.steps = 0;
        self.ctx.depth = 0;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        match res {
            Ok(resp) => {
                let obj = make_response_obj(resp, &self.ctx.protos);
                self.ctx.resolve_promise(&p, obj);
            }
            Err(err) => {
                let e = make_error_obj_with_proto(self.ctx.protos.error_proto.clone(), "TypeError", &format!("Failed to fetch (code {})", err.code));
                self.ctx.reject_promise(&p, e);
            }
        }
        self.drain_microtasks();
        self.flush_mutations();
        self.ctx.deadline = prev_dl;
    }

    pub fn on_ws_event(&mut self, ws_id: u64, ev: WsEvent) {
        let Some(ws) = self.ctx.ws_sockets.get(&ws_id).cloned() else { return };
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        self.ctx.steps = 0;
        self.ctx.depth = 0;
        let obj_proto = self.ctx.protos.object_proto.clone();
        let ab_proto = self.ctx.protos.array_buffer_proto.clone();
        let ev_obj = JsObject::with_proto(self.ctx.protos.event_proto.clone());
        let ev_name = match ev {
            WsEvent::Open(proto) => {
                let mut g = ws.borrow_mut();
                g.props.insert("readyState".into(), JsVal::Num(1.0));
                g.props.insert("protocol".into(), JsVal::Str(proto));
                "open"
            }
            WsEvent::Text(txt) => {
                ev_obj.borrow_mut().props.insert("data".into(), JsVal::Str(txt));
                "message"
            }
            WsEvent::Binary(bytes) => {
                let btype = ws.borrow().props.get("binaryType").map(JsVal::to_str_val).unwrap_or_else(|| "blob".into());
                let data = if btype == "arraybuffer" {
                    make_array_buffer_obj(Rc::new(RefCell::new(bytes)), ab_proto)
                } else {
                    make_blob_obj(bytes, String::new(), self.ctx.protos.blob_proto.clone())
                };
                ev_obj.borrow_mut().props.insert("data".into(), data);
                "message"
            }
            WsEvent::Close(code, reason, clean) => {
                ws.borrow_mut().props.insert("readyState".into(), JsVal::Num(3.0));
                self.ctx.ws_sockets.remove(&ws_id);
                let mut eg = ev_obj.borrow_mut();
                eg.props.insert("code".into(), JsVal::Num(code as f64));
                eg.props.insert("reason".into(), JsVal::Str(reason));
                eg.props.insert("wasClean".into(), JsVal::Bool(clean));
                "close"
            }
            WsEvent::Error(msg) => {
                let mut eg = ev_obj.borrow_mut();
                eg.props.insert("message".into(), JsVal::Str(msg));
                let _ = obj_proto;
                "error"
            }
        };
        {
            let mut eg = ev_obj.borrow_mut();
            eg.props.insert("type".into(), JsVal::Str(ev_name.into()));
            eg.props.insert("target".into(), JsVal::Obj(ws.clone()));
            eg.props.insert("currentTarget".into(), JsVal::Obj(ws.clone()));
        }
        fire_obj_event(&mut self.ctx, &ws, ev_name, JsVal::Obj(ev_obj));
        self.drain_microtasks();
        self.ctx.deadline = prev_dl;
    }

    pub fn flush_observers(&mut self) {
        let Some(bridge_rc) = self.ctx.layout_bridge.clone() else { return };
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let (rects, vw, vh, sx, sy) = {
            let b = bridge_rc.borrow();
            (b.node_rects.clone(), b.vw as f64, b.vh as f64, b.scroll_x as f64, b.scroll_y as f64)
        };
        let obj_proto = self.ctx.protos.object_proto.clone();

        let io_ids: Vec<u64> = self.ctx.intersection_observers.keys().copied().collect();
        for id in io_ids {
            let delivery = {
                let Some(entry) = self.ctx.intersection_observers.get_mut(&id) else { continue };
                let mut changed = Vec::new();
                for &nid in &entry.targets {
                    let Some(r) = rects.get(&nid) else { continue };
                    let left = r.x as f64 - sx;
                    let top = r.y as f64 - sy;
                    let w = (r.w as f64).max(0.0);
                    let h = (r.h as f64).max(0.0);
                    let right = left + w;
                    let bottom = top + h;
                    let ix0 = left.max(0.0);
                    let iy0 = top.max(0.0);
                    let ix1 = right.min(vw);
                    let iy1 = bottom.min(vh);
                    let iw = (ix1 - ix0).max(0.0);
                    let ih = (iy1 - iy0).max(0.0);
                    let is_int = iw > 0.0 && ih > 0.0;
                    let area = w * h;
                    let ratio = if area > 0.0 { (iw * ih) / area } else if is_int { 1.0 } else { 0.0 };
                    let key = (is_int, (ratio * 100.0).round() as i32);
                    if entry.last_state.get(&nid) == Some(&key) { continue; }
                    entry.last_state.insert(nid, key);
                    let rec = JsObject::with_proto(obj_proto.clone());
                    let mut rg = rec.borrow_mut();
                    rg.props.insert("target".into(), JsVal::Node(nid));
                    rg.props.insert("isIntersecting".into(), JsVal::Bool(is_int));
                    rg.props.insert("intersectionRatio".into(), JsVal::Num(ratio));
                    rg.props.insert("boundingClientRect".into(), make_dom_rect(&obj_proto, left, top, w, h));
                    rg.props.insert("intersectionRect".into(), make_dom_rect(&obj_proto, ix0, iy0, iw, ih));
                    rg.props.insert("rootBounds".into(), make_dom_rect(&obj_proto, 0.0, 0.0, vw, vh));
                    drop(rg);
                    changed.push(JsVal::Obj(rec));
                }
                if changed.is_empty() { None } else { Some((entry.cb.clone(), entry.observer.clone(), changed)) }
            };
            if let Some((cb, obs, recs)) = delivery {
                self.ctx.steps = 0;
                self.ctx.depth = 0;
                let _ = call_val(&mut self.ctx, &cb, obs.clone(), vec![js_arr(recs), obs]);
                self.drain_microtasks();
            }
        }

        let ro_ids: Vec<u64> = self.ctx.resize_observers.keys().copied().collect();
        for id in ro_ids {
            let delivery = {
                let Some(entry) = self.ctx.resize_observers.get_mut(&id) else { continue };
                let mut changed = Vec::new();
                for &nid in &entry.targets {
                    let Some(r) = rects.get(&nid) else { continue };
                    let w = (r.w as f64).max(0.0);
                    let h = (r.h as f64).max(0.0);
                    let key = (w.round() as i32, h.round() as i32);
                    if entry.last_size.get(&nid) == Some(&key) { continue; }
                    entry.last_size.insert(nid, key);
                    let rec = JsObject::with_proto(obj_proto.clone());
                    let mut rg = rec.borrow_mut();
                    rg.props.insert("target".into(), JsVal::Node(nid));
                    rg.props.insert("contentRect".into(), make_dom_rect(&obj_proto, 0.0, 0.0, w, h));
                    drop(rg);
                    changed.push(JsVal::Obj(rec));
                }
                if changed.is_empty() { None } else { Some((entry.cb.clone(), entry.observer.clone(), changed)) }
            };
            if let Some((cb, obs, recs)) = delivery {
                self.ctx.steps = 0;
                self.ctx.depth = 0;
                let _ = call_val(&mut self.ctx, &cb, obs.clone(), vec![js_arr(recs), obs]);
                self.drain_microtasks();
            }
        }
        self.ctx.deadline = prev_dl;
    }

    pub fn resolve_module_import(&mut self, p: PromiseHandle, res: Result<JsVal, String>) {
        self.ctx.steps = 0;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        match res {
            Ok(ns) => self.ctx.resolve_promise(&p, ns),
            Err(e) => {
                let err = make_error_obj_with_proto(self.ctx.protos.error_proto.clone(), "Error", &e);
                self.ctx.reject_promise(&p, err);
            }
        }
        self.drain_microtasks();
        self.ctx.deadline = prev_dl;
    }

    pub fn resolve_host_rpc(&mut self, reply_id: u64, res: Result<Value, String>) {
        let Some(p) = self.ctx.pending_host_rpcs.remove(&reply_id) else { return };
        self.ctx.steps = 0;
        self.ctx.depth = 0;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        match res {
            Ok(v) => {
                let jv = JsVal::from_json_with_protos(&v, &self.ctx.protos);
                self.ctx.resolve_promise(&p, jv);
            }
            Err(e) => {
                self.ctx.last_error = Some(e.clone());
                let err = make_error_obj_with_proto(self.ctx.protos.error_proto.clone(), "Error", &e);
                self.ctx.reject_promise(&p, err);
            }
        }
        self.drain_microtasks();
        self.flush_mutations();
        self.ctx.deadline = prev_dl;
    }

    pub fn resolve_ext_reply(&mut self, p: PromiseHandle, res: Result<Value, String>) {
        self.ctx.steps = 0;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        match res {
            Ok(v) => {
                let jv = JsVal::from_json_with_protos(&v, &self.ctx.protos);
                self.ctx.resolve_promise(&p, jv);
            }
            Err(e) => {
                self.ctx.last_error = Some(e.clone());
                let err = make_error_obj_with_proto(self.ctx.protos.error_proto.clone(), "Error", &e);
                self.ctx.reject_promise(&p, err);
            }
        }
        self.drain_microtasks();
        self.ctx.deadline = prev_dl;
    }

    pub fn dispatch_ext_event(&mut self, event: &str, args: Vec<Value>) {
        let list = self.ctx.ext_listeners.get(event).cloned().unwrap_or_default();
        let area_list = if event == "storage.onChanged" {
            args.get(1)
                .and_then(Value::as_str)
                .and_then(|area| self.ctx.ext_listeners.get(&format!("storage.{area}.onChanged")).cloned())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if list.is_empty() && area_list.is_empty() { return; }
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let js_args: Vec<JsVal> = args.iter().map(|v| JsVal::from_json_with_protos(v, &self.ctx.protos)).collect();
        for cb in list {
            self.ctx.steps = 0;
            let _ = call_val(&mut self.ctx, &cb, JsVal::Undef, js_args.clone());
            self.drain_microtasks();
        }
        if !area_list.is_empty() {
            let ch_v = js_args.first().cloned().unwrap_or(JsVal::Undef);
            for cb in area_list {
                self.ctx.steps = 0;
                let _ = call_val(&mut self.ctx, &cb, JsVal::Undef, vec![ch_v.clone()]);
                self.drain_microtasks();
            }
        }
        self.ctx.deadline = prev_dl;
    }

    pub fn flush_mutations(&mut self) {
        let (doc_rc, cur_ver, raw_muts) = match &self.ctx.doc {
            Some(d) => {
                let mut db = d.borrow_mut();
                (d.clone(), db.mutation_ver, std::mem::take(&mut db.mutations))
            }
            None => return,
        };
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let obj_proto = self.ctx.protos.object_proto.clone();
        let ids: Vec<u64> = self.ctx.mutation_observers.keys().copied().collect();
        if !raw_muts.is_empty() {
            let db = doc_rc.borrow();
            for id in ids.iter().copied() {
                let Some(entry) = self.ctx.mutation_observers.get_mut(&id) else { continue };
                if !entry.active { continue; }
                entry.last_ver = cur_ver;
                for m in &raw_muts {
                    if let Some(rec) = match_mutation_record(&db, &obj_proto, &entry.targets, m) {
                        entry.pending.push(rec);
                    }
                }
            }
        }
        for id in ids {
            let delivery = {
                let Some(entry) = self.ctx.mutation_observers.get_mut(&id) else { continue };
                if !entry.active { continue; }
                if entry.pending.is_empty() && cur_ver != entry.last_ver {
                    entry.last_ver = cur_ver;
                }
                if entry.pending.is_empty() {
                    None
                } else {
                    Some((entry.cb.clone(), entry.observer.clone(), std::mem::take(&mut entry.pending)))
                }
            };
            if let Some((cb, obs, recs)) = delivery {
                self.ctx.steps = 0;
                self.ctx.depth = 0;
                let _ = call_val(&mut self.ctx, &cb, obs.clone(), vec![js_arr(recs), obs]);
                self.drain_microtasks();
            }
        }
        self.ctx.deadline = prev_dl;
    }

    pub fn dispatch_runtime_message(&mut self, message: &Value, sender: &Value, reply_id: u64) -> RuntimeMsgResult {
        self.dispatch_runtime_msg_event("runtime.onMessage", message, sender, reply_id)
    }

    pub fn dispatch_user_script_message(&mut self, message: &Value, sender: &Value, reply_id: u64) -> RuntimeMsgResult {
        self.dispatch_runtime_msg_event("runtime.onUserScriptMessage", message, sender, reply_id)
    }

    fn dispatch_runtime_msg_event(&mut self, event: &str, message: &Value, sender: &Value, reply_id: u64) -> RuntimeMsgResult {
        let list = self.ctx.ext_listeners.get(event).cloned().unwrap_or_default();
        if list.is_empty() { return RuntimeMsgResult::NoReply; }
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let msg_v = JsVal::from_json_with_protos(message, &self.ctx.protos);
        let snd_v = JsVal::from_json_with_protos(sender, &self.ctx.protos);
        let reply_slot: Rc<RefCell<Option<Value>>> = Rc::new(RefCell::new(None));
        let sent = Rc::new(Cell::new(false));
        let mut deferred = false;
        let mut immediate: Option<RuntimeMsgResult> = None;
        for cb in list {
            let slot = reply_slot.clone();
            let sent_flag = sent.clone();
            let in_dispatch = Rc::new(Cell::new(true));
            let in_disp_cb = in_dispatch.clone();
            let allow_async = Rc::new(Cell::new(true));
            let allow_async_cb = allow_async.clone();
            let send_resp = nf(move |c, _, args| {
                if sent_flag.get() { return Ok(JsVal::Undef); }
                if !in_disp_cb.get() && !allow_async_cb.get() { return Ok(JsVal::Undef); }
                sent_flag.set(true);
                let first = args.first().cloned().unwrap_or(JsVal::Undef).to_json();
                if in_disp_cb.get() {
                    *slot.borrow_mut() = Some(first);
                } else {
                    c.out_ext_msgs.push(OutExtMsg::AsyncReply { reply_id, value: first });
                }
                Ok(JsVal::Undef)
            });
            self.ctx.steps = 0;
            let ret = call_val(&mut self.ctx, &cb, JsVal::Undef, vec![msg_v.clone(), snd_v.clone(), send_resp]);
            self.drain_microtasks();
            in_dispatch.set(false);
            if sent.get() {
                if let Some(val) = reply_slot.borrow_mut().take() {
                    immediate = Some(RuntimeMsgResult::Immediate(val));
                    break;
                }
            }
            if matches!(ret, Ok(JsVal::Bool(true))) {
                deferred = true;
            } else {
                allow_async.set(false);
            }
        }
        self.ctx.deadline = prev_dl;
        if let Some(r) = immediate { r }
        else if deferred { RuntimeMsgResult::Deferred } else { RuntimeMsgResult::NoReply }
    }

    pub fn dispatch_port_connect(&mut self, ext_id: &str, port_id: u64, name: &str, sender: &Value, reply_from_bg: bool) {
        self.dispatch_port_connect_event("runtime.onConnect", ext_id, port_id, name, sender, reply_from_bg);
    }

    pub fn dispatch_user_script_port_connect(&mut self, ext_id: &str, port_id: u64, name: &str, sender: &Value, reply_from_bg: bool) {
        self.dispatch_port_connect_event("runtime.onUserScriptConnect", ext_id, port_id, name, sender, reply_from_bg);
    }

    fn dispatch_port_connect_event(&mut self, event: &str, ext_id: &str, port_id: u64, name: &str, sender: &Value, reply_from_bg: bool) {
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let port = make_port_obj(&mut self.ctx, ext_id.to_string(), port_id, name.to_string(), Some(sender.clone()), reply_from_bg);
        let list = self.ctx.ext_listeners.get(event).cloned().unwrap_or_default();
        for cb in list {
            self.ctx.steps = 0;
            let _ = call_val(&mut self.ctx, &cb, JsVal::Undef, vec![port.clone()]);
            self.drain_microtasks();
        }
        self.ctx.deadline = prev_dl;
    }

    pub fn eval_ext_script_async(&mut self, js: &str, reply_id: u64) -> Option<Result<Value, String>> {
        match self.eval(js) {
            Err(e) => Some(Err(e)),
            Ok(JsVal::Promise(p)) => {
                let settled = {
                    let g = p.0.borrow();
                    match &g.state {
                        PromiseState::Fulfilled(v) => Some(Ok(v.to_json())),
                        PromiseState::Rejected(e) => Some(Err(js_err_reason_to_string(e))),
                        PromiseState::Pending(_) => None,
                    }
                };
                if let Some(res) = settled {
                    return Some(res);
                }
                let ok_fn = nf(move |c, _, a| {
                    let v = a.first().map(JsVal::to_json).unwrap_or(Value::Null);
                    c.out_ext_msgs.push(OutExtMsg::ScriptEvalDone { reply_id, res: Ok(v) });
                    Ok(JsVal::Undef)
                });
                let err_fn = nf(move |c, _, a| {
                    let msg = a.first().map(js_err_reason_to_string).unwrap_or_else(|| "rejected".into());
                    c.out_ext_msgs.push(OutExtMsg::ScriptEvalDone { reply_id, res: Err(msg) });
                    Ok(JsVal::Undef)
                });
                self.ctx.promise_then(&p, Some(ok_fn), Some(err_fn));
                None
            }
            Ok(v) => Some(Ok(v.to_json())),
        }
    }

    pub fn dispatch_port_message(&mut self, port_id: u64, message: &Value) {
        let Some(port) = self.ctx.ext_ports.get(&port_id).cloned() else { return };
        let key = format!("port.{port_id}.onMessage");
        let list = self.ctx.ext_listeners.get(&key).cloned().unwrap_or_default();
        if list.is_empty() { return; }
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let msg_v = JsVal::from_json_with_protos(message, &self.ctx.protos);
        for cb in list {
            self.ctx.steps = 0;
            let _ = call_val(&mut self.ctx, &cb, JsVal::Undef, vec![msg_v.clone(), port.clone()]);
            self.drain_microtasks();
        }
        self.ctx.deadline = prev_dl;
    }

    pub fn dispatch_port_disconnect(&mut self, port_id: u64) {
        let Some(port) = self.ctx.ext_ports.remove(&port_id) else { return };
        self.ctx.ext_listeners.remove(&format!("port.{port_id}.onMessage"));
        let list = self.ctx.ext_listeners.remove(&format!("port.{port_id}.onDisconnect")).unwrap_or_default();
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        for cb in list {
            self.ctx.steps = 0;
            let _ = call_val(&mut self.ctx, &cb, JsVal::Undef, vec![port.clone()]);
            self.drain_microtasks();
        }
        self.ctx.deadline = prev_dl;
    }

    pub fn dispatch_event(&mut self, node: NodeId, event: &str) {
        self.ctx.ev_prevent = false;
        self.ctx.ev_stop = false;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let ev = JsObject::with_proto(self.ctx.protos.event_proto.clone());
        {
            let mut ep = ev.borrow_mut();
            ep.props.insert("type".into(), JsVal::Str(event.into()));
            ep.props.insert("target".into(), JsVal::Node(node));
            ep.props.insert("bubbles".into(), JsVal::Bool(true));
            ep.props.insert("cancelable".into(), JsVal::Bool(true));
            ep.props.insert("defaultPrevented".into(), JsVal::Bool(false));
            ep.props.insert("eventPhase".into(), JsVal::Num(0.0));
        }
        dispatch_node_event_obj(&mut self.ctx, node, &ev);
        self.drain_microtasks();
        self.flush_mutations();
        self.ctx.deadline = prev_dl;
    }

    pub fn set_ready_state(&mut self, state: &str) {
        self.ctx.ready_state = state.to_string();
    }

    pub fn dispatch_window_event(&mut self, ev_type: &str) {
        self.ctx.ev_prevent = false;
        self.ctx.ev_stop = false;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let is_dcl = ev_type == "DOMContentLoaded";
        let target = if is_dcl {
            self.ctx.doc.as_ref().map(|d| d.borrow().root).unwrap_or(WINDOW_NODE_ID)
        } else {
            WINDOW_NODE_ID
        };
        let ev = JsObject::with_proto(self.ctx.protos.event_proto.clone());
        {
            let mut ep = ev.borrow_mut();
            ep.props.insert("type".into(), JsVal::Str(ev_type.into()));
            ep.props.insert("bubbles".into(), JsVal::Bool(is_dcl));
            ep.props.insert("cancelable".into(), JsVal::Bool(false));
            ep.props.insert("defaultPrevented".into(), JsVal::Bool(false));
            ep.props.insert("eventPhase".into(), JsVal::Num(0.0));
        }
        dispatch_node_event_obj(&mut self.ctx, target, &ev);
        self.drain_microtasks();
        self.flush_mutations();
        self.ctx.deadline = prev_dl;
    }

    pub fn dispatch_mouse_event(&mut self, target: NodeId, ev_type: &str, init: &MouseEvInit) {
        self.ctx.ev_prevent = false;
        self.ctx.ev_stop = false;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let bubbles = !matches!(ev_type, "mouseenter" | "mouseleave" | "pointerenter" | "pointerleave");
        let cancelable = bubbles;
        let ts = self.ctx.start_instant.elapsed().as_secs_f64() * 1000.0;
        let ev = JsObject::with_proto(self.ctx.protos.mouse_event_proto.clone());
        {
            let mut ep = ev.borrow_mut();
            ep.props.insert("type".into(), JsVal::Str(ev_type.into()));
            ep.props.insert("bubbles".into(), JsVal::Bool(bubbles));
            ep.props.insert("cancelable".into(), JsVal::Bool(cancelable));
            ep.props.insert("defaultPrevented".into(), JsVal::Bool(false));
            ep.props.insert("eventPhase".into(), JsVal::Num(0.0));
            ep.props.insert("isTrusted".into(), JsVal::Bool(true));
            ep.props.insert("timeStamp".into(), JsVal::Num(ts));
            fill_mouse_ev_props(&mut ep, init);
        }
        dispatch_node_event_obj(&mut self.ctx, target, &ev);
        self.drain_microtasks();
        self.flush_mutations();
        self.ctx.deadline = prev_dl;
    }

    pub fn dispatch_wheel_event(&mut self, target: NodeId, init: &MouseEvInit, dx: f32, dy: f32) {
        self.ctx.ev_prevent = false;
        self.ctx.ev_stop = false;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let ts = self.ctx.start_instant.elapsed().as_secs_f64() * 1000.0;
        let ev = JsObject::with_proto(self.ctx.protos.wheel_event_proto.clone());
        {
            let mut ep = ev.borrow_mut();
            ep.props.insert("type".into(), JsVal::Str("wheel".into()));
            ep.props.insert("bubbles".into(), JsVal::Bool(true));
            ep.props.insert("cancelable".into(), JsVal::Bool(true));
            ep.props.insert("defaultPrevented".into(), JsVal::Bool(false));
            ep.props.insert("eventPhase".into(), JsVal::Num(0.0));
            ep.props.insert("isTrusted".into(), JsVal::Bool(true));
            ep.props.insert("timeStamp".into(), JsVal::Num(ts));
            fill_mouse_ev_props(&mut ep, init);
            ep.props.insert("deltaX".into(), JsVal::Num(dx as f64));
            ep.props.insert("deltaY".into(), JsVal::Num(dy as f64));
            ep.props.insert("deltaZ".into(), JsVal::Num(0.0));
            ep.props.insert("deltaMode".into(), JsVal::Num(0.0));
        }
        dispatch_node_event_obj(&mut self.ctx, target, &ev);
        self.drain_microtasks();
        self.flush_mutations();
        self.ctx.deadline = prev_dl;
    }

    pub fn dispatch_focus_event(&mut self, target: NodeId, ev_type: &str, related: Option<NodeId>) {
        self.ctx.ev_prevent = false;
        self.ctx.ev_stop = false;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let bubbles = matches!(ev_type, "focusin" | "focusout");
        let ts = self.ctx.start_instant.elapsed().as_secs_f64() * 1000.0;
        let ev = JsObject::with_proto(self.ctx.protos.focus_event_proto.clone());
        {
            let mut ep = ev.borrow_mut();
            ep.props.insert("type".into(), JsVal::Str(ev_type.into()));
            ep.props.insert("bubbles".into(), JsVal::Bool(bubbles));
            ep.props.insert("cancelable".into(), JsVal::Bool(false));
            ep.props.insert("defaultPrevented".into(), JsVal::Bool(false));
            ep.props.insert("eventPhase".into(), JsVal::Num(0.0));
            ep.props.insert("isTrusted".into(), JsVal::Bool(true));
            ep.props.insert("timeStamp".into(), JsVal::Num(ts));
            ep.props.insert("relatedTarget".into(), related.map(JsVal::Node).unwrap_or(JsVal::Null));
        }
        dispatch_node_event_obj(&mut self.ctx, target, &ev);
        self.drain_microtasks();
        self.flush_mutations();
        self.ctx.deadline = prev_dl;
    }

    pub fn sync_history_state(&mut self, idx: usize, url: &str, fire_popstate: bool) {
        if !self.ctx.history_stack.is_empty() {
            self.ctx.history_idx = idx.min(self.ctx.history_stack.len() - 1);
        } else {
            self.ctx.history_idx = 0;
        }
        self.ctx.page_url = url.to_string();
        if fire_popstate {
            self.ctx.ev_prevent = false;
            self.ctx.ev_stop = false;
            let prev_dl = self.ctx.deadline;
            if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
            let state = self.ctx.history_stack.get(idx).map(|(_, s)| s.clone()).unwrap_or(JsVal::Null);
            let ts = self.ctx.start_instant.elapsed().as_secs_f64() * 1000.0;
            let ev = JsObject::with_proto(self.ctx.protos.pop_state_event_proto.clone());
            {
                let mut ep = ev.borrow_mut();
                ep.props.insert("type".into(), JsVal::Str("popstate".into()));
                ep.props.insert("state".into(), state);
                ep.props.insert("bubbles".into(), JsVal::Bool(false));
                ep.props.insert("cancelable".into(), JsVal::Bool(false));
                ep.props.insert("defaultPrevented".into(), JsVal::Bool(false));
                ep.props.insert("eventPhase".into(), JsVal::Num(0.0));
                ep.props.insert("isTrusted".into(), JsVal::Bool(true));
                ep.props.insert("timeStamp".into(), JsVal::Num(ts));
            }
            dispatch_node_event_obj(&mut self.ctx, WINDOW_NODE_ID, &ev);
            self.drain_microtasks();
            self.flush_mutations();
            self.ctx.deadline = prev_dl;
        }
    }

    pub fn dispatch_hashchange(&mut self, old_url: &str, new_url: &str) {
        self.ctx.ev_prevent = false;
        self.ctx.ev_stop = false;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let ts = self.ctx.start_instant.elapsed().as_secs_f64() * 1000.0;
        let ev = JsObject::with_proto(self.ctx.protos.hash_change_event_proto.clone());
        {
            let mut ep = ev.borrow_mut();
            ep.props.insert("type".into(), JsVal::Str("hashchange".into()));
            ep.props.insert("oldURL".into(), JsVal::Str(old_url.to_string()));
            ep.props.insert("newURL".into(), JsVal::Str(new_url.to_string()));
            ep.props.insert("bubbles".into(), JsVal::Bool(true));
            ep.props.insert("cancelable".into(), JsVal::Bool(false));
            ep.props.insert("defaultPrevented".into(), JsVal::Bool(false));
            ep.props.insert("eventPhase".into(), JsVal::Num(0.0));
            ep.props.insert("isTrusted".into(), JsVal::Bool(true));
            ep.props.insert("timeStamp".into(), JsVal::Num(ts));
        }
        dispatch_node_event_obj(&mut self.ctx, WINDOW_NODE_ID, &ev);
        self.drain_microtasks();
        self.flush_mutations();
        self.ctx.deadline = prev_dl;
    }

    pub fn dispatch_keyboard_event(&mut self, target: NodeId, ev_type: &str, key: &str, code: &str, ctrl: bool, shift: bool, alt: bool) {
        self.ctx.ev_prevent = false;
        self.ctx.ev_stop = false;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let ts = self.ctx.start_instant.elapsed().as_secs_f64() * 1000.0;
        let ev = JsObject::with_proto(self.ctx.protos.keyboard_event_proto.clone());
        {
            let mut ep = ev.borrow_mut();
            ep.props.insert("type".into(), JsVal::Str(ev_type.into()));
            ep.props.insert("key".into(), JsVal::Str(key.into()));
            ep.props.insert("code".into(), JsVal::Str(code.into()));
            ep.props.insert("ctrlKey".into(), JsVal::Bool(ctrl));
            ep.props.insert("shiftKey".into(), JsVal::Bool(shift));
            ep.props.insert("altKey".into(), JsVal::Bool(alt));
            ep.props.insert("metaKey".into(), JsVal::Bool(false));
            ep.props.insert("bubbles".into(), JsVal::Bool(true));
            ep.props.insert("cancelable".into(), JsVal::Bool(true));
            ep.props.insert("defaultPrevented".into(), JsVal::Bool(false));
            ep.props.insert("eventPhase".into(), JsVal::Num(0.0));
            ep.props.insert("isTrusted".into(), JsVal::Bool(true));
            ep.props.insert("timeStamp".into(), JsVal::Num(ts));
        }
        dispatch_node_event_obj(&mut self.ctx, target, &ev);
        self.drain_microtasks();
        self.flush_mutations();
        self.ctx.deadline = prev_dl;
    }

    pub fn dispatch_media_event(&mut self, target: NodeId, ev_type: &str) {
        self.ctx.ev_prevent = false;
        self.ctx.ev_stop = false;
        let prev_dl = self.ctx.deadline;
        if prev_dl.is_none() { self.ctx.deadline = Some(Instant::now() + Duration::from_millis(350)); }
        let ev = JsObject::with_proto(self.ctx.protos.event_proto.clone());
        {
            let mut ep = ev.borrow_mut();
            ep.props.insert("type".into(), JsVal::Str(ev_type.into()));
            ep.props.insert("bubbles".into(), JsVal::Bool(false));
            ep.props.insert("cancelable".into(), JsVal::Bool(false));
            ep.props.insert("defaultPrevented".into(), JsVal::Bool(false));
            ep.props.insert("eventPhase".into(), JsVal::Num(0.0));
        }
        dispatch_node_event_obj(&mut self.ctx, target, &ev);
        self.drain_microtasks();
        self.flush_mutations();
        self.ctx.deadline = prev_dl;
    }

    pub fn was_prevented(&self) -> bool { self.ctx.ev_prevent }
}

impl Drop for JsEngine {
    fn drop(&mut self) {
        self.ctx.clear_cycles();
    }
}

pub fn extract_module_imports(source: &str) -> Result<Vec<String>, String> {
    let tokens = lex(source)?;
    let stmts = Parser::new(tokens).parse_program()?;
    let mut out = Vec::new();
    for s in stmts {
        match s {
            Stmt::Import { spec, .. } | Stmt::ExportReexport { spec, .. } => {
                if !out.contains(&spec) { out.push(spec); }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn drain_microtasks_ctx(ctx: &mut JsCtx) {
    let prev_dl = ctx.deadline;
    if prev_dl.is_none() {
        ctx.deadline = Some(Instant::now() + Duration::from_millis(350));
    }
    for _ in 0..MAX_MICROTASKS {
        if ctx.deadline.is_some_and(|d| Instant::now() >= d) { break; }
        let Some(task) = ctx.microtasks.pop_front() else { break };
        ctx.steps = 0;
        ctx.depth = 0;
        match task {
            Microtask::Call { func, this, args, next } => {
                let res = call_val(ctx, &func, this, args);
                if let Some(np) = next {
                    match res {
                        Ok(v) => ctx.resolve_promise(&np, v),
                        Err(e) => ctx.reject_promise(&np, e.to_js_with_proto(&ctx.protos.error_proto)),
                    }
                }
            }
            Microtask::ResumeAsync { task, val, rejected } => {
                step_async(ctx, task, Some((val, rejected)));
            }
        }
    }
    ctx.deadline = prev_dl;
}

fn is_callable(v: &JsVal) -> bool {
    matches!(v, JsVal::Func(_) | JsVal::Class(_) | JsVal::Proxy(_))
}

fn resolve_blob_url_from_ctx(ctx: &JsCtx, url: &str) -> Option<(Vec<u8>, String)> {
    let key = url.split('#').next().unwrap_or(url);
    let obj = match ctx.blob_urls.get(key)? {
        JsVal::Obj(o) => o,
        _ => return None,
    };
    let g = obj.borrow();
    let buf = g.buffer.as_ref()?.borrow();
    let bytes = match g.byte_view {
        Some((off, len)) => {
            let s = off.min(buf.len());
            let e = off.saturating_add(len).min(buf.len());
            buf[s..e].to_vec()
        }
        None => buf.clone(),
    };
    let mime = g.props.get("type")
        .map(JsVal::to_str_val)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "application/octet-stream".into());
    Some((bytes, mime))
}

fn blob_http_response(url: String, bytes: Vec<u8>, mime: String) -> HttpResponse {
    let len = bytes.len();
    HttpResponse {
        final_url: url,
        status: 200,
        status_text: "OK".into(),
        headers: vec![
            ("content-type".into(), mime.clone()),
            ("content-length".into(), len.to_string()),
        ],
        content_type: mime,
        content_disposition: String::new(),
        content_length: Some(len as u64),
        content_range: String::new(),
        redirected: false,
        body: bytes,
    }
}

fn make_response_obj(resp: HttpResponse, protos: &Intrinsics) -> JsVal {
    let ok = (200..300).contains(&resp.status);
    let url_s = resp.final_url.clone();
    let status = resp.status as f64;
    let status_text = resp.status_text.clone();
    let redirected = resp.redirected;
    let headers_obj = make_headers_obj(resp.headers.clone());
    let o = JsObject::with_proto(protos.response_proto.clone());
    {
        let mut p = o.borrow_mut();
        p.props.insert("ok".into(), JsVal::Bool(ok));
        p.props.insert("status".into(), JsVal::Num(status));
        p.props.insert("statusText".into(), JsVal::Str(status_text));
        p.props.insert("url".into(), JsVal::Str(url_s));
        p.props.insert("redirected".into(), JsVal::Bool(redirected));
        p.props.insert("headers".into(), headers_obj);
        p.props.insert("type".into(), JsVal::Str("basic".into()));
        p.props.insert("bodyUsed".into(), JsVal::Bool(false));
        p.resp_data = Some(Rc::new(resp));
    }
    JsVal::Obj(o)
}

fn make_headers_obj(initial: Vec<(String, String)>) -> JsVal {
    let map = Rc::new(RefCell::new(initial.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect::<Vec<(String, String)>>()));
    let o = make_obj();
    o.borrow_mut().headers_store = Some(map.clone());
    let m1 = map.clone();
    o.borrow_mut().props.insert("get".into(), nf(move |_, _, a| {
        let k = a.first().map(JsVal::to_str_val).unwrap_or_default().to_ascii_lowercase();
        let vals: Vec<String> = m1.borrow().iter().filter(|(hk, _)| hk == &k).map(|(_, v)| v.clone()).collect();
        Ok(if vals.is_empty() { JsVal::Null } else { JsVal::Str(vals.join(", ")) })
    }));
    let m2 = map.clone();
    o.borrow_mut().props.insert("has".into(), nf(move |_, _, a| {
        let k = a.first().map(JsVal::to_str_val).unwrap_or_default().to_ascii_lowercase();
        Ok(JsVal::Bool(m2.borrow().iter().any(|(hk, _)| hk == &k)))
    }));
    let m3 = map.clone();
    o.borrow_mut().props.insert("set".into(), nf(move |_, _, a| {
        let k = a.first().map(JsVal::to_str_val).unwrap_or_default().to_ascii_lowercase();
        let v = a.get(1).map(JsVal::to_str_val).unwrap_or_default();
        let mut g = m3.borrow_mut();
        g.retain(|(hk, _)| hk != &k);
        g.push((k, v));
        Ok(JsVal::Undef)
    }));
    let m4 = map.clone();
    o.borrow_mut().props.insert("append".into(), nf(move |_, _, a| {
        let k = a.first().map(JsVal::to_str_val).unwrap_or_default().to_ascii_lowercase();
        let v = a.get(1).map(JsVal::to_str_val).unwrap_or_default();
        m4.borrow_mut().push((k, v));
        Ok(JsVal::Undef)
    }));
    let m5 = map.clone();
    o.borrow_mut().props.insert("entries".into(), nf(move |_, _, _| {
        Ok(js_arr(
            m5.borrow().iter().map(|(k, v)| js_arr(vec![JsVal::Str(k.clone()), JsVal::Str(v.clone())])).collect()
        ))
    }));
    let m6 = map;
    o.borrow_mut().props.insert("forEach".into(), nf(move |c, _, a| {
        let Some(cb) = a.first() else { return Ok(JsVal::Undef) };
        let items = m6.borrow().clone();
        for (k, v) in items { call_val(c, cb, JsVal::Undef, vec![JsVal::Str(v), JsVal::Str(k)])?; }
        Ok(JsVal::Undef)
    }));
    JsVal::Obj(o)
}

fn make_native_class(
    builtin_tag: Option<&str>,
    prototype: Rc<RefCell<JsObject>>,
    fn_proto: &Rc<RefCell<JsObject>>,
    ctor: impl Fn(&mut JsCtx, JsVal, Vec<JsVal>) -> Result<JsVal, JsErr> + 'static,
) -> Rc<JsClass> {
    let statics = JsObject::with_proto(fn_proto.clone());
    if let Some(tag) = builtin_tag {
        statics.borrow_mut().props.insert("__madify_builtin".into(), JsVal::Str(tag.into()));
    }
    let cls = Rc::new(JsClass {
        id: CLASS_SEQ.fetch_add(1, Ordering::Relaxed),
        name: builtin_tag.unwrap_or("").to_string(),
        ctor: Some(Rc::new(JsFunc::Native(Rc::new(ctor)))),
        super_cls: None,
        prototype,
        statics,
        fields: Vec::new(),
        field_env: None,
        private_methods: HashMap::new(),
        private_getters: HashMap::new(),
        private_setters: HashMap::new(),
        private_static_methods: HashMap::new(),
    });
    cls.prototype.borrow_mut().ctor_weak = Some(Rc::downgrade(&cls));
    cls
}

fn make_storage_obj() -> JsVal {
    let store: Rc<RefCell<BTreeMap<String, String>>> = Rc::new(RefCell::new(BTreeMap::new()));
    let o = make_obj();
    let s1 = store.clone();
    o.borrow_mut().props.insert("getItem".into(), nf(move |_, _, a| {
        let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
        Ok(s1.borrow().get(&k).cloned().map(JsVal::Str).unwrap_or(JsVal::Null))
    }));
    let s2 = store.clone();
    o.borrow_mut().props.insert("setItem".into(), nf(move |_, _, a| {
        let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let v = a.get(1).map(JsVal::to_str_val).unwrap_or_default();
        s2.borrow_mut().insert(k, v);
        Ok(JsVal::Undef)
    }));
    let s3 = store.clone();
    o.borrow_mut().props.insert("removeItem".into(), nf(move |_, _, a| {
        let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
        s3.borrow_mut().remove(&k);
        Ok(JsVal::Undef)
    }));
    let s4 = store.clone();
    o.borrow_mut().props.insert("clear".into(), nf(move |_, _, _| {
        s4.borrow_mut().clear();
        Ok(JsVal::Undef)
    }));
    let s5 = store.clone();
    o.borrow_mut().props.insert("key".into(), nf(move |_, _, a| {
        let idx = a.first().map_or(0.0, JsVal::to_num);
        if !idx.is_finite() || idx < 0.0 { return Ok(JsVal::Null); }
        Ok(s5.borrow().keys().nth(idx as usize).cloned().map(JsVal::Str).unwrap_or(JsVal::Null))
    }));
    let s6 = store;
    o.borrow_mut().getters.insert("length".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| {
        Ok(JsVal::Num(s6.borrow().len() as f64))
    }))));
    JsVal::Obj(o)
}

fn make_origin_storage_obj(proto: Rc<RefCell<JsObject>>) -> JsVal {
    let o = JsObject::with_proto(proto);
    {
        let mut op = o.borrow_mut();
        op.props.insert("getItem".into(), nf(|c, _, a| {
            let origin = ParsedUrl::parse(&c.page_url).map(|u| u.origin()).unwrap_or_default();
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            Ok(c.local_storage.get(&origin, &k).map(JsVal::Str).unwrap_or(JsVal::Null))
        }));
        op.props.insert("setItem".into(), nf(|c, _, a| {
            let origin = ParsedUrl::parse(&c.page_url).map(|u| u.origin()).unwrap_or_default();
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let v = a.get(1).map(JsVal::to_str_val).unwrap_or_default();
            c.local_storage.set(&origin, k, v);
            Ok(JsVal::Undef)
        }));
        op.props.insert("removeItem".into(), nf(|c, _, a| {
            let origin = ParsedUrl::parse(&c.page_url).map(|u| u.origin()).unwrap_or_default();
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            c.local_storage.remove(&origin, &k);
            Ok(JsVal::Undef)
        }));
        op.props.insert("clear".into(), nf(|c, _, _| {
            let origin = ParsedUrl::parse(&c.page_url).map(|u| u.origin()).unwrap_or_default();
            c.local_storage.clear_origin(&origin);
            Ok(JsVal::Undef)
        }));
        op.props.insert("key".into(), nf(|c, _, a| {
            let origin = ParsedUrl::parse(&c.page_url).map(|u| u.origin()).unwrap_or_default();
            let idx = a.first().map_or(0.0, JsVal::to_num);
            if !idx.is_finite() || idx < 0.0 { return Ok(JsVal::Null); }
            Ok(c.local_storage.key(&origin, idx as usize).map(JsVal::Str).unwrap_or(JsVal::Null))
        }));
        op.getters.insert("length".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            let origin = ParsedUrl::parse(&c.page_url).map(|u| u.origin()).unwrap_or_default();
            Ok(JsVal::Num(c.local_storage.len(&origin) as f64))
        }))));
    }
    JsVal::Obj(o)
}

fn make_url_search_params(raw: &str) -> JsVal {
    let pairs = Rc::new(RefCell::new(parse_query(raw.trim_start_matches('?'))));
    let o = make_obj();
    o.borrow_mut().props.insert("__madify_url_sp".into(), JsVal::Bool(true));
    let p1 = pairs.clone();
    o.borrow_mut().props.insert("get".into(), nf(move |_, _, qa| {
        let k = qa.first().map(JsVal::to_str_val).unwrap_or_default();
        Ok(p1.borrow().iter().find(|(pk, _)| pk == &k).map(|(_, v)| JsVal::Str(v.clone())).unwrap_or(JsVal::Null))
    }));
    let p2 = pairs.clone();
    o.borrow_mut().props.insert("has".into(), nf(move |_, _, qa| {
        let k = qa.first().map(JsVal::to_str_val).unwrap_or_default();
        Ok(JsVal::Bool(p2.borrow().iter().any(|(pk, _)| pk == &k)))
    }));
    let p3 = pairs.clone();
    o.borrow_mut().props.insert("set".into(), nf(move |_, _, qa| {
        let k = qa.first().map(JsVal::to_str_val).unwrap_or_default();
        let v = qa.get(1).map(JsVal::to_str_val).unwrap_or_default();
        let mut g = p3.borrow_mut();
        g.retain(|(pk, _)| pk != &k);
        g.push((k, v));
        Ok(JsVal::Undef)
    }));
    let p4 = pairs.clone();
    o.borrow_mut().props.insert("append".into(), nf(move |_, _, qa| {
        p4.borrow_mut().push((qa.first().map(JsVal::to_str_val).unwrap_or_default(), qa.get(1).map(JsVal::to_str_val).unwrap_or_default()));
        Ok(JsVal::Undef)
    }));
    let p5 = pairs.clone();
    o.borrow_mut().props.insert("delete".into(), nf(move |_, _, qa| {
        let k = qa.first().map(JsVal::to_str_val).unwrap_or_default();
        p5.borrow_mut().retain(|(pk, _)| pk != &k);
        Ok(JsVal::Undef)
    }));
    let p6 = pairs;
    o.borrow_mut().props.insert("toString".into(), nf(move |_, _, _| {
        Ok(JsVal::Str(p6.borrow().iter().map(|(k, v)| format!("{}={}", crate::web::url::encode_form_component(k), crate::web::url::encode_form_component(v))).collect::<Vec<_>>().join("&")))
    }));
    JsVal::Obj(o)
}

fn make_date_obj(ms: f64, proto: Rc<RefCell<JsObject>>) -> JsVal {
    let o = JsObject::with_proto(proto);
    o.borrow_mut().props.insert("__madify_date_ms".into(), JsVal::Num(ms));
    JsVal::Obj(o)
}

fn date_parts_of(this: &JsVal) -> Option<(i64, u32, u32, i64, i64, i64, i64)> {
    let ms = match this {
        JsVal::Obj(obj) => obj.borrow().props.get("__madify_date_ms").map(JsVal::to_num)?,
        _ => return None,
    };
    if !ms.is_finite() { return None; }
    let ms_i = ms.trunc() as i64;
    let days = ms_i.div_euclid(86_400_000);
    let tod = ms_i.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let h = tod / 3_600_000;
    let min = (tod % 3_600_000) / 60_000;
    let sec = (tod % 60_000) / 1_000;
    let millis = tod % 1_000;
    Some((y, m, d, h, min, sec, millis))
}

fn date_ms_of(this: &JsVal) -> f64 {
    match this {
        JsVal::Obj(obj) => obj.borrow().props.get("__madify_date_ms").map_or(f64::NAN, JsVal::to_num),
        _ => f64::NAN,
    }
}

fn to_u8_wrap(v: &JsVal) -> u8 {
    let n = v.to_num();
    if !n.is_finite() || n == 0.0 { 0 } else { (n.trunc() as i64).rem_euclid(256) as u8 }
}

fn extract_bytes(v: &JsVal) -> Option<Vec<u8>> {
    match v {
        JsVal::Obj(o) => {
            let g = o.borrow();
            let buf = g.buffer.as_ref()?;
            let b = buf.borrow();
            match g.byte_view {
                Some((off, len)) => {
                    let s = off.min(b.len());
                    let e = off.saturating_add(len).min(b.len());
                    Some(b[s..e].to_vec())
                }
                None => Some(b.clone()),
            }
        }
        JsVal::Arr(a) => Some(a.borrow().elems.iter().map(to_u8_wrap).collect()),
        _ => None,
    }
}

fn make_array_buffer_obj(buf: Rc<RefCell<Vec<u8>>>, proto: Rc<RefCell<JsObject>>) -> JsVal {
    let o = JsObject::with_proto(proto);
    let mut g = o.borrow_mut();
    g.buffer = Some(buf.clone());
    g.getters.insert("byteLength".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| {
        Ok(JsVal::Num(buf.borrow().len() as f64))
    }))));
    drop(g);
    JsVal::Obj(o)
}

fn make_typed_array_obj(
    kind: TypedArrayKind,
    buf: Rc<RefCell<Vec<u8>>>,
    byte_offset: usize,
    elem_len: usize,
    ab_obj: JsVal,
    proto: Rc<RefCell<JsObject>>,
) -> JsVal {
    let byte_len = elem_len.saturating_mul(kind.elem_size());
    let o = JsObject::with_proto(proto);
    let mut g = o.borrow_mut();
    g.buffer = Some(buf);
    g.byte_view = Some((byte_offset, byte_len));
    g.typed_kind = Some(kind);
    g.props.insert("buffer".into(), ab_obj);
    g.non_enum.insert("buffer".into());
    g.getters.insert("length".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| Ok(JsVal::Num(elem_len as f64))))));
    g.getters.insert("byteLength".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| Ok(JsVal::Num(byte_len as f64))))));
    g.getters.insert("byteOffset".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| Ok(JsVal::Num(byte_offset as f64))))));
    drop(g);
    JsVal::Obj(o)
}

fn make_data_view_obj(
    buf: Rc<RefCell<Vec<u8>>>,
    byte_offset: usize,
    byte_len: usize,
    ab_obj: JsVal,
    proto: Rc<RefCell<JsObject>>,
) -> JsVal {
    let o = JsObject::with_proto(proto);
    let mut g = o.borrow_mut();
    g.buffer = Some(buf);
    g.byte_view = Some((byte_offset, byte_len));
    g.data_view = true;
    g.props.insert("buffer".into(), ab_obj);
    g.non_enum.insert("buffer".into());
    g.getters.insert("byteLength".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| Ok(JsVal::Num(byte_len as f64))))));
    g.getters.insert("byteOffset".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| Ok(JsVal::Num(byte_offset as f64))))));
    drop(g);
    JsVal::Obj(o)
}

fn make_blob_obj(bytes: Vec<u8>, mime: String, blob_proto: Rc<RefCell<JsObject>>) -> JsVal {
    let size = bytes.len();
    let o = JsObject::with_proto(blob_proto);
    let mut g = o.borrow_mut();
    g.buffer = Some(Rc::new(RefCell::new(bytes)));
    g.props.insert("size".into(), JsVal::Num(size as f64));
    g.props.insert("type".into(), JsVal::Str(mime));
    drop(g);
    JsVal::Obj(o)
}

fn abort_err_for(reason: &JsVal) -> JsVal {
    if let JsVal::Obj(o) = reason {
        if o.borrow().props.get("name").is_some_and(|n| n.to_str_val() == "AbortError") {
            return reason.clone();
        }
    }
    let msg = if matches!(reason, JsVal::Undef) {
        "The operation was aborted.".to_string()
    } else {
        reason.to_str_val()
    };
    make_error_obj("AbortError", &msg)
}

fn make_abort_signal(c: &mut JsCtx, proto: Rc<RefCell<JsObject>>, aborted: bool, reason: JsVal) -> (u64, JsVal) {
    let aid = c.next_abort_id;
    c.next_abort_id += 1;
    let sig = JsObject::with_proto(proto);
    let sig_val = JsVal::Obj(sig.clone());
    c.abort_states.insert(aid, AbortState {
        aborted,
        reason,
        listeners: Vec::new(),
        fetch_ids: Vec::new(),
        signal: sig_val.clone(),
    });
    let mut sp = sig.borrow_mut();
    sp.props.insert("__madify_abort_id".into(), JsVal::Num(aid as f64));
    sp.getters.insert("aborted".into(), Rc::new(JsFunc::Native(Rc::new(move |ctx, _, _| {
        Ok(JsVal::Bool(ctx.abort_states.get(&aid).is_some_and(|s| s.aborted)))
    }))));
    sp.getters.insert("reason".into(), Rc::new(JsFunc::Native(Rc::new(move |ctx, _, _| {
        Ok(ctx.abort_states.get(&aid).map(|s| s.reason.clone()).unwrap_or(JsVal::Undef))
    }))));
    sp.props.insert("addEventListener".into(), nf(move |ctx, _, a| {
        if a.first().map(JsVal::to_str_val).as_deref() == Some("abort") {
            if let Some(cb) = a.get(1).filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))) {
                if let Some(st) = ctx.abort_states.get_mut(&aid) {
                    if !st.listeners.iter().any(|x| strict_eq(x, cb)) {
                        st.listeners.push(cb.clone());
                    }
                }
            }
        }
        Ok(JsVal::Undef)
    }));
    sp.props.insert("removeEventListener".into(), nf(move |ctx, _, a| {
        if a.first().map(JsVal::to_str_val).as_deref() == Some("abort") {
            if let Some(cb) = a.get(1) {
                if let Some(st) = ctx.abort_states.get_mut(&aid) {
                    st.listeners.retain(|x| !strict_eq(x, cb));
                }
            }
        }
        Ok(JsVal::Undef)
    }));
    sp.props.insert("throwIfAborted".into(), nf(move |ctx, _, _| {
        if let Some(st) = ctx.abort_states.get(&aid) {
            if st.aborted {
                return Err(JsErr::Throw(st.reason.clone()));
            }
        }
        Ok(JsVal::Undef)
    }));
    drop(sp);
    (aid, sig_val)
}

fn trigger_abort(c: &mut JsCtx, aid: u64, reason_arg: Option<JsVal>) {
    let (reason, listeners, fetch_ids, sig_val) = {
        let Some(st) = c.abort_states.get_mut(&aid) else { return };
        if st.aborted { return; }
        let reason = reason_arg
            .filter(|v| !matches!(v, JsVal::Undef))
            .unwrap_or_else(|| make_error_obj("AbortError", "The operation was aborted."));
        st.aborted = true;
        st.reason = reason.clone();
        (
            reason,
            std::mem::take(&mut st.listeners),
            std::mem::take(&mut st.fetch_ids),
            st.signal.clone(),
        )
    };
    let abort_err = abort_err_for(&reason);
    if !fetch_ids.is_empty() {
        c.pending_fetches.retain(|f| !fetch_ids.contains(&f.fetch_id));
        for fid in fetch_ids {
            if let Some(p) = c.pending_fetch_promises.remove(&fid) {
                c.reject_promise(&p, abort_err.clone());
            }
        }
    }
    if !listeners.is_empty() {
        let ev = make_obj();
        {
            let mut ep = ev.borrow_mut();
            ep.props.insert("type".into(), JsVal::Str("abort".into()));
            ep.props.insert("target".into(), sig_val.clone());
            ep.props.insert("currentTarget".into(), sig_val.clone());
        }
        let ev_val = JsVal::Obj(ev);
        for cb in listeners {
            let _ = call_val(c, &cb, sig_val.clone(), vec![ev_val.clone()]);
        }
    }
}

fn observer_id_of(this: &JsVal) -> Option<u64> {
    match this {
        JsVal::Obj(o) => o.borrow().props.get("__madify_observer_id").map(|v| v.to_num() as u64),
        _ => None,
    }
}

fn parse_listener_opts(arg: Option<&JsVal>) -> (bool, bool, bool) {
    match arg {
        Some(JsVal::Bool(b)) => (*b, false, false),
        Some(JsVal::Obj(o)) => {
            let g = o.borrow();
            (
                g.props.get("capture").is_some_and(JsVal::is_truthy),
                g.props.get("once").is_some_and(JsVal::is_truthy),
                g.props.get("passive").is_some_and(JsVal::is_truthy),
            )
        }
        _ => (false, false, false),
    }
}

fn event_target_node_id(ctx: &JsCtx, this: &JsVal) -> Option<NodeId> {
    match this {
        JsVal::Node(id) => Some(*id),
        JsVal::Obj(o) => {
            let g = o.borrow();
            if g.props.contains_key("__madify_global") {
                Some(WINDOW_NODE_ID)
            } else if g.props.contains_key("__madify_doc") {
                ctx.doc.as_ref().map(|d| d.borrow().root)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn add_event_listener_on(ctx: &mut JsCtx, this: &JsVal, ev_type: String, cb: JsVal, opts: Option<&JsVal>) {
    if !matches!(cb, JsVal::Func(_) | JsVal::Class(_) | JsVal::Obj(_)) { return; }
    let (capture, once, passive) = parse_listener_opts(opts);
    let entry = EventListener { cb: cb.clone(), capture, once, passive };
    if let Some(nid) = event_target_node_id(ctx, this) {
        let list = ctx.listeners.entry((nid, ev_type)).or_default();
        if !list.iter().any(|l| l.capture == capture && strict_eq(&l.cb, &cb)) {
            list.push(entry);
        }
        return;
    }
    if let JsVal::Obj(o) = this {
        let mut g = o.borrow_mut();
        let list = g.ev_listeners.get_or_insert_with(HashMap::new).entry(ev_type).or_default();
        if !list.iter().any(|l| l.capture == capture && strict_eq(&l.cb, &cb)) {
            list.push(entry);
        }
    }
}

fn remove_event_listener_on(ctx: &mut JsCtx, this: &JsVal, ev_type: &str, cb: &JsVal, opts: Option<&JsVal>) {
    let (capture, _, _) = parse_listener_opts(opts);
    if let Some(nid) = event_target_node_id(ctx, this) {
        if let Some(list) = ctx.listeners.get_mut(&(nid, ev_type.to_string())) {
            list.retain(|l| !(l.capture == capture && strict_eq(&l.cb, cb)));
        }
        return;
    }
    if let JsVal::Obj(o) = this {
        let mut g = o.borrow_mut();
        if let Some(map) = g.ev_listeners.as_mut() {
            if let Some(list) = map.get_mut(ev_type) {
                list.retain(|l| !(l.capture == capture && strict_eq(&l.cb, cb)));
            }
        }
    }
}

fn listener_still_registered(ctx: &JsCtx, live_node: Option<&(NodeId, String)>, live_obj: Option<(&Rc<RefCell<JsObject>>, &str)>, l: &EventListener) -> bool {
    if l.once { return true; }
    if let Some(key) = live_node {
        return ctx.listeners.get(key).is_some_and(|list| list.iter().any(|x| x.capture == l.capture && strict_eq(&x.cb, &l.cb)));
    }
    if let Some((obj, ev_name)) = live_obj {
        return obj.borrow().ev_listeners.as_ref()
            .and_then(|m| m.get(ev_name))
            .is_some_and(|list| list.iter().any(|x| x.capture == l.capture && strict_eq(&x.cb, &l.cb)));
    }
    true
}

fn invoke_listener_list(
    ctx: &mut JsCtx,
    list: &[EventListener],
    this_val: &JsVal,
    ev_obj: &Rc<RefCell<JsObject>>,
    passive_flag: &mut bool,
    live_node: Option<&(NodeId, String)>,
    live_obj: Option<(&Rc<RefCell<JsObject>>, &str)>,
) {
    let ev_val = JsVal::Obj(ev_obj.clone());
    for l in list {
        if !listener_still_registered(ctx, live_node, live_obj, l) { continue; }
        *passive_flag = l.passive;
        ev_obj.borrow_mut().props.insert("__madify_in_passive".into(), JsVal::Bool(l.passive));
        match &l.cb {
            JsVal::Obj(lo) => {
                if let Ok(he) = get_obj_prop(ctx, lo, "handleEvent", l.cb.clone()) {
                    if matches!(he, JsVal::Func(_) | JsVal::Class(_)) {
                        let _ = call_val(ctx, &he, l.cb.clone(), vec![ev_val.clone()]);
                    }
                }
            }
            _ => {
                let _ = call_val(ctx, &l.cb, this_val.clone(), vec![ev_val.clone()]);
            }
        }
        if ev_obj.borrow().props.get("__madify_stop_immediate").is_some_and(JsVal::is_truthy) {
            break;
        }
    }
    ev_obj.borrow_mut().props.remove("__madify_in_passive");
}

fn inline_handler_for(ctx: &JsCtx, nid: NodeId, doc_root: Option<NodeId>, win_val: &JsVal, doc_val: &JsVal, on_prop: &str) -> Option<JsVal> {
    let raw = if nid == WINDOW_NODE_ID {
        match win_val { JsVal::Obj(o) => o.borrow().props.get(on_prop).cloned(), _ => None }
    } else if doc_root == Some(nid) {
        match doc_val { JsVal::Obj(o) => o.borrow().props.get(on_prop).cloned(), _ => None }
    } else {
        ctx.node_expandos.get(&nid).and_then(|m| m.get(on_prop)).cloned()
    };
    raw.filter(is_callable)
}

fn has_inline_handler(ctx: &JsCtx, nid: NodeId, doc_root: Option<NodeId>, win_val: &JsVal, doc_val: &JsVal, on_prop: &str) -> bool {
    if inline_handler_for(ctx, nid, doc_root, win_val, doc_val, on_prop).is_some() {
        return true;
    }
    if nid == WINDOW_NODE_ID || doc_root == Some(nid) {
        return false;
    }
    ctx.doc.as_ref().is_some_and(|d| {
        d.borrow().get_attr(nid, on_prop).is_some_and(|s| !s.trim().is_empty())
    })
}

fn invoke_inline_handler(
    ctx: &mut JsCtx,
    nid: NodeId,
    doc_root: Option<NodeId>,
    win_val: &JsVal,
    doc_val: &JsVal,
    on_prop: &str,
    this_val: &JsVal,
    ev: &Rc<RefCell<JsObject>>,
) {
    let fn_val = if let Some(cb) = inline_handler_for(ctx, nid, doc_root, win_val, doc_val, on_prop) {
        Some(cb)
    } else if nid == WINDOW_NODE_ID || doc_root == Some(nid) {
        None
    } else {
        let code = ctx.doc.as_ref().and_then(|d| d.borrow().get_attr(nid, on_prop).map(String::from));
        code.filter(|s| !s.trim().is_empty()).and_then(|src| {
            let wrapped = format!("(function(event){{\n{src}\n}})");
            let toks = lex_spanned_at(&wrapped, 0).ok()?;
            let stmts = Parser::with_source(toks, &wrapped).parse_program().ok()?;
            let g_env = ctx.global.clone();
            match exec_block(ctx, &g_env, &stmts, None).ok()? {
                Flow::Return(v) | Flow::None(v) => Some(v),
                _ => None,
            }
        }).filter(is_callable)
    };
    if let Some(cb) = fn_val {
        let res = call_val(ctx, &cb, this_val.clone(), vec![JsVal::Obj(ev.clone())]);
        if matches!(res, Ok(JsVal::Bool(false))) {
            let mut eg = ev.borrow_mut();
            if eg.props.get("cancelable").map_or(true, JsVal::is_truthy) {
                eg.props.insert("defaultPrevented".into(), JsVal::Bool(true));
            }
        }
    }
}

fn dispatch_node_event_obj(ctx: &mut JsCtx, target: NodeId, ev: &Rc<RefCell<JsObject>>) {
    let (ev_type, bubbles) = {
        let g = ev.borrow();
        let t = g.props.get("type").map(JsVal::to_str_val).unwrap_or_default();
        let b = g.props.get("bubbles").map_or(true, JsVal::is_truthy);
        (t, b)
    };
    let doc_root = ctx.doc.as_ref().map(|d| d.borrow().root);
    let win_val = ctx.global.borrow().get("window").unwrap_or(JsVal::Undef);
    let doc_val = ctx.global.borrow().get("document").unwrap_or(JsVal::Undef);
    let target_val = if target == WINDOW_NODE_ID {
        win_val.clone()
    } else if doc_root == Some(target) {
        doc_val.clone()
    } else {
        JsVal::Node(target)
    };
    {
        let mut eg = ev.borrow_mut();
        eg.props.insert("target".into(), target_val.clone());
        eg.props.entry("defaultPrevented".into()).or_insert(JsVal::Bool(false));
        eg.props.insert("__madify_stopped".into(), JsVal::Bool(false));
        eg.props.insert("__madify_stop_immediate".into(), JsVal::Bool(false));
    }

    let mut ancestors: Vec<NodeId> = Vec::new();
    if target != WINDOW_NODE_ID {
        if let Some(d) = &ctx.doc {
            let db = d.borrow();
            let mut cur_id = target;
            let mut guard = 0usize;
            while guard <= 512 {
                guard += 1;
                let next = db.parent_of(cur_id).or_else(|| {
                    match db.nodes.get(cur_id.0).map(|n| &n.kind) {
                        Some(NodeKind::ShadowRoot { host, .. }) => Some(*host),
                        _ => None,
                    }
                });
                let Some(nid) = next else { break };
                ancestors.push(nid);
                cur_id = nid;
            }
        }
        ancestors.push(WINDOW_NODE_ID);
        ancestors.reverse();
    }

    let node_to_val = |nid: NodeId| -> JsVal {
        if nid == WINDOW_NODE_ID { win_val.clone() }
        else if doc_root == Some(nid) { doc_val.clone() }
        else { JsVal::Node(nid) }
    };
    let on_prop = format!("on{ev_type}");
    let mut passive_flag = false;

    for &nid in &ancestors {
        let key = (nid, ev_type.clone());
        let cap_list: Vec<EventListener> = ctx.listeners.get(&key)
            .map(|l| l.iter().filter(|e| e.capture).cloned().collect())
            .unwrap_or_default();
        if let Some(list) = ctx.listeners.get_mut(&key) {
            list.retain(|e| !(e.capture && e.once));
        }
        if !cap_list.is_empty() {
            ev.borrow_mut().props.insert("eventPhase".into(), JsVal::Num(1.0));
            let ct = node_to_val(nid);
            ev.borrow_mut().props.insert("currentTarget".into(), ct.clone());
            invoke_listener_list(ctx, &cap_list, &ct, ev, &mut passive_flag, Some(&key), None);
            let stopped = {
                let eg = ev.borrow();
                if eg.props.get("__madify_stopped").is_some_and(JsVal::is_truthy)
                    || eg.props.get("__madify_stop_immediate").is_some_and(JsVal::is_truthy)
                {
                    ctx.ev_prevent = eg.props.get("defaultPrevented").is_some_and(JsVal::is_truthy);
                    ctx.ev_stop = true;
                    true
                } else {
                    false
                }
            };
            if stopped {
                ev.borrow_mut().props.insert("currentTarget".into(), JsVal::Null);
                return;
            }
        }
    }

    {
        let key = (target, ev_type.clone());
        let t_list = ctx.listeners.get(&key).cloned().unwrap_or_default();
        if let Some(list) = ctx.listeners.get_mut(&key) {
            list.retain(|e| !e.once);
        }
        ev.borrow_mut().props.insert("eventPhase".into(), JsVal::Num(2.0));
        ev.borrow_mut().props.insert("currentTarget".into(), target_val.clone());
        invoke_inline_handler(ctx, target, doc_root, &win_val, &doc_val, &on_prop, &target_val, ev);
        if !ev.borrow().props.get("__madify_stop_immediate").is_some_and(JsVal::is_truthy) && !t_list.is_empty() {
            invoke_listener_list(ctx, &t_list, &target_val, ev, &mut passive_flag, Some(&key), None);
        }
    }

    if bubbles && !ev.borrow().props.get("__madify_stopped").is_some_and(JsVal::is_truthy)
        && !ev.borrow().props.get("__madify_stop_immediate").is_some_and(JsVal::is_truthy)
    {
        for &nid in ancestors.iter().rev() {
            let key = (nid, ev_type.clone());
            let bub_list: Vec<EventListener> = ctx.listeners.get(&key)
                .map(|l| l.iter().filter(|e| !e.capture).cloned().collect())
                .unwrap_or_default();
            if let Some(list) = ctx.listeners.get_mut(&key) {
                list.retain(|e| !(!e.capture && e.once));
            }
            let has_inline = has_inline_handler(ctx, nid, doc_root, &win_val, &doc_val, &on_prop);
            if has_inline || !bub_list.is_empty() {
                ev.borrow_mut().props.insert("eventPhase".into(), JsVal::Num(3.0));
                let ct = node_to_val(nid);
                ev.borrow_mut().props.insert("currentTarget".into(), ct.clone());
                if has_inline {
                    invoke_inline_handler(ctx, nid, doc_root, &win_val, &doc_val, &on_prop, &ct, ev);
                }
                if !ev.borrow().props.get("__madify_stop_immediate").is_some_and(JsVal::is_truthy) && !bub_list.is_empty() {
                    invoke_listener_list(ctx, &bub_list, &ct, ev, &mut passive_flag, Some(&key), None);
                }
                let eg = ev.borrow();
                if eg.props.get("__madify_stopped").is_some_and(JsVal::is_truthy)
                    || eg.props.get("__madify_stop_immediate").is_some_and(JsVal::is_truthy)
                {
                    break;
                }
            }
        }
    }

    {
        let eg = ev.borrow();
        ctx.ev_prevent = eg.props.get("defaultPrevented").is_some_and(JsVal::is_truthy);
        ctx.ev_stop = eg.props.get("__madify_stopped").is_some_and(JsVal::is_truthy)
            || eg.props.get("__madify_stop_immediate").is_some_and(JsVal::is_truthy);
    }
    ev.borrow_mut().props.insert("currentTarget".into(), JsVal::Null);
}

fn fill_mouse_ev_props(ep: &mut JsObject, init: &MouseEvInit) {
    ep.props.insert("clientX".into(), JsVal::Num(init.client_x as f64));
    ep.props.insert("clientY".into(), JsVal::Num(init.client_y as f64));
    ep.props.insert("x".into(), JsVal::Num(init.client_x as f64));
    ep.props.insert("y".into(), JsVal::Num(init.client_y as f64));
    ep.props.insert("pageX".into(), JsVal::Num(init.page_x as f64));
    ep.props.insert("pageY".into(), JsVal::Num(init.page_y as f64));
    ep.props.insert("offsetX".into(), JsVal::Num(init.offset_x as f64));
    ep.props.insert("offsetY".into(), JsVal::Num(init.offset_y as f64));
    ep.props.insert("screenX".into(), JsVal::Num(init.client_x as f64));
    ep.props.insert("screenY".into(), JsVal::Num(init.client_y as f64));
    ep.props.insert("button".into(), JsVal::Num(init.button as f64));
    ep.props.insert("buttons".into(), JsVal::Num(init.buttons as f64));
    ep.props.insert("detail".into(), JsVal::Num(init.detail as f64));
    ep.props.insert("ctrlKey".into(), JsVal::Bool(init.ctrl));
    ep.props.insert("shiftKey".into(), JsVal::Bool(init.shift));
    ep.props.insert("altKey".into(), JsVal::Bool(init.alt));
    ep.props.insert("metaKey".into(), JsVal::Bool(init.meta));
    ep.props.insert("relatedTarget".into(), init.related_target.map(JsVal::Node).unwrap_or(JsVal::Null));
}

fn js_err_reason_to_string(v: &JsVal) -> String {
    if let JsVal::Obj(o) = v {
        if let Some(msg) = o.borrow().props.get("message") {
            return msg.to_str_val();
        }
    }
    v.to_str_val()
}

fn fire_obj_event(ctx: &mut JsCtx, obj: &Rc<RefCell<JsObject>>, ev_name: &str, ev_val: JsVal) {
    let ev_obj = match &ev_val {
        JsVal::Obj(o) => Some(o.clone()),
        _ => None,
    };
    if let Some(ref eo) = ev_obj {
        let mut eg = eo.borrow_mut();
        eg.props.entry("type".into()).or_insert_with(|| JsVal::Str(ev_name.to_string()));
        eg.props.entry("target".into()).or_insert_with(|| JsVal::Obj(obj.clone()));
        eg.props.insert("currentTarget".into(), JsVal::Obj(obj.clone()));
        eg.props.entry("defaultPrevented".into()).or_insert(JsVal::Bool(false));
        eg.props.insert("__madify_stop_immediate".into(), JsVal::Bool(false));
    }
    let on_key = format!("on{ev_name}");
    let (on_cb, list) = {
        let mut g = obj.borrow_mut();
        let on_cb = g.props.get(&on_key).cloned().filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_)));
        let list = g.ev_listeners.as_mut().and_then(|m| {
            let l = m.get_mut(ev_name)?;
            let snap = l.clone();
            l.retain(|e| !e.once);
            Some(snap)
        }).unwrap_or_default();
        (on_cb, list)
    };
    if let Some(cb) = on_cb {
        let _ = call_val(ctx, &cb, JsVal::Obj(obj.clone()), vec![ev_val.clone()]);
    }
    if let Some(eo) = ev_obj {
        if !eo.borrow().props.get("__madify_stop_immediate").is_some_and(JsVal::is_truthy) {
            let mut passive_flag = false;
            invoke_listener_list(ctx, &list, &JsVal::Obj(obj.clone()), &eo, &mut passive_flag, None, Some((obj, ev_name)));
        }
    } else {
        for l in list {
            if !listener_still_registered(ctx, None, Some((obj, ev_name)), &l) { continue; }
            match &l.cb {
                JsVal::Obj(lo) => {
                    if let Ok(he) = get_obj_prop(ctx, lo, "handleEvent", l.cb.clone()) {
                        if matches!(he, JsVal::Func(_) | JsVal::Class(_)) {
                            let _ = call_val(ctx, &he, l.cb.clone(), vec![ev_val.clone()]);
                        }
                    }
                }
                _ => {
                    let _ = call_val(ctx, &l.cb, JsVal::Obj(obj.clone()), vec![ev_val.clone()]);
                }
            }
        }
    }
}

fn dispatch_event_on(ctx: &mut JsCtx, this: &JsVal, ev_val: JsVal) -> bool {
    let JsVal::Obj(ev_obj) = ev_val.clone() else { return true };
    if let Some(nid) = event_target_node_id(ctx, this) {
        dispatch_node_event_obj(ctx, nid, &ev_obj);
        return !ev_obj.borrow().props.get("defaultPrevented").is_some_and(JsVal::is_truthy);
    }
    if let JsVal::Obj(o) = this {
        let ev_name = ev_obj.borrow().props.get("type").map(JsVal::to_str_val).unwrap_or_default();
        fire_obj_event(ctx, o, &ev_name, ev_val);
        return !ev_obj.borrow().props.get("defaultPrevented").is_some_and(JsVal::is_truthy);
    }
    true
}

fn make_dom_rect(obj_proto: &Rc<RefCell<JsObject>>, x: f64, y: f64, w: f64, h: f64) -> JsVal {
    let o = JsObject::with_proto(obj_proto.clone());
    let right = x + w;
    let bottom = y + h;
    let op_j = obj_proto.clone();
    let mut g = o.borrow_mut();
    g.props.insert("x".into(), JsVal::Num(x));
    g.props.insert("y".into(), JsVal::Num(y));
    g.props.insert("left".into(), JsVal::Num(x));
    g.props.insert("top".into(), JsVal::Num(y));
    g.props.insert("right".into(), JsVal::Num(right));
    g.props.insert("bottom".into(), JsVal::Num(bottom));
    g.props.insert("width".into(), JsVal::Num(w));
    g.props.insert("height".into(), JsVal::Num(h));
    g.props.insert("toJSON".into(), nf(move |_, _, _| {
        let j = JsObject::with_proto(op_j.clone());
        let mut jg = j.borrow_mut();
        jg.props.insert("x".into(), JsVal::Num(x));
        jg.props.insert("y".into(), JsVal::Num(y));
        jg.props.insert("left".into(), JsVal::Num(x));
        jg.props.insert("top".into(), JsVal::Num(y));
        jg.props.insert("right".into(), JsVal::Num(right));
        jg.props.insert("bottom".into(), JsVal::Num(bottom));
        jg.props.insert("width".into(), JsVal::Num(w));
        jg.props.insert("height".into(), JsVal::Num(h));
        drop(jg);
        Ok(JsVal::Obj(j))
    }));
    drop(g);
    JsVal::Obj(o)
}

fn is_node_descendant_or_self(db: &Document, anc: NodeId, node: NodeId) -> bool {
    let mut cur = Some(node);
    let mut guard = 0usize;
    while let Some(n) = cur {
        if n == anc { return true; }
        if guard > 512 { break; }
        guard += 1;
        cur = db.parent_of(n);
    }
    false
}

fn match_mutation_record(
    db: &Document,
    obj_proto: &Rc<RefCell<JsObject>>,
    targets: &[(NodeId, MutationObserverInit)],
    m: &DomMutation,
) -> Option<JsVal> {
    let m_target = match m {
        DomMutation::ChildList { target, .. }
        | DomMutation::Attributes { target, .. }
        | DomMutation::CharacterData { target, .. } => *target,
    };
    let mut matched: Option<&MutationObserverInit> = None;
    for (tid, init) in targets {
        if *tid != m_target && !(init.subtree && is_node_descendant_or_self(db, *tid, m_target)) {
            continue;
        }
        let ok = match m {
            DomMutation::ChildList { .. } => init.child_list,
            DomMutation::Attributes { name, .. } => {
                init.attributes && match &init.attribute_filter {
                    Some(f) => f.iter().any(|x| x.eq_ignore_ascii_case(name)),
                    None => true,
                }
            }
            DomMutation::CharacterData { .. } => init.character_data,
        };
        if ok { matched = Some(init); break; }
    }
    let init = matched?;
    let rec = JsObject::with_proto(obj_proto.clone());
    let mut rg = rec.borrow_mut();
    match m {
        DomMutation::ChildList { target, added, removed, prev_sibling, next_sibling } => {
            rg.props.insert("type".into(), JsVal::Str("childList".into()));
            rg.props.insert("target".into(), JsVal::Node(*target));
            rg.props.insert("addedNodes".into(), js_arr(added.iter().copied().map(JsVal::Node).collect()));
            rg.props.insert("removedNodes".into(), js_arr(removed.iter().copied().map(JsVal::Node).collect()));
            rg.props.insert("previousSibling".into(), prev_sibling.map(JsVal::Node).unwrap_or(JsVal::Null));
            rg.props.insert("nextSibling".into(), next_sibling.map(JsVal::Node).unwrap_or(JsVal::Null));
            rg.props.insert("attributeName".into(), JsVal::Null);
            rg.props.insert("oldValue".into(), JsVal::Null);
        }
        DomMutation::Attributes { target, name, old_value } => {
            rg.props.insert("type".into(), JsVal::Str("attributes".into()));
            rg.props.insert("target".into(), JsVal::Node(*target));
            rg.props.insert("addedNodes".into(), js_arr_empty());
            rg.props.insert("removedNodes".into(), js_arr_empty());
            rg.props.insert("previousSibling".into(), JsVal::Null);
            rg.props.insert("nextSibling".into(), JsVal::Null);
            rg.props.insert("attributeName".into(), JsVal::Str(name.clone()));
            rg.props.insert("oldValue".into(), if init.attribute_old_value {
                old_value.clone().map(JsVal::Str).unwrap_or(JsVal::Null)
            } else { JsVal::Null });
        }
        DomMutation::CharacterData { target, old_value } => {
            rg.props.insert("type".into(), JsVal::Str("characterData".into()));
            rg.props.insert("target".into(), JsVal::Node(*target));
            rg.props.insert("addedNodes".into(), js_arr_empty());
            rg.props.insert("removedNodes".into(), js_arr_empty());
            rg.props.insert("previousSibling".into(), JsVal::Null);
            rg.props.insert("nextSibling".into(), JsVal::Null);
            rg.props.insert("attributeName".into(), JsVal::Null);
            rg.props.insert("oldValue".into(), if init.character_data_old_value {
                JsVal::Str(old_value.clone())
            } else { JsVal::Null });
        }
    }
    drop(rg);
    Some(JsVal::Obj(rec))
}

fn update_mutation_logging(ctx: &JsCtx) {
    if let Some(d) = &ctx.doc {
        let any_active = ctx.mutation_observers.values().any(|e| e.active);
        d.borrow_mut().mutation_logging = any_active;
    }
}

fn drain_mutations_into_observers(ctx: &mut JsCtx) {
    let Some(doc_rc) = ctx.doc.clone() else { return };
    let (cur_ver, raw_muts) = {
        let mut db = doc_rc.borrow_mut();
        (db.mutation_ver, std::mem::take(&mut db.mutations))
    };
    if raw_muts.is_empty() { return; }
    let obj_proto = ctx.protos.object_proto.clone();
    let db = doc_rc.borrow();
    for entry in ctx.mutation_observers.values_mut() {
        if !entry.active { continue; }
        entry.last_ver = cur_ver;
        for m in &raw_muts {
            if let Some(rec) = match_mutation_record(&db, &obj_proto, &entry.targets, m) {
                entry.pending.push(rec);
            }
        }
    }
}

fn serialize_fetch_body(ctx: &mut JsCtx, body: &JsVal) -> Option<(Vec<u8>, Option<String>)> {
    match body {
        JsVal::Undef | JsVal::Null => None,
        JsVal::Obj(o) => {
            let (fd, buf_opt, view_opt, blob_mime, is_sp) = {
                let g = o.borrow();
                let mime = g.props.get("type").map(JsVal::to_str_val).filter(|s| !s.is_empty());
                let has_blob_size = g.props.contains_key("size") && g.props.contains_key("type");
                (
                    g.form_data_store.clone(),
                    g.buffer.clone(),
                    g.byte_view,
                    if has_blob_size { mime } else { None },
                    g.props.contains_key("__madify_url_sp"),
                )
            };
            if let Some(fd_rc) = fd {
                let mut rnd = [0u8; 8];
                if os_random_bytes(&mut rnd).is_err() {
                    rnd = next_prng_u64(&mut ctx.rng_state).to_le_bytes();
                }
                let boundary = format!(
                    "----MadifyFormBoundary{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                    rnd[0], rnd[1], rnd[2], rnd[3], rnd[4], rnd[5], rnd[6], rnd[7]
                );
                let mut out = Vec::new();
                for (name, entry) in fd_rc.borrow().iter() {
                    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
                    match entry {
                        FormEntry::Str(val) => {
                            let safe_name = name.replace('"', "%22");
                            out.extend_from_slice(format!("Content-Disposition: form-data; name=\"{safe_name}\"\r\n\r\n").as_bytes());
                            out.extend_from_slice(val.as_bytes());
                            out.extend_from_slice(b"\r\n");
                        }
                        FormEntry::Blob(bytes, mime, filename) => {
                            let safe_name = name.replace('"', "%22");
                            let safe_fn = filename.replace('"', "%22");
                            let ct = if mime.is_empty() { "application/octet-stream" } else { mime.as_str() };
                            out.extend_from_slice(
                                format!("Content-Disposition: form-data; name=\"{safe_name}\"; filename=\"{safe_fn}\"\r\nContent-Type: {ct}\r\n\r\n").as_bytes(),
                            );
                            out.extend_from_slice(bytes);
                            out.extend_from_slice(b"\r\n");
                        }
                    }
                }
                out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                return Some((out, Some(format!("multipart/form-data; boundary={boundary}"))));
            }
            if let Some(buf) = buf_opt {
                let b = buf.borrow();
                let bytes = match view_opt {
                    Some((off, len)) => {
                        let s = off.min(b.len());
                        let e = off.saturating_add(len).min(b.len());
                        b[s..e].to_vec()
                    }
                    None => b.clone(),
                };
                return Some((bytes, blob_mime));
            }
            if is_sp {
                let ts = o.borrow().props.get("toString").cloned();
                if let Some(f) = ts {
                    if let Ok(v) = call_val(ctx, &f, body.clone(), Vec::new()) {
                        return Some((v.to_str_val().into_bytes(), Some("application/x-www-form-urlencoded;charset=UTF-8".into())));
                    }
                }
            }
            Some((body.to_str_val().into_bytes(), None))
        }
        _ => Some((body.to_str_val().into_bytes(), None)),
    }
}

fn apply_xhr_response(ctx: &mut JsCtx, xhr: &Rc<RefCell<JsObject>>, res: Result<HttpResponse, NetErr>) {
    let ev_proto = ctx.protos.event_proto.clone();
    let ab_proto = ctx.protos.array_buffer_proto.clone();
    let blob_proto = ctx.protos.blob_proto.clone();
    let mk_ev = |name: &str| {
        let eo = JsObject::with_proto(ev_proto.clone());
        eo.borrow_mut().props.insert("type".into(), JsVal::Str(name.into()));
        JsVal::Obj(eo)
    };
    let rtype = xhr.borrow().props.get("responseType").map(JsVal::to_str_val).unwrap_or_default();
    let ok = match res {
        Ok(resp) => {
            {
                let mut g = xhr.borrow_mut();
                g.props.insert("readyState".into(), JsVal::Num(2.0));
                g.props.insert("status".into(), JsVal::Num(resp.status as f64));
                g.props.insert("statusText".into(), JsVal::Str(resp.status_text));
                g.props.insert("responseURL".into(), JsVal::Str(resp.final_url));
                g.headers_store = Some(Rc::new(RefCell::new(resp.headers)));
            }
            fire_obj_event(ctx, xhr, "readystatechange", mk_ev("readystatechange"));

            let text = String::from_utf8_lossy(&resp.body).into_owned();
            {
                let mut g = xhr.borrow_mut();
                g.props.insert("readyState".into(), JsVal::Num(3.0));
                g.props.insert("responseText".into(), JsVal::Str(text.clone()));
            }
            fire_obj_event(ctx, xhr, "readystatechange", mk_ev("readystatechange"));

            let resp_val = match rtype.as_str() {
                "json" => serde_json::from_slice::<Value>(&resp.body)
                    .map(|v| JsVal::from_json_with_protos(&v, &ctx.protos))
                    .unwrap_or(JsVal::Null),
                "arraybuffer" => make_array_buffer_obj(Rc::new(RefCell::new(resp.body)), ab_proto),
                "blob" => make_blob_obj(resp.body, resp.content_type, blob_proto),
                _ => JsVal::Str(text),
            };
            {
                let mut g = xhr.borrow_mut();
                g.props.insert("readyState".into(), JsVal::Num(4.0));
                g.props.insert("response".into(), resp_val);
            }
            true
        }
        Err(_) => {
            let empty_resp = if rtype.is_empty() || rtype == "text" { JsVal::Str(String::new()) } else { JsVal::Null };
            let mut g = xhr.borrow_mut();
            g.props.insert("readyState".into(), JsVal::Num(4.0));
            g.props.insert("status".into(), JsVal::Num(0.0));
            g.props.insert("statusText".into(), JsVal::Str(String::new()));
            g.props.insert("responseText".into(), JsVal::Str(String::new()));
            g.props.insert("response".into(), empty_resp);
            g.headers_store = Some(Rc::new(RefCell::new(Vec::new())));
            false
        }
    };
    fire_obj_event(ctx, xhr, "readystatechange", mk_ev("readystatechange"));
    if ok {
        fire_obj_event(ctx, xhr, "load", mk_ev("load"));
    } else {
        fire_obj_event(ctx, xhr, "error", mk_ev("error"));
    }
    fire_obj_event(ctx, xhr, "loadend", mk_ev("loadend"));
}

fn fmt_css_color(c: css::Color) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        let a = (c.a as f64) / 255.0;
        let a_s = format!("{a:.3}");
        let a_trim = a_s.trim_end_matches('0').trim_end_matches('.');
        format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, if a_trim.is_empty() { "0" } else { a_trim })
    }
}

fn fmt_size_val(v: css::SizeVal, resolved: Option<f32>) -> String {
    match v {
        css::SizeVal::Px(p) => format!("{p}px"),
        css::SizeVal::Pct(p) => format!("{p}%"),
        css::SizeVal::Auto => match resolved {
            Some(r) => format!("{r}px"),
            None => "auto".to_string(),
        },
    }
}

fn computed_style_to_obj(st: &ComputedStyle, obj_proto: &Rc<RefCell<JsObject>>, rect: Option<crate::web::layout::RectF>) -> JsVal {
    let display = match st.display {
        css::Display::Block => "block",
        css::Display::Inline => "inline",
        css::Display::InlineBlock => "inline-block",
        css::Display::Flex => "flex",
        css::Display::Grid => "grid",
        css::Display::Table => "table",
        css::Display::TableRow => "table-row",
        css::Display::TableCell => "table-cell",
        css::Display::ListItem => "list-item",
        css::Display::None => "none",
    };
    let position = match st.position {
        css::Position::Static => "static",
        css::Position::Relative => "relative",
        css::Position::Absolute => "absolute",
        css::Position::Fixed => "fixed",
        css::Position::Sticky => "sticky",
    };
    let text_align = match st.text_align {
        css::TextAlign::Left => "left",
        css::TextAlign::Center => "center",
        css::TextAlign::Right => "right",
    };
    let white_space = match st.white_space {
        css::WhiteSpace::Normal => "normal",
        css::WhiteSpace::Pre => "pre",
        css::WhiteSpace::NoWrap => "nowrap",
    };
    let text_deco = match st.text_deco {
        css::TextDeco::None => "none",
        css::TextDeco::Underline => "underline",
        css::TextDeco::LineThrough => "line-through",
    };
    let flex_dir = match st.flex_dir {
        css::FlexDirection::Row => "row",
        css::FlexDirection::Column => "column",
    };
    let justify = match st.justify {
        css::JustifyContent::Start => "flex-start",
        css::JustifyContent::Center => "center",
        css::JustifyContent::End => "flex-end",
        css::JustifyContent::SpaceBetween => "space-between",
        css::JustifyContent::SpaceAround => "space-around",
    };
    let align = match st.align {
        css::AlignItems::Stretch => "stretch",
        css::AlignItems::Start => "flex-start",
        css::AlignItems::Center => "center",
        css::AlignItems::End => "flex-end",
    };
    let ov = |o: css::Overflow| match o {
        css::Overflow::Visible => "visible",
        css::Overflow::Hidden => "hidden",
        css::Overflow::Scroll => "scroll",
        css::Overflow::Auto => "auto",
    };
    let float_s = match st.float {
        css::Float::None => "none",
        css::Float::Left => "left",
        css::Float::Right => "right",
    };
    let clear_s = match st.clear {
        css::Clear::None => "none",
        css::Clear::Left => "left",
        css::Clear::Right => "right",
        css::Clear::Both => "both",
    };
    let cursor_s = match st.cursor {
        css::CursorKind::Default => "default",
        css::CursorKind::Pointer => "pointer",
        css::CursorKind::Text => "text",
        css::CursorKind::NotAllowed => "not-allowed",
    };
    let bg_img = match &st.background_image {
        css::BackgroundImage::None => "none".to_string(),
        css::BackgroundImage::Url(u) => format!("url(\"{u}\")"),
        css::BackgroundImage::LinearGradient { angle_deg, .. } => format!("linear-gradient({angle_deg}deg, ...)"),
        css::BackgroundImage::RadialGradient { .. } => "radial-gradient(...)".to_string(),
    };
    let box_shadow = if st.box_shadows.is_empty() {
        "none".to_string()
    } else {
        st.box_shadows.iter().map(|s| {
            format!("{}{}px {}px {}px {}px {}", if s.inset { "inset " } else { "" }, s.offset_x, s.offset_y, s.blur, s.spread, fmt_css_color(s.color))
        }).collect::<Vec<_>>().join(", ")
    };
    let o = JsObject::with_proto(obj_proto.clone());
    let pairs: Vec<(&str, String)> = vec![
        ("display", display.into()),
        ("position", position.into()),
        ("visibility", if st.display == css::Display::None { "hidden".into() } else { "visible".into() }),
        ("opacity", format!("{}", st.opacity)),
        ("color", fmt_css_color(st.color)),
        ("backgroundColor", fmt_css_color(st.background)),
        ("backgroundImage", bg_img),
        ("boxShadow", box_shadow),
        ("fontSize", format!("{}px", st.font_size)),
        ("fontWeight", if st.font_bold { "700" } else { "400" }.into()),
        ("fontStyle", if st.font_italic { "italic" } else { "normal" }.into()),
        ("fontFamily", if st.font_family.is_empty() { if st.font_mono { "monospace".into() } else { "sans-serif".into() } } else { st.font_family.join(", ") }),
        ("lineHeight", format!("{}px", st.line_height * st.font_size)),
        ("textAlign", text_align.into()),
        ("textDecoration", text_deco.into()),
        ("whiteSpace", white_space.into()),
        ("width", fmt_size_val(st.width, rect.map(|r| r.w))),
        ("height", fmt_size_val(st.height, rect.map(|r| r.h))),
        ("minWidth", fmt_size_val(st.min_width, None)),
        ("maxWidth", fmt_size_val(st.max_width, None)),
        ("minHeight", fmt_size_val(st.min_height, None)),
        ("maxHeight", fmt_size_val(st.max_height, None)),
        ("top", fmt_size_val(st.top, None)),
        ("right", fmt_size_val(st.right, None)),
        ("bottom", fmt_size_val(st.bottom, None)),
        ("left", fmt_size_val(st.left, None)),
        ("marginTop", format!("{}px", st.margin.top)),
        ("marginRight", format!("{}px", st.margin.right)),
        ("marginBottom", format!("{}px", st.margin.bottom)),
        ("marginLeft", format!("{}px", st.margin.left)),
        ("paddingTop", format!("{}px", st.padding.top)),
        ("paddingRight", format!("{}px", st.padding.right)),
        ("paddingBottom", format!("{}px", st.padding.bottom)),
        ("paddingLeft", format!("{}px", st.padding.left)),
        ("borderTopWidth", format!("{}px", st.border_width.top)),
        ("borderRightWidth", format!("{}px", st.border_width.right)),
        ("borderBottomWidth", format!("{}px", st.border_width.bottom)),
        ("borderLeftWidth", format!("{}px", st.border_width.left)),
        ("borderColor", fmt_css_color(st.border_color)),
        ("borderRadius", format!("{}px", st.border_radius)),
        ("overflowX", ov(st.overflow_x).into()),
        ("overflowY", ov(st.overflow_y).into()),
        ("overflow", ov(st.overflow_x).into()),
        ("zIndex", st.z_index.map_or_else(|| "auto".into(), |z| z.to_string())),
        ("flexDirection", flex_dir.into()),
        ("flexWrap", if st.flex_wrap { "wrap" } else { "nowrap" }.into()),
        ("flexGrow", format!("{}", st.flex_grow)),
        ("flexShrink", format!("{}", st.flex_shrink)),
        ("justifyContent", justify.into()),
        ("alignItems", align.into()),
        ("float", float_s.into()),
        ("clear", clear_s.into()),
        ("cursor", cursor_s.into()),
    ];
    let mut g = o.borrow_mut();
    for (k, v) in pairs {
        g.props.insert(k.to_string(), JsVal::Str(v));
    }
    let w = Rc::downgrade(&o);
    g.props.insert("getPropertyValue".into(), nf(move |_, _, a| {
        let Some(obj) = w.upgrade() else { return Ok(JsVal::Str(String::new())) };
        let key = kebab_to_camel(&a.first().map(JsVal::to_str_val).unwrap_or_default());
        let v = obj.borrow().props.get(&key).filter(|v| !matches!(v, JsVal::Func(_))).map(JsVal::to_str_val).unwrap_or_default();
        Ok(JsVal::Str(v))
    }));
    drop(g);
    JsVal::Obj(o)
}

fn is_node_connected(db: &Document, id: NodeId) -> bool {
    let mut cur = Some(id);
    let mut guard = 0usize;
    while let Some(n) = cur {
        if n == db.root { return true; }
        if guard > 512 { return false; }
        guard += 1;
        cur = match db.nodes.get(n.0).map(|x| &x.kind) {
            Some(NodeKind::ShadowRoot { host, .. }) => Some(*host),
            _ => db.parent_of(n),
        };
    }
    false
}

fn notify_custom_elem_connected(ctx: &mut JsCtx, id: NodeId) {
    let Some(doc_rc) = ctx.doc.clone() else { return };
    let (tag, connected) = {
        let db = doc_rc.borrow();
        (db.elem(id).map(|e| e.tag.clone()), is_node_connected(&db, id))
    };
    if !connected { return; }
    let Some(tag) = tag else { return };
    let Some(def_ctor) = ctx.custom_elements.get(&tag).map(|d| d.ctor.clone()) else { return };
    if let Ok(JsVal::Obj(proto)) = get_prop(ctx, &def_ctor, "prototype") {
        let cb = proto.borrow().props.get("connectedCallback").cloned();
        if let Some(f) = cb.filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))) {
            let _ = call_val(ctx, &f, JsVal::Node(id), Vec::new());
        }
    }
}

fn notify_custom_elem_disconnected(ctx: &mut JsCtx, id: NodeId) {
    let Some(doc_rc) = ctx.doc.clone() else { return };
    let Some(tag) = doc_rc.borrow().elem(id).map(|e| e.tag.clone()) else { return };
    let Some(def_ctor) = ctx.custom_elements.get(&tag).map(|d| d.ctor.clone()) else { return };
    if let Ok(JsVal::Obj(proto)) = get_prop(ctx, &def_ctor, "prototype") {
        let cb = proto.borrow().props.get("disconnectedCallback").cloned();
        if let Some(f) = cb.filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))) {
            let _ = call_val(ctx, &f, JsVal::Node(id), Vec::new());
        }
    }
}

fn notify_custom_elem_attr_changed(ctx: &mut JsCtx, id: NodeId, name: &str, old_val: Option<String>, new_val: Option<String>) {
    if old_val == new_val { return; }
    let Some(doc_rc) = ctx.doc.clone() else { return };
    let Some(tag) = doc_rc.borrow().elem(id).map(|e| e.tag.clone()) else { return };
    let Some((def_ctor, watched)) = ctx.custom_elements.get(&tag).map(|d| (d.ctor.clone(), d.observed_attrs.iter().any(|a| a.eq_ignore_ascii_case(name)))) else { return };
    if !watched { return; }
    if let Ok(JsVal::Obj(proto)) = get_prop(ctx, &def_ctor, "prototype") {
        let cb = proto.borrow().props.get("attributeChangedCallback").cloned();
        if let Some(f) = cb.filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))) {
            let ov = old_val.map(JsVal::Str).unwrap_or(JsVal::Null);
            let nv = new_val.map(JsVal::Str).unwrap_or(JsVal::Null);
            let _ = call_val(ctx, &f, JsVal::Node(id), vec![JsVal::Str(name.to_string()), ov, nv]);
        }
    }
}

fn make_extra_doc_obj(doc: Rc<RefCell<Document>>, id: NodeId, protos: &Intrinsics) -> JsVal {
    let proto = match doc.borrow().nodes.get(id.0).map(|n| &n.kind) {
        Some(NodeKind::Element(_)) => protos.html_element_proto.clone(),
        _ => protos.node_proto.clone(),
    };
    let o = JsObject::with_proto(proto);
    o.borrow_mut().extra_doc = Some((doc, id));
    JsVal::Obj(o)
}

fn extra_doc_get_prop(ctx: &JsCtx, doc: &Rc<RefCell<Document>>, id: NodeId, prop: &str) -> JsVal {
    let protos = &ctx.protos;
    let wrap = |nid: NodeId| make_extra_doc_obj(doc.clone(), nid, protos);
    let wrap_opt = |opt: Option<NodeId>| opt.map(wrap).unwrap_or(JsVal::Null);
    match prop {
        "documentElement" => wrap_opt(doc.borrow().document_element()),
        "head" => wrap_opt(doc.borrow().head()),
        "body" => wrap_opt(doc.borrow().body()),
        "title" => JsVal::Str(doc.borrow().title()),
        "textContent" | "innerText" => JsVal::Str(doc.borrow().text_content(id)),
        "innerHTML" => JsVal::Str(doc.borrow().inner_html(id)),
        "outerHTML" => JsVal::Str(doc.borrow().outer_html(id)),
        "tagName" => JsVal::Str(doc.borrow().elem(id).map(|e| e.tag.to_ascii_uppercase()).unwrap_or_default()),
        "nodeName" => {
            let nn = doc.borrow().nodes.get(id.0).map(|n| match &n.kind {
                NodeKind::Document => "#document".to_string(),
                NodeKind::Fragment | NodeKind::ShadowRoot { .. } => "#document-fragment".to_string(),
                NodeKind::Element(e) => e.tag.to_ascii_uppercase(),
                NodeKind::Text(_) => "#text".to_string(),
                NodeKind::Comment(_) => "#comment".to_string(),
            }).unwrap_or_default();
            JsVal::Str(nn)
        }
        "nodeType" => {
            let nt = doc.borrow().nodes.get(id.0).map(|n| match &n.kind {
                NodeKind::Document => 9,
                NodeKind::Fragment | NodeKind::ShadowRoot { .. } => 11,
                NodeKind::Element(_) => 1,
                NodeKind::Text(_) => 3,
                NodeKind::Comment(_) => 8,
            }).unwrap_or(0);
            JsVal::Num(nt as f64)
        }
        "nodeValue" => {
            let nv = doc.borrow().nodes.get(id.0).and_then(|n| match &n.kind {
                NodeKind::Text(t) | NodeKind::Comment(t) => Some(t.clone()),
                _ => None,
            });
            nv.map(JsVal::Str).unwrap_or(JsVal::Null)
        }
        "id" => JsVal::Str(doc.borrow().get_attr(id, "id").unwrap_or("").into()),
        "className" => JsVal::Str(doc.borrow().get_attr(id, "class").unwrap_or("").into()),
        "parentNode" => wrap_opt(doc.borrow().parent_of(id)),
        "parentElement" => {
            let db = doc.borrow();
            match db.parent_of(id) {
                Some(pid) if matches!(db.nodes.get(pid.0).map(|n| &n.kind), Some(NodeKind::Element(_))) => wrap(pid),
                _ => JsVal::Null,
            }
        },
        "children" => js_arr(doc.borrow().element_children_of(id).into_iter().map(wrap).collect()),
        "childNodes" => js_arr(doc.borrow().children_of(id).into_iter().map(wrap).collect()),
        "firstChild" => wrap_opt(doc.borrow().children_of(id).first().copied()),
        "lastChild" => wrap_opt(doc.borrow().children_of(id).last().copied()),
        "nextSibling" => wrap_opt(doc.borrow().next_sibling(id)),
        "previousSibling" => wrap_opt(doc.borrow().prev_sibling(id)),
        "getAttribute" => {
            let d = doc.clone();
            nf(move |_, _, a| {
                let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(d.borrow().get_attr(id, &k).map(|s| JsVal::Str(s.into())).unwrap_or(JsVal::Null))
            })
        }
        "setAttribute" => {
            let d = doc.clone();
            nf(move |_, _, a| {
                if let (Some(k), Some(v)) = (a.first(), a.get(1)) {
                    d.borrow_mut().set_attr(id, &k.to_str_val(), &v.to_str_val());
                }
                Ok(JsVal::Undef)
            })
        }
        "removeAttribute" => {
            let d = doc.clone();
            nf(move |_, _, a| {
                if let Some(k) = a.first() {
                    d.borrow_mut().remove_attr(id, &k.to_str_val());
                }
                Ok(JsVal::Undef)
            })
        }
        "hasAttribute" => {
            let d = doc.clone();
            nf(move |_, _, a| {
                let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(JsVal::Bool(d.borrow().get_attr(id, &k).is_some()))
            })
        }
        "classList" => make_class_list_obj(ctx, doc.clone(), id),
        "matches" => {
            let d = doc.clone();
            nf(move |_, _, a| {
                let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(JsVal::Bool(d.borrow().matches_selector(id, &sel)))
            })
        }
        "closest" => {
            let d = doc.clone();
            nf(move |c, _, a| {
                let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let hit = {
                    let db = d.borrow();
                    let mut cur = Some(id);
                    let mut found = None;
                    while let Some(n) = cur {
                        if db.matches_selector(n, &sel) { found = Some(n); break; }
                        cur = db.parent_of(n);
                    }
                    found
                };
                Ok(hit.map(|n| make_extra_doc_obj(d.clone(), n, &c.protos)).unwrap_or(JsVal::Null))
            })
        }
        "getElementById" => {
            let d = doc.clone();
            nf(move |c, _, a| {
                let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(d.borrow().get_element_by_id(&k).map(|n| make_extra_doc_obj(d.clone(), n, &c.protos)).unwrap_or(JsVal::Null))
            })
        }
        "querySelector" => {
            let d = doc.clone();
            nf(move |c, _, a| {
                let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(d.borrow().query_selector(id, &sel).map(|n| make_extra_doc_obj(d.clone(), n, &c.protos)).unwrap_or(JsVal::Null))
            })
        }
        "querySelectorAll" => {
            let d = doc.clone();
            nf(move |c, _, a| {
                let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let list = d.borrow().query_selector_all(id, &sel).into_iter().map(|n| make_extra_doc_obj(d.clone(), n, &c.protos)).collect();
                Ok(js_arr(list))
            })
        }
        "getElementsByTagName" => {
            let d = doc.clone();
            nf(move |c, _, a| {
                let tag = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let list = d.borrow().get_elements_by_tag_name(id, &tag).into_iter().map(|n| make_extra_doc_obj(d.clone(), n, &c.protos)).collect();
                Ok(js_arr(list))
            })
        }
        "getElementsByClassName" => {
            let d = doc.clone();
            nf(move |c, _, a| {
                let cls = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let list = d.borrow().get_elements_by_class_name(id, &cls).into_iter().map(|n| make_extra_doc_obj(d.clone(), n, &c.protos)).collect();
                Ok(js_arr(list))
            })
        }
        _ => JsVal::Undef,
    }
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let crc = crc32_ieee(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn encode_canvas_png_data_url(buf: &CanvasBuffer) -> String {
    let w = buf.width;
    let h = buf.height;
    let mut raw = Vec::with_capacity((w as usize * 4 + 1) * h as usize);
    for y in 0..h {
        raw.push(0);
        let row_start = y as usize * w as usize;
        for x in 0..w as usize {
            let px = buf.pixels.get(row_start + x).copied().unwrap_or(0);
            let a = (px >> 24) & 0xFF;
            let mut r = (px >> 16) & 0xFF;
            let mut g = (px >> 8) & 0xFF;
            let mut b = px & 0xFF;
            if a > 0 && a < 255 {
                r = ((r * 255 + a / 2) / a).min(255);
                g = ((g * 255 + a / 2) / a).min(255);
                b = ((b * 255 + a / 2) / a).min(255);
            }
            raw.push(r as u8);
            raw.push(g as u8);
            raw.push(b as u8);
            raw.push(a as u8);
        }
    }
    let mut zlib = Vec::with_capacity(raw.len() + raw.len() / 65535 * 5 + 16);
    zlib.push(0x78);
    zlib.push(0x01);
    let chunks: Vec<&[u8]> = raw.chunks(65535).collect();
    if chunks.is_empty() {
        zlib.push(0x01);
        zlib.extend_from_slice(&0u16.to_le_bytes());
        zlib.extend_from_slice(&(!0u16).to_le_bytes());
    } else {
        for (i, ch) in chunks.iter().enumerate() {
            let last = i + 1 == chunks.len();
            zlib.push(if last { 0x01 } else { 0x00 });
            let len = ch.len() as u16;
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(ch);
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    png_push_chunk(&mut png, b"IHDR", &ihdr);
    png_push_chunk(&mut png, b"IDAT", &zlib);
    png_push_chunk(&mut png, b"IEND", &[]);
    format!("data:image/png;base64,{}", b64_encode(&png))
}

fn make_class_list_obj(ctx: &JsCtx, doc: Rc<RefCell<Document>>, id: NodeId) -> JsVal {
    let cl = make_obj_ctx(ctx);
    let mut cg = cl.borrow_mut();
    let d1 = doc.clone();
    cg.props.insert("add".into(), nf(move |_, _, a| {
        let mut db = d1.borrow_mut();
        for x in a { db.add_class(id, &x.to_str_val()); }
        Ok(JsVal::Undef)
    }));
    let d2 = doc.clone();
    cg.props.insert("remove".into(), nf(move |_, _, a| {
        let mut db = d2.borrow_mut();
        for x in a { db.remove_class(id, &x.to_str_val()); }
        Ok(JsVal::Undef)
    }));
    let d3 = doc.clone();
    cg.props.insert("toggle".into(), nf(move |_, _, a| {
        let Some(cls) = a.first().map(JsVal::to_str_val) else { return Ok(JsVal::Bool(false)) };
        if let Some(force) = a.get(1).filter(|v| !matches!(v, JsVal::Undef)) {
            let on = force.is_truthy();
            let mut db = d3.borrow_mut();
            if on { db.add_class(id, &cls); } else { db.remove_class(id, &cls); }
            return Ok(JsVal::Bool(on));
        }
        Ok(JsVal::Bool(d3.borrow_mut().toggle_class(id, &cls)))
    }));
    let d4 = doc.clone();
    cg.props.insert("contains".into(), nf(move |_, _, a| {
        let Some(cls) = a.first() else { return Ok(JsVal::Bool(false)) };
        Ok(JsVal::Bool(d4.borrow().has_class(id, &cls.to_str_val())))
    }));
    let d5 = doc.clone();
    cg.props.insert("replace".into(), nf(move |_, _, a| {
        let (Some(old_c), Some(new_c)) = (a.first().map(JsVal::to_str_val), a.get(1).map(JsVal::to_str_val)) else {
            return Ok(JsVal::Bool(false));
        };
        let mut db = d5.borrow_mut();
        if !db.has_class(id, &old_c) { return Ok(JsVal::Bool(false)); }
        db.remove_class(id, &old_c);
        db.add_class(id, &new_c);
        Ok(JsVal::Bool(true))
    }));
    let d6 = doc.clone();
    cg.getters.insert("length".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| {
        let n = d6.borrow().get_attr(id, "class").map(|s| s.split_whitespace().count()).unwrap_or(0);
        Ok(JsVal::Num(n as f64))
    }))));
    let d7 = doc.clone();
    cg.getters.insert("value".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| {
        Ok(JsVal::Str(d7.borrow().get_attr(id, "class").unwrap_or("").to_string()))
    }))));
    let d8 = doc.clone();
    cg.setters.insert("value".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, a| {
        let v = a.first().map(JsVal::to_str_val).unwrap_or_default();
        d8.borrow_mut().set_attr(id, "class", &v);
        Ok(JsVal::Undef)
    }))));
    let d9 = doc.clone();
    cg.props.insert("item".into(), nf(move |_, _, a| {
        let idx = a.first().map_or(0.0, JsVal::to_num);
        if !idx.is_finite() || idx < 0.0 { return Ok(JsVal::Null); }
        let s = d9.borrow().get_attr(id, "class")
            .and_then(|c| c.split_whitespace().nth(idx as usize).map(String::from));
        Ok(s.map(JsVal::Str).unwrap_or(JsVal::Null))
    }));
    let d10 = doc.clone();
    cg.props.insert("forEach".into(), nf(move |c, this, a| {
        let Some(cb) = a.first().cloned() else { return Ok(JsVal::Undef) };
        let this_arg = a.get(1).cloned().unwrap_or(JsVal::Undef);
        let items: Vec<String> = d10.borrow().get_attr(id, "class")
            .map(|s| s.split_whitespace().map(String::from).collect())
            .unwrap_or_default();
        for (i, item) in items.into_iter().enumerate() {
            call_val(c, &cb, this_arg.clone(), vec![JsVal::Str(item), JsVal::Num(i as f64), this.clone()])?;
        }
        Ok(JsVal::Undef)
    }));
    let d11 = doc;
    cg.props.insert("toString".into(), nf(move |_, _, _| {
        Ok(JsVal::Str(d11.borrow().get_attr(id, "class").unwrap_or("").to_string()))
    }));
    drop(cg);
    JsVal::Obj(cl)
}

fn canvas_glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x0C, 0x04, 0x08],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        ';' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x04, 0x08],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        ' ' => [0x00; 7],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F],
    }
}

#[derive(Clone)]
struct CanvasState {
    fill_color: css::Color,
    stroke_color: css::Color,
    line_width: f64,
    global_alpha: f64,
    transform: [f64; 6],
    font_size: f64,
    font_str: String,
}

impl Default for CanvasState {
    fn default() -> Self {
        Self {
            fill_color: css::Color::BLACK,
            stroke_color: css::Color::BLACK,
            line_width: 1.0,
            global_alpha: 1.0,
            transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            font_size: 10.0,
            font_str: "10px sans-serif".into(),
        }
    }
}

fn canvas_tx(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn canvas_blend_px(buf: &mut CanvasBuffer, x: i32, y: i32, col: css::Color, alpha_scale: f64) {
    if x < 0 || y < 0 || x >= buf.width as i32 || y >= buf.height as i32 { return; }
    let sa = ((col.a as f64 / 255.0) * alpha_scale.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    if sa <= 0.0 { return; }
    let sr = (col.r as f64 / 255.0) * sa;
    let sg = (col.g as f64 / 255.0) * sa;
    let sb = (col.b as f64 / 255.0) * sa;
    let idx = y as usize * buf.width as usize + x as usize;
    let dst = buf.pixels[idx];
    let da = ((dst >> 24) & 0xFF) as f64 / 255.0;
    let dr = ((dst >> 16) & 0xFF) as f64 / 255.0;
    let dg = ((dst >> 8) & 0xFF) as f64 / 255.0;
    let db = (dst & 0xFF) as f64 / 255.0;
    let inv = 1.0 - sa;
    let oa = (sa + da * inv).clamp(0.0, 1.0);
    let or = (sr + dr * inv).clamp(0.0, 1.0);
    let og = (sg + dg * inv).clamp(0.0, 1.0);
    let ob = (sb + db * inv).clamp(0.0, 1.0);
    buf.pixels[idx] = (((oa * 255.0).round() as u32) << 24)
        | (((or * 255.0).round() as u32) << 16)
        | (((og * 255.0).round() as u32) << 8)
        | ((ob * 255.0).round() as u32);
}

fn canvas_draw_line(buf: &mut CanvasBuffer, x0: f64, y0: f64, x1: f64, y1: f64, col: css::Color, alpha: f64, lw: f64) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let steps = dx.abs().max(dy.abs()).ceil() as usize;
    let r = ((lw.max(1.0) - 1.0) * 0.5).round() as i32;
    let n = steps.max(1);
    for i in 0..=n {
        let t = i as f64 / n as f64;
        let cx = (x0 + dx * t).round() as i32;
        let cy = (y0 + dy * t).round() as i32;
        for oy in -r..=r {
            for ox in -r..=r {
                canvas_blend_px(buf, cx + ox, cy + oy, col, alpha);
            }
        }
    }
}

fn canvas_fill_subpaths(buf: &mut CanvasBuffer, subpaths: &[Vec<(f64, f64)>], col: css::Color, alpha: f64) {
    let mut min_y = buf.height as f64;
    let mut max_y = 0.0f64;
    for sp in subpaths {
        for &(_, y) in sp {
            if y < min_y { min_y = y; }
            if y > max_y { max_y = y; }
        }
    }
    let y0 = (min_y.floor() as i32).max(0);
    let y1 = (max_y.ceil() as i32).min(buf.height as i32 - 1);
    let mut xs = Vec::new();
    for y in y0..=y1 {
        let sy = y as f64 + 0.5;
        xs.clear();
        for sp in subpaths {
            if sp.len() < 3 { continue; }
            for i in 0..sp.len() {
                let (x1, py1) = sp[i];
                let (x2, py2) = sp[(i + 1) % sp.len()];
                if (py1 <= sy && py2 > sy) || (py2 <= sy && py1 > sy) {
                    let t = (sy - py1) / (py2 - py1);
                    xs.push(x1 + t * (x2 - x1));
                }
            }
        }
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        for pair in xs.chunks_exact(2) {
            let x_start = (pair[0].ceil() as i32).max(0);
            let x_end = (pair[1].floor() as i32).min(buf.width as i32 - 1);
            for x in x_start..=x_end {
                canvas_blend_px(buf, x, y, col, alpha);
            }
        }
    }
}

fn ensure_canvas_buf<'a>(db: &'a mut Document, id: NodeId) -> &'a mut CanvasBuffer {
    if !db.canvases.contains_key(&id) {
        let w = db.get_attr(id, "width").and_then(|s| s.parse::<u32>().ok()).unwrap_or(300).clamp(1, 4096);
        let h = db.get_attr(id, "height").and_then(|s| s.parse::<u32>().ok()).unwrap_or(150).clamp(1, 4096);
        db.canvases.insert(id, CanvasBuffer::new(w, h));
    }
    db.canvases.get_mut(&id).unwrap()
}

fn make_canvas_2d_ctx(ctx: &mut JsCtx, id: NodeId) -> JsVal {
    if let Some(existing) = ctx.canvas_ctxs.get(&id) {
        return JsVal::Obj(existing.clone());
    }
    let state = Rc::new(RefCell::new(CanvasState::default()));
    let stack = Rc::new(RefCell::new(Vec::<CanvasState>::new()));
    let path = Rc::new(RefCell::new(Vec::<Vec<(f64, f64)>>::new()));
    let o = JsObject::with_proto(ctx.protos.object_proto.clone());
    {
        let mut g = o.borrow_mut();
        g.props.insert("canvas".into(), JsVal::Node(id));
        g.props.insert("fillStyle".into(), JsVal::Str("#000000".into()));
        g.props.insert("strokeStyle".into(), JsVal::Str("#000000".into()));
        g.props.insert("lineWidth".into(), JsVal::Num(1.0));
        g.props.insert("globalAlpha".into(), JsVal::Num(1.0));
        g.props.insert("font".into(), JsVal::Str("10px sans-serif".into()));
        let w_o = Rc::downgrade(&o);
        let st_sync = state.clone();
        let sync_state = move |obj: &Rc<RefCell<JsObject>>| {
            let mut s = st_sync.borrow_mut();
            let og = obj.borrow();
            if let Some(v) = og.props.get("fillStyle") {
                if let Some(c) = css::parse_color(&v.to_str_val()) { s.fill_color = c; }
            }
            if let Some(v) = og.props.get("strokeStyle") {
                if let Some(c) = css::parse_color(&v.to_str_val()) { s.stroke_color = c; }
            }
            if let Some(v) = og.props.get("lineWidth") {
                let lw = v.to_num();
                if lw.is_finite() && lw > 0.0 { s.line_width = lw; }
            }
            if let Some(v) = og.props.get("globalAlpha") {
                let ga = v.to_num();
                if ga.is_finite() && (0.0..=1.0).contains(&ga) { s.global_alpha = ga; }
            }
            if let Some(v) = og.props.get("font") {
                let fs = v.to_str_val();
                s.font_str = fs.clone();
                if let Some(px_pos) = fs.find("px") {
                    let prefix = &fs[..px_pos];
                    let num_s: String = prefix.chars().rev().take_while(|c| c.is_ascii_digit() || *c == '.').collect::<String>().chars().rev().collect();
                    if let Ok(n) = num_s.parse::<f64>() { s.font_size = n.max(1.0); }
                }
            }
            drop(og);
            s.clone()
        };

        let s1 = sync_state.clone(); let sk1 = stack.clone(); let w1 = w_o.clone();
        g.props.insert("save".into(), nf(move |_, _, _| {
            if let Some(obj) = w1.upgrade() {
                sk1.borrow_mut().push(s1(&obj));
            }
            Ok(JsVal::Undef)
        }));
        let s2 = state.clone(); let sk2 = stack; let w2 = w_o.clone();
        g.props.insert("restore".into(), nf(move |_, _, _| {
            if let Some(prev) = sk2.borrow_mut().pop() {
                *s2.borrow_mut() = prev.clone();
                if let Some(obj) = w2.upgrade() {
                    let mut og = obj.borrow_mut();
                    og.props.insert("fillStyle".into(), JsVal::Str(fmt_css_color(prev.fill_color)));
                    og.props.insert("strokeStyle".into(), JsVal::Str(fmt_css_color(prev.stroke_color)));
                    og.props.insert("lineWidth".into(), JsVal::Num(prev.line_width));
                    og.props.insert("globalAlpha".into(), JsVal::Num(prev.global_alpha));
                    og.props.insert("font".into(), JsVal::Str(prev.font_str));
                }
            }
            Ok(JsVal::Undef)
        }));
        let s_fr = sync_state.clone(); let w_fr = w_o.clone();
        g.props.insert("fillRect".into(), nf(move |c, _, a| {
            let Some(obj) = w_fr.upgrade() else { return Ok(JsVal::Undef) };
            let st = s_fr(&obj);
            let (x, y, w, h) = (a.first().map_or(0.0, JsVal::to_num), a.get(1).map_or(0.0, JsVal::to_num), a.get(2).map_or(0.0, JsVal::to_num), a.get(3).map_or(0.0, JsVal::to_num));
            let poly = vec![
                canvas_tx(st.transform, x, y),
                canvas_tx(st.transform, x + w, y),
                canvas_tx(st.transform, x + w, y + h),
                canvas_tx(st.transform, x, y + h),
            ];
            if let Some(d) = &c.doc {
                let mut db = d.borrow_mut();
                let buf = ensure_canvas_buf(&mut db, id);
                canvas_fill_subpaths(buf, &[poly], st.fill_color, st.global_alpha);
                c.canvas_dirty = true;
            }
            Ok(JsVal::Undef)
        }));
        let s_sr = sync_state.clone(); let w_sr = w_o.clone();
        g.props.insert("strokeRect".into(), nf(move |c, _, a| {
            let Some(obj) = w_sr.upgrade() else { return Ok(JsVal::Undef) };
            let st = s_sr(&obj);
            let (x, y, w, h) = (a.first().map_or(0.0, JsVal::to_num), a.get(1).map_or(0.0, JsVal::to_num), a.get(2).map_or(0.0, JsVal::to_num), a.get(3).map_or(0.0, JsVal::to_num));
            let pts = [
                canvas_tx(st.transform, x, y),
                canvas_tx(st.transform, x + w, y),
                canvas_tx(st.transform, x + w, y + h),
                canvas_tx(st.transform, x, y + h),
            ];
            if let Some(d) = &c.doc {
                let mut db = d.borrow_mut();
                let buf = ensure_canvas_buf(&mut db, id);
                for i in 0..4 {
                    canvas_draw_line(buf, pts[i].0, pts[i].1, pts[(i + 1) % 4].0, pts[(i + 1) % 4].1, st.stroke_color, st.global_alpha, st.line_width);
                }
                c.canvas_dirty = true;
            }
            Ok(JsVal::Undef)
        }));
        let s_cr = state.clone();
        g.props.insert("clearRect".into(), nf(move |c, _, a| {
            let m = s_cr.borrow().transform;
            let (x, y, w, h) = (a.first().map_or(0.0, JsVal::to_num), a.get(1).map_or(0.0, JsVal::to_num), a.get(2).map_or(0.0, JsVal::to_num), a.get(3).map_or(0.0, JsVal::to_num));
            let (x0, y0) = canvas_tx(m, x, y);
            let (x1, y1) = canvas_tx(m, x + w, y + h);
            let min_x = x0.min(x1).floor() as i32;
            let max_x = x0.max(x1).ceil() as i32;
            let min_y = y0.min(y1).floor() as i32;
            let max_y = y0.max(y1).ceil() as i32;
            if let Some(d) = &c.doc {
                let mut db = d.borrow_mut();
                let buf = ensure_canvas_buf(&mut db, id);
                for py in min_y.max(0)..max_y.min(buf.height as i32) {
                    let row = py as usize * buf.width as usize;
                    for px in min_x.max(0)..max_x.min(buf.width as i32) {
                        buf.pixels[row + px as usize] = 0;
                    }
                }
                c.canvas_dirty = true;
            }
            Ok(JsVal::Undef)
        }));
        let p_bp = path.clone();
        g.props.insert("beginPath".into(), nf(move |_, _, _| { p_bp.borrow_mut().clear(); Ok(JsVal::Undef) }));
        let p_mt = path.clone(); let s_mt = state.clone();
        g.props.insert("moveTo".into(), nf(move |_, _, a| {
            let pt = canvas_tx(s_mt.borrow().transform, a.first().map_or(0.0, JsVal::to_num), a.get(1).map_or(0.0, JsVal::to_num));
            p_mt.borrow_mut().push(vec![pt]);
            Ok(JsVal::Undef)
        }));
        let p_lt = path.clone(); let s_lt = state.clone();
        g.props.insert("lineTo".into(), nf(move |_, _, a| {
            let pt = canvas_tx(s_lt.borrow().transform, a.first().map_or(0.0, JsVal::to_num), a.get(1).map_or(0.0, JsVal::to_num));
            let mut pg = p_lt.borrow_mut();
            if let Some(sp) = pg.last_mut() { sp.push(pt); } else { pg.push(vec![pt]); }
            Ok(JsVal::Undef)
        }));
        let p_rc = path.clone(); let s_rc = state.clone();
        g.props.insert("rect".into(), nf(move |_, _, a| {
            let m = s_rc.borrow().transform;
            let (x, y, w, h) = (a.first().map_or(0.0, JsVal::to_num), a.get(1).map_or(0.0, JsVal::to_num), a.get(2).map_or(0.0, JsVal::to_num), a.get(3).map_or(0.0, JsVal::to_num));
            let p0 = canvas_tx(m, x, y);
            p_rc.borrow_mut().push(vec![
                p0,
                canvas_tx(m, x + w, y),
                canvas_tx(m, x + w, y + h),
                canvas_tx(m, x, y + h),
                p0,
            ]);
            Ok(JsVal::Undef)
        }));
        let p_bc = path.clone(); let s_bc = state.clone();
        g.props.insert("bezierCurveTo".into(), nf(move |_, _, a| {
            let m = s_bc.borrow().transform;
            let cp1 = canvas_tx(m, a.first().map_or(0.0, JsVal::to_num), a.get(1).map_or(0.0, JsVal::to_num));
            let cp2 = canvas_tx(m, a.get(2).map_or(0.0, JsVal::to_num), a.get(3).map_or(0.0, JsVal::to_num));
            let end = canvas_tx(m, a.get(4).map_or(0.0, JsVal::to_num), a.get(5).map_or(0.0, JsVal::to_num));
            let mut pg = p_bc.borrow_mut();
            if pg.is_empty() { pg.push(vec![cp1]); }
            let sp = pg.last_mut().unwrap();
            let p0 = sp.last().copied().unwrap_or(cp1);
            for i in 1..=24 {
                let t = i as f64 / 24.0;
                let u = 1.0 - t;
                let x = u * u * u * p0.0 + 3.0 * u * u * t * cp1.0 + 3.0 * u * t * t * cp2.0 + t * t * t * end.0;
                let y = u * u * u * p0.1 + 3.0 * u * u * t * cp1.1 + 3.0 * u * t * t * cp2.1 + t * t * t * end.1;
                sp.push((x, y));
            }
            Ok(JsVal::Undef)
        }));
        let p_qc = path.clone(); let s_qc = state.clone();
        g.props.insert("quadraticCurveTo".into(), nf(move |_, _, a| {
            let m = s_qc.borrow().transform;
            let cp = canvas_tx(m, a.first().map_or(0.0, JsVal::to_num), a.get(1).map_or(0.0, JsVal::to_num));
            let end = canvas_tx(m, a.get(2).map_or(0.0, JsVal::to_num), a.get(3).map_or(0.0, JsVal::to_num));
            let mut pg = p_qc.borrow_mut();
            if pg.is_empty() { pg.push(vec![cp]); }
            let sp = pg.last_mut().unwrap();
            let p0 = sp.last().copied().unwrap_or(cp);
            for i in 1..=16 {
                let t = i as f64 / 16.0;
                let u = 1.0 - t;
                let x = u * u * p0.0 + 2.0 * u * t * cp.0 + t * t * end.0;
                let y = u * u * p0.1 + 2.0 * u * t * cp.1 + t * t * end.1;
                sp.push((x, y));
            }
            Ok(JsVal::Undef)
        }));
        let p_el = path.clone(); let s_el = state.clone();
        g.props.insert("ellipse".into(), nf(move |_, _, a| {
            let m = s_el.borrow().transform;
            let cx = a.first().map_or(0.0, JsVal::to_num);
            let cy = a.get(1).map_or(0.0, JsVal::to_num);
            let rx = a.get(2).map_or(0.0, JsVal::to_num).max(0.0);
            let ry = a.get(3).map_or(0.0, JsVal::to_num).max(0.0);
            let rot = a.get(4).map_or(0.0, JsVal::to_num);
            let sa = a.get(5).map_or(0.0, JsVal::to_num);
            let ea = a.get(6).map_or(std::f64::consts::TAU, JsVal::to_num);
            let ccw = a.get(7).is_some_and(JsVal::is_truthy);
            let mut sweep = ea - sa;
            if ccw && sweep > 0.0 { sweep -= std::f64::consts::TAU; }
            if !ccw && sweep < 0.0 { sweep += std::f64::consts::TAU; }
            let segs = ((rx.max(ry) * sweep.abs()).ceil() as usize).clamp(16, 128);
            let (cr, sr) = (rot.cos(), rot.sin());
            let mut pg = p_el.borrow_mut();
            if pg.is_empty() { pg.push(Vec::new()); }
            let sp = pg.last_mut().unwrap();
            for i in 0..=segs {
                let ang = sa + sweep * (i as f64 / segs as f64);
                let ex = rx * ang.cos();
                let ey = ry * ang.sin();
                sp.push(canvas_tx(m, cx + ex * cr - ey * sr, cy + ex * sr + ey * cr));
            }
            Ok(JsVal::Undef)
        }));
        let p_ar = path.clone(); let s_ar = state.clone();
        g.props.insert("arc".into(), nf(move |_, _, a| {
            let m = s_ar.borrow().transform;
            let cx = a.first().map_or(0.0, JsVal::to_num);
            let cy = a.get(1).map_or(0.0, JsVal::to_num);
            let r = a.get(2).map_or(0.0, JsVal::to_num).max(0.0);
            let sa = a.get(3).map_or(0.0, JsVal::to_num);
            let ea = a.get(4).map_or(std::f64::consts::TAU, JsVal::to_num);
            let ccw = a.get(5).is_some_and(JsVal::is_truthy);
            let mut sweep = ea - sa;
            if ccw && sweep > 0.0 { sweep -= std::f64::consts::TAU; }
            if !ccw && sweep < 0.0 { sweep += std::f64::consts::TAU; }
            let segs = ((r * sweep.abs()).ceil() as usize).clamp(16, 128);
            let mut pg = p_ar.borrow_mut();
            if pg.is_empty() { pg.push(Vec::new()); }
            let sp = pg.last_mut().unwrap();
            for i in 0..=segs {
                let ang = sa + sweep * (i as f64 / segs as f64);
                sp.push(canvas_tx(m, cx + r * ang.cos(), cy + r * ang.sin()));
            }
            Ok(JsVal::Undef)
        }));
        let p_cp = path.clone();
        g.props.insert("closePath".into(), nf(move |_, _, _| {
            if let Some(sp) = p_cp.borrow_mut().last_mut() {
                if let Some(&first) = sp.first() {
                    if sp.last() != Some(&first) { sp.push(first); }
                }
            }
            Ok(JsVal::Undef)
        }));
        let p_f = path.clone(); let s_f = sync_state.clone(); let w_f = w_o.clone();
        g.props.insert("fill".into(), nf(move |c, _, _| {
            let Some(obj) = w_f.upgrade() else { return Ok(JsVal::Undef) };
            let st = s_f(&obj);
            let subpaths = p_f.borrow().clone();
            if let Some(d) = &c.doc {
                let mut db = d.borrow_mut();
                let buf = ensure_canvas_buf(&mut db, id);
                canvas_fill_subpaths(buf, &subpaths, st.fill_color, st.global_alpha);
                c.canvas_dirty = true;
            }
            Ok(JsVal::Undef)
        }));
        let p_st = path; let s_st = sync_state.clone(); let w_st = w_o.clone();
        g.props.insert("stroke".into(), nf(move |c, _, _| {
            let Some(obj) = w_st.upgrade() else { return Ok(JsVal::Undef) };
            let st = s_st(&obj);
            let subpaths = p_st.borrow().clone();
            if let Some(d) = &c.doc {
                let mut db = d.borrow_mut();
                let buf = ensure_canvas_buf(&mut db, id);
                for sp in &subpaths {
                    for win in sp.windows(2) {
                        canvas_draw_line(buf, win[0].0, win[0].1, win[1].0, win[1].1, st.stroke_color, st.global_alpha, st.line_width);
                    }
                }
                c.canvas_dirty = true;
            }
            Ok(JsVal::Undef)
        }));
        let s_di = sync_state.clone(); let w_di = w_o.clone();
        let s_ft = sync_state; let w_ft = w_o;
        g.props.insert("fillText".into(), nf(move |c, _, a| {
            let Some(obj) = w_ft.upgrade() else { return Ok(JsVal::Undef) };
            let st = s_ft(&obj);
            let txt = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let base_x = a.get(1).map_or(0.0, JsVal::to_num);
            let base_y = a.get(2).map_or(0.0, JsVal::to_num);
            let scale = (st.font_size / 7.0).max(1.0).round() as i32;
            let top_y = base_y - (7 * scale) as f64;
            if let Some(d) = &c.doc {
                let mut db = d.borrow_mut();
                let buf = ensure_canvas_buf(&mut db, id);
                let mut pen_x = base_x;
                for ch in txt.chars() {
                    let glyph = canvas_glyph_5x7(ch);
                    for (row, &bits) in glyph.iter().enumerate() {
                        for col in 0..5 {
                            if (bits & (1 << (4 - col))) != 0 {
                                for sy in 0..scale {
                                    for sx in 0..scale {
                                        let lx = pen_x + (col as i32 * scale + sx) as f64;
                                        let ly = top_y + (row as i32 * scale + sy) as f64;
                                        let (tx, ty) = canvas_tx(st.transform, lx, ly);
                                        canvas_blend_px(buf, tx.round() as i32, ty.round() as i32, st.fill_color, st.global_alpha);
                                    }
                                }
                            }
                        }
                    }
                    pen_x += (6 * scale) as f64;
                }
                c.canvas_dirty = true;
            }
            Ok(JsVal::Undef)
        }));
        let s_tr = state.clone();
        g.props.insert("translate".into(), nf(move |_, _, a| {
            let (tx, ty) = (a.first().map_or(0.0, JsVal::to_num), a.get(1).map_or(0.0, JsVal::to_num));
            let mut s = s_tr.borrow_mut();
            let m = s.transform;
            s.transform[4] = m[0] * tx + m[2] * ty + m[4];
            s.transform[5] = m[1] * tx + m[3] * ty + m[5];
            Ok(JsVal::Undef)
        }));
        let s_sc = state.clone();
        g.props.insert("scale".into(), nf(move |_, _, a| {
            let (sx, sy) = (a.first().map_or(1.0, JsVal::to_num), a.get(1).map_or(1.0, JsVal::to_num));
            let mut s = s_sc.borrow_mut();
            s.transform[0] *= sx; s.transform[1] *= sx;
            s.transform[2] *= sy; s.transform[3] *= sy;
            Ok(JsVal::Undef)
        }));
        let s_rt = state.clone();
        g.props.insert("rotate".into(), nf(move |_, _, a| {
            let ang = a.first().map_or(0.0, JsVal::to_num);
            let (cs, sn) = (ang.cos(), ang.sin());
            let mut s = s_rt.borrow_mut();
            let m = s.transform;
            s.transform[0] = m[0] * cs + m[2] * sn;
            s.transform[1] = m[1] * cs + m[3] * sn;
            s.transform[2] = m[0] * -sn + m[2] * cs;
            s.transform[3] = m[1] * -sn + m[3] * cs;
            Ok(JsVal::Undef)
        }));
        let s_sm = state.clone();
        g.props.insert("setTransform".into(), nf(move |_, _, a| {
            let mut s = s_sm.borrow_mut();
            if a.len() >= 6 {
                s.transform = [a[0].to_num(), a[1].to_num(), a[2].to_num(), a[3].to_num(), a[4].to_num(), a[5].to_num()];
            } else {
                s.transform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            }
            Ok(JsVal::Undef)
        }));
        let mk_img_data = |c: &JsCtx, w: u32, h: u32, bytes: Vec<u8>| -> JsVal {
            let len = bytes.len();
            let buf = Rc::new(RefCell::new(bytes));
            let ab = make_array_buffer_obj(buf.clone(), c.protos.array_buffer_proto.clone());
            let u8c_proto = c.global.borrow().get("Uint8ClampedArray")
                .and_then(|v| if let JsVal::Class(cls) = v { Some(cls.prototype.clone()) } else { None })
                .unwrap_or_else(|| c.protos.typed_array_proto.clone());
            let data = make_typed_array_obj(TypedArrayKind::Uint8Clamped, buf, 0, len, ab, u8c_proto);
            let obj = JsObject::with_proto(c.protos.object_proto.clone());
            let mut og = obj.borrow_mut();
            og.props.insert("width".into(), JsVal::Num(w as f64));
            og.props.insert("height".into(), JsVal::Num(h as f64));
            og.props.insert("data".into(), data);
            drop(og);
            JsVal::Obj(obj)
        };
        g.props.insert("createImageData".into(), nf(move |c, _, a| {
            let w = a.first().map_or(1.0, JsVal::to_num).clamp(1.0, 4096.0) as u32;
            let h = a.get(1).map_or(1.0, JsVal::to_num).clamp(1.0, 4096.0) as u32;
            Ok(mk_img_data(c, w, h, vec![0u8; w as usize * h as usize * 4]))
        }));
        g.props.insert("getImageData".into(), nf(move |c, _, a| {
            let sx = a.first().map_or(0.0, JsVal::to_num) as i32;
            let sy = a.get(1).map_or(0.0, JsVal::to_num) as i32;
            let sw = a.get(2).map_or(1.0, JsVal::to_num).clamp(1.0, 4096.0) as u32;
            let sh = a.get(3).map_or(1.0, JsVal::to_num).clamp(1.0, 4096.0) as u32;
            let mut out = vec![0u8; sw as usize * sh as usize * 4];
            if let Some(d) = &c.doc {
                let mut db = d.borrow_mut();
                let buf = ensure_canvas_buf(&mut db, id);
                for dy in 0..sh as i32 {
                    for dx in 0..sw as i32 {
                        let px_x = sx + dx;
                        let px_y = sy + dy;
                        if px_x >= 0 && px_y >= 0 && px_x < buf.width as i32 && px_y < buf.height as i32 {
                            let px = buf.pixels[px_y as usize * buf.width as usize + px_x as usize];
                            let a_v = (px >> 24) & 0xFF;
                            let mut r_v = (px >> 16) & 0xFF;
                            let mut g_v = (px >> 8) & 0xFF;
                            let mut b_v = px & 0xFF;
                            if a_v > 0 && a_v < 255 {
                                r_v = ((r_v * 255 + a_v / 2) / a_v).min(255);
                                g_v = ((g_v * 255 + a_v / 2) / a_v).min(255);
                                b_v = ((b_v * 255 + a_v / 2) / a_v).min(255);
                            }
                            let idx = (dy as usize * sw as usize + dx as usize) * 4;
                            out[idx] = r_v as u8;
                            out[idx + 1] = g_v as u8;
                            out[idx + 2] = b_v as u8;
                            out[idx + 3] = a_v as u8;
                        }
                    }
                }
            }
            Ok(mk_img_data(c, sw, sh, out))
        }));
        g.props.insert("putImageData".into(), nf(move |c, _, a| {
            let Some(JsVal::Obj(img)) = a.first() else { return Ok(JsVal::Undef) };
            let dx = a.get(1).map_or(0.0, JsVal::to_num) as i32;
            let dy = a.get(2).map_or(0.0, JsVal::to_num) as i32;
            let (w, h, data_opt) = {
                let ig = img.borrow();
                (
                    ig.props.get("width").map_or(0.0, JsVal::to_num) as i32,
                    ig.props.get("height").map_or(0.0, JsVal::to_num) as i32,
                    ig.props.get("data").cloned(),
                )
            };
            let Some(bytes) = data_opt.as_ref().and_then(extract_bytes) else { return Ok(JsVal::Undef) };
            if let Some(d) = &c.doc {
                let mut db = d.borrow_mut();
                let buf = ensure_canvas_buf(&mut db, id);
                for y in 0..h {
                    for x in 0..w {
                        let tx = dx + x;
                        let ty = dy + y;
                        if tx >= 0 && ty >= 0 && tx < buf.width as i32 && ty < buf.height as i32 {
                            let idx = (y as usize * w as usize + x as usize) * 4;
                            if idx + 3 < bytes.len() {
                                let a_v = bytes[idx + 3] as u32;
                                let r_v = (bytes[idx] as u32 * a_v + 127) / 255;
                                let g_v = (bytes[idx + 1] as u32 * a_v + 127) / 255;
                                let b_v = (bytes[idx + 2] as u32 * a_v + 127) / 255;
                                buf.pixels[ty as usize * buf.width as usize + tx as usize] = (a_v << 24) | (r_v << 16) | (g_v << 8) | b_v;
                            }
                        }
                    }
                }
                c.canvas_dirty = true;
            }
            Ok(JsVal::Undef)
        }));
        g.props.insert("drawImage".into(), nf(move |c, _, a| {
            let Some(obj) = w_di.upgrade() else { return Ok(JsVal::Undef) };
            let Some(JsVal::Node(src_id)) = a.first() else { return Ok(JsVal::Undef) };
            let src_id = *src_id;
            let st = s_di(&obj);
            let dx = a.get(1).map_or(0.0, JsVal::to_num);
            let dy = a.get(2).map_or(0.0, JsVal::to_num);
            let Some(d) = &c.doc else { return Ok(JsVal::Undef) };
            let (src_w, src_h, src_pixels) = {
                let db = d.borrow();
                let Some(src) = db.canvases.get(&src_id) else { return Ok(JsVal::Undef) };
                (src.width, src.height, src.pixels.clone())
            };
            let dw = a.get(3).map_or(src_w as f64, JsVal::to_num);
            let dh = a.get(4).map_or(src_h as f64, JsVal::to_num);
            if src_w == 0 || src_h == 0 || !dw.is_finite() || !dh.is_finite() || dw <= 0.0 || dh <= 0.0 {
                return Ok(JsVal::Undef);
            }
            let m = st.transform;
            let det = m[0] * m[3] - m[1] * m[2];
            if det.abs() <= 1e-12 { return Ok(JsVal::Undef); }
            let corners = [
                canvas_tx(m, dx, dy),
                canvas_tx(m, dx + dw, dy),
                canvas_tx(m, dx + dw, dy + dh),
                canvas_tx(m, dx, dy + dh),
            ];
            let min_x = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min).floor() as i32;
            let max_x = corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max).ceil() as i32;
            let min_y = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min).floor() as i32;
            let max_y = corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max).ceil() as i32;
            let alpha = st.global_alpha.clamp(0.0, 1.0);
            let mut db = d.borrow_mut();
            let buf = ensure_canvas_buf(&mut db, id);
            let dst_w = buf.width as usize;
            let dst_h = buf.height as i32;
            for ty in min_y.max(0)..max_y.min(dst_h) {
                for tx in min_x.max(0)..max_x.min(buf.width as i32) {
                    let rx = tx as f64 + 0.5 - m[4];
                    let ry = ty as f64 + 0.5 - m[5];
                    let lx = (m[3] * rx - m[2] * ry) / det;
                    let ly = (-m[1] * rx + m[0] * ry) / det;
                    if lx >= dx && lx < dx + dw && ly >= dy && ly < dy + dh {
                        let sx = (((lx - dx) / dw) * src_w as f64).floor().clamp(0.0, (src_w - 1) as f64) as usize;
                        let sy = (((ly - dy) / dh) * src_h as f64).floor().clamp(0.0, (src_h - 1) as f64) as usize;
                        let px = src_pixels[sy * src_w as usize + sx];
                        let sa = (((px >> 24) & 0xFF) as f64 / 255.0) * alpha;
                        if sa <= 0.0 { continue; }
                        let sr = (((px >> 16) & 0xFF) as f64 / 255.0) * alpha;
                        let sg = (((px >> 8) & 0xFF) as f64 / 255.0) * alpha;
                        let sb = ((px & 0xFF) as f64 / 255.0) * alpha;
                        let d_idx = ty as usize * dst_w + tx as usize;
                        let dst = buf.pixels[d_idx];
                        let inv = 1.0 - sa;
                        let oa = (sa + (((dst >> 24) & 0xFF) as f64 / 255.0) * inv).clamp(0.0, 1.0);
                        let or = (sr + (((dst >> 16) & 0xFF) as f64 / 255.0) * inv).clamp(0.0, 1.0);
                        let og = (sg + (((dst >> 8) & 0xFF) as f64 / 255.0) * inv).clamp(0.0, 1.0);
                        let ob = (sb + ((dst & 0xFF) as f64 / 255.0) * inv).clamp(0.0, 1.0);
                        buf.pixels[d_idx] = (((oa * 255.0).round() as u32) << 24)
                            | (((or * 255.0).round() as u32) << 16)
                            | (((og * 255.0).round() as u32) << 8)
                            | ((ob * 255.0).round() as u32);
                    }
                }
            }
            c.canvas_dirty = true;
            Ok(JsVal::Undef)
        }));
        let s_mt2 = state;
        g.props.insert("measureText".into(), nf(move |c, _, a| {
            let txt = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let fs = s_mt2.borrow().font_size;
            let m = JsObject::with_proto(c.protos.object_proto.clone());
            m.borrow_mut().props.insert("width".into(), JsVal::Num(txt.chars().count() as f64 * fs * 0.6));
            Ok(JsVal::Obj(m))
        }));
    }
    ctx.canvas_ctxs.insert(id, o.clone());
    JsVal::Obj(o)
}

fn make_port_obj(c: &mut JsCtx, ext_id: String, port_id: u64, name: String, sender: Option<Value>, from_bg: bool) -> JsVal {
    let port = make_obj();
    {
        let mut p = port.borrow_mut();
        p.props.insert("name".into(), JsVal::Str(name));
        if let Some(s) = sender {
            p.props.insert("sender".into(), JsVal::from_json_with_protos(&s, &c.protos));
        }
        let ep = ext_id.clone();
        p.props.insert("postMessage".into(), nf(move |ctx, _, ma| {
            if !ctx.ext_ports.contains_key(&port_id) {
                return Ok(JsVal::Undef);
            }
            ctx.out_ext_msgs.push(OutExtMsg::PortMessage {
                ext_id: ep.clone(),
                port_id,
                message: ma.first().map(JsVal::to_json).unwrap_or(Value::Null),
                from_bg,
            });
            Ok(JsVal::Undef)
        }));
        let ed = ext_id;
        p.props.insert("disconnect".into(), nf(move |ctx, _, _| {
            if ctx.ext_ports.remove(&port_id).is_some() {
                ctx.ext_listeners.remove(&format!("port.{port_id}.onMessage"));
                ctx.ext_listeners.remove(&format!("port.{port_id}.onDisconnect"));
                ctx.out_ext_msgs.push(OutExtMsg::PortDisconnect {
                    ext_id: ed.clone(),
                    port_id,
                    from_bg,
                });
            }
            Ok(JsVal::Undef)
        }));
        p.props.insert("onMessage".into(), make_event_obj(&format!("port.{port_id}.onMessage")));
        p.props.insert("onDisconnect".into(), make_event_obj(&format!("port.{port_id}.onDisconnect")));
    }
    let val = JsVal::Obj(port);
    c.ext_ports.insert(port_id, val.clone());
    val
}

fn object_to_string_tag(ctx: &mut JsCtx, v: &JsVal) -> String {
    if let JsVal::Obj(o) = v {
        if let Ok(JsVal::Str(tag)) = get_obj_prop_sym(ctx, o, SYM_TO_STRING_TAG, v.clone()) {
            return tag;
        }
    }
    match v {
        JsVal::Undef => "Undefined".into(),
        JsVal::Null => "Null".into(),
        JsVal::Bool(_) => "Boolean".into(),
        JsVal::Num(_) => "Number".into(),
        JsVal::BigInt(_) => "BigInt".into(),
        JsVal::Str(_) => "String".into(),
        JsVal::Symbol(_, _) => "Symbol".into(),
        JsVal::Arr(_) => "Array".into(),
        JsVal::Func(_) | JsVal::Class(_) => "Function".into(),
        JsVal::RegExp(_) => "RegExp".into(),
        JsVal::Promise(_) => "Promise".into(),
        JsVal::Map(_) => "Map".into(),
        JsVal::Set(_) => "Set".into(),
        JsVal::Node(_) => "HTMLElement".into(),
        JsVal::Proxy(p) => {
            let t = p.borrow().target.clone();
            object_to_string_tag(ctx, &t)
        }
        JsVal::Obj(o) => {
            let g = o.borrow();
            if g.props.contains_key("__madify_date_ms") { "Date".into() }
            else if g.props.contains_key("__madify_err_kind") { "Error".into() }
            else if let Some(k) = g.typed_kind { k.tag().into() }
            else if g.data_view { "DataView".into() }
            else if g.weak_map.is_some() { "WeakMap".into() }
            else if g.weak_set.is_some() { "WeakSet".into() }
            else if g.resp_data.is_some() { "Response".into() }
            else if g.buffer.is_some() && g.byte_view.is_none() && !g.props.contains_key("size") { "ArrayBuffer".into() }
            else { "Object".into() }
        }
    }
}

fn proto_of_val(ctx: &JsCtx, v: &JsVal) -> Result<Option<Rc<RefCell<JsObject>>>, JsErr> {
    match v {
        JsVal::Obj(o) => Ok(o.borrow().proto.clone()),
        JsVal::Arr(_) => Ok(Some(ctx.protos.array_proto.clone())),
        JsVal::Str(_) => Ok(Some(ctx.protos.string_proto.clone())),
        JsVal::Num(_) => Ok(Some(ctx.protos.number_proto.clone())),
        JsVal::Bool(_) => Ok(Some(ctx.protos.boolean_proto.clone())),
        JsVal::BigInt(_) => Ok(Some(ctx.protos.bigint_proto.clone())),
        JsVal::Symbol(_, _) => Ok(Some(ctx.protos.symbol_proto.clone())),
        JsVal::Func(_) => Ok(Some(ctx.protos.function_proto.clone())),
        JsVal::Class(c) => Ok(c.statics.borrow().proto.clone()),
        JsVal::RegExp(_) => Ok(Some(ctx.protos.regexp_proto.clone())),
        JsVal::Promise(_) => Ok(Some(ctx.protos.promise_proto.clone())),
        JsVal::Map(_) => Ok(Some(ctx.protos.map_proto.clone())),
        JsVal::Set(_) => Ok(Some(ctx.protos.set_proto.clone())),
        JsVal::Node(id) => {
            let is_elem = ctx.doc.as_ref().is_some_and(|d| d.borrow().elem(*id).is_some());
            Ok(Some(if is_elem { ctx.protos.html_element_proto.clone() } else { ctx.protos.node_proto.clone() }))
        }
        JsVal::Null | JsVal::Undef => Ok(None),
        JsVal::Proxy(_) => Ok(None),
    }
}

fn parse_bigint_str(s: &str) -> Result<i128, String> {
    let t = s.trim();
    if t.is_empty() { return Ok(0); }
    let (neg, body) = if let Some(r) = t.strip_prefix('-') { (true, r) }
                      else if let Some(r) = t.strip_prefix('+') { (false, r) }
                      else { (false, t) };
    let val = if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        u128::from_str_radix(h, 16).map_err(|_| format!("Cannot convert {s} to a BigInt"))?
    } else if let Some(b) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        u128::from_str_radix(b, 2).map_err(|_| format!("Cannot convert {s} to a BigInt"))?
    } else if let Some(o) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        u128::from_str_radix(o, 8).map_err(|_| format!("Cannot convert {s} to a BigInt"))?
    } else {
        body.parse::<u128>().map_err(|_| format!("Cannot convert {s} to a BigInt"))?
    };
    if neg {
        if val > (i128::MAX as u128) + 1 { return Err(format!("BigInt out of range: {s}")); }
        Ok((val as i128).wrapping_neg())
    } else {
        i128::try_from(val).map_err(|_| format!("BigInt out of range: {s}"))
    }
}

fn compile_function_ctor(ctx: &mut JsCtx, args: Vec<JsVal>) -> Result<JsVal, JsErr> {
    let (params_src, body_src) = if args.is_empty() {
        (String::new(), String::new())
    } else {
        let body = args.last().unwrap().to_str_val();
        let params = args[..args.len() - 1].iter().map(JsVal::to_str_val).collect::<Vec<_>>().join(",");
        (params, body)
    };
    let wrapped = format!("(function({params_src}){{{body_src}\n}})");
    let toks = lex_spanned_at(&wrapped, 0).map_err(|e| JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", &e)))?;
    let stmts = Parser::with_source(toks, &wrapped).parse_program().map_err(|e| JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", &e)))?;
    let global = ctx.global.clone();
    match stmts.into_iter().next() {
        Some(Stmt::Expr(Expr::Fn { name, params, body, is_async, is_arrow, is_gen, source })) => {
            Ok(JsVal::Func(Rc::new(JsFunc::User {
                name: name.unwrap_or_else(|| "anonymous".into()),
                is_named_expr: false,
                params,
                body,
                env: global,
                is_async,
                is_arrow,
                is_gen,
                bound_super: None,
                source,
                own: RefCell::new(None),
                prototype: RefCell::new(None),
            })))
        }
        _ => Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", "Invalid Function constructor"))),
    }
}

fn eval_code_in(ctx: &mut JsCtx, code_arg: JsVal, env: &EnvRef, this_val: JsVal, bs: Option<Rc<JsClass>>) -> Result<JsVal, JsErr> {
    let JsVal::Str(src) = code_arg else { return Ok(code_arg) };
    let tokens = lex_spanned_at(&src, 0).map_err(|e| JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", &e)))?;
    let stmts = Parser::with_source(tokens, &src).parse_program().map_err(|e| JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", &e)))?;
    hoist_decls(env, &stmts, bs.clone());
    match exec_block_with_this(ctx, env, &stmts, this_val, bs)? {
        Flow::Return(v) | Flow::None(v) => Ok(v),
        _ => Ok(JsVal::Undef),
    }
}

fn install_core_protos(protos: &Intrinsics) {
    // Object.prototype
    {
        let op = &protos.object_proto;
        set_non_enum(op, "toString", nf(|c, this, _| Ok(JsVal::Str(format!("[object {}]", object_to_string_tag(c, &this))))));
        set_non_enum(op, "valueOf", nf(|_, this, _| Ok(this)));
        set_non_enum(op, "hasOwnProperty", nf(|_, this, a| {
            let key = a.first().unwrap_or(&JsVal::Undef);
            let has = match (&this, key) {
                (JsVal::Obj(o), JsVal::Symbol(sid, _)) => o.borrow().sym_props.contains_key(sid),
                (JsVal::Obj(o), k) => {
                    let ks = k.to_str_val();
                    let g = o.borrow();
                    g.props.contains_key(&ks) || g.getters.contains_key(&ks) || g.setters.contains_key(&ks)
                }
                (JsVal::Arr(ar), JsVal::Symbol(sid, _)) => ar.borrow().get_sym(*sid).is_some(),
                (JsVal::Arr(ar), k) => {
                    let ks = k.to_str_val();
                    let g = ar.borrow();
                    ks == "length" || ks.parse::<usize>().is_ok_and(|i| i < g.elems.len()) || g.get_prop(&ks).is_some()
                }
                (JsVal::Str(s), k) => {
                    let ks = k.to_str_val();
                    ks == "length" || ks.parse::<usize>().is_ok_and(|i| i < s.chars().count())
                }
                (JsVal::Func(f), k) => {
                    let ks = k.to_str_val();
                    if ks == "length" || ks == "name" { true }
                    else if let JsFunc::User { own, is_arrow, .. } = f.as_ref() {
                        (ks == "prototype" && !*is_arrow) || own.borrow().as_ref().is_some_and(|o| o.borrow().props.contains_key(&ks))
                    } else { false }
                }
                (JsVal::Class(c), k) => {
                    let ks = k.to_str_val();
                    ks == "prototype" || c.statics.borrow().props.contains_key(&ks)
                }
                _ => false,
            };
            Ok(JsVal::Bool(has))
        }));
        set_non_enum(op, "isPrototypeOf", nf(|c, this, a| {
            let JsVal::Obj(needle) = this else { return Ok(JsVal::Bool(false)) };
            let Some(arg) = a.first() else { return Ok(JsVal::Bool(false)) };
            let mut cur = proto_of_val(c, arg)?;
            while let Some(p) = cur {
                if Rc::ptr_eq(&p, &needle) { return Ok(JsVal::Bool(true)); }
                cur = p.borrow().proto.clone();
            }
            Ok(JsVal::Bool(false))
        }));
        set_non_enum(op, "propertyIsEnumerable", nf(|_, this, a| {
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let en = match this {
                JsVal::Obj(o) => {
                    let g = o.borrow();
                    (g.props.contains_key(&k) || g.getters.contains_key(&k)) && !k.starts_with("__madify_") && !g.non_enum.contains(&k)
                }
                JsVal::Arr(ar) => k.parse::<usize>().is_ok_and(|i| i < ar.borrow().elems.len()) || ar.borrow().get_prop(&k).is_some(),
                _ => false,
            };
            Ok(JsVal::Bool(en))
        }));
        let mut og = op.borrow_mut();
        og.getters.insert("__proto__".into(), Rc::new(JsFunc::Native(Rc::new(|c, this, _| {
            Ok(proto_of_val(c, &this)?.map(JsVal::Obj).unwrap_or(JsVal::Null))
        }))));
        og.setters.insert("__proto__".into(), Rc::new(JsFunc::Native(Rc::new(|_, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Undef) };
            match a.first() {
                Some(JsVal::Obj(p)) => set_proto_checked(&o, Some(p.clone()))?,
                Some(JsVal::Null) => o.borrow_mut().proto = None,
                _ => {}
            }
            Ok(JsVal::Undef)
        }))));
    }

    // Function.prototype
    {
        let fp = &protos.function_proto;
        set_non_enum(fp, "call", nf(|c, this, a| {
            let this_arg = a.first().cloned().unwrap_or(JsVal::Undef);
            let rest = if a.len() > 1 { a[1..].to_vec() } else { Vec::new() };
            call_val(c, &this, this_arg, rest)
        }));
        set_non_enum(fp, "apply", nf(|c, this, a| {
            let this_arg = a.first().cloned().unwrap_or(JsVal::Undef);
            let rest = match a.get(1) {
                Some(v) if !matches!(v, JsVal::Null | JsVal::Undef) => iter_or_array_like_ctx(c, v)?,
                _ => Vec::new(),
            };
            call_val(c, &this, this_arg, rest)
        }));
        set_non_enum(fp, "bind", nf(|_, this, a| {
            let f2 = this;
            let bound_this = a.first().cloned().unwrap_or(JsVal::Undef);
            let bound_args = if a.len() > 1 { a[1..].to_vec() } else { Vec::new() };
            Ok(nf(move |c2, _, call_args| {
                let mut all = bound_args.clone();
                all.extend(call_args);
                call_val(c2, &f2, bound_this.clone(), all)
            }))
        }));
    }

    // Array.prototype (works on JsVal::Arr AND array-like objects/strings via length + get_prop)
    {
        let ap = &protos.array_proto;
        let read_elems = |c: &mut JsCtx, this: &JsVal| -> Result<Vec<JsVal>, JsErr> {
            match this {
                JsVal::Arr(ar) => Ok(ar.borrow().elems.clone()),
                JsVal::Str(s) => Ok(s.chars().map(|ch| JsVal::Str(ch.to_string())).collect()),
                _ => {
                    let len = get_prop(c, this, "length")?.to_num();
                    let n = if len.is_finite() && len > 0.0 { len.min(1_000_000.0) as usize } else { 0 };
                    let mut out = Vec::with_capacity(n);
                    for i in 0..n {
                        out.push(get_prop(c, this, &i.to_string())?);
                    }
                    Ok(out)
                }
            }
        };
        set_non_enum(ap, "push", nf(|c, this, args| {
            if let JsVal::Arr(a) = this {
                let mut g = a.borrow_mut();
                g.elems.extend(args);
                return Ok(JsVal::Num(g.elems.len() as f64));
            }
            let mut len = get_prop(c, &this, "length")?.to_num().max(0.0) as usize;
            for v in args {
                set_prop(c, &this, &len.to_string(), v)?;
                len += 1;
            }
            set_prop(c, &this, "length", JsVal::Num(len as f64))?;
            Ok(JsVal::Num(len as f64))
        }));
        set_non_enum(ap, "pop", nf(|_, this, _| {
            if let JsVal::Arr(a) = this { Ok(a.borrow_mut().elems.pop().unwrap_or(JsVal::Undef)) }
            else { Ok(JsVal::Undef) }
        }));
        set_non_enum(ap, "shift", nf(|_, this, _| {
            if let JsVal::Arr(a) = this {
                let mut g = a.borrow_mut();
                Ok(if g.elems.is_empty() { JsVal::Undef } else { g.elems.remove(0) })
            } else { Ok(JsVal::Undef) }
        }));
        set_non_enum(ap, "unshift", nf(|_, this, args| {
            if let JsVal::Arr(a) = this {
                let mut g = a.borrow_mut();
                for (i, v) in args.into_iter().enumerate() { g.elems.insert(i, v); }
                Ok(JsVal::Num(g.elems.len() as f64))
            } else { Ok(JsVal::Num(0.0)) }
        }));
        set_non_enum(ap, "join", nf(move |c, this, args| {
            let sep = args.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_else(|| ",".into());
            let elems = read_elems(c, &this)?;
            let out = elems.iter().map(|v| match v {
                JsVal::Null | JsVal::Undef => String::new(),
                x => x.to_str_val(),
            }).collect::<Vec<_>>().join(&sep);
            Ok(JsVal::Str(out))
        }));
        set_non_enum(ap, "includes", nf(move |c, this, args| {
            let needle = args.first().unwrap_or(&JsVal::Undef);
            let elems = read_elems(c, &this)?;
            Ok(JsVal::Bool(elems.iter().any(|x| same_value_zero(x, needle))))
        }));
        set_non_enum(ap, "indexOf", nf(move |c, this, args| {
            let needle = args.first().unwrap_or(&JsVal::Undef);
            let elems = read_elems(c, &this)?;
            let from = args.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64);
            let start = norm_idx(from, elems.len() as i64);
            Ok(JsVal::Num(elems[start..].iter().position(|x| strict_eq(x, needle)).map(|i| (start + i) as f64).unwrap_or(-1.0)))
        }));
        set_non_enum(ap, "lastIndexOf", nf(move |c, this, args| {
            let needle = args.first().unwrap_or(&JsVal::Undef);
            let elems = read_elems(c, &this)?;
            Ok(JsVal::Num(elems.iter().rposition(|x| strict_eq(x, needle)).map(|i| i as f64).unwrap_or(-1.0)))
        }));
        set_non_enum(ap, "slice", nf(move |c, this, args| {
            let elems = read_elems(c, &this)?;
            let len = elems.len() as i64;
            let s = norm_idx(args.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), len);
            let e = norm_idx(args.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(len, |v| v.to_num() as i64), len);
            Ok(js_arr(if e > s { elems[s..e].to_vec() } else { Vec::new() }))
        }));
        set_non_enum(ap, "concat", nf(move |c, this, args| {
            let mut out = read_elems(c, &this)?;
            for x in args {
                if let JsVal::Arr(oa) = x { out.extend(oa.borrow().elems.clone()); } else { out.push(x); }
            }
            Ok(js_arr(out))
        }));
        set_non_enum(ap, "reverse", nf(|_, this, _| {
            if let JsVal::Arr(a) = &this { a.borrow_mut().elems.reverse(); }
            Ok(this)
        }));
        set_non_enum(ap, "toString", nf(move |c, this, _| {
            let elems = read_elems(c, &this)?;
            let out = elems.iter().map(|v| match v {
                JsVal::Null | JsVal::Undef => String::new(),
                x => x.to_str_val(),
            }).collect::<Vec<_>>().join(",");
            Ok(JsVal::Str(out))
        }));
        set_non_enum(ap, "flat", nf(move |c, this, args| {
            let raw_d = args.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(1.0, JsVal::to_num);
            let depth = if raw_d.is_nan() || raw_d <= 0.0 { 0 } else if raw_d.is_infinite() { 64 } else { (raw_d as usize).min(64) };
            fn flatten(items: &[JsVal], d: usize, out: &mut Vec<JsVal>, seen: &mut HashSet<usize>) {
                for x in items {
                    if d > 0 {
                        if let JsVal::Arr(inner) = x {
                            let ptr = Rc::as_ptr(inner) as usize;
                            if seen.insert(ptr) {
                                let snap = inner.borrow().elems.clone();
                                flatten(&snap, d - 1, out, seen);
                                seen.remove(&ptr);
                            }
                            continue;
                        }
                    }
                    out.push(x.clone());
                }
            }
            let elems = read_elems(c, &this)?;
            let mut seen = HashSet::new();
            if let JsVal::Arr(ar) = &this { seen.insert(Rc::as_ptr(ar) as usize); }
            let mut out = Vec::new();
            flatten(&elems, depth, &mut out, &mut seen);
            Ok(js_arr(out))
        }));
        set_non_enum(ap, "flatMap", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(js_arr_empty()) };
            let elems = read_elems(c, &this)?;
            let mut out = Vec::new();
            for (i, v) in elems.into_iter().enumerate() {
                let r = call_val(c, cb, JsVal::Undef, vec![v, JsVal::Num(i as f64), this.clone()])?;
                if let JsVal::Arr(inner) = r { out.extend(inner.borrow().elems.clone()); } else { out.push(r); }
            }
            Ok(js_arr(out))
        }));
        set_non_enum(ap, "at", nf(move |c, this, args| {
            let elems = read_elems(c, &this)?;
            let i = args.first().map_or(0, |v| v.to_num() as i64);
            let idx = if i < 0 { elems.len() as i64 + i } else { i };
            Ok(if idx >= 0 { elems.get(idx as usize).cloned().unwrap_or(JsVal::Undef) } else { JsVal::Undef })
        }));
        set_non_enum(ap, "fill", nf(|_, this, args| {
            if let JsVal::Arr(a) = &this {
                let val = args.first().cloned().unwrap_or(JsVal::Undef);
                let mut g = a.borrow_mut();
                let len = g.elems.len() as i64;
                let s = norm_idx(args.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), len);
                let e = norm_idx(args.get(2).filter(|v| !matches!(v, JsVal::Undef)).map_or(len, |v| v.to_num() as i64), len);
                for slot in g.elems.iter_mut().take(e).skip(s) { *slot = val.clone(); }
            }
            Ok(this)
        }));
        set_non_enum(ap, "splice", nf(|_, this, args| {
            let JsVal::Arr(a) = this else { return Ok(js_arr_empty()) };
            let mut g = a.borrow_mut();
            let len = g.elems.len() as i64;
            let s = norm_idx(args.first().map_or(0, |v| v.to_num() as i64), len);
            let dc = args.get(1).map_or(g.elems.len() - s, |v| v.to_num().max(0.0) as usize).min(g.elems.len() - s);
            let removed: Vec<JsVal> = g.elems.drain(s..s + dc).collect();
            for (i, item) in args.into_iter().skip(2).enumerate() { g.elems.insert(s + i, item); }
            Ok(js_arr(removed))
        }));
        set_non_enum(ap, "forEach", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Undef) };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undef);
            for (i, v) in read_elems(c, &this)?.into_iter().enumerate() {
                call_val(c, cb, this_arg.clone(), vec![v, JsVal::Num(i as f64), this.clone()])?;
            }
            Ok(JsVal::Undef)
        }));
        set_non_enum(ap, "map", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(js_arr_empty()) };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undef);
            let mut out = Vec::new();
            for (i, v) in read_elems(c, &this)?.into_iter().enumerate() {
                out.push(call_val(c, cb, this_arg.clone(), vec![v, JsVal::Num(i as f64), this.clone()])?);
            }
            Ok(js_arr(out))
        }));
        set_non_enum(ap, "filter", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(js_arr_empty()) };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undef);
            let mut out = Vec::new();
            for (i, v) in read_elems(c, &this)?.into_iter().enumerate() {
                if call_val(c, cb, this_arg.clone(), vec![v.clone(), JsVal::Num(i as f64), this.clone()])?.is_truthy() {
                    out.push(v);
                }
            }
            Ok(js_arr(out))
        }));
        set_non_enum(ap, "find", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Undef) };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undef);
            for (i, v) in read_elems(c, &this)?.into_iter().enumerate() {
                if call_val(c, cb, this_arg.clone(), vec![v.clone(), JsVal::Num(i as f64), this.clone()])?.is_truthy() {
                    return Ok(v);
                }
            }
            Ok(JsVal::Undef)
        }));
        set_non_enum(ap, "findIndex", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Num(-1.0)) };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undef);
            for (i, v) in read_elems(c, &this)?.into_iter().enumerate() {
                if call_val(c, cb, this_arg.clone(), vec![v, JsVal::Num(i as f64), this.clone()])?.is_truthy() {
                    return Ok(JsVal::Num(i as f64));
                }
            }
            Ok(JsVal::Num(-1.0))
        }));
        set_non_enum(ap, "some", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Bool(false)) };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undef);
            for (i, v) in read_elems(c, &this)?.into_iter().enumerate() {
                if call_val(c, cb, this_arg.clone(), vec![v, JsVal::Num(i as f64), this.clone()])?.is_truthy() {
                    return Ok(JsVal::Bool(true));
                }
            }
            Ok(JsVal::Bool(false))
        }));
        set_non_enum(ap, "every", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Bool(true)) };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undef);
            for (i, v) in read_elems(c, &this)?.into_iter().enumerate() {
                if !call_val(c, cb, this_arg.clone(), vec![v, JsVal::Num(i as f64), this.clone()])?.is_truthy() {
                    return Ok(JsVal::Bool(false));
                }
            }
            Ok(JsVal::Bool(true))
        }));
        set_non_enum(ap, "reduce", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Undef) };
            let items = read_elems(c, &this)?;
            let (mut acc, start) = if let Some(init) = args.get(1) { (init.clone(), 0) }
                                   else if !items.is_empty() { (items[0].clone(), 1) }
                                   else { return Ok(JsVal::Undef) };
            for (i, v) in items.into_iter().enumerate().skip(start) {
                acc = call_val(c, cb, JsVal::Undef, vec![acc, v, JsVal::Num(i as f64), this.clone()])?;
            }
            Ok(acc)
        }));
        set_non_enum(ap, "reduceRight", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Undef) };
            let items = read_elems(c, &this)?;
            let (mut acc, end) = if let Some(init) = args.get(1) { (init.clone(), items.len()) }
                                 else if !items.is_empty() { (items[items.len() - 1].clone(), items.len() - 1) }
                                 else { return Ok(JsVal::Undef) };
            for i in (0..end).rev() {
                acc = call_val(c, cb, JsVal::Undef, vec![acc, items[i].clone(), JsVal::Num(i as f64), this.clone()])?;
            }
            Ok(acc)
        }));
        set_non_enum(ap, "sort", nf(|c, this, args| {
            let JsVal::Arr(a) = &this else { return Ok(this) };
            let mut items = a.borrow().elems.clone();
            if let Some(cmp) = args.first().filter(|v| matches!(v, JsVal::Func(_))) {
                let n = items.len();
                for i in 0..n {
                    for j in i + 1..n {
                        if call_val(c, cmp, JsVal::Undef, vec![items[i].clone(), items[j].clone()])?.to_num() > 0.0 {
                            items.swap(i, j);
                        }
                    }
                }
            } else {
                items.sort_by_key(JsVal::to_str_val);
            }
            a.borrow_mut().elems = items;
            Ok(this)
        }));
        set_non_enum(ap, "keys", nf(move |c, this, _| {
            let n = read_elems(c, &this)?.len();
            Ok(make_array_iterator(c, (0..n).map(|i| JsVal::Num(i as f64)).collect()))
        }));
        set_non_enum(ap, "values", nf(move |c, this, _| {
            let elems = read_elems(c, &this)?;
            Ok(make_array_iterator(c, elems))
        }));
        set_non_enum(ap, "entries", nf(move |c, this, _| {
            let elems = read_elems(c, &this)?;
            let pairs = elems.into_iter().enumerate().map(|(i, v)| js_arr(vec![JsVal::Num(i as f64), v])).collect();
            Ok(make_array_iterator(c, pairs))
        }));
        set_non_enum(ap, "findLast", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Undef) };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undef);
            let elems = read_elems(c, &this)?;
            for (i, v) in elems.into_iter().enumerate().rev() {
                if call_val(c, cb, this_arg.clone(), vec![v.clone(), JsVal::Num(i as f64), this.clone()])?.is_truthy() {
                    return Ok(v);
                }
            }
            Ok(JsVal::Undef)
        }));
        set_non_enum(ap, "findLastIndex", nf(move |c, this, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Num(-1.0)) };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undef);
            let elems = read_elems(c, &this)?;
            for (i, v) in elems.into_iter().enumerate().rev() {
                if call_val(c, cb, this_arg.clone(), vec![v, JsVal::Num(i as f64), this.clone()])?.is_truthy() {
                    return Ok(JsVal::Num(i as f64));
                }
            }
            Ok(JsVal::Num(-1.0))
        }));
        set_non_enum(ap, "toReversed", nf(move |c, this, _| {
            let mut items = read_elems(c, &this)?;
            items.reverse();
            Ok(js_arr(items))
        }));
        set_non_enum(ap, "toSorted", nf(move |c, this, args| {
            let mut items = read_elems(c, &this)?;
            if let Some(cmp) = args.first().filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))) {
                let n = items.len();
                for i in 0..n {
                    for j in i + 1..n {
                        if call_val(c, cmp, JsVal::Undef, vec![items[i].clone(), items[j].clone()])?.to_num() > 0.0 {
                            items.swap(i, j);
                        }
                    }
                }
            } else {
                items.sort_by_key(JsVal::to_str_val);
            }
            Ok(js_arr(items))
        }));
        set_non_enum(ap, "toSpliced", nf(move |c, this, args| {
            let mut items = read_elems(c, &this)?;
            let len = items.len() as i64;
            let s = norm_idx(args.first().map_or(0, |v| v.to_num() as i64), len);
            let dc = args.get(1).map_or(items.len() - s, |v| v.to_num().max(0.0) as usize).min(items.len() - s);
            items.drain(s..s + dc);
            for (i, item) in args.into_iter().skip(2).enumerate() { items.insert(s + i, item); }
            Ok(js_arr(items))
        }));
        set_non_enum(ap, "with", nf(move |c, this, args| {
            let mut items = read_elems(c, &this)?;
            let raw_idx = args.first().map_or(0, |v| v.to_num() as i64);
            let idx = if raw_idx < 0 { items.len() as i64 + raw_idx } else { raw_idx };
            if idx < 0 || idx as usize >= items.len() {
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Invalid index")));
            }
            items[idx as usize] = args.get(1).cloned().unwrap_or(JsVal::Undef);
            Ok(js_arr(items))
        }));
        set_non_enum(ap, "copyWithin", nf(|_, this, args| {
            if let JsVal::Arr(a) = &this {
                let mut g = a.borrow_mut();
                let len = g.elems.len() as i64;
                let to = norm_idx(args.first().map_or(0, |v| v.to_num() as i64), len);
                let start = norm_idx(args.get(1).map_or(0, |v| v.to_num() as i64), len);
                let end = norm_idx(args.get(2).filter(|v| !matches!(v, JsVal::Undef)).map_or(len, |v| v.to_num() as i64), len);
                if start < end && to < g.elems.len() {
                    let count = (end - start).min(g.elems.len() - to);
                    let copied: Vec<JsVal> = g.elems[start..start + count].to_vec();
                    for (i, v) in copied.into_iter().enumerate() { g.elems[to + i] = v; }
                }
            }
            Ok(this)
        }));
        set_non_enum_sym(ap, SYM_ITERATOR, nf(move |c, this, _| {
            let elems = read_elems(c, &this)?;
            Ok(make_array_iterator(c, elems))
        }));
    }

    // String.prototype
    {
        let sp = &protos.string_proto;
        set_non_enum(sp, "toUpperCase", nf(|_, this, _| Ok(JsVal::Str(this.to_str_val().to_uppercase()))));
        set_non_enum(sp, "toLowerCase", nf(|_, this, _| Ok(JsVal::Str(this.to_str_val().to_lowercase()))));
        set_non_enum(sp, "trim", nf(|_, this, _| Ok(JsVal::Str(this.to_str_val().trim().to_string()))));
        set_non_enum(sp, "trimStart", nf(|_, this, _| Ok(JsVal::Str(this.to_str_val().trim_start().to_string()))));
        set_non_enum(sp, "trimLeft", nf(|_, this, _| Ok(JsVal::Str(this.to_str_val().trim_start().to_string()))));
        set_non_enum(sp, "trimEnd", nf(|_, this, _| Ok(JsVal::Str(this.to_str_val().trim_end().to_string()))));
        set_non_enum(sp, "trimRight", nf(|_, this, _| Ok(JsVal::Str(this.to_str_val().trim_end().to_string()))));
        set_non_enum(sp, "includes", nf(|_, this, a| {
            let s = this.to_str_val();
            let n = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let start_c = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num().max(0.0) as usize);
            let start_b = s.char_indices().nth(start_c).map(|(b, _)| b).unwrap_or(s.len());
            Ok(JsVal::Bool(s[start_b..].contains(&n)))
        }));
        set_non_enum(sp, "startsWith", nf(|_, this, a| {
            let s = this.to_str_val();
            let n = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let start_c = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num().max(0.0) as usize);
            let start_b = s.char_indices().nth(start_c).map(|(b, _)| b).unwrap_or(s.len());
            Ok(JsVal::Bool(s[start_b..].starts_with(&n)))
        }));
        set_non_enum(sp, "endsWith", nf(|_, this, a| {
            let s = this.to_str_val();
            let n = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let total_c = s.chars().count();
            let end_c = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(total_c, |v| v.to_num().max(0.0) as usize).min(total_c);
            let end_b = s.char_indices().nth(end_c).map(|(b, _)| b).unwrap_or(s.len());
            Ok(JsVal::Bool(s[..end_b].ends_with(&n)))
        }));
        set_non_enum(sp, "indexOf", nf(|_, this, a| {
            let s = this.to_str_val();
            let n = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let start_c = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num().max(0.0) as usize);
            let start_b = s.char_indices().nth(start_c).map(|(b, _)| b).unwrap_or(s.len());
            Ok(JsVal::Num(s[start_b..].find(&n).map(|rel| s[..start_b + rel].chars().count() as f64).unwrap_or(-1.0)))
        }));
        set_non_enum(sp, "lastIndexOf", nf(|_, this, a| {
            let s = this.to_str_val();
            let n = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let total_c = s.chars().count();
            let max_pos = match a.get(1).filter(|v| !matches!(v, JsVal::Undef)) {
                Some(v) => {
                    let p = v.to_num();
                    if p.is_nan() { total_c } else { p.max(0.0).min(total_c as f64) as usize }
                }
                None => total_c,
            };
            let needle_len = n.chars().count();
            let end_c = (max_pos + needle_len).min(total_c);
            let end_b = s.char_indices().nth(end_c).map(|(b, _)| b).unwrap_or(s.len());
            let mut found = None;
            for (b, _) in s[..end_b].char_indices() {
                let ci = s[..b].chars().count();
                if ci > max_pos { break; }
                if s[b..].starts_with(&n) { found = Some(ci); }
            }
            if n.is_empty() { found = Some(max_pos); }
            Ok(JsVal::Num(found.map(|i| i as f64).unwrap_or(-1.0)))
        }));
        set_non_enum(sp, "concat", nf(|_, this, a| {
            let mut s = this.to_str_val();
            for v in a { s.push_str(&v.to_str_val()); }
            Ok(JsVal::Str(s))
        }));
        set_non_enum(sp, "substr", nf(|_, this, a| {
            let chars: Vec<char> = this.to_str_val().chars().collect();
            let len = chars.len() as i64;
            let start = norm_idx(a.first().map_or(0, |v| v.to_num() as i64), len);
            let count = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(chars.len() - start, |v| v.to_num().max(0.0) as usize);
            let end = (start + count).min(chars.len());
            Ok(JsVal::Str(if end > start { chars[start..end].iter().collect() } else { String::new() }))
        }));
        set_non_enum(sp, "localeCompare", nf(|_, this, a| {
            let s = this.to_str_val();
            let other = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let ord = match natural_cmp(&s, &other, false) {
                std::cmp::Ordering::Less => -1.0,
                std::cmp::Ordering::Equal => 0.0,
                std::cmp::Ordering::Greater => 1.0,
            };
            Ok(JsVal::Num(ord))
        }));
        set_non_enum(sp, "matchAll", nf(|c, this, a| {
            let owned = this.to_str_val();
            let re = match a.first() {
                Some(JsVal::RegExp(r)) => {
                    let inner = r.borrow().inner.clone();
                    if !inner.flags.global {
                        return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "String.prototype.matchAll called with a non-global RegExp argument")));
                    }
                    inner
                }
                Some(v) => {
                    let mut flags = RegexFlags::default();
                    flags.global = true;
                    JsRegex::compile(&v.to_str_val(), flags).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "SyntaxError", &e)))?
                }
                None => {
                    let mut flags = RegexFlags::default();
                    flags.global = true;
                    JsRegex::compile("", flags).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "SyntaxError", &e)))?
                }
            };
            let matches = re.find_all(&owned).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "Error", &e)))?;
            let items: Vec<JsVal> = matches.into_iter().map(|m| build_regex_match_array(&re, &owned, m)).collect();
            Ok(make_array_iterator(c, items))
        }));
        set_non_enum(sp, "slice", nf(|_, this, a| {
            let chars: Vec<char> = this.to_str_val().chars().collect();
            let len = chars.len() as i64;
            let st = norm_idx(a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), len);
            let en = norm_idx(a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(len, |v| v.to_num() as i64), len);
            Ok(JsVal::Str(if en > st { chars[st..en].iter().collect() } else { String::new() }))
        }));
        set_non_enum(sp, "substring", nf(|_, this, a| {
            let chars: Vec<char> = this.to_str_val().chars().collect();
            let len = chars.len();
            let s1 = a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num().max(0.0) as usize).min(len);
            let s2 = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(len, |v| v.to_num().max(0.0) as usize).min(len);
            let (st, en) = if s1 > s2 { (s2, s1) } else { (s1, s2) };
            Ok(JsVal::Str(chars[st..en].iter().collect()))
        }));
        set_non_enum(sp, "charAt", nf(|_, this, a| {
            let i = a.first().map_or(0, |v| v.to_num().max(0.0) as usize);
            Ok(JsVal::Str(this.to_str_val().chars().nth(i).map(|c| c.to_string()).unwrap_or_default()))
        }));
        set_non_enum(sp, "charCodeAt", nf(|_, this, a| {
            let i = a.first().map_or(0, |v| v.to_num().max(0.0) as usize);
            Ok(JsVal::Num(this.to_str_val().chars().nth(i).map_or(f64::NAN, |c| c as u32 as f64)))
        }));
        set_non_enum(sp, "codePointAt", nf(|_, this, a| {
            let i = a.first().map_or(0, |v| v.to_num().max(0.0) as usize);
            Ok(this.to_str_val().chars().nth(i).map_or(JsVal::Undef, |c| JsVal::Num(c as u32 as f64)))
        }));
        set_non_enum(sp, "at", nf(|_, this, a| {
            let chars: Vec<char> = this.to_str_val().chars().collect();
            let i = a.first().map_or(0, |v| v.to_num() as i64);
            let idx = if i < 0 { chars.len() as i64 + i } else { i };
            Ok(if idx >= 0 { chars.get(idx as usize).map(|c| JsVal::Str(c.to_string())).unwrap_or(JsVal::Undef) } else { JsVal::Undef })
        }));
        set_non_enum(sp, "padStart", nf(|_, this, a| {
            let s = this.to_str_val();
            let target = a.first().map_or(0, |v| v.to_num().max(0.0) as usize).min(10000);
            let fill = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_else(|| " ".into());
            let cur_len = s.chars().count();
            if cur_len >= target || fill.is_empty() { return Ok(JsVal::Str(s)); }
            let pad: String = fill.chars().cycle().take(target - cur_len).collect();
            Ok(JsVal::Str(format!("{pad}{s}")))
        }));
        set_non_enum(sp, "padEnd", nf(|_, this, a| {
            let s = this.to_str_val();
            let target = a.first().map_or(0, |v| v.to_num().max(0.0) as usize).min(10000);
            let fill = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_else(|| " ".into());
            let cur_len = s.chars().count();
            if cur_len >= target || fill.is_empty() { return Ok(JsVal::Str(s)); }
            let pad: String = fill.chars().cycle().take(target - cur_len).collect();
            Ok(JsVal::Str(format!("{s}{pad}")))
        }));
        set_non_enum(sp, "repeat", nf(|_, this, a| Ok(JsVal::Str(this.to_str_val().repeat(a.first().map_or(0, |v| v.to_num().max(0.0) as usize).min(1000))))));
        set_non_enum(sp, "match", nf(|c, this, a| {
            let owned = this.to_str_val();
            let re = match a.first() {
                Some(JsVal::RegExp(r)) => r.borrow().inner.clone(),
                Some(v) => JsRegex::compile(&v.to_str_val(), RegexFlags::default()).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "SyntaxError", &e)))?,
                None => return Ok(JsVal::Null),
            };
            if re.flags.global {
                let all = re.find_all(&owned).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "Error", &e)))?;
                if all.is_empty() { return Ok(JsVal::Null); }
                Ok(js_arr(all.into_iter().map(|m| JsVal::Str(m.groups[0].clone().unwrap_or_default())).collect()))
            } else {
                match re.exec_at(&owned, 0).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "Error", &e)))? {
                    Some(m) => Ok(build_regex_match_array(&re, &owned, m)),
                    None => Ok(JsVal::Null),
                }
            }
        }));
        set_non_enum(sp, "search", nf(|c, this, a| {
            let owned = this.to_str_val();
            let re = match a.first() {
                Some(JsVal::RegExp(r)) => r.borrow().inner.clone(),
                Some(v) => JsRegex::compile(&v.to_str_val(), RegexFlags::default()).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "SyntaxError", &e)))?,
                None => return Ok(JsVal::Num(0.0)),
            };
            Ok(JsVal::Num(re.exec_at(&owned, 0).ok().flatten().map(|m| m.start as f64).unwrap_or(-1.0)))
        }));
        for is_all_method in [false, true] {
            let mname = if is_all_method { "replaceAll" } else { "replace" };
            set_non_enum(sp, mname, nf(move |c, this, a| {
                let owned = this.to_str_val();
                let Some(pat) = a.first() else { return Ok(JsVal::Str(owned)) };
                let repl = a.get(1).cloned().unwrap_or(JsVal::Undef);
                if let JsVal::RegExp(r) = pat {
                    let re = r.borrow().inner.clone();
                    let all = is_all_method || re.flags.global;
                    let mut err_opt: Option<JsErr> = None;
                    let out = re.replace_with(&owned, all, |m| {
                        if let JsVal::Func(_) = &repl {
                            let mut cb_args: Vec<JsVal> = m.groups.iter().map(|g| g.clone().map(JsVal::Str).unwrap_or(JsVal::Undef)).collect();
                            cb_args.push(JsVal::Num(m.start as f64));
                            cb_args.push(JsVal::Str(owned.clone()));
                            match call_val(c, &repl, JsVal::Undef, cb_args) {
                                Ok(v) => v.to_str_val(),
                                Err(e) => { err_opt = Some(e); String::new() }
                            }
                        } else {
                            let mut rstr = repl.to_str_val();
                            let full = m.groups[0].as_deref().unwrap_or("");
                            rstr = rstr.replace("$&", full);
                            for (i, g) in m.groups.iter().enumerate().skip(1) {
                                rstr = rstr.replace(&format!("${i}"), g.as_deref().unwrap_or(""));
                            }
                            rstr.replace("$$", "$")
                        }
                    }).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "Error", &e)))?;
                    if let Some(e) = err_opt { return Err(e); }
                    return Ok(JsVal::Str(out));
                }
                let needle = pat.to_str_val();
                let rep_s = if let JsVal::Func(_) = &repl {
                    call_val(c, &repl, JsVal::Undef, vec![JsVal::Str(needle.clone())])?.to_str_val()
                } else { repl.to_str_val() };
                Ok(JsVal::Str(if is_all_method { owned.replace(&needle, &rep_s) } else { owned.replacen(&needle, &rep_s, 1) }))
            }));
        }
        set_non_enum(sp, "split", nf(|c, this, a| {
            let owned = this.to_str_val();
            let limit = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map(|v| v.to_num().max(0.0) as usize);
            match a.first() {
                Some(JsVal::RegExp(r)) => {
                    let re = r.borrow().inner.clone();
                    let parts = re.split(&owned, limit).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "Error", &e)))?;
                    Ok(js_arr(parts.into_iter().map(|p| p.map(JsVal::Str).unwrap_or(JsVal::Undef)).collect()))
                }
                Some(v) => {
                    let sep = v.to_str_val();
                    let mut parts: Vec<JsVal> = if sep.is_empty() { owned.chars().map(|ch| JsVal::Str(ch.to_string())).collect() } else { owned.split(&sep).map(|p| JsVal::Str(p.to_string())).collect() };
                    if let Some(l) = limit { parts.truncate(l); }
                    Ok(js_arr(parts))
                }
                None => Ok(js_arr(vec![JsVal::Str(owned)])),
            }
        }));
        set_non_enum_sym(sp, SYM_ITERATOR, nf(|c, this, _| {
            let chars: Vec<JsVal> = this.to_str_val().chars().map(|ch| JsVal::Str(ch.to_string())).collect();
            Ok(make_array_iterator(c, chars))
        }));
    }

    // Number, Boolean, BigInt, Symbol prototypes
    {
        let np = &protos.number_proto;
        set_non_enum(np, "toFixed", nf(|_, this, a| {
            let num = this.to_num();
            let d = a.first().map_or(0, |v| v.to_num().max(0.0).min(20.0) as usize);
            Ok(JsVal::Str(format!("{num:.d$}")))
        }));
        set_non_enum(np, "toString", nf(|c, this, a| {
            let num = this.to_num();
            let radix = a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(10, |v| v.to_num() as i32);
            if !(2..=36).contains(&radix) {
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "toString() radix argument must be between 2 and 36")));
            }
            if radix == 10 || !num.is_finite() {
                return Ok(JsVal::Str(JsVal::Num(num).to_str_val()));
            }
            let r = radix as u32;
            if num == 0.0 { return Ok(JsVal::Str("0".into())); }
            if num.fract() == 0.0 && num.abs() < 1e38 {
                let neg = num < 0.0;
                let mut n = num.abs() as u128;
                let mut digits = Vec::new();
                while n > 0 {
                    let d = (n % r as u128) as u8;
                    digits.push(if d < 10 { (b'0' + d) as char } else { (b'a' + d - 10) as char });
                    n /= r as u128;
                }
                if neg { digits.push('-'); }
                digits.reverse();
                return Ok(JsVal::Str(digits.into_iter().collect()));
            }
            let neg = num < 0.0;
            let abs = num.abs();
            let mut int_part = abs.trunc();
            let mut frac_part = abs - int_part;
            let mut int_digits = Vec::new();
            if int_part == 0.0 {
                int_digits.push('0');
            } else {
                while int_part >= 1.0 {
                    let d = (int_part % r as f64) as u8;
                    int_digits.push(if d < 10 { (b'0' + d) as char } else { (b'a' + d - 10) as char });
                    int_part = (int_part / r as f64).floor();
                }
                int_digits.reverse();
            }
            let mut out = String::new();
            if neg { out.push('-'); }
            for ch in int_digits { out.push(ch); }
            if frac_part > 0.0 {
                out.push('.');
                let max_digits = ((53.0_f64 / (r as f64).log2()).ceil() as usize).clamp(4, 54);
                for _ in 0..max_digits {
                    frac_part *= r as f64;
                    let d = frac_part.floor() as u8;
                    frac_part -= d as f64;
                    out.push(if d < 10 { (b'0' + d) as char } else { (b'a' + d - 10) as char });
                    if frac_part <= f64::EPSILON { break; }
                }
            }
            Ok(JsVal::Str(out))
        }));
        set_non_enum(np, "valueOf", nf(|_, this, _| Ok(JsVal::Num(this.to_num()))));

        let bp = &protos.boolean_proto;
        set_non_enum(bp, "toString", nf(|_, this, _| Ok(JsVal::Str(this.to_str_val()))));
        set_non_enum(bp, "valueOf", nf(|_, this, _| Ok(JsVal::Bool(this.is_truthy()))));

        let bip = &protos.bigint_proto;
        set_non_enum(bip, "toString", nf(|_, this, a| {
            let JsVal::BigInt(val) = this else { return Err(JsErr::Throw(make_error_obj("TypeError", "Not a BigInt"))) };
            let radix = a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(10, |v| v.to_num() as u32);
            if radix == 10 || !(2..=36).contains(&radix) { return Ok(JsVal::Str(val.to_string())); }
            let neg = val < 0;
            let mut n = val.unsigned_abs();
            if n == 0 { return Ok(JsVal::Str("0".into())); }
            let mut digits = Vec::new();
            while n > 0 {
                let d = (n % radix as u128) as u8;
                digits.push(if d < 10 { (b'0' + d) as char } else { (b'a' + d - 10) as char });
                n /= radix as u128;
            }
            if neg { digits.push('-'); }
            digits.reverse();
            Ok(JsVal::Str(digits.into_iter().collect()))
        }));
        set_non_enum(bip, "valueOf", nf(|_, this, _| Ok(this)));

        let syp = &protos.symbol_proto;
        set_non_enum(syp, "toString", nf(|_, this, _| Ok(JsVal::Str(this.to_str_val()))));
        set_non_enum(syp, "valueOf", nf(|_, this, _| Ok(this)));
    }

    // RegExp.prototype
    {
        let rp = &protos.regexp_proto;
        set_non_enum(rp, "exec", nf(|c, this, a| {
            let JsVal::RegExp(rc) = this else { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Not a RegExp"))) };
            let s = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let mut g = rc.borrow_mut();
            let start = if g.inner.flags.global || g.inner.flags.sticky { g.last_index } else { 0 };
            let m = g.inner.exec_at(&s, start).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "Error", &e)))?;
            match m {
                Some(mat) => {
                    if g.inner.flags.global || g.inner.flags.sticky { g.last_index = mat.end; }
                    Ok(build_regex_match_array(&g.inner, &s, mat))
                }
                None => { g.last_index = 0; Ok(JsVal::Null) }
            }
        }));
        set_non_enum(rp, "test", nf(|c, this, a| {
            let JsVal::RegExp(rc) = this else { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Not a RegExp"))) };
            let s = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let mut g = rc.borrow_mut();
            let start = if g.inner.flags.global || g.inner.flags.sticky { g.last_index } else { 0 };
            match g.inner.exec_at(&s, start).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "Error", &e)))? {
                Some(mat) => { if g.inner.flags.global || g.inner.flags.sticky { g.last_index = mat.end; } Ok(JsVal::Bool(true)) }
                None => { g.last_index = 0; Ok(JsVal::Bool(false)) }
            }
        }));
        set_non_enum(rp, "toString", nf(|_, this, _| Ok(JsVal::Str(this.to_str_val()))));
    }

    // Promise.prototype
    {
        let pp = &protos.promise_proto;
        set_non_enum(pp, "then", nf(|c, this, a| {
            let JsVal::Promise(pr) = this else { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Not a Promise"))) };
            Ok(JsVal::Promise(c.promise_then(&pr, a.first().cloned(), a.get(1).cloned())))
        }));
        set_non_enum(pp, "catch", nf(|c, this, a| {
            let JsVal::Promise(pr) = this else { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Not a Promise"))) };
            Ok(JsVal::Promise(c.promise_then(&pr, None, a.first().cloned())))
        }));
        set_non_enum(pp, "finally", nf(|c, this, a| {
            let JsVal::Promise(pr) = this else { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Not a Promise"))) };
            let Some(cb) = a.into_iter().next() else { return Ok(JsVal::Promise(pr)) };
            if !matches!(cb, JsVal::Func(_) | JsVal::Class(_)) {
                return Ok(JsVal::Promise(c.promise_then(&pr, Some(cb.clone()), Some(cb))));
            }
            let cb2 = cb.clone();
            let on_f = nf(move |c2, _, ra| {
                let v = ra.into_iter().next().unwrap_or(JsVal::Undef);
                let res = call_val(c2, &cb, JsVal::Undef, Vec::new())?;
                let inner = c2.new_promise();
                c2.resolve_promise(&inner, res);
                Ok(JsVal::Promise(c2.promise_then(&inner, Some(nf(move |_, _, _| Ok(v.clone()))), None)))
            });
            let on_r = nf(move |c2, _, ra| {
                let e = ra.into_iter().next().unwrap_or(JsVal::Undef);
                let res = call_val(c2, &cb2, JsVal::Undef, Vec::new())?;
                let inner = c2.new_promise();
                c2.resolve_promise(&inner, res);
                Ok(JsVal::Promise(c2.promise_then(&inner, Some(nf(move |_, _, _| Err(JsErr::Throw(e.clone())))), None)))
            });
            Ok(JsVal::Promise(c.promise_then(&pr, Some(on_f), Some(on_r))))
        }));
    }

    // Map.prototype & Set.prototype
    {
        let mp = &protos.map_proto;
        mp.borrow_mut().getters.insert("size".into(), Rc::new(JsFunc::Native(Rc::new(|_, this, _| {
            let n = match this { JsVal::Map(m) => m.borrow().len() as f64, _ => 0.0 };
            Ok(JsVal::Num(n))
        }))));
        set_non_enum(mp, "get", nf(|_, this, a| {
            let JsVal::Map(mc) = this else { return Ok(JsVal::Undef) };
            let k = a.first().unwrap_or(&JsVal::Undef);
            let res = mc.borrow().iter().find(|(ek, _)| same_value_zero(ek, k)).map(|(_, v)| v.clone()).unwrap_or(JsVal::Undef);
            Ok(res)
        }));
        set_non_enum(mp, "has", nf(|_, this, a| {
            let JsVal::Map(mc) = this else { return Ok(JsVal::Bool(false)) };
            let k = a.first().unwrap_or(&JsVal::Undef);
            let found = mc.borrow().iter().any(|(ek, _)| same_value_zero(ek, k));
            Ok(JsVal::Bool(found))
        }));
        set_non_enum(mp, "set", nf(|_, this, a| {
            if let JsVal::Map(mc) = &this {
                let k = a.first().cloned().unwrap_or(JsVal::Undef);
                let v = a.get(1).cloned().unwrap_or(JsVal::Undef);
                let mut g = mc.borrow_mut();
                if let Some((_, slot)) = g.iter_mut().find(|(ek, _)| same_value_zero(ek, &k)) { *slot = v; } else { g.push((k, v)); }
            }
            Ok(this)
        }));
        set_non_enum(mp, "delete", nf(|_, this, a| {
            let JsVal::Map(mc) = this else { return Ok(JsVal::Bool(false)) };
            let k = a.first().unwrap_or(&JsVal::Undef);
            let removed = {
                let mut g = mc.borrow_mut();
                let before = g.len();
                g.retain(|(ek, _)| !same_value_zero(ek, k));
                g.len() != before
            };
            Ok(JsVal::Bool(removed))
        }));
        set_non_enum(mp, "clear", nf(|_, this, _| {
            if let JsVal::Map(mc) = this { mc.borrow_mut().clear(); }
            Ok(JsVal::Undef)
        }));
        set_non_enum(mp, "keys", nf(|c, this, _| {
            let JsVal::Map(mc) = this else { return Ok(make_array_iterator(c, Vec::new())) };
            let out = mc.borrow().iter().map(|(k, _)| k.clone()).collect();
            Ok(make_array_iterator(c, out))
        }));
        set_non_enum(mp, "values", nf(|c, this, _| {
            let JsVal::Map(mc) = this else { return Ok(make_array_iterator(c, Vec::new())) };
            let out = mc.borrow().iter().map(|(_, v)| v.clone()).collect();
            Ok(make_array_iterator(c, out))
        }));
        set_non_enum(mp, "entries", nf(|c, this, _| {
            let JsVal::Map(mc) = this else { return Ok(make_array_iterator(c, Vec::new())) };
            let out = mc.borrow().iter().map(|(k, v)| js_arr(vec![k.clone(), v.clone()])).collect();
            Ok(make_array_iterator(c, out))
        }));
        set_non_enum(mp, "forEach", nf(|c, this, a| {
            let JsVal::Map(mc) = &this else { return Ok(JsVal::Undef) };
            let Some(cb) = a.first() else { return Ok(JsVal::Undef) };
            let snap = mc.borrow().clone();
            for (k, v) in snap { call_val(c, cb, JsVal::Undef, vec![v, k, this.clone()])?; }
            Ok(JsVal::Undef)
        }));
        set_non_enum_sym(mp, SYM_ITERATOR, nf(|c, this, _| {
            let JsVal::Map(mc) = this else { return Ok(make_array_iterator(c, Vec::new())) };
            let entries = mc.borrow().iter().map(|(k, v)| js_arr(vec![k.clone(), v.clone()])).collect();
            Ok(make_array_iterator(c, entries))
        }));

        let sp = &protos.set_proto;
        sp.borrow_mut().getters.insert("size".into(), Rc::new(JsFunc::Native(Rc::new(|_, this, _| {
            let n = match this { JsVal::Set(s) => s.borrow().len() as f64, _ => 0.0 };
            Ok(JsVal::Num(n))
        }))));
        set_non_enum(sp, "add", nf(|_, this, a| {
            if let JsVal::Set(sc) = &this {
                let v = a.into_iter().next().unwrap_or(JsVal::Undef);
                let mut g = sc.borrow_mut();
                if !g.iter().any(|x| same_value_zero(x, &v)) { g.push(v); }
            }
            Ok(this)
        }));
        set_non_enum(sp, "has", nf(|_, this, a| {
            let JsVal::Set(sc) = this else { return Ok(JsVal::Bool(false)) };
            let v = a.first().unwrap_or(&JsVal::Undef);
            let found = sc.borrow().iter().any(|x| same_value_zero(x, v));
            Ok(JsVal::Bool(found))
        }));
        set_non_enum(sp, "delete", nf(|_, this, a| {
            let JsVal::Set(sc) = this else { return Ok(JsVal::Bool(false)) };
            let v = a.first().unwrap_or(&JsVal::Undef);
            let removed = {
                let mut g = sc.borrow_mut();
                let b = g.len();
                g.retain(|x| !same_value_zero(x, v));
                g.len() != b
            };
            Ok(JsVal::Bool(removed))
        }));
        set_non_enum(sp, "clear", nf(|_, this, _| {
            if let JsVal::Set(sc) = this { sc.borrow_mut().clear(); }
            Ok(JsVal::Undef)
        }));
        set_non_enum(sp, "values", nf(|c, this, _| {
            let JsVal::Set(sc) = this else { return Ok(make_array_iterator(c, Vec::new())) };
            let out = sc.borrow().clone();
            Ok(make_array_iterator(c, out))
        }));
        set_non_enum(sp, "keys", nf(|c, this, _| {
            let JsVal::Set(sc) = this else { return Ok(make_array_iterator(c, Vec::new())) };
            let out = sc.borrow().clone();
            Ok(make_array_iterator(c, out))
        }));
        set_non_enum(sp, "entries", nf(|c, this, _| {
            let JsVal::Set(sc) = this else { return Ok(make_array_iterator(c, Vec::new())) };
            let out = sc.borrow().iter().map(|v| js_arr(vec![v.clone(), v.clone()])).collect();
            Ok(make_array_iterator(c, out))
        }));
        set_non_enum(sp, "forEach", nf(|c, this, a| {
            let JsVal::Set(sc) = &this else { return Ok(JsVal::Undef) };
            let Some(cb) = a.first() else { return Ok(JsVal::Undef) };
            let snap = sc.borrow().clone();
            for v in snap { call_val(c, cb, JsVal::Undef, vec![v.clone(), v, this.clone()])?; }
            Ok(JsVal::Undef)
        }));
        set_non_enum_sym(sp, SYM_ITERATOR, nf(|c, this, _| {
            let JsVal::Set(sc) = this else { return Ok(make_array_iterator(c, Vec::new())) };
            let snap = sc.borrow().clone();
            Ok(make_array_iterator(c, snap))
        }));
    }

    // WeakMap.prototype & WeakSet.prototype
    {
        let wmp = &protos.weak_map_proto;
        set_non_enum(wmp, "get", nf(|_, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Undef) };
            let Some(wm) = o.borrow().weak_map.clone() else { return Ok(JsVal::Undef) };
            let Some(k) = a.first().and_then(weak_key_of) else { return Ok(JsVal::Undef) };
            let mut g = wm.borrow_mut();
            g.retain(|(ek, _)| ek.is_alive());
            let res = g.iter().find(|(ek, _)| ek.same(&k)).map(|(_, v)| v.clone()).unwrap_or(JsVal::Undef);
            Ok(res)
        }));
        set_non_enum(wmp, "has", nf(|_, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Bool(false)) };
            let Some(wm) = o.borrow().weak_map.clone() else { return Ok(JsVal::Bool(false)) };
            let Some(k) = a.first().and_then(weak_key_of) else { return Ok(JsVal::Bool(false)) };
            let mut g = wm.borrow_mut();
            g.retain(|(ek, _)| ek.is_alive());
            let found = g.iter().any(|(ek, _)| ek.same(&k));
            Ok(JsVal::Bool(found))
        }));
        set_non_enum(wmp, "set", nf(|c, this, a| {
            let JsVal::Obj(o) = &this else { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Not a WeakMap"))) };
            let Some(wm) = o.borrow().weak_map.clone() else { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Not a WeakMap"))) };
            let Some(k) = a.first().and_then(weak_key_of) else {
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Invalid value used as weak map key")));
            };
            let v = a.get(1).cloned().unwrap_or(JsVal::Undef);
            let mut g = wm.borrow_mut();
            g.retain(|(ek, _)| ek.is_alive());
            if let Some((_, slot)) = g.iter_mut().find(|(ek, _)| ek.same(&k)) { *slot = v; } else { g.push((k, v)); }
            Ok(this)
        }));
        set_non_enum(wmp, "delete", nf(|_, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Bool(false)) };
            let Some(wm) = o.borrow().weak_map.clone() else { return Ok(JsVal::Bool(false)) };
            let Some(k) = a.first().and_then(weak_key_of) else { return Ok(JsVal::Bool(false)) };
            let mut g = wm.borrow_mut();
            g.retain(|(ek, _)| ek.is_alive());
            let before = g.len();
            g.retain(|(ek, _)| !ek.same(&k));
            Ok(JsVal::Bool(g.len() != before))
        }));

        let wsp = &protos.weak_set_proto;
        set_non_enum(wsp, "add", nf(|c, this, a| {
            let JsVal::Obj(o) = &this else { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Not a WeakSet"))) };
            let Some(ws) = o.borrow().weak_set.clone() else { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Not a WeakSet"))) };
            let Some(k) = a.first().and_then(weak_key_of) else {
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Invalid value used in weak set")));
            };
            let mut g = ws.borrow_mut();
            g.retain(WeakKey::is_alive);
            if !g.iter().any(|ek| ek.same(&k)) { g.push(k); }
            Ok(this)
        }));
        set_non_enum(wsp, "has", nf(|_, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Bool(false)) };
            let Some(ws) = o.borrow().weak_set.clone() else { return Ok(JsVal::Bool(false)) };
            let Some(k) = a.first().and_then(weak_key_of) else { return Ok(JsVal::Bool(false)) };
            let mut g = ws.borrow_mut();
            g.retain(WeakKey::is_alive);
            Ok(JsVal::Bool(g.iter().any(|ek| ek.same(&k))))
        }));
        set_non_enum(wsp, "delete", nf(|_, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Bool(false)) };
            let Some(ws) = o.borrow().weak_set.clone() else { return Ok(JsVal::Bool(false)) };
            let Some(k) = a.first().and_then(weak_key_of) else { return Ok(JsVal::Bool(false)) };
            let mut g = ws.borrow_mut();
            g.retain(WeakKey::is_alive);
            let before = g.len();
            g.retain(|ek| !ek.same(&k));
            Ok(JsVal::Bool(g.len() != before))
        }));
    }

    // Date.prototype
    {
        let dp = &protos.date_proto;
        let weekday_of = |this: &JsVal| -> f64 {
            let ms = date_ms_of(this);
            if !ms.is_finite() { return f64::NAN; }
            ((ms.trunc() as i64).div_euclid(86_400_000) + 4).rem_euclid(7) as f64
        };
        let compose_ms = |y: i64, m: i64, d: i64, h: i64, min: i64, sec: i64, millis: i64| -> f64 {
            let year = y + m.div_euclid(12);
            let month = (m.rem_euclid(12) + 1) as u32;
            let days = days_from_civil(year, month, 1) + (d - 1);
            (days * 86_400_000 + h * 3_600_000 + min * 60_000 + sec * 1_000 + millis) as f64
        };
        let set_ms = |this: &JsVal, ms: f64| -> JsVal {
            if let JsVal::Obj(o) = this { o.borrow_mut().props.insert("__madify_date_ms".into(), JsVal::Num(ms)); }
            JsVal::Num(ms)
        };
        set_non_enum(dp, "getTime", nf(|_, this, _| Ok(JsVal::Num(date_ms_of(&this)))));
        set_non_enum(dp, "valueOf", nf(|_, this, _| Ok(JsVal::Num(date_ms_of(&this)))));
        set_non_enum(dp, "getTimezoneOffset", nf(|_, _, _| Ok(JsVal::Num(0.0))));
        set_non_enum(dp, "toISOString", nf(|c, this, _| {
            let Some((y, m, d, h, min, sec, millis)) = date_parts_of(&this) else {
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Invalid time value")));
            };
            let ys = if (0..=9999).contains(&y) { format!("{y:04}") } else if y < 0 { format!("-{:06}", -y) } else { format!("+{y:06}") };
            Ok(JsVal::Str(format!("{ys}-{m:02}-{d:02}T{h:02}:{min:02}:{sec:02}.{millis:03}Z")))
        }));
        set_non_enum(dp, "toJSON", nf(|_, this, _| {
            let Some((y, m, d, h, min, sec, millis)) = date_parts_of(&this) else { return Ok(JsVal::Null) };
            let ys = if (0..=9999).contains(&y) { format!("{y:04}") } else if y < 0 { format!("-{:06}", -y) } else { format!("+{y:06}") };
            Ok(JsVal::Str(format!("{ys}-{m:02}-{d:02}T{h:02}:{min:02}:{sec:02}.{millis:03}Z")))
        }));
        set_non_enum(dp, "toUTCString", nf(|_, this, _| {
            let Some((y, m, d, h, min, sec, _)) = date_parts_of(&this) else { return Ok(JsVal::Str("Invalid Date".into())) };
            const WDS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
            const MOS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
            let wd = (days_from_civil(y, m, d) + 4).rem_euclid(7) as usize;
            let mo = (m as usize).saturating_sub(1).min(11);
            Ok(JsVal::Str(format!("{}, {d:02} {} {y:04} {h:02}:{min:02}:{sec:02} GMT", WDS[wd], MOS[mo])))
        }));
        set_non_enum(dp, "toString", nf(|_, this, _| {
            let Some((y, m, d, h, min, sec, _)) = date_parts_of(&this) else { return Ok(JsVal::Str("Invalid Date".into())) };
            Ok(JsVal::Str(format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{sec:02} GMT")))
        }));
        set_non_enum(dp, "getFullYear", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.0 as f64)))));
        set_non_enum(dp, "getUTCFullYear", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.0 as f64)))));
        set_non_enum(dp, "getMonth", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| (p.1 - 1) as f64)))));
        set_non_enum(dp, "getUTCMonth", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| (p.1 - 1) as f64)))));
        set_non_enum(dp, "getDate", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.2 as f64)))));
        set_non_enum(dp, "getUTCDate", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.2 as f64)))));
        set_non_enum(dp, "getDay", nf(move |_, this, _| Ok(JsVal::Num(weekday_of(&this)))));
        set_non_enum(dp, "getUTCDay", nf(move |_, this, _| Ok(JsVal::Num(weekday_of(&this)))));
        set_non_enum(dp, "getHours", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.3 as f64)))));
        set_non_enum(dp, "getUTCHours", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.3 as f64)))));
        set_non_enum(dp, "getMinutes", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.4 as f64)))));
        set_non_enum(dp, "getUTCMinutes", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.4 as f64)))));
        set_non_enum(dp, "getSeconds", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.5 as f64)))));
        set_non_enum(dp, "getUTCSeconds", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.5 as f64)))));
        set_non_enum(dp, "getMilliseconds", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.6 as f64)))));
        set_non_enum(dp, "getUTCMilliseconds", nf(|_, this, _| Ok(JsVal::Num(date_parts_of(&this).map_or(f64::NAN, |p| p.6 as f64)))));
        set_non_enum(dp, "setTime", nf(move |_, this, a| Ok(set_ms(&this, a.first().map_or(f64::NAN, JsVal::to_num)))));
        for name in ["setFullYear", "setUTCFullYear"] {
            set_non_enum(dp, name, nf(move |_, this, a| {
                let Some((y, m, d, h, min, sec, ms)) = date_parts_of(&this) else { return Ok(JsVal::Num(f64::NAN)) };
                let ny = a.first().map_or(y as f64, JsVal::to_num);
                let nm = a.get(1).map_or((m - 1) as f64, JsVal::to_num);
                let nd = a.get(2).map_or(d as f64, JsVal::to_num);
                if [ny, nm, nd].iter().any(|x| !x.is_finite()) { return Ok(set_ms(&this, f64::NAN)); }
                Ok(set_ms(&this, compose_ms(ny as i64, nm as i64, nd as i64, h, min, sec, ms)))
            }));
        }
        for name in ["setMonth", "setUTCMonth"] {
            set_non_enum(dp, name, nf(move |_, this, a| {
                let Some((y, m, d, h, min, sec, ms)) = date_parts_of(&this) else { return Ok(JsVal::Num(f64::NAN)) };
                let nm = a.first().map_or((m - 1) as f64, JsVal::to_num);
                let nd = a.get(1).map_or(d as f64, JsVal::to_num);
                if [nm, nd].iter().any(|x| !x.is_finite()) { return Ok(set_ms(&this, f64::NAN)); }
                Ok(set_ms(&this, compose_ms(y, nm as i64, nd as i64, h, min, sec, ms)))
            }));
        }
        for name in ["setDate", "setUTCDate"] {
            set_non_enum(dp, name, nf(move |_, this, a| {
                let Some((y, m, d, h, min, sec, ms)) = date_parts_of(&this) else { return Ok(JsVal::Num(f64::NAN)) };
                let nd = a.first().map_or(d as f64, JsVal::to_num);
                if !nd.is_finite() { return Ok(set_ms(&this, f64::NAN)); }
                Ok(set_ms(&this, compose_ms(y, m as i64 - 1, nd as i64, h, min, sec, ms)))
            }));
        }
        for name in ["setHours", "setUTCHours"] {
            set_non_enum(dp, name, nf(move |_, this, a| {
                let Some((y, m, d, h, min, sec, ms)) = date_parts_of(&this) else { return Ok(JsVal::Num(f64::NAN)) };
                let nh = a.first().map_or(h as f64, JsVal::to_num);
                let nmin = a.get(1).map_or(min as f64, JsVal::to_num);
                let nsec = a.get(2).map_or(sec as f64, JsVal::to_num);
                let nms = a.get(3).map_or(ms as f64, JsVal::to_num);
                if [nh, nmin, nsec, nms].iter().any(|x| !x.is_finite()) { return Ok(set_ms(&this, f64::NAN)); }
                Ok(set_ms(&this, compose_ms(y, m as i64 - 1, d as i64, nh as i64, nmin as i64, nsec as i64, nms as i64)))
            }));
        }
        for name in ["setMinutes", "setUTCMinutes"] {
            set_non_enum(dp, name, nf(move |_, this, a| {
                let Some((y, m, d, h, min, sec, ms)) = date_parts_of(&this) else { return Ok(JsVal::Num(f64::NAN)) };
                let nmin = a.first().map_or(min as f64, JsVal::to_num);
                let nsec = a.get(1).map_or(sec as f64, JsVal::to_num);
                let nms = a.get(2).map_or(ms as f64, JsVal::to_num);
                if [nmin, nsec, nms].iter().any(|x| !x.is_finite()) { return Ok(set_ms(&this, f64::NAN)); }
                Ok(set_ms(&this, compose_ms(y, m as i64 - 1, d as i64, h, nmin as i64, nsec as i64, nms as i64)))
            }));
        }
        for name in ["setSeconds", "setUTCSeconds"] {
            set_non_enum(dp, name, nf(move |_, this, a| {
                let Some((y, m, d, h, min, sec, ms)) = date_parts_of(&this) else { return Ok(JsVal::Num(f64::NAN)) };
                let nsec = a.first().map_or(sec as f64, JsVal::to_num);
                let nms = a.get(1).map_or(ms as f64, JsVal::to_num);
                if [nsec, nms].iter().any(|x| !x.is_finite()) { return Ok(set_ms(&this, f64::NAN)); }
                Ok(set_ms(&this, compose_ms(y, m as i64 - 1, d as i64, h, min, nsec as i64, nms as i64)))
            }));
        }
        for name in ["setMilliseconds", "setUTCMilliseconds"] {
            set_non_enum(dp, name, nf(move |_, this, a| {
                let Some((y, m, d, h, min, sec, ms)) = date_parts_of(&this) else { return Ok(JsVal::Num(f64::NAN)) };
                let nms = a.first().map_or(ms as f64, JsVal::to_num);
                if !nms.is_finite() { return Ok(set_ms(&this, f64::NAN)); }
                Ok(set_ms(&this, compose_ms(y, m as i64 - 1, d as i64, h, min, sec, nms as i64)))
            }));
        }
    }

    // Response.prototype & Request.prototype
    {
        let rsp = &protos.response_proto;
        set_non_enum(rsp, "text", nf(|c, this, _| {
            let pr = c.new_promise();
            let txt = match this {
                JsVal::Obj(o) => {
                    o.borrow_mut().props.insert("bodyUsed".into(), JsVal::Bool(true));
                    o.borrow().resp_data.as_ref().map(|r| String::from_utf8_lossy(&r.body).into_owned()).unwrap_or_default()
                }
                _ => String::new(),
            };
            c.resolve_promise(&pr, JsVal::Str(txt));
            Ok(JsVal::Promise(pr))
        }));
        set_non_enum(rsp, "json", nf(|c, this, _| {
            let pr = c.new_promise();
            let txt = match this {
                JsVal::Obj(o) => {
                    o.borrow_mut().props.insert("bodyUsed".into(), JsVal::Bool(true));
                    o.borrow().resp_data.as_ref().map(|r| String::from_utf8_lossy(&r.body).into_owned()).unwrap_or_default()
                }
                _ => String::new(),
            };
            let parse_res = (|| -> Result<JsVal, JsErr> {
                let json_obj = c.global.borrow().get("JSON").unwrap_or(JsVal::Undef);
                let parse_fn = get_prop(c, &json_obj, "parse")?;
                if matches!(parse_fn, JsVal::Func(_) | JsVal::Class(_)) {
                    return call_val(c, &parse_fn, json_obj, vec![JsVal::Str(txt)]);
                }
                serde_json::from_str::<Value>(&txt)
                    .map(|v| JsVal::from_json_with_protos(&v, &c.protos))
                    .map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "SyntaxError", &e.to_string())))
            })();
            match parse_res {
                Ok(v) => c.resolve_promise(&pr, v),
                Err(e) => {
                    let err = e.to_js_with_proto(&c.protos.error_proto);
                    c.reject_promise(&pr, err);
                }
            }
            Ok(JsVal::Promise(pr))
        }));
        set_non_enum(rsp, "arrayBuffer", nf(|c, this, _| {
            let pr = c.new_promise();
            let bytes = match this {
                JsVal::Obj(o) => {
                    o.borrow_mut().props.insert("bodyUsed".into(), JsVal::Bool(true));
                    o.borrow().resp_data.as_ref().map(|r| r.body.clone()).unwrap_or_default()
                }
                _ => Vec::new(),
            };
            let ab = make_array_buffer_obj(Rc::new(RefCell::new(bytes)), c.protos.array_buffer_proto.clone());
            c.resolve_promise(&pr, ab);
            Ok(JsVal::Promise(pr))
        }));
        set_non_enum(rsp, "blob", nf(|c, this, _| {
            let pr = c.new_promise();
            let (bytes, ct) = match this {
                JsVal::Obj(o) => {
                    o.borrow_mut().props.insert("bodyUsed".into(), JsVal::Bool(true));
                    o.borrow().resp_data.as_ref().map(|r| (r.body.clone(), r.content_type.clone())).unwrap_or_default()
                }
                _ => (Vec::new(), String::new()),
            };
            let blob = make_blob_obj(bytes, ct, c.protos.blob_proto.clone());
            c.resolve_promise(&pr, blob);
            Ok(JsVal::Promise(pr))
        }));
        set_non_enum(rsp, "clone", nf(|c, this, _| {
            let resp = match this {
                JsVal::Obj(o) => o.borrow().resp_data.as_ref().map(|r| (**r).clone()),
                _ => None,
            };
            match resp {
                Some(r) => Ok(make_response_obj(r, &c.protos)),
                None => Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Illegal invocation"))),
            }
        }));

        let rqp = &protos.request_proto;
        set_non_enum(rqp, "clone", nf(|c, this, _| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Undef) };
            let copy = JsObject::with_proto(c.protos.request_proto.clone());
            let snap: Vec<(String, JsVal)> = o.borrow().props.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            for (k, v) in snap { copy.borrow_mut().props.insert(k, v); }
            Ok(JsVal::Obj(copy))
        }));
    }

    // Error.prototype
    {
        let ep = &protos.error_proto;
        set_non_enum(ep, "name", JsVal::Str("Error".into()));
        set_non_enum(ep, "message", JsVal::Str(String::new()));
        set_non_enum(ep, "toString", nf(|_, this, _| error_to_string(this)));
    }
}

fn build_regex_match_array(re: &JsRegex, input: &str, mat: crate::web::regex::RegexMatch) -> JsVal {
    let elems: Vec<JsVal> = mat.groups.into_iter().map(|opt| opt.map(JsVal::Str).unwrap_or(JsVal::Undef)).collect();
    let arr = JsArray::from_vec(elems);
    {
        let mut ag = arr.borrow_mut();
        ag.set_prop("index".into(), JsVal::Num(mat.start as f64));
        ag.set_prop("input".into(), JsVal::Str(input.to_string()));
        let groups_val = if re.has_named_groups() {
            let go = JsObject::new(); // null-prototype per ES spec
            for (k, v) in mat.named {
                go.borrow_mut().props.insert(k, v.map(JsVal::Str).unwrap_or(JsVal::Undef));
            }
            JsVal::Obj(go)
        } else {
            JsVal::Undef
        };
        ag.set_prop("groups".into(), groups_val);
    }
    JsVal::Arr(arr)
}

fn make_array_iterator(ctx: &JsCtx, items: Vec<JsVal>) -> JsVal {
    let idx = Rc::new(Cell::new(0usize));
    let data = Rc::new(items);
    let o = make_obj_ctx(ctx);
    let i1 = idx;
    let d1 = data;
    set_non_enum(&o, "next", nf(move |c, _, _| {
        let cur = i1.get();
        let res = make_obj_ctx(c);
        if cur < d1.len() {
            i1.set(cur + 1);
            res.borrow_mut().props.insert("value".into(), d1[cur].clone());
            res.borrow_mut().props.insert("done".into(), JsVal::Bool(false));
        } else {
            res.borrow_mut().props.insert("value".into(), JsVal::Undef);
            res.borrow_mut().props.insert("done".into(), JsVal::Bool(true));
        }
        Ok(JsVal::Obj(res))
    }));
    set_non_enum_sym(&o, SYM_ITERATOR, nf(|_, this, _| Ok(this)));
    JsVal::Obj(o)
}

fn install_builtins(global: &EnvRef, ctx: &mut JsCtx) {
    let protos = ctx.protos.clone();
    install_core_protos(&protos);
    let fn_proto = &protos.function_proto;

    let win = JsObject::with_proto(protos.event_target_proto.clone());
    win.borrow_mut().props.insert("__madify_global".into(), JsVal::Bool(true));
    global.borrow_mut().define("window".into(), JsVal::Obj(win.clone()), false);
    global.borrow_mut().define("globalThis".into(), JsVal::Obj(win.clone()), false);
    global.borrow_mut().define("self".into(), JsVal::Obj(win.clone()), false);
    global.borrow_mut().define("top".into(), JsVal::Obj(win.clone()), false);
    global.borrow_mut().define("parent".into(), JsVal::Obj(win.clone()), false);
    global.borrow_mut().define("frames".into(), JsVal::Obj(win), false);
    global.borrow_mut().define("frameElement".into(), JsVal::Null, false);
    global.borrow_mut().define("opener".into(), JsVal::Null, false);

    // EventTarget.prototype unified 3-phase listeners
    {
        let etp = &protos.event_target_proto;
        set_non_enum(etp, "addEventListener", nf(|c, this, a| {
            if let (Some(ev), Some(cb)) = (a.first(), a.get(1)) {
                add_event_listener_on(c, &this, ev.to_str_val(), cb.clone(), a.get(2));
            }
            Ok(JsVal::Undef)
        }));
        set_non_enum(etp, "removeEventListener", nf(|c, this, a| {
            if let (Some(ev), Some(cb)) = (a.first(), a.get(1)) {
                remove_event_listener_on(c, &this, &ev.to_str_val(), cb, a.get(2));
            }
            Ok(JsVal::Undef)
        }));
        set_non_enum(etp, "dispatchEvent", nf(|c, this, a| {
            let ev = a.into_iter().next().unwrap_or(JsVal::Undef);
            Ok(JsVal::Bool(dispatch_event_on(c, &this, ev)))
        }));
    }

    // DOM hierarchy classes
    let et_cls = make_native_class(None, protos.event_target_proto.clone(), fn_proto, |c, _, _| Ok(JsVal::Obj(JsObject::with_proto(c.protos.event_target_proto.clone()))));
    et_cls.statics.borrow_mut().props.insert("__madify_dom_class".into(), JsVal::Str("EventTarget".into()));
    let node_cls = make_native_class(None, protos.node_proto.clone(), fn_proto, |_, _, _| Err(JsErr::Throw(make_error_obj("TypeError", "Illegal constructor"))));
    node_cls.statics.borrow_mut().proto = Some(et_cls.statics.clone());
    node_cls.statics.borrow_mut().props.insert("__madify_dom_class".into(), JsVal::Str("Node".into()));
    for (k, v) in [
        ("ELEMENT_NODE", 1.0),
        ("ATTRIBUTE_NODE", 2.0),
        ("TEXT_NODE", 3.0),
        ("CDATA_SECTION_NODE", 4.0),
        ("PROCESSING_INSTRUCTION_NODE", 7.0),
        ("COMMENT_NODE", 8.0),
        ("DOCUMENT_NODE", 9.0),
        ("DOCUMENT_TYPE_NODE", 10.0),
        ("DOCUMENT_FRAGMENT_NODE", 11.0),
    ] {
        node_cls.statics.borrow_mut().props.insert(k.into(), JsVal::Num(v));
        protos.node_proto.borrow_mut().props.insert(k.into(), JsVal::Num(v));
    }
    let elem_cls = make_native_class(None, protos.element_proto.clone(), fn_proto, |_, _, _| Err(JsErr::Throw(make_error_obj("TypeError", "Illegal constructor"))));
    elem_cls.statics.borrow_mut().proto = Some(node_cls.statics.clone());
    elem_cls.statics.borrow_mut().props.insert("__madify_dom_class".into(), JsVal::Str("Element".into()));
    let html_elem_cls = make_native_class(None, protos.html_element_proto.clone(), fn_proto, |_, _, _| Err(JsErr::Throw(make_error_obj("TypeError", "Illegal constructor"))));
    html_elem_cls.statics.borrow_mut().proto = Some(elem_cls.statics.clone());
    html_elem_cls.statics.borrow_mut().props.insert("__madify_dom_class".into(), JsVal::Str("HTMLElement".into()));
    global.borrow_mut().define("EventTarget".into(), JsVal::Class(et_cls), false);
    global.borrow_mut().define("Node".into(), JsVal::Class(node_cls), false);
    global.borrow_mut().define("Element".into(), JsVal::Class(elem_cls), false);
    global.borrow_mut().define("HTMLElement".into(), JsVal::Class(html_elem_cls), false);

    // Function & eval
    let func_cls = make_native_class(Some("Function"), protos.function_proto.clone(), fn_proto, |c, _, a| compile_function_ctor(c, a));
    global.borrow_mut().define("Function".into(), JsVal::Class(func_cls), false);
    let eval_rc = Rc::new(JsFunc::Native(Rc::new(|c, _, a| {
        let code = a.into_iter().next().unwrap_or(JsVal::Undef);
        let glob = c.global.clone();
        eval_code_in(c, code, &glob, JsVal::Undef, None)
    })));
    ctx.eval_fn = Some(eval_rc.clone());
    global.borrow_mut().define("eval".into(), JsVal::Func(eval_rc), false);

    global.borrow_mut().define("localStorage".into(), make_origin_storage_obj(protos.object_proto.clone()), false);
    global.borrow_mut().define("sessionStorage".into(), make_storage_obj(), false);

    let nav = make_obj_ctx(ctx);
    {
        let lang = ctx.ext.as_ref().map(|r| r.locale()).unwrap_or_else(|| "en-US".into());
        let mut langs = vec![JsVal::Str(lang.clone())];
        if let Some((base, _)) = lang.split_once('-') {
            if base != lang { langs.push(JsVal::Str(base.to_string())); }
        }
        let platform = if cfg!(target_os = "windows") { "Win32" } else if cfg!(target_os = "macos") { "MacIntel" } else { "Linux x86_64" };
        let mut np = nav.borrow_mut();
        np.props.insert("userAgent".into(), JsVal::Str(net::DEFAULT_UA.into()));
        np.props.insert("language".into(), JsVal::Str(lang));
        np.props.insert("languages".into(), js_arr(langs));
        np.props.insert("platform".into(), JsVal::Str(platform.into()));
        np.props.insert("onLine".into(), JsVal::Bool(true));
        np.props.insert("hardwareConcurrency".into(), JsVal::Num(std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) as f64));
        np.props.insert("maxTouchPoints".into(), JsVal::Num(0.0));
        np.props.insert("cookieEnabled".into(), JsVal::Bool(true));
        np.props.insert("vendor".into(), JsVal::Str(String::new()));
        np.props.insert("webdriver".into(), JsVal::Bool(false));
        let clip = make_obj_ctx(ctx);
        {
            let buf = Rc::new(RefCell::new(String::new()));
            let b1 = buf.clone();
            clip.borrow_mut().props.insert("writeText".into(), nf(move |c, _, a| {
                *b1.borrow_mut() = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let p = c.new_promise();
                c.resolve_promise(&p, JsVal::Undef);
                Ok(JsVal::Promise(p))
            }));
            let b2 = buf;
            clip.borrow_mut().props.insert("readText".into(), nf(move |c, _, _| {
                let p = c.new_promise();
                let s = b2.borrow().clone();
                c.resolve_promise(&p, JsVal::Str(s));
                Ok(JsVal::Promise(p))
            }));
        }
        np.props.insert("clipboard".into(), JsVal::Obj(clip));
        let uad = make_obj_ctx(ctx);
        {
            let mk_brand = |name: &str, ver: &str| {
                let b = make_obj_ctx(ctx);
                b.borrow_mut().props.insert("brand".into(), JsVal::Str(name.into()));
                b.borrow_mut().props.insert("version".into(), JsVal::Str(ver.into()));
                JsVal::Obj(b)
            };
            let mut ug = uad.borrow_mut();
            ug.props.insert("brands".into(), js_arr(vec![
                mk_brand("Chromium", "134"),
                mk_brand("Google Chrome", "134"),
                mk_brand("Madify", env!("CARGO_PKG_VERSION")),
            ]));
            ug.props.insert("mobile".into(), JsVal::Bool(false));
            ug.props.insert("platform".into(), JsVal::Str(if cfg!(target_os = "windows") { "Windows" } else if cfg!(target_os = "macos") { "macOS" } else { "Linux" }.into()));
            ug.props.insert("getHighEntropyValues".into(), nf(|c, _, _| {
                let o = make_obj_ctx(c);
                o.borrow_mut().props.insert("platform".into(), JsVal::Str(if cfg!(target_os = "windows") { "Windows" } else if cfg!(target_os = "macos") { "macOS" } else { "Linux" }.into()));
                o.borrow_mut().props.insert("mobile".into(), JsVal::Bool(false));
                let p = c.new_promise();
                c.resolve_promise(&p, JsVal::Obj(o));
                Ok(JsVal::Promise(p))
            }));
        }
        np.props.insert("userAgentData".into(), JsVal::Obj(uad));
        np.props.insert("sendBeacon".into(), nf(|c, _, a| {
            let Some(raw_url) = a.first().map(JsVal::to_str_val).filter(|s| !s.is_empty()) else {
                return Ok(JsVal::Bool(false));
            };
            let resolved = ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw_url)).map(|u| u.raw).unwrap_or(raw_url);
            let mut headers = Vec::new();
            let body = if let Some(bv) = a.get(1).filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)) {
                if let Some((bytes, ct)) = serialize_fetch_body(c, bv) {
                    if let Some(ct_s) = ct { headers.push(("Content-Type".into(), ct_s)); }
                    Some(bytes)
                } else { None }
            } else { None };
            let id = c.next_fetch_id;
            c.next_fetch_id += 1;
            c.pending_fetches.push(PendingFetch {
                fetch_id: id,
                url: resolved,
                method: "POST".into(),
                headers,
                body,
                redirect: RedirectMode::Follow,
                credentials: CredentialsMode::Include,
            });
            Ok(JsVal::Bool(true))
        }));
    }
    global.borrow_mut().define("navigator".into(), JsVal::Obj(nav), false);

    let screen = make_obj_ctx(ctx);
    {
        let mut sp = screen.borrow_mut();
        sp.getters.insert("width".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(1280.0, |b| b.borrow().vw.max(1.0) as f64)))))));
        sp.getters.insert("height".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(720.0, |b| b.borrow().vh.max(1.0) as f64)))))));
        sp.getters.insert("availWidth".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(1280.0, |b| b.borrow().vw.max(1.0) as f64)))))));
        sp.getters.insert("availHeight".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(720.0, |b| b.borrow().vh.max(1.0) as f64)))))));
        sp.props.insert("colorDepth".into(), JsVal::Num(24.0));
        sp.props.insert("pixelDepth".into(), JsVal::Num(24.0));
    }
    global.borrow_mut().define("screen".into(), JsVal::Obj(screen), false);

    let perf = make_obj_ctx(ctx);
    {
        let mk_entry = |c: &JsCtx, name: &str, entry_type: &str, start: f64, dur: f64| -> JsVal {
            let e = make_obj_ctx(c);
            let mut eg = e.borrow_mut();
            eg.props.insert("name".into(), JsVal::Str(name.to_string()));
            eg.props.insert("entryType".into(), JsVal::Str(entry_type.to_string()));
            eg.props.insert("startTime".into(), JsVal::Num(start));
            eg.props.insert("duration".into(), JsVal::Num(dur));
            drop(eg);
            JsVal::Obj(e)
        };
        let mut pp = perf.borrow_mut();
        pp.props.insert("timeOrigin".into(), JsVal::Num(now_ms() as f64));
        pp.props.insert("now".into(), nf(|c, _, _| Ok(JsVal::Num(c.start_instant.elapsed().as_secs_f64() * 1000.0))));
        pp.props.insert("mark".into(), nf(move |c, _, a| {
            let name = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let t = c.start_instant.elapsed().as_secs_f64() * 1000.0;
            c.perf_entries.push((name.clone(), "mark".into(), t, 0.0));
            Ok(mk_entry(c, &name, "mark", t, 0.0))
        }));
        pp.props.insert("measure".into(), nf(move |c, _, a| {
            let name = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let now = c.start_instant.elapsed().as_secs_f64() * 1000.0;
            let find_mark = |entries: &[(String, String, f64, f64)], m: &str| entries.iter().rev().find(|(n, t, _, _)| n == m && t == "mark").map(|(_, _, st, _)| *st);
            let start = a.get(1).filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)).and_then(|v| find_mark(&c.perf_entries, &v.to_str_val())).unwrap_or(0.0);
            let end = a.get(2).filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)).and_then(|v| find_mark(&c.perf_entries, &v.to_str_val())).unwrap_or(now);
            let dur = (end - start).max(0.0);
            c.perf_entries.push((name.clone(), "measure".into(), start, dur));
            Ok(mk_entry(c, &name, "measure", start, dur))
        }));
        pp.props.insert("clearMarks".into(), nf(|c, _, a| {
            match a.first().filter(|v| !matches!(v, JsVal::Undef)) {
                Some(n) => { let ns = n.to_str_val(); c.perf_entries.retain(|(en, et, _, _)| !(et == "mark" && en == &ns)); }
                None => c.perf_entries.retain(|(_, et, _, _)| et != "mark"),
            }
            Ok(JsVal::Undef)
        }));
        pp.props.insert("clearMeasures".into(), nf(|c, _, a| {
            match a.first().filter(|v| !matches!(v, JsVal::Undef)) {
                Some(n) => { let ns = n.to_str_val(); c.perf_entries.retain(|(en, et, _, _)| !(et == "measure" && en == &ns)); }
                None => c.perf_entries.retain(|(_, et, _, _)| et != "measure"),
            }
            Ok(JsVal::Undef)
        }));
        pp.props.insert("getEntries".into(), nf(move |c, _, _| {
            let list = c.perf_entries.clone().into_iter().map(|(n, t, s, d)| mk_entry(c, &n, &t, s, d)).collect();
            Ok(js_arr(list))
        }));
        pp.props.insert("getEntriesByName".into(), nf(move |c, _, a| {
            let name = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let ty = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val);
            let list = c.perf_entries.clone().into_iter()
                .filter(|(n, t, _, _)| n == &name && ty.as_ref().is_none_or(|ft| ft == t))
                .map(|(n, t, s, d)| mk_entry(c, &n, &t, s, d)).collect();
            Ok(js_arr(list))
        }));
        pp.props.insert("getEntriesByType".into(), nf(move |c, _, a| {
            let ty = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let list = c.perf_entries.clone().into_iter()
                .filter(|(_, t, _, _)| t == &ty)
                .map(|(n, t, s, d)| mk_entry(c, &n, &t, s, d)).collect();
            Ok(js_arr(list))
        }));
    }
    global.borrow_mut().define("performance".into(), JsVal::Obj(perf), false);

    let crypto = make_obj_ctx(ctx);
    crypto.borrow_mut().props.insert("randomUUID".into(), nf(|c, _, _| {
        let mut b = [0u8; 16];
        os_random_bytes(&mut b).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "Error", &e)))?;
        b[6] = (b[6] & 0x0f) | 0x40;
        b[8] = (b[8] & 0x3f) | 0x80;
        Ok(JsVal::Str(format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
        )))
    }));
    crypto.borrow_mut().props.insert("getRandomValues".into(), nf(|c, _, a| {
        let Some(target) = a.into_iter().next() else {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Failed to execute 'getRandomValues' on 'Crypto': 1 argument required")));
        };
        let (buf, off, byte_len) = match &target {
            JsVal::Obj(o) => {
                let g = o.borrow();
                let Some(kind) = g.typed_kind else {
                    return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "getRandomValues argument must be an integer TypedArray")));
                };
                if matches!(kind, TypedArrayKind::Float32 | TypedArrayKind::Float64) {
                    return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "getRandomValues does not support floating-point TypedArrays")));
                }
                let Some(buf) = g.buffer.clone() else {
                    return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Invalid buffer")));
                };
                let (off, len) = g.byte_view.unwrap_or_else(|| (0, buf.borrow().len()));
                (buf, off, len)
            }
            _ => return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "getRandomValues argument must be a TypedArray"))),
        };
        if byte_len > 65_536 {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "QuotaExceededError", "The ArrayBufferView's byte length exceeds 65536")));
        }
        {
            let mut b = buf.borrow_mut();
            let end = off.saturating_add(byte_len).min(b.len());
            if end > off {
                os_random_bytes(&mut b[off..end])
                    .map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "Error", &e)))?;
            }
        }
        Ok(target)
    }));
    global.borrow_mut().define("crypto".into(), JsVal::Obj(crypto), false);

    let ev_proto = protos.event_proto.clone();
    set_non_enum(&ev_proto, "preventDefault", nf(|_, this, _| {
        if let JsVal::Obj(o) = this {
            let mut g = o.borrow_mut();
            if g.props.get("__madify_in_passive").is_some_and(JsVal::is_truthy) {
                return Ok(JsVal::Undef);
            }
            if g.props.get("cancelable").is_some_and(JsVal::is_truthy) {
                g.props.insert("defaultPrevented".into(), JsVal::Bool(true));
            }
        }
        Ok(JsVal::Undef)
    }));
    set_non_enum(&ev_proto, "stopPropagation", nf(|_, this, _| {
        if let JsVal::Obj(o) = this {
            o.borrow_mut().props.insert("__madify_stopped".into(), JsVal::Bool(true));
        }
        Ok(JsVal::Undef)
    }));
    set_non_enum(&ev_proto, "stopImmediatePropagation", nf(|_, this, _| {
        if let JsVal::Obj(o) = this {
            let mut g = o.borrow_mut();
            g.props.insert("__madify_stopped".into(), JsVal::Bool(true));
            g.props.insert("__madify_stop_immediate".into(), JsVal::Bool(true));
        }
        Ok(JsVal::Undef)
    }));
    let ev_proto_c = ev_proto.clone();
    let event_cls = make_native_class(None, ev_proto.clone(), fn_proto, move |_, this, a| {
        let o = match this { JsVal::Obj(o) => o, _ => JsObject::with_proto(ev_proto_c.clone()) };
        let ev_type = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let (bubbles, cancelable) = match a.get(1) {
            Some(JsVal::Obj(init)) => {
                let g = init.borrow();
                (g.props.get("bubbles").is_some_and(JsVal::is_truthy), g.props.get("cancelable").is_some_and(JsVal::is_truthy))
            }
            _ => (false, false),
        };
        let mut g = o.borrow_mut();
        g.props.insert("type".into(), JsVal::Str(ev_type));
        g.props.insert("bubbles".into(), JsVal::Bool(bubbles));
        g.props.insert("cancelable".into(), JsVal::Bool(cancelable));
        g.props.insert("defaultPrevented".into(), JsVal::Bool(false));
        g.props.entry("target".into()).or_insert(JsVal::Null);
        g.props.entry("currentTarget".into()).or_insert(JsVal::Null);
        drop(g);
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("Event".into(), JsVal::Class(event_cls), false);

    let ce_proto = JsObject::with_proto(ev_proto);
    let ce_proto_c = ce_proto.clone();
    let custom_event_cls = make_native_class(None, ce_proto, fn_proto, move |_, this, a| {
        let o = match this { JsVal::Obj(o) => o, _ => JsObject::with_proto(ce_proto_c.clone()) };
        let ev_type = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let (bubbles, cancelable, detail) = match a.get(1) {
            Some(JsVal::Obj(init)) => {
                let g = init.borrow();
                (
                    g.props.get("bubbles").is_some_and(JsVal::is_truthy),
                    g.props.get("cancelable").is_some_and(JsVal::is_truthy),
                    g.props.get("detail").cloned().unwrap_or(JsVal::Null),
                )
            }
            _ => (false, false, JsVal::Null),
        };
        let mut g = o.borrow_mut();
        g.props.insert("type".into(), JsVal::Str(ev_type));
        g.props.insert("bubbles".into(), JsVal::Bool(bubbles));
        g.props.insert("cancelable".into(), JsVal::Bool(cancelable));
        g.props.insert("defaultPrevented".into(), JsVal::Bool(false));
        g.props.insert("detail".into(), detail);
        g.props.entry("target".into()).or_insert(JsVal::Null);
        g.props.entry("currentTarget".into()).or_insert(JsVal::Null);
        drop(g);
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("CustomEvent".into(), JsVal::Class(custom_event_cls), false);

    for ev_sub in [
        "MouseEvent", "KeyboardEvent", "InputEvent", "FocusEvent", "PointerEvent",
        "UIEvent", "HashChangeEvent", "PopStateEvent", "MessageEvent", "ErrorEvent",
        "CloseEvent", "ProgressEvent", "WheelEvent", "SubmitEvent", "StorageEvent",
    ] {
        let sub_proto = match ev_sub {
            "MouseEvent" => protos.mouse_event_proto.clone(),
            "KeyboardEvent" => protos.keyboard_event_proto.clone(),
            "WheelEvent" => protos.wheel_event_proto.clone(),
            "FocusEvent" => protos.focus_event_proto.clone(),
            "MessageEvent" => protos.message_event_proto.clone(),
            "PopStateEvent" => protos.pop_state_event_proto.clone(),
            "HashChangeEvent" => protos.hash_change_event_proto.clone(),
            _ => JsObject::with_proto(protos.event_proto.clone()),
        };
        let sub_c = sub_proto.clone();
        let sub_cls = make_native_class(None, sub_proto, fn_proto, move |_, this, a| {
            let o = match this { JsVal::Obj(o) => o, _ => JsObject::with_proto(sub_c.clone()) };
            let ev_type = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let mut g = o.borrow_mut();
            g.props.insert("type".into(), JsVal::Str(ev_type));
            g.props.insert("bubbles".into(), JsVal::Bool(false));
            g.props.insert("cancelable".into(), JsVal::Bool(false));
            g.props.insert("defaultPrevented".into(), JsVal::Bool(false));
            if let Some(JsVal::Obj(init)) = a.get(1) {
                for (k, v) in &init.borrow().props {
                    if !k.starts_with("__madify_") {
                        g.props.insert(k.clone(), v.clone());
                    }
                }
            }
            g.props.entry("target".into()).or_insert(JsVal::Null);
            g.props.entry("currentTarget".into()).or_insert(JsVal::Null);
            drop(g);
            Ok(JsVal::Obj(o))
        });
        global.borrow_mut().define(ev_sub.into(), JsVal::Class(sub_cls), false);
    }

    let console = make_obj_ctx(ctx);
    for kind in ["log", "warn", "error", "info", "debug", "trace", "dir", "table", "group"] {
        let tag = kind.to_string();
        console.borrow_mut().props.insert(kind.into(), nf(move |c, _, args| {
            let line = args.iter().map(JsVal::to_str_val).collect::<Vec<_>>().join(" ");
            c.logs.push(format!("[{tag}] {line}"));
            Ok(JsVal::Undef)
        }));
    }
    console.borrow_mut().props.insert("groupEnd".into(), nf(|_, _, _| Ok(JsVal::Undef)));
    console.borrow_mut().props.insert("clear".into(), nf(|c, _, _| { c.logs.clear(); Ok(JsVal::Undef) }));
    console.borrow_mut().props.insert("time".into(), nf(|c, _, a| {
        let label = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_else(|| "default".into());
        c.console_timers.insert(label, Instant::now());
        Ok(JsVal::Undef)
    }));
    console.borrow_mut().props.insert("timeEnd".into(), nf(|c, _, a| {
        let label = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_else(|| "default".into());
        if let Some(start) = c.console_timers.remove(&label) {
            c.logs.push(format!("[time] {label}: {:.3} ms", start.elapsed().as_secs_f64() * 1000.0));
        }
        Ok(JsVal::Undef)
    }));
    console.borrow_mut().props.insert("assert".into(), nf(|c, _, a| {
        if !a.first().is_some_and(JsVal::is_truthy) {
            let msg = if a.len() > 1 { a[1..].iter().map(JsVal::to_str_val).collect::<Vec<_>>().join(" ") } else { "console.assert".into() };
            c.logs.push(format!("[assert] {msg}"));
        }
        Ok(JsVal::Undef)
    }));
    console.borrow_mut().props.insert("count".into(), nf(|c, _, a| {
        let label = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_else(|| "default".into());
        let n = c.console_counts.entry(label.clone()).or_insert(0);
        *n += 1;
        c.logs.push(format!("[count] {label}: {n}"));
        Ok(JsVal::Undef)
    }));
    global.borrow_mut().define("console".into(), JsVal::Obj(console), false);

    let math = make_obj_ctx(ctx);
    {
        let mut mp = math.borrow_mut();
        mp.props.insert("PI".into(), JsVal::Num(std::f64::consts::PI));
        mp.props.insert("E".into(), JsVal::Num(std::f64::consts::E));
        mp.props.insert("LN2".into(), JsVal::Num(std::f64::consts::LN_2));
        mp.props.insert("LN10".into(), JsVal::Num(std::f64::consts::LN_10));
        mp.props.insert("SQRT2".into(), JsVal::Num(std::f64::consts::SQRT_2));
        mp.props.insert("floor".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).floor()))));
        mp.props.insert("ceil".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).ceil()))));
        mp.props.insert("round".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).round()))));
        mp.props.insert("abs".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).abs()))));
        mp.props.insert("sqrt".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).sqrt()))));
        mp.props.insert("cbrt".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(f64::NAN, JsVal::to_num).cbrt()))));
        mp.props.insert("pow".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).powf(a.get(1).map_or(0.0, JsVal::to_num))))));
        mp.props.insert("trunc".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).trunc()))));
        mp.props.insert("sign".into(), nf(|_, _, a| {
            let n = a.first().map_or(f64::NAN, JsVal::to_num);
            Ok(JsVal::Num(if n.is_nan() || n == 0.0 { n } else if n > 0.0 { 1.0 } else { -1.0 }))
        }));
        mp.props.insert("max".into(), nf(|_, _, a| {
            let mut acc = f64::NEG_INFINITY;
            for v in &a {
                let n = v.to_num();
                if n.is_nan() { return Ok(JsVal::Num(f64::NAN)); }
                if n > acc { acc = n; }
            }
            Ok(JsVal::Num(acc))
        }));
        mp.props.insert("min".into(), nf(|_, _, a| {
            let mut acc = f64::INFINITY;
            for v in &a {
                let n = v.to_num();
                if n.is_nan() { return Ok(JsVal::Num(f64::NAN)); }
                if n < acc { acc = n; }
            }
            Ok(JsVal::Num(acc))
        }));
        mp.props.insert("sin".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).sin()))));
        mp.props.insert("cos".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).cos()))));
        mp.props.insert("tan".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(f64::NAN, JsVal::to_num).tan()))));
        mp.props.insert("asin".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(f64::NAN, JsVal::to_num).asin()))));
        mp.props.insert("acos".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(f64::NAN, JsVal::to_num).acos()))));
        mp.props.insert("atan".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(f64::NAN, JsVal::to_num).atan()))));
        mp.props.insert("atan2".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(f64::NAN, JsVal::to_num).atan2(a.get(1).map_or(f64::NAN, JsVal::to_num))))));
        mp.props.insert("exp".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(f64::NAN, JsVal::to_num).exp()))));
        mp.props.insert("log".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(f64::NAN, JsVal::to_num).ln()))));
        mp.props.insert("log2".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(f64::NAN, JsVal::to_num).log2()))));
        mp.props.insert("log10".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(f64::NAN, JsVal::to_num).log10()))));
        mp.props.insert("imul".into(), nf(|_, _, a| {
            let x = to_i32_wrap(a.first().map_or(0.0, JsVal::to_num));
            let y = to_i32_wrap(a.get(1).map_or(0.0, JsVal::to_num));
            Ok(JsVal::Num(x.wrapping_mul(y) as f64))
        }));
        mp.props.insert("clz32".into(), nf(|_, _, a| {
            let x = to_i32_wrap(a.first().map_or(0.0, JsVal::to_num)) as u32;
            Ok(JsVal::Num(x.leading_zeros() as f64))
        }));
        mp.props.insert("hypot".into(), nf(|_, _, a| {
            let mut sum = 0.0f64;
            for v in &a {
                let n = v.to_num();
                if n.is_infinite() { return Ok(JsVal::Num(f64::INFINITY)); }
                sum += n * n;
            }
            Ok(JsVal::Num(sum.sqrt()))
        }));
        mp.props.insert("fround".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num) as f32 as f64))));
        mp.props.insert("random".into(), nf(|c, _, _| {
            let r = ((next_prng_u64(&mut c.rng_state) >> 11) as f64) / ((1u64 << 53) as f64);
            Ok(JsVal::Num(r))
        }));
    }
    global.borrow_mut().define("Math".into(), JsVal::Obj(math), false);

    let json_o = make_obj_ctx(ctx);
    json_o.borrow_mut().props.insert("parse".into(), nf(|c, _, a| {
        let s = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let mut parsed = serde_json::from_str::<Value>(&s)
            .map(|v| JsVal::from_json_with_protos(&v, &c.protos))
            .map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "SyntaxError", &e.to_string())))?;
        if let Some(rev) = a.get(1).filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))) {
            fn walk_revive(c: &mut JsCtx, rev: &JsVal, holder: JsVal, key: &str, val: JsVal) -> Result<JsVal, JsErr> {
                match &val {
                    JsVal::Obj(o) => {
                        let keys: Vec<String> = o.borrow().props.keys().cloned().collect();
                        for k in keys {
                            let child = o.borrow().props.get(&k).cloned().unwrap_or(JsVal::Undef);
                            let nv = walk_revive(c, rev, val.clone(), &k, child)?;
                            if matches!(nv, JsVal::Undef) { o.borrow_mut().props.remove(&k); }
                            else { o.borrow_mut().props.insert(k, nv); }
                        }
                    }
                    JsVal::Arr(ar) => {
                        let len = ar.borrow().elems.len();
                        for i in 0..len {
                            let child = ar.borrow().elems[i].clone();
                            let nv = walk_revive(c, rev, val.clone(), &i.to_string(), child)?;
                            ar.borrow_mut().elems[i] = nv;
                        }
                    }
                    _ => {}
                }
                call_val(c, rev, holder, vec![JsVal::Str(key.to_string()), val])
            }
            let root = make_obj_ctx(c);
            root.borrow_mut().props.insert(String::new(), parsed);
            let cur = root.borrow().props.get("").cloned().unwrap_or(JsVal::Undef);
            parsed = walk_revive(c, rev, JsVal::Obj(root), "", cur)?;
        }
        Ok(parsed)
    }));
    json_o.borrow_mut().props.insert("stringify".into(), nf(|c, _, a| {
        let Some(root_val) = a.first().cloned() else { return Ok(JsVal::Undef) };
        let repl_fn = a.get(1).filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))).cloned();
        let repl_keys: Option<HashSet<String>> = match a.get(1) {
            Some(JsVal::Arr(ar)) => Some(ar.borrow().elems.iter().map(JsVal::to_str_val).collect()),
            _ => None,
        };
        fn js_to_json(c: &mut JsCtx, holder: JsVal, key: &str, mut val: JsVal, repl_fn: Option<&JsVal>, repl_keys: Option<&HashSet<String>>, depth: usize) -> Result<Option<Value>, JsErr> {
            if depth > MAX_JSON_DEPTH { return Ok(None); }
            if matches!(val, JsVal::Obj(_)) {
                if let Ok(tj) = get_prop(c, &val, "toJSON") {
                    if matches!(tj, JsVal::Func(_) | JsVal::Class(_)) {
                        val = call_val(c, &tj, val, vec![JsVal::Str(key.to_string())])?;
                    }
                }
            }
            if let Some(rf) = repl_fn {
                val = call_val(c, rf, holder.clone(), vec![JsVal::Str(key.to_string()), val])?;
            }
            Ok(match val {
                JsVal::Undef | JsVal::Func(_) | JsVal::Class(_) | JsVal::Symbol(_, _) => None,
                JsVal::Null => Some(Value::Null),
                JsVal::Bool(b) => Some(Value::Bool(b)),
                JsVal::Num(n) => Some(serde_json::Number::from_f64(n).map(Value::Number).unwrap_or(Value::Null)),
                JsVal::BigInt(n) => return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", &format!("Do not know how to serialize a BigInt ({n})")))),
                JsVal::Str(s) => Some(Value::String(s)),
                JsVal::Arr(ar) => {
                    let snap = ar.borrow().elems.clone();
                    let mut out = Vec::with_capacity(snap.len());
                    for (i, el) in snap.into_iter().enumerate() {
                        let k = i.to_string();
                        out.push(js_to_json(c, JsVal::Arr(ar.clone()), &k, el, repl_fn, repl_keys, depth + 1)?.unwrap_or(Value::Null));
                    }
                    Some(Value::Array(out))
                }
                JsVal::Obj(o) => {
                    let snap: Vec<(String, JsVal)> = {
                        let g = o.borrow();
                        g.props.iter()
                            .filter(|(k, _)| !k.starts_with("__madify_") && !g.non_enum.contains(*k))
                            .filter(|(k, _)| repl_keys.is_none_or(|set| set.contains(*k)))
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect()
                    };
                    let mut m = serde_json::Map::new();
                    for (k, v) in snap {
                        if let Some(jv) = js_to_json(c, JsVal::Obj(o.clone()), &k, v, repl_fn, repl_keys, depth + 1)? {
                            m.insert(k, jv);
                        }
                    }
                    Some(Value::Object(m))
                }
                JsVal::Proxy(p) => {
                    let t = p.borrow().target.clone();
                    js_to_json(c, holder, key, t, repl_fn, repl_keys, depth + 1)?
                }
                _ => Some(Value::Object(serde_json::Map::new())),
            })
        }
        let holder = make_obj_ctx(c);
        holder.borrow_mut().props.insert(String::new(), root_val.clone());
        let Some(v) = js_to_json(c, JsVal::Obj(holder), "", root_val, repl_fn.as_ref(), repl_keys.as_ref(), 0)? else {
            return Ok(JsVal::Undef);
        };
        let pretty = match a.get(2) {
            Some(JsVal::Num(n)) => *n > 0.0,
            Some(JsVal::Str(s)) => !s.is_empty(),
            _ => false,
        };
        let s = if pretty { serde_json::to_string_pretty(&v) } else { serde_json::to_string(&v) };
        Ok(JsVal::Str(s.unwrap_or_else(|_| "null".into())))
    }));
    global.borrow_mut().define("JSON".into(), JsVal::Obj(json_o), false);

    let object_cls = make_native_class(None, protos.object_proto.clone(), fn_proto, |c, _, a| match a.into_iter().next() {
        Some(JsVal::Undef) | Some(JsVal::Null) | None => Ok(JsVal::Obj(make_obj_ctx(c))),
        Some(v) => Ok(v),
    });
    {
        let mut op = object_cls.statics.borrow_mut();
        op.props.insert("keys".into(), nf(|c, _, a| match a.first() {
            Some(JsVal::Proxy(p)) => {
                let keys = proxy_own_keys(c, p)?;
                Ok(js_arr(keys.into_iter().filter(|k| matches!(k, JsVal::Str(_))).collect()))
            }
            Some(JsVal::Obj(o)) => {
                let g = o.borrow();
                Ok(js_arr(g.props.keys().filter(|k| !k.starts_with("__madify_") && !g.non_enum.contains(*k)).map(|k| JsVal::Str(k.clone())).collect()))
            }
            Some(JsVal::Arr(arr)) => Ok(js_arr((0..arr.borrow().elems.len()).map(|i| JsVal::Str(i.to_string())).collect())),
            _ => Ok(js_arr_empty()),
        }));
        op.props.insert("getOwnPropertyNames".into(), nf(|c, _, a| match a.first() {
            Some(JsVal::Proxy(p)) => {
                let keys = proxy_own_keys(c, p)?;
                Ok(js_arr(keys.into_iter().filter(|k| matches!(k, JsVal::Str(_))).collect()))
            }
            Some(JsVal::Obj(o)) => {
                let g = o.borrow();
                let mut keys: Vec<String> = g.props.keys().filter(|k| !k.starts_with("__madify_")).cloned().collect();
                for k in g.getters.keys().chain(g.setters.keys()) {
                    if !k.starts_with("__madify_") && !keys.contains(k) { keys.push(k.clone()); }
                }
                Ok(js_arr(keys.into_iter().map(JsVal::Str).collect()))
            }
            Some(JsVal::Arr(arr)) => {
                let mut keys: Vec<JsVal> = (0..arr.borrow().elems.len()).map(|i| JsVal::Str(i.to_string())).collect();
                keys.push(JsVal::Str("length".into()));
                if let Some(props) = &arr.borrow().props {
                    for k in props.keys() { keys.push(JsVal::Str(k.clone())); }
                }
                Ok(js_arr(keys))
            }
            _ => Ok(js_arr_empty()),
        }));
        op.props.insert("getOwnPropertySymbols".into(), nf(|_, _, a| match a.first() {
            Some(JsVal::Obj(o)) => Ok(js_arr(o.borrow().sym_props.keys().map(|&id| JsVal::Symbol(id, None)).collect())),
            Some(JsVal::Arr(ar)) => Ok(js_arr(ar.borrow().sym_props.as_ref().map(|m| m.keys().map(|&id| JsVal::Symbol(id, None)).collect()).unwrap_or_default())),
            _ => Ok(js_arr_empty()),
        }));
        op.props.insert("values".into(), nf(|_, _, a| match a.first() {
            Some(JsVal::Obj(o)) => {
                let g = o.borrow();
                Ok(js_arr(g.props.iter().filter(|(k, _)| !k.starts_with("__madify_") && !g.non_enum.contains(*k)).map(|(_, v)| v.clone()).collect()))
            }
            Some(JsVal::Arr(arr)) => Ok(js_arr(arr.borrow().elems.clone())),
            _ => Ok(js_arr_empty()),
        }));
        op.props.insert("entries".into(), nf(|_, _, a| match a.first() {
            Some(JsVal::Obj(o)) => {
                let g = o.borrow();
                Ok(js_arr(
                    g.props.iter().filter(|(k, _)| !k.starts_with("__madify_") && !g.non_enum.contains(*k)).map(|(k, v)| js_arr(vec![JsVal::Str(k.clone()), v.clone()])).collect()
                ))
            }
            _ => Ok(js_arr_empty()),
        }));
        op.props.insert("assign".into(), nf(|c, _, a| {
            let Some(JsVal::Obj(dst)) = a.first().cloned() else { return Ok(JsVal::Obj(make_obj_ctx(c))) };
            for src in a.iter().skip(1) {
                match src {
                    JsVal::Obj(s) => {
                        let (keys, sym_entries): (Vec<String>, Vec<(u64, JsVal)>) = {
                            let sg = s.borrow();
                            let mut ks: Vec<String> = sg.props.keys()
                                .filter(|k| !k.starts_with("__madify_") && !sg.non_enum.contains(*k))
                                .cloned().collect();
                            for k in sg.getters.keys() {
                                if !k.starts_with("__madify_") && !sg.non_enum.contains(k) && !ks.contains(k) {
                                    ks.push(k.clone());
                                }
                            }
                            let syms = sg.sym_props.iter().map(|(&sym, v)| (sym, v.clone())).collect();
                            (ks, syms)
                        };
                        for k in keys {
                            let v = get_obj_prop(c, s, &k, src.clone())?;
                            set_prop(c, &JsVal::Obj(dst.clone()), &k, v)?;
                        }
                        for (sym, v) in sym_entries {
                            if !dst.borrow().frozen { dst.borrow_mut().sym_props.insert(sym, v); }
                        }
                    }
                    JsVal::Arr(arr) => {
                        let elems = arr.borrow().elems.clone();
                        for (i, v) in elems.into_iter().enumerate() {
                            set_prop(c, &JsVal::Obj(dst.clone()), &i.to_string(), v)?;
                        }
                    }
                    JsVal::Str(st) => {
                        for (i, ch) in st.chars().enumerate() {
                            set_prop(c, &JsVal::Obj(dst.clone()), &i.to_string(), JsVal::Str(ch.to_string()))?;
                        }
                    }
                    _ => {}
                }
            }
            Ok(JsVal::Obj(dst))
        }));
        op.props.insert("fromEntries".into(), nf(|c, _, a| {
            let o = make_obj_ctx(c);
            if let Some(src) = a.first() {
                for entry in iter_to_vec_ctx(c, src)? {
                    let pair = iter_to_vec_ctx(c, &entry)?;
                    if let Some(k) = pair.first() {
                        let v = pair.get(1).cloned().unwrap_or(JsVal::Undef);
                        if let JsVal::Symbol(sid, _) = k {
                            o.borrow_mut().sym_props.insert(*sid, v);
                        } else {
                            o.borrow_mut().props.insert(k.to_str_val(), v);
                        }
                    }
                }
            }
            Ok(JsVal::Obj(o))
        }));
        op.props.insert("create".into(), nf(|c, _, a| {
            let o = match a.first() {
                Some(JsVal::Obj(proto)) => JsObject::with_proto(proto.clone()),
                Some(JsVal::Null) => JsObject::new(),
                _ => make_obj_ctx(c),
            };
            if let Some(JsVal::Obj(descs)) = a.get(1) {
                let entries: Vec<(String, JsVal)> = {
                    let g = descs.borrow();
                    g.props.iter().filter(|(k, _)| !k.starts_with("__madify_") && !g.non_enum.contains(*k)).map(|(k, v)| (k.clone(), v.clone())).collect()
                };
                for (k, dv) in entries {
                    if let JsVal::Obj(d) = dv {
                        apply_prop_descriptor(&o, &k, &d);
                    }
                }
            }
            Ok(JsVal::Obj(o))
        }));
        op.props.insert("freeze".into(), nf(|_, _, a| {
            if let Some(v) = a.into_iter().next() {
                match &v {
                    JsVal::Obj(o) => o.borrow_mut().frozen = true,
                    JsVal::Arr(ar) => ar.borrow_mut().frozen = true,
                    _ => {}
                }
                Ok(v)
            } else { Ok(JsVal::Undef) }
        }));
        op.props.insert("seal".into(), nf(|_, _, a| {
            Ok(a.into_iter().next().unwrap_or(JsVal::Undef))
        }));
        op.props.insert("isFrozen".into(), nf(|_, _, a| Ok(JsVal::Bool(match a.first() {
            Some(JsVal::Obj(o)) => o.borrow().frozen,
            Some(JsVal::Arr(ar)) => ar.borrow().frozen,
            _ => true,
        }))));
        op.props.insert("isSealed".into(), nf(|_, _, a| Ok(JsVal::Bool(match a.first() {
            Some(JsVal::Obj(o)) => o.borrow().frozen,
            Some(JsVal::Arr(ar)) => ar.borrow().frozen,
            _ => true,
        }))));
        op.props.insert("defineProperties".into(), nf(|_, _, a| {
            let (Some(target), Some(JsVal::Obj(descs))) = (a.first().cloned(), a.get(1)) else {
                return Ok(a.into_iter().next().unwrap_or(JsVal::Undef));
            };
            let entries: Vec<(String, JsVal)> = {
                let g = descs.borrow();
                g.props.iter().filter(|(k, _)| !k.starts_with("__madify_") && !g.non_enum.contains(*k)).map(|(k, v)| (k.clone(), v.clone())).collect()
            };
            if let JsVal::Obj(o) = &target {
                for (k, dv) in entries {
                    if let JsVal::Obj(d) = dv { apply_prop_descriptor(o, &k, &d); }
                }
            }
            Ok(target)
        }));
        op.props.insert("getOwnPropertyDescriptors".into(), nf(|c, _, a| {
            let out = make_obj_ctx(c);
            let Some(target) = a.first() else { return Ok(JsVal::Obj(out)) };
            let keys = own_keys_of(c, target)?;
            for k in keys {
                let desc = get_own_prop_desc(c, target, &k)?;
                if !matches!(desc, JsVal::Undef) {
                    if let JsVal::Symbol(sid, _) = k {
                        out.borrow_mut().sym_props.insert(sid, desc);
                    } else {
                        out.borrow_mut().props.insert(k.to_str_val(), desc);
                    }
                }
            }
            Ok(JsVal::Obj(out))
        }));
        op.props.insert("is".into(), nf(|_, _, a| {
            let x = a.first().unwrap_or(&JsVal::Undef);
            let y = a.get(1).unwrap_or(&JsVal::Undef);
            let same = match (x, y) {
                (JsVal::Num(a), JsVal::Num(b)) => (a.is_nan() && b.is_nan()) || a.to_bits() == b.to_bits(),
                _ => strict_eq(x, y),
            };
            Ok(JsVal::Bool(same))
        }));
        op.props.insert("hasOwn".into(), nf(|_, _, a| match (a.first(), a.get(1)) {
            (Some(JsVal::Obj(o)), Some(JsVal::Symbol(sid, _))) => Ok(JsVal::Bool(o.borrow().sym_props.contains_key(sid))),
            (Some(JsVal::Obj(o)), Some(k)) => Ok(JsVal::Bool(o.borrow().props.contains_key(&k.to_str_val()))),
            (Some(JsVal::Arr(ar)), Some(k)) => {
                let ks = k.to_str_val();
                let g = ar.borrow();
                Ok(JsVal::Bool(ks == "length" || ks.parse::<usize>().is_ok_and(|i| i < g.elems.len()) || g.get_prop(&ks).is_some()))
            }
            _ => Ok(JsVal::Bool(false)),
        }));
        op.props.insert("getPrototypeOf".into(), nf(|c, _, a| match a.first() {
            Some(JsVal::Proxy(p)) => proxy_get_proto(c, p),
            Some(v) => Ok(proto_of_val(c, v)?.map(JsVal::Obj).unwrap_or(JsVal::Null)),
            None => Ok(JsVal::Null),
        }));
        op.props.insert("setPrototypeOf".into(), nf(|c, _, a| {
            let (Some(target), Some(proto_val)) = (a.first().cloned(), a.get(1).cloned()) else {
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Object.setPrototypeOf called on null or undefined")));
            };
            let new_proto = match &proto_val {
                JsVal::Obj(p) => Some(p.clone()),
                JsVal::Null => None,
                _ => return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Object prototype may only be an Object or null"))),
            };
            match &target {
                JsVal::Proxy(pr) => {
                    let ok = proxy_set_proto(c, pr, proto_val)?;
                    if !ok { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "setPrototypeOf trap returned falsish"))); }
                    Ok(target)
                }
                JsVal::Obj(o) => { set_proto_checked(o, new_proto)?; Ok(target) }
                _ => Ok(target),
            }
        }));
        op.props.insert("getOwnPropertyDescriptor".into(), nf(|c, _, a| {
            let (Some(target), Some(k)) = (a.first(), a.get(1)) else { return Ok(JsVal::Undef) };
            get_own_prop_desc(c, target, k)
        }));
        op.props.insert("defineProperty".into(), nf(|c, _, a| {
            let (Some(target), Some(k), Some(JsVal::Obj(desc))) = (a.first().cloned(), a.get(1), a.get(2)) else {
                return Ok(JsVal::Undef);
            };
            match (&target, k) {
                (JsVal::Obj(o), JsVal::Symbol(sid, _)) => {
                    if let Some(v) = desc.borrow().props.get("value") {
                        o.borrow_mut().sym_props.insert(*sid, v.clone());
                    }
                    Ok(target)
                }
                (JsVal::Obj(o), key) => {
                    apply_prop_descriptor(o, &key.to_str_val(), desc);
                    Ok(target)
                }
                (JsVal::Arr(ar), JsVal::Symbol(sid, _)) => {
                    if let Some(v) = desc.borrow().props.get("value") {
                        ar.borrow_mut().set_sym(*sid, v.clone());
                    }
                    Ok(target)
                }
                (JsVal::Arr(ar), key) => {
                    if let Some(v) = desc.borrow().props.get("value") {
                        ar.borrow_mut().set_prop(key.to_str_val(), v.clone());
                    }
                    Ok(target)
                }
                _ => { let _ = c; Ok(target) }
            }
        }));
    }
    global.borrow_mut().define("Object".into(), JsVal::Class(object_cls), false);

    let array_cls = make_native_class(Some("Array"), protos.array_proto.clone(), fn_proto, |c, _, a| {
        if a.len() == 1 {
            if let JsVal::Num(n) = a[0] {
                if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= 1_000_000.0 {
                    return Ok(js_arr(vec![JsVal::Undef; n as usize]));
                }
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Invalid array length")));
            }
        }
        Ok(js_arr(a))
    });
    array_cls.statics.borrow_mut().props.insert("isArray".into(), nf(|_, _, a| Ok(JsVal::Bool(match a.first() {
        Some(JsVal::Arr(_)) => true,
        Some(JsVal::Proxy(p)) => matches!(p.borrow().target, JsVal::Arr(_)),
        _ => false,
    }))));
    array_cls.statics.borrow_mut().props.insert("from".into(), nf(|c, _, a| {
        let mut items = iter_or_array_like_ctx(c, a.first().unwrap_or(&JsVal::Undef))?;
        if let Some(map_fn) = a.get(1) {
            if matches!(map_fn, JsVal::Func(_) | JsVal::Class(_)) {
                let this_arg = a.get(2).cloned().unwrap_or(JsVal::Undef);
                for (i, item) in items.iter_mut().enumerate() { *item = call_val(c, map_fn, this_arg.clone(), vec![item.clone(), JsVal::Num(i as f64)])?; }
            }
        }
        Ok(js_arr(items))
    }));
    array_cls.statics.borrow_mut().props.insert("of".into(), nf(|_, _, a| Ok(js_arr(a))));
    global.borrow_mut().define("Array".into(), JsVal::Class(array_cls), false);

    let string_cls = make_native_class(None, protos.string_proto.clone(), fn_proto, |_, _, a| {
        Ok(JsVal::Str(a.first().map(JsVal::to_str_val).unwrap_or_default()))
    });
    string_cls.statics.borrow_mut().props.insert("fromCharCode".into(), nf(|_, _, a| {
        let units: Vec<u16> = a.iter().map(|v| (v.to_num() as i64 & 0xFFFF) as u16).collect();
        Ok(JsVal::Str(String::from_utf16_lossy(&units)))
    }));
    string_cls.statics.borrow_mut().props.insert("fromCodePoint".into(), nf(|c, _, a| {
        let mut out = String::new();
        for v in &a {
            let n = v.to_num();
            if !n.is_finite() || n.fract() != 0.0 || n < 0.0 || n > 0x10_FFFF as f64 {
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Invalid code point")));
            }
            let ch = char::from_u32(n as u32).ok_or_else(|| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Invalid code point")))?;
            out.push(ch);
        }
        Ok(JsVal::Str(out))
    }));
    string_cls.statics.borrow_mut().props.insert("raw".into(), nf(|c, _, a| {
        let Some(tmpl) = a.first() else { return Ok(JsVal::Str(String::new())) };
        let raw_v = get_prop(c, tmpl, "raw")?;
        let parts = iter_or_array_like_ctx(c, &raw_v)?;
        let mut out = String::new();
        for (i, p) in parts.iter().enumerate() {
            out.push_str(&p.to_str_val());
            if i + 1 < parts.len() {
                if let Some(sub) = a.get(i + 1) {
                    out.push_str(&sub.to_str_val());
                }
            }
        }
        Ok(JsVal::Str(out))
    }));
    global.borrow_mut().define("String".into(), JsVal::Class(string_cls), false);

    let bool_cls = make_native_class(None, protos.boolean_proto.clone(), fn_proto, |_, _, a| {
        Ok(JsVal::Bool(a.first().is_some_and(JsVal::is_truthy)))
    });
    global.borrow_mut().define("Boolean".into(), JsVal::Class(bool_cls), false);

    let num_cls = make_native_class(None, protos.number_proto.clone(), fn_proto, |_, _, a| {
        Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num)))
    });
    {
        let mut np = num_cls.statics.borrow_mut();
        np.props.insert("MAX_SAFE_INTEGER".into(), JsVal::Num(9_007_199_254_740_991.0));
        np.props.insert("MIN_SAFE_INTEGER".into(), JsVal::Num(-9_007_199_254_740_991.0));
        np.props.insert("NaN".into(), JsVal::Num(f64::NAN));
        np.props.insert("POSITIVE_INFINITY".into(), JsVal::Num(f64::INFINITY));
        np.props.insert("isNaN".into(), nf(|_, _, a| Ok(JsVal::Bool(matches!(a.first(), Some(JsVal::Num(n)) if n.is_nan())))));
        np.props.insert("isFinite".into(), nf(|_, _, a| Ok(JsVal::Bool(matches!(a.first(), Some(JsVal::Num(n)) if n.is_finite())))));
        np.props.insert("isInteger".into(), nf(|_, _, a| Ok(JsVal::Bool(matches!(a.first(), Some(JsVal::Num(n)) if n.is_finite() && n.fract() == 0.0)))));
        np.props.insert("parseInt".into(), nf(|_, _, a| Ok(JsVal::Num(js_parse_int(&a)))));
        np.props.insert("parseFloat".into(), nf(|_, _, a| Ok(JsVal::Num(js_parse_float(&a)))));
    }
    global.borrow_mut().define("Number".into(), JsVal::Class(num_cls), false);

    // BigInt (callable only; not constructible with `new`)
    let bigint_cls = make_native_class(None, protos.bigint_proto.clone(), fn_proto, |c, _, a| {
        let v = a.first().unwrap_or(&JsVal::Undef);
        let n = match v {
            JsVal::BigInt(x) => *x,
            JsVal::Bool(b) => if *b { 1 } else { 0 },
            JsVal::Num(x) => {
                if !x.is_finite() || x.fract() != 0.0 {
                    return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Cannot convert non-integer to BigInt")));
                }
                *x as i128
            }
            JsVal::Str(s) => parse_bigint_str(s).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "SyntaxError", &e)))?,
            _ => return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Cannot convert value to BigInt"))),
        };
        Ok(JsVal::BigInt(n))
    });
    bigint_cls.statics.borrow_mut().props.insert("__madify_non_ctor".into(), JsVal::Bool(true));
    bigint_cls.statics.borrow_mut().props.insert("asIntN".into(), nf(|_, _, a| {
        let bits = a.first().map_or(0, |v| v.to_num().max(0.0).min(128.0) as u32);
        let val = match a.get(1) { Some(JsVal::BigInt(x)) => *x, _ => 0 };
        if bits == 0 { return Ok(JsVal::BigInt(0)); }
        if bits >= 128 { return Ok(JsVal::BigInt(val)); }
        let shift = 128 - bits;
        Ok(JsVal::BigInt((val << shift) >> shift))
    }));
    bigint_cls.statics.borrow_mut().props.insert("asUintN".into(), nf(|_, _, a| {
        let bits = a.first().map_or(0, |v| v.to_num().max(0.0).min(128.0) as u32);
        let val = match a.get(1) { Some(JsVal::BigInt(x)) => *x as u128, _ => 0 };
        if bits == 0 { return Ok(JsVal::BigInt(0)); }
        if bits >= 128 { return Ok(JsVal::BigInt(val as i128)); }
        let mask = (1u128 << bits) - 1;
        Ok(JsVal::BigInt((val & mask) as i128))
    }));
    global.borrow_mut().define("BigInt".into(), JsVal::Class(bigint_cls), false);

    // Symbol (callable only; not constructible with `new`)
    let sym_cls = make_native_class(None, protos.symbol_proto.clone(), fn_proto, |_, _, a| {
        let id = SYM_SEQ.fetch_add(1, Ordering::Relaxed);
        let desc = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val);
        Ok(JsVal::Symbol(id, desc))
    });
    {
        let mut sp = sym_cls.statics.borrow_mut();
        sp.props.insert("__madify_non_ctor".into(), JsVal::Bool(true));
        sp.props.insert("iterator".into(), JsVal::Symbol(SYM_ITERATOR, Some("Symbol.iterator".into())));
        sp.props.insert("toStringTag".into(), JsVal::Symbol(SYM_TO_STRING_TAG, Some("Symbol.toStringTag".into())));
        sp.props.insert("hasInstance".into(), JsVal::Symbol(SYM_HAS_INSTANCE, Some("Symbol.hasInstance".into())));
        sp.props.insert("asyncIterator".into(), JsVal::Symbol(SYM_ASYNC_ITERATOR, Some("Symbol.asyncIterator".into())));
        sp.props.insert("species".into(), JsVal::Symbol(SYM_SPECIES, Some("Symbol.species".into())));
        sp.props.insert("toPrimitive".into(), JsVal::Symbol(SYM_TO_PRIMITIVE, Some("Symbol.toPrimitive".into())));
        sp.props.insert("for".into(), nf(|c, _, a| {
            let key = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let id = if let Some(&existing) = c.sym_registry.get(&key) {
                existing
            } else {
                let nid = SYM_SEQ.fetch_add(1, Ordering::Relaxed);
                c.sym_registry.insert(key.clone(), nid);
                nid
            };
            Ok(JsVal::Symbol(id, Some(key)))
        }));
        sp.props.insert("keyFor".into(), nf(|c, _, a| {
            let Some(JsVal::Symbol(id, _)) = a.first() else { return Ok(JsVal::Undef) };
            Ok(c.sym_registry.iter().find(|(_, &v)| v == *id).map(|(k, _)| JsVal::Str(k.clone())).unwrap_or(JsVal::Undef))
        }));
    }
    global.borrow_mut().define("Symbol".into(), JsVal::Class(sym_cls), false);

    let date_proto = protos.date_proto.clone();
    let date_cls = make_native_class(None, date_proto.clone(), fn_proto, move |_, _, a| {
        let ms = match a.len() {
            0 => now_ms() as f64,
            1 => match &a[0] {
                JsVal::Num(n) => *n,
                JsVal::Str(s) => parse_date_str(s),
                JsVal::Obj(o) => o.borrow().props.get("__madify_date_ms").map_or_else(|| a[0].to_num(), JsVal::to_num),
                other => other.to_num(),
            },
            _ => {
                let y = a[0].to_num();
                let m = a[1].to_num();
                let d = a.get(2).map_or(1.0, JsVal::to_num);
                let h = a.get(3).map_or(0.0, JsVal::to_num);
                let min = a.get(4).map_or(0.0, JsVal::to_num);
                let sec = a.get(5).map_or(0.0, JsVal::to_num);
                let ms_a = a.get(6).map_or(0.0, JsVal::to_num);
                if [y, m, d, h, min, sec, ms_a].iter().any(|x| !x.is_finite()) {
                    f64::NAN
                } else {
                    let yi = y as i64;
                    let mi = m as i64;
                    let year = yi + mi.div_euclid(12);
                    let month = (mi.rem_euclid(12) + 1) as u32;
                    let days = days_from_civil(year, month, 1) + (d as i64 - 1);
                    (days * 86_400_000 + h as i64 * 3_600_000 + min as i64 * 60_000 + sec as i64 * 1_000 + ms_a as i64) as f64
                }
            }
        };
        Ok(make_date_obj(ms, date_proto.clone()))
    });
    date_cls.statics.borrow_mut().props.insert("now".into(), nf(|_, _, _| Ok(JsVal::Num(now_ms() as f64))));
    date_cls.statics.borrow_mut().props.insert("parse".into(), nf(|_, _, a| {
        Ok(JsVal::Num(parse_date_str(&a.first().map(JsVal::to_str_val).unwrap_or_default())))
    }));
    date_cls.statics.borrow_mut().props.insert("UTC".into(), nf(|_, _, a| {
        let Some(y) = a.first().map(JsVal::to_num) else { return Ok(JsVal::Num(f64::NAN)) };
        let m = a.get(1).map_or(0.0, JsVal::to_num);
        let d = a.get(2).map_or(1.0, JsVal::to_num);
        let h = a.get(3).map_or(0.0, JsVal::to_num);
        let min = a.get(4).map_or(0.0, JsVal::to_num);
        let sec = a.get(5).map_or(0.0, JsVal::to_num);
        let ms_a = a.get(6).map_or(0.0, JsVal::to_num);
        if [y, m, d, h, min, sec, ms_a].iter().any(|x| !x.is_finite()) { return Ok(JsVal::Num(f64::NAN)); }
        let yi = if (0.0..=99.0).contains(&y) { 1900 + y as i64 } else { y as i64 };
        let mi = m as i64;
        let year = yi + mi.div_euclid(12);
        let month = (mi.rem_euclid(12) + 1) as u32;
        let days = days_from_civil(year, month, 1) + (d as i64 - 1);
        Ok(JsVal::Num((days * 86_400_000 + h as i64 * 3_600_000 + min as i64 * 60_000 + sec as i64 * 1_000 + ms_a as i64) as f64))
    }));
    global.borrow_mut().define("Date".into(), JsVal::Class(date_cls), false);

    let err_proto = protos.error_proto.clone();
    let mut err_base_statics = None;
    for err_name in ["Error", "TypeError", "RangeError", "SyntaxError", "ReferenceError", "URIError", "AggregateError"] {
        let proto = if err_name == "Error" { err_proto.clone() } else {
            let p = JsObject::with_proto(err_proto.clone());
            set_non_enum(&p, "name", JsVal::Str(err_name.into()));
            p
        };
        let proto_c = proto.clone();
        let en = err_name.to_string();
        let cls = make_native_class(None, proto, fn_proto, move |c, this, a| {
            let o = match this { JsVal::Obj(o) => o, _ => JsObject::with_proto(proto_c.clone()) };
            if en == "AggregateError" {
                let errs = match a.first() {
                    Some(v) => iter_or_array_like_ctx(c, v).unwrap_or_default(),
                    None => Vec::new(),
                };
                let msg = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_default();
                let mut g = o.borrow_mut();
                g.props.insert("__madify_err_kind".into(), JsVal::Str(en.clone()));
                g.props.entry("name".into()).or_insert_with(|| JsVal::Str(en.clone()));
                g.props.insert("message".into(), JsVal::Str(msg));
                g.props.insert("errors".into(), js_arr(errs));
                g.non_enum.insert("name".into());
                g.non_enum.insert("message".into());
                drop(g);
                return Ok(JsVal::Obj(o));
            }
            let msg = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_default();
            {
                let mut g = o.borrow_mut();
                g.props.insert("__madify_err_kind".into(), JsVal::Str(en.clone()));
                g.props.entry("name".into()).or_insert_with(|| JsVal::Str(en.clone()));
                g.props.insert("message".into(), JsVal::Str(msg));
                g.non_enum.insert("name".into());
                g.non_enum.insert("message".into());
            }
            Ok(JsVal::Obj(o))
        });
        if err_name == "Error" {
            err_base_statics = Some(cls.statics.clone());
        } else if let Some(ref base_st) = err_base_statics {
            cls.statics.borrow_mut().proto = Some(base_st.clone());
        }
        cls.statics.borrow_mut().props.insert("__madify_err_class".into(), JsVal::Str(err_name.into()));
        global.borrow_mut().define(err_name.into(), JsVal::Class(cls), false);
    }
    let dom_exc_proto = JsObject::with_proto(err_proto.clone());
    let dom_exc_c = dom_exc_proto.clone();
    let dom_exc_cls = make_native_class(None, dom_exc_proto, fn_proto, move |_, this, a| {
        let o = match this { JsVal::Obj(o) => o, _ => JsObject::with_proto(dom_exc_c.clone()) };
        let msg = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_default();
        let name = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_else(|| "Error".into());
        let mut g = o.borrow_mut();
        g.props.insert("__madify_err_kind".into(), JsVal::Str("DOMException".into()));
        g.props.insert("name".into(), JsVal::Str(name));
        g.props.insert("message".into(), JsVal::Str(msg));
        drop(g);
        Ok(JsVal::Obj(o))
    });
    if let Some(ref base_st) = err_base_statics { dom_exc_cls.statics.borrow_mut().proto = Some(base_st.clone()); }
    global.borrow_mut().define("DOMException".into(), JsVal::Class(dom_exc_cls), false);

    global.borrow_mut().define("NaN".into(), JsVal::Num(f64::NAN), true);
    global.borrow_mut().define("Infinity".into(), JsVal::Num(f64::INFINITY), true);
    global.borrow_mut().define("parseInt".into(), nf(|_, _, a| Ok(JsVal::Num(js_parse_int(&a)))), false);
    global.borrow_mut().define("parseFloat".into(), nf(|_, _, a| Ok(JsVal::Num(js_parse_float(&a)))), false);
    global.borrow_mut().define("isNaN".into(), nf(|_, _, a| Ok(JsVal::Bool(a.first().map_or(true, |v| v.to_num().is_nan())))), false);
    global.borrow_mut().define("isFinite".into(), nf(|_, _, a| Ok(JsVal::Bool(a.first().is_some_and(|v| v.to_num().is_finite())))), false);
    global.borrow_mut().define("encodeURI".into(), nf(|_, _, a| Ok(JsVal::Str(encode_uri(&a.first().map(JsVal::to_str_val).unwrap_or_default())))), false);
    global.borrow_mut().define("decodeURI".into(), nf(|_, _, a| Ok(JsVal::Str(decode_uri(&a.first().map(JsVal::to_str_val).unwrap_or_default())))), false);
    global.borrow_mut().define("encodeURIComponent".into(), nf(|_, _, a| Ok(JsVal::Str(encode_uri_component(&a.first().map(JsVal::to_str_val).unwrap_or_default())))), false);
    global.borrow_mut().define("decodeURIComponent".into(), nf(|_, _, a| Ok(JsVal::Str(percent_decode(&a.first().map(JsVal::to_str_val).unwrap_or_default())))), false);
    global.borrow_mut().define("btoa".into(), nf(|c, _, a| {
        let s = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let mut bytes = Vec::with_capacity(s.len());
        for ch in s.chars() {
            let code = ch as u32;
            if code > 0xFF {
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "InvalidCharacterError", "btoa: string contains characters outside Latin-1 range")));
            }
            bytes.push(code as u8);
        }
        Ok(JsVal::Str(b64_encode(&bytes)))
    }), false);
    global.borrow_mut().define("atob".into(), nf(|c, _, a| {
        let bytes = b64_decode(&a.first().map(JsVal::to_str_val).unwrap_or_default())
            .ok_or_else(|| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "InvalidCharacterError", "atob: invalid base64 string")))?;
        Ok(JsVal::Str(bytes.into_iter().map(|b| b as char).collect()))
    }), false);
    global.borrow_mut().define("structuredClone".into(), nf(|_, _, a| Ok(JsVal::from_json(&a.first().map(JsVal::to_json).unwrap_or(Value::Null)))), false);

    // Timers & microtasks
    global.borrow_mut().define("queueMicrotask".into(), nf(|c, _, a| {
        if let Some(cb) = a.into_iter().next() {
            c.microtasks.push_back(Microtask::Call { func: cb, this: JsVal::Undef, args: Vec::new(), next: None });
        }
        Ok(JsVal::Undef)
    }), false);
    global.borrow_mut().define("setTimeout".into(), nf(|c, _, a| {
        let Some(cb) = a.first().cloned() else { return Ok(JsVal::Num(0.0)) };
        let delay = a.get(1).map_or(0.0, JsVal::to_num).max(0.0) as u64;
        let args = if a.len() > 2 { a[2..].to_vec() } else { Vec::new() };
        let id = c.next_timer_id;
        c.next_timer_id += 1;
        c.timers.insert(id, JsTimer { due: Instant::now() + Duration::from_millis(delay), interval_ms: None, cb, args });
        Ok(JsVal::Num(id as f64))
    }), false);
    global.borrow_mut().define("setInterval".into(), nf(|c, _, a| {
        let Some(cb) = a.first().cloned() else { return Ok(JsVal::Num(0.0)) };
        let delay = a.get(1).map_or(10.0, JsVal::to_num).max(4.0) as u64;
        let args = if a.len() > 2 { a[2..].to_vec() } else { Vec::new() };
        let id = c.next_timer_id;
        c.next_timer_id += 1;
        c.timers.insert(id, JsTimer { due: Instant::now() + Duration::from_millis(delay), interval_ms: Some(delay), cb, args });
        Ok(JsVal::Num(id as f64))
    }), false);
    global.borrow_mut().define("requestAnimationFrame".into(), nf(|c, _, a| {
        let Some(cb) = a.first().cloned() else { return Ok(JsVal::Num(0.0)) };
        let id = c.next_timer_id;
        c.next_timer_id += 1;
        let ts = c.start_instant.elapsed().as_secs_f64() * 1000.0;
        c.timers.insert(id, JsTimer { due: Instant::now() + Duration::from_millis(16), interval_ms: None, cb, args: vec![JsVal::Num(ts)] });
        Ok(JsVal::Num(id as f64))
    }), false);
    global.borrow_mut().define("requestIdleCallback".into(), nf(|c, _, a| {
        let Some(cb) = a.first().cloned() else { return Ok(JsVal::Num(0.0)) };
        let id = c.next_timer_id;
        c.next_timer_id += 1;
        let deadline = make_obj_ctx(c);
        deadline.borrow_mut().props.insert("didTimeout".into(), JsVal::Bool(false));
        deadline.borrow_mut().props.insert("timeRemaining".into(), nf(|_, _, _| Ok(JsVal::Num(50.0))));
        c.timers.insert(id, JsTimer { due: Instant::now() + Duration::from_millis(16), interval_ms: None, cb, args: vec![JsVal::Obj(deadline)] });
        Ok(JsVal::Num(id as f64))
    }), false);
    for clr in ["clearTimeout", "clearInterval", "cancelAnimationFrame", "cancelIdleCallback"] {
        global.borrow_mut().define(clr.into(), nf(|c, _, a| {
            if let Some(id) = a.first().map(JsVal::to_num).filter(|n| n.is_finite() && *n > 0.0) {
                c.timers.remove(&(id as u64));
            }
            Ok(JsVal::Undef)
        }), false);
    }

    // Real Promise constructor + statics
    let prom_cls = make_native_class(Some("Promise"), protos.promise_proto.clone(), fn_proto, |c, _, a| {
        let p = c.new_promise();
        if let Some(exec) = a.first() {
            let p1 = p.clone();
            let p2 = p.clone();
            let res_fn = nf(move |c2, _, ra| { c2.resolve_promise(&p1, ra.into_iter().next().unwrap_or(JsVal::Undef)); Ok(JsVal::Undef) });
            let rej_fn = nf(move |c2, _, ra| { c2.reject_promise(&p2, ra.into_iter().next().unwrap_or(JsVal::Undef)); Ok(JsVal::Undef) });
            if let Err(e) = call_val(c, exec, JsVal::Undef, vec![res_fn, rej_fn]) {
                let err = e.to_js_with_proto(&c.protos.error_proto);
                c.reject_promise(&p, err);
            }
        }
        Ok(JsVal::Promise(p))
    });
    {
        let mut sp = prom_cls.statics.borrow_mut();
        sp.props.insert("resolve".into(), nf(|c, _, a| {
            let v = a.into_iter().next().unwrap_or(JsVal::Undef);
            if let JsVal::Promise(p) = v { return Ok(JsVal::Promise(p)); }
            let p = c.new_promise();
            c.resolve_promise(&p, v);
            Ok(JsVal::Promise(p))
        }));
        sp.props.insert("reject".into(), nf(|c, _, a| {
            let p = c.new_promise();
            c.reject_promise(&p, a.into_iter().next().unwrap_or(JsVal::Undef));
            Ok(JsVal::Promise(p))
        }));
        sp.props.insert("all".into(), nf(|c, _, a| {
            let out_p = c.new_promise();
            let items = match iter_to_vec_ctx(c, a.first().unwrap_or(&JsVal::Undef)) {
                Ok(v) => v,
                Err(e) => {
                    let err = e.to_js_with_proto(&c.protos.error_proto);
                    c.reject_promise(&out_p, err);
                    return Ok(JsVal::Promise(out_p));
                }
            };
            if items.is_empty() { c.resolve_promise(&out_p, js_arr_empty()); return Ok(JsVal::Promise(out_p)); }
            let results = Rc::new(RefCell::new(vec![JsVal::Undef; items.len()]));
            let rem = Rc::new(RefCell::new(items.len()));
            for (i, it) in items.into_iter().enumerate() {
                let pr = match it { JsVal::Promise(p) => p, other => { let p = c.new_promise(); c.resolve_promise(&p, other); p } };
                let r1 = results.clone(); let rm = rem.clone(); let op1 = out_p.clone(); let op2 = out_p.clone();
                let on_f = nf(move |c2, _, ra| {
                    r1.borrow_mut()[i] = ra.into_iter().next().unwrap_or(JsVal::Undef);
                    let mut left = rm.borrow_mut();
                    *left -= 1;
                    if *left == 0 { c2.resolve_promise(&op1, js_arr(r1.borrow().clone())); }
                    Ok(JsVal::Undef)
                });
                let on_r = nf(move |c2, _, ra| { c2.reject_promise(&op2, ra.into_iter().next().unwrap_or(JsVal::Undef)); Ok(JsVal::Undef) });
                c.promise_then(&pr, Some(on_f), Some(on_r));
            }
            Ok(JsVal::Promise(out_p))
        }));
        sp.props.insert("allSettled".into(), nf(|c, _, a| {
            let out_p = c.new_promise();
            let items = match iter_to_vec_ctx(c, a.first().unwrap_or(&JsVal::Undef)) {
                Ok(v) => v,
                Err(e) => {
                    let err = e.to_js_with_proto(&c.protos.error_proto);
                    c.reject_promise(&out_p, err);
                    return Ok(JsVal::Promise(out_p));
                }
            };
            if items.is_empty() { c.resolve_promise(&out_p, js_arr_empty()); return Ok(JsVal::Promise(out_p)); }
            let results = Rc::new(RefCell::new(vec![JsVal::Undef; items.len()]));
            let rem = Rc::new(RefCell::new(items.len()));
            for (i, it) in items.into_iter().enumerate() {
                let pr = match it { JsVal::Promise(p) => p, other => { let p = c.new_promise(); c.resolve_promise(&p, other); p } };
                let r1 = results.clone(); let rm1 = rem.clone(); let op1 = out_p.clone();
                let r2 = results.clone(); let rm2 = rem.clone(); let op2 = out_p.clone();
                let on_f = nf(move |c2, _, ra| {
                    let o = make_obj_ctx(c2);
                    o.borrow_mut().props.insert("status".into(), JsVal::Str("fulfilled".into()));
                    o.borrow_mut().props.insert("value".into(), ra.into_iter().next().unwrap_or(JsVal::Undef));
                    r1.borrow_mut()[i] = JsVal::Obj(o);
                    let mut left = rm1.borrow_mut(); *left -= 1;
                    if *left == 0 { c2.resolve_promise(&op1, js_arr(r1.borrow().clone())); }
                    Ok(JsVal::Undef)
                });
                let on_r = nf(move |c2, _, ra| {
                    let o = make_obj_ctx(c2);
                    o.borrow_mut().props.insert("status".into(), JsVal::Str("rejected".into()));
                    o.borrow_mut().props.insert("reason".into(), ra.into_iter().next().unwrap_or(JsVal::Undef));
                    r2.borrow_mut()[i] = JsVal::Obj(o);
                    let mut left = rm2.borrow_mut(); *left -= 1;
                    if *left == 0 { c2.resolve_promise(&op2, js_arr(r2.borrow().clone())); }
                    Ok(JsVal::Undef)
                });
                c.promise_then(&pr, Some(on_f), Some(on_r));
            }
            Ok(JsVal::Promise(out_p))
        }));
        sp.props.insert("race".into(), nf(|c, _, a| {
            let out_p = c.new_promise();
            let items = match iter_to_vec_ctx(c, a.first().unwrap_or(&JsVal::Undef)) {
                Ok(v) => v,
                Err(e) => {
                    let err = e.to_js_with_proto(&c.protos.error_proto);
                    c.reject_promise(&out_p, err);
                    return Ok(JsVal::Promise(out_p));
                }
            };
            for it in items {
                let pr = match it { JsVal::Promise(p) => p, other => { let p = c.new_promise(); c.resolve_promise(&p, other); p } };
                let op1 = out_p.clone(); let op2 = out_p.clone();
                c.promise_then(
                    &pr,
                    Some(nf(move |c2, _, ra| { c2.resolve_promise(&op1, ra.into_iter().next().unwrap_or(JsVal::Undef)); Ok(JsVal::Undef) })),
                    Some(nf(move |c2, _, ra| { c2.reject_promise(&op2, ra.into_iter().next().unwrap_or(JsVal::Undef)); Ok(JsVal::Undef) })),
                );
            }
            Ok(JsVal::Promise(out_p))
        }));
        sp.props.insert("any".into(), nf(|c, _, a| {
            let out_p = c.new_promise();
            let items = match iter_to_vec_ctx(c, a.first().unwrap_or(&JsVal::Undef)) {
                Ok(v) => v,
                Err(e) => {
                    let err = e.to_js_with_proto(&c.protos.error_proto);
                    c.reject_promise(&out_p, err);
                    return Ok(JsVal::Promise(out_p));
                }
            };
            if items.is_empty() {
                let agg = make_error_obj_with_proto(c.protos.error_proto.clone(), "AggregateError", "All promises were rejected");
                if let JsVal::Obj(o) = &agg { o.borrow_mut().props.insert("errors".into(), js_arr_empty()); }
                c.reject_promise(&out_p, agg);
                return Ok(JsVal::Promise(out_p));
            }
            let errors = Rc::new(RefCell::new(vec![JsVal::Undef; items.len()]));
            let rem = Rc::new(RefCell::new(items.len()));
            for (i, it) in items.into_iter().enumerate() {
                let pr = match it { JsVal::Promise(p) => p, other => { let p = c.new_promise(); c.resolve_promise(&p, other); p } };
                let op1 = out_p.clone(); let op2 = out_p.clone();
                let errs = errors.clone(); let rm = rem.clone();
                c.promise_then(
                    &pr,
                    Some(nf(move |c2, _, ra| { c2.resolve_promise(&op1, ra.into_iter().next().unwrap_or(JsVal::Undef)); Ok(JsVal::Undef) })),
                    Some(nf(move |c2, _, ra| {
                        errs.borrow_mut()[i] = ra.into_iter().next().unwrap_or(JsVal::Undef);
                        let mut left = rm.borrow_mut();
                        *left -= 1;
                        if *left == 0 {
                            let agg = make_error_obj_with_proto(c2.protos.error_proto.clone(), "AggregateError", "All promises were rejected");
                            if let JsVal::Obj(o) = &agg { o.borrow_mut().props.insert("errors".into(), js_arr(errs.borrow().clone())); }
                            c2.reject_promise(&op2, agg);
                        }
                        Ok(JsVal::Undef)
                    })),
                );
            }
            Ok(JsVal::Promise(out_p))
        }));
        sp.props.insert("withResolvers".into(), nf(|c, _, _| {
            let p = c.new_promise();
            let p1 = p.clone();
            let p2 = p.clone();
            let o = make_obj_ctx(c);
            let mut og = o.borrow_mut();
            og.props.insert("promise".into(), JsVal::Promise(p));
            og.props.insert("resolve".into(), nf(move |c2, _, ra| {
                c2.resolve_promise(&p1, ra.into_iter().next().unwrap_or(JsVal::Undef));
                Ok(JsVal::Undef)
            }));
            og.props.insert("reject".into(), nf(move |c2, _, ra| {
                c2.reject_promise(&p2, ra.into_iter().next().unwrap_or(JsVal::Undef));
                Ok(JsVal::Undef)
            }));
            drop(og);
            Ok(JsVal::Obj(o))
        }));
    }
    global.borrow_mut().define("Promise".into(), JsVal::Class(prom_cls), false);

    // RegExp, Map, Set, WeakMap, WeakSet, Proxy, Reflect, Headers, URL, URLSearchParams
    let regex_cls = make_native_class(Some("RegExp"), protos.regexp_proto.clone(), fn_proto, |c, _, a| {
        let (pat, src_flags) = match a.first() {
            Some(JsVal::RegExp(r)) => { let g = r.borrow(); (g.inner.pattern.clone(), Some(g.inner.flags.as_string())) }
            Some(v) => (v.to_str_val(), None),
            None => (String::new(), None),
        };
        let flags_s = match a.get(1) {
            Some(v) if !matches!(v, JsVal::Undef) => v.to_str_val(),
            _ => src_flags.unwrap_or_default(),
        };
        let flags = RegexFlags::parse(&flags_s).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "SyntaxError", &e)))?;
        let re = JsRegex::compile(&pat, flags).map_err(|e| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "SyntaxError", &e)))?;
        Ok(JsVal::RegExp(Rc::new(RefCell::new(JsRegExp { inner: re, last_index: 0 }))))
    });
    global.borrow_mut().define("RegExp".into(), JsVal::Class(regex_cls), false);

    let map_cls = make_native_class(Some("Map"), protos.map_proto.clone(), fn_proto, |c, _, a| {
        let mut entries = Vec::new();
        if let Some(src) = a.first().filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)) {
            for it in iter_to_vec_ctx(c, src)? {
                let p = iter_to_vec_ctx(c, &it)?;
                entries.push((p.first().cloned().unwrap_or(JsVal::Undef), p.get(1).cloned().unwrap_or(JsVal::Undef)));
            }
        }
        Ok(JsVal::Map(Rc::new(RefCell::new(entries))))
    });
    global.borrow_mut().define("Map".into(), JsVal::Class(map_cls), false);

    let set_cls = make_native_class(Some("Set"), protos.set_proto.clone(), fn_proto, |c, _, a| {
        let mut items = Vec::new();
        if let Some(init) = a.first().filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)) {
            for v in iter_to_vec_ctx(c, init)? {
                if !items.iter().any(|x| same_value_zero(x, &v)) { items.push(v); }
            }
        }
        Ok(JsVal::Set(Rc::new(RefCell::new(items))))
    });
    global.borrow_mut().define("Set".into(), JsVal::Class(set_cls), false);

    let wm_cls = make_native_class(Some("WeakMap"), protos.weak_map_proto.clone(), fn_proto, |c, _, a| {
        let mut map: Vec<(WeakKey, JsVal)> = Vec::new();
        if let Some(src) = a.first().filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)) {
            for it in iter_to_vec_ctx(c, src)? {
                let pair = iter_to_vec_ctx(c, &it)?;
                if let Some(k) = pair.first().and_then(weak_key_of) {
                    let v = pair.get(1).cloned().unwrap_or(JsVal::Undef);
                    if let Some((_, slot)) = map.iter_mut().find(|(ek, _)| ek.same(&k)) { *slot = v; } else { map.push((k, v)); }
                } else {
                    return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Invalid value used as weak map key")));
                }
            }
        }
        let o = JsObject::with_proto(c.protos.weak_map_proto.clone());
        o.borrow_mut().weak_map = Some(Rc::new(RefCell::new(map)));
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("WeakMap".into(), JsVal::Class(wm_cls), false);

    let ws_cls = make_native_class(Some("WeakSet"), protos.weak_set_proto.clone(), fn_proto, |c, _, a| {
        let mut set: Vec<WeakKey> = Vec::new();
        if let Some(src) = a.first().filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)) {
            for v in iter_to_vec_ctx(c, src)? {
                if let Some(k) = weak_key_of(&v) {
                    if !set.iter().any(|ek| ek.same(&k)) { set.push(k); }
                } else {
                    return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Invalid value used in weak set")));
                }
            }
        }
        let o = JsObject::with_proto(c.protos.weak_set_proto.clone());
        o.borrow_mut().weak_set = Some(Rc::new(RefCell::new(set)));
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("WeakSet".into(), JsVal::Class(ws_cls), false);

    let proxy_cls = make_native_class(Some("Proxy"), protos.object_proto.clone(), fn_proto, |c, _, a| {
        let (Some(target), Some(JsVal::Obj(handler))) = (a.first().cloned(), a.get(1).cloned()) else {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Cannot create proxy with a non-object as target or handler")));
        };
        Ok(JsVal::Proxy(Rc::new(RefCell::new(JsProxy { target, handler, revoked: false }))))
    });
    proxy_cls.statics.borrow_mut().props.insert("revocable".into(), nf(|c, _, a| {
        let (Some(target), Some(JsVal::Obj(handler))) = (a.first().cloned(), a.get(1).cloned()) else {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Cannot create proxy with a non-object as target or handler")));
        };
        let pr = Rc::new(RefCell::new(JsProxy { target, handler, revoked: false }));
        let pr_c = pr.clone();
        let out = make_obj_ctx(c);
        out.borrow_mut().props.insert("proxy".into(), JsVal::Proxy(pr));
        out.borrow_mut().props.insert("revoke".into(), nf(move |_, _, _| {
            pr_c.borrow_mut().revoked = true;
            Ok(JsVal::Undef)
        }));
        Ok(JsVal::Obj(out))
    }));
    global.borrow_mut().define("Proxy".into(), JsVal::Class(proxy_cls), false);

    let reflect = make_obj_ctx(ctx);
    {
        let mut rp = reflect.borrow_mut();
        rp.props.insert("get".into(), nf(|c, _, a| {
            let Some(target) = a.first() else { return Ok(JsVal::Undef) };
            let key = a.get(1).unwrap_or(&JsVal::Undef);
            let recv = a.get(2).cloned().unwrap_or_else(|| target.clone());
            if let JsVal::Proxy(p) = target { return proxy_get(c, p, key, recv); }
            get_prop_val(c, target, key)
        }));
        rp.props.insert("set".into(), nf(|c, _, a| {
            let Some(target) = a.first() else { return Ok(JsVal::Bool(false)) };
            let key = a.get(1).unwrap_or(&JsVal::Undef);
            let val = a.get(2).cloned().unwrap_or(JsVal::Undef);
            let recv = a.get(3).cloned().unwrap_or_else(|| target.clone());
            if let JsVal::Proxy(p) = target { return proxy_set(c, p, key, val, recv); }
            set_prop_val(c, target, key, val)?;
            Ok(JsVal::Bool(true))
        }));
        rp.props.insert("has".into(), nf(|c, _, a| {
            let (Some(target), Some(key)) = (a.first(), a.get(1)) else { return Ok(JsVal::Bool(false)) };
            Ok(JsVal::Bool(has_prop_val(c, target, key)?))
        }));
        rp.props.insert("deleteProperty".into(), nf(|c, _, a| {
            let (Some(target), Some(key)) = (a.first(), a.get(1)) else { return Ok(JsVal::Bool(false)) };
            Ok(JsVal::Bool(delete_prop_val(c, target, key)?))
        }));
        rp.props.insert("apply".into(), nf(|c, _, a| {
            let Some(target) = a.first() else { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Reflect.apply target is not a function"))) };
            let this_arg = a.get(1).cloned().unwrap_or(JsVal::Undef);
            let args = match a.get(2) { Some(v) => iter_to_vec_ctx(c, v)?, None => Vec::new() };
            call_val(c, target, this_arg, args)
        }));
        rp.props.insert("construct".into(), nf(|c, _, a| {
            let Some(target) = a.first() else { return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Reflect.construct target is not a constructor"))) };
            let args = match a.get(1) { Some(v) => iter_to_vec_ctx(c, v)?, None => Vec::new() };
            construct_val(c, target, args)
        }));
        rp.props.insert("ownKeys".into(), nf(|c, _, a| {
            let Some(target) = a.first() else { return Ok(js_arr_empty()) };
            Ok(js_arr(own_keys_of(c, target)?))
        }));
        rp.props.insert("getOwnPropertyDescriptor".into(), nf(|c, _, a| {
            let (Some(target), Some(key)) = (a.first(), a.get(1)) else { return Ok(JsVal::Undef) };
            get_own_prop_desc(c, target, key)
        }));
        rp.props.insert("defineProperty".into(), nf(|_, _, a| {
            let (Some(JsVal::Obj(o)), Some(k), Some(JsVal::Obj(desc))) = (a.first(), a.get(1), a.get(2)) else { return Ok(JsVal::Bool(false)) };
            if let JsVal::Symbol(sid, _) = k {
                if let Some(v) = desc.borrow().props.get("value") { o.borrow_mut().sym_props.insert(*sid, v.clone()); }
            } else {
                apply_prop_descriptor(o, &k.to_str_val(), desc);
            }
            Ok(JsVal::Bool(true))
        }));
        rp.props.insert("getPrototypeOf".into(), nf(|c, _, a| match a.first() {
            Some(JsVal::Proxy(p)) => proxy_get_proto(c, p),
            Some(v) => Ok(proto_of_val(c, v)?.map(JsVal::Obj).unwrap_or(JsVal::Null)),
            None => Ok(JsVal::Null),
        }));
        rp.props.insert("setPrototypeOf".into(), nf(|c, _, a| {
            let (Some(target), Some(pv)) = (a.first(), a.get(1)) else { return Ok(JsVal::Bool(false)) };
            if let JsVal::Proxy(p) = target { return Ok(JsVal::Bool(proxy_set_proto(c, p, pv.clone())?)); }
            let JsVal::Obj(o) = target else { return Ok(JsVal::Bool(false)) };
            match pv {
                JsVal::Obj(p) => Ok(JsVal::Bool(set_proto_checked(o, Some(p.clone())).is_ok())),
                JsVal::Null => { o.borrow_mut().proto = None; Ok(JsVal::Bool(true)) }
                _ => Ok(JsVal::Bool(false)),
            }
        }));
        rp.props.insert("isExtensible".into(), nf(|_, _, a| Ok(JsVal::Bool(match a.first() {
            Some(JsVal::Obj(o)) => !o.borrow().frozen,
            Some(JsVal::Arr(ar)) => !ar.borrow().frozen,
            _ => false,
        }))));
        rp.props.insert("preventExtensions".into(), nf(|_, _, a| {
            match a.first() {
                Some(JsVal::Obj(o)) => { o.borrow_mut().frozen = true; Ok(JsVal::Bool(true)) }
                Some(JsVal::Arr(ar)) => { ar.borrow_mut().frozen = true; Ok(JsVal::Bool(true)) }
                _ => Ok(JsVal::Bool(false)),
            }
        }));
    }
    global.borrow_mut().define("Reflect".into(), JsVal::Obj(reflect), false);

    global.borrow_mut().define("Headers".into(), nf(|_, _, a| {
        let mut init = Vec::new();
        match a.first() {
            Some(JsVal::Obj(o)) => {
                let b = o.borrow();
                if let Some(store) = &b.headers_store {
                    init.extend(store.borrow().iter().cloned());
                } else {
                    for (k, v) in &b.props {
                        if !matches!(v, JsVal::Func(_)) && !k.starts_with("__madify_") {
                            init.push((k.clone(), v.to_str_val()));
                        }
                    }
                }
            }
            Some(JsVal::Arr(arr)) => for row in arr.borrow().elems.iter() {
                if let JsVal::Arr(p) = row {
                    let b = p.borrow();
                    if let (Some(k), Some(v)) = (b.elems.first(), b.elems.get(1)) { init.push((k.to_str_val(), v.to_str_val())); }
                }
            },
            _ => {}
        }
        Ok(make_headers_obj(init))
    }), false);

    global.borrow_mut().define("URLSearchParams".into(), nf(|_, _, a| {
        Ok(make_url_search_params(&a.first().map(JsVal::to_str_val).unwrap_or_default()))
    }), false);

    let url_proto = JsObject::with_proto(protos.object_proto.clone());
    let url_cls = make_native_class(Some("URL"), url_proto, fn_proto, |c, _, a| {
        let raw = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let parsed = if let Some(b) = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).and_then(|s| ParsedUrl::parse(&s)) {
            b.resolve(&raw)
        } else { ParsedUrl::parse(&raw) }.ok_or_else(|| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Invalid URL")))?;
        let host = match parsed.port {
            Some(port) => format!("{}:{port}", parsed.host),
            None => parsed.host.clone(),
        };
        let port = parsed.port.map(|n| n.to_string()).unwrap_or_default();
        let sp = make_url_search_params(parsed.query.as_deref().unwrap_or(""));
        let o = make_obj_ctx(c);
        let mut p = o.borrow_mut();
        p.props.insert("href".into(), JsVal::Str(parsed.raw.clone()));
        p.props.insert("origin".into(), JsVal::Str(parsed.origin()));
        p.props.insert("protocol".into(), JsVal::Str(format!("{}:", parsed.scheme)));
        p.props.insert("host".into(), JsVal::Str(host));
        p.props.insert("hostname".into(), JsVal::Str(parsed.host.clone()));
        p.props.insert("port".into(), JsVal::Str(port));
        p.props.insert("pathname".into(), JsVal::Str(parsed.path.clone()));
        p.props.insert("search".into(), JsVal::Str(parsed.query.as_deref().filter(|s| !s.is_empty()).map(|q| format!("?{q}")).unwrap_or_default()));
        p.props.insert("hash".into(), JsVal::Str(parsed.fragment.as_deref().filter(|s| !s.is_empty()).map(|f| format!("#{f}")).unwrap_or_default()));
        p.props.insert("searchParams".into(), sp);
        let href = parsed.raw.clone();
        p.props.insert("toString".into(), nf(move |_, _, _| Ok(JsVal::Str(href.clone()))));
        drop(p);
        Ok(JsVal::Obj(o))
    });
    {
        let mut us = url_cls.statics.borrow_mut();
        us.props.insert("canParse".into(), nf(|_, _, a| {
            let raw = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let ok = if let Some(b) = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).and_then(|s| ParsedUrl::parse(&s)) {
                b.resolve(&raw).is_some()
            } else { ParsedUrl::parse(&raw).is_some() };
            Ok(JsVal::Bool(ok))
        }));
        us.props.insert("createObjectURL".into(), nf(|c, _, a| {
            let origin = ParsedUrl::parse(&c.page_url).map(|u| u.origin()).unwrap_or_else(|| "null".into());
            let mut rnd = [0u8; 8];
            if os_random_bytes(&mut rnd).is_err() {
                rnd = next_prng_u64(&mut c.rng_state).to_le_bytes();
            }
            let url = format!(
                "blob:{origin}/{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}",
                rnd[0], rnd[1], rnd[2], rnd[3], rnd[4], rnd[5], rnd[6], rnd[7]
            );
            if let Some(obj) = a.into_iter().next() {
                c.blob_urls.insert(url.clone(), obj);
            }
            Ok(JsVal::Str(url))
        }));
        us.props.insert("revokeObjectURL".into(), nf(|c, _, a| {
            if let Some(u) = a.first() {
                c.blob_urls.remove(&u.to_str_val());
            }
            Ok(JsVal::Undef)
        }));
    }
    global.borrow_mut().define("URL".into(), JsVal::Class(url_cls), false);

    let css_obj = make_obj_ctx(ctx);
    css_obj.borrow_mut().props.insert("escape".into(), nf(|_, _, a| {
        let s = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let mut out = String::with_capacity(s.len());
        let chars: Vec<char> = s.chars().collect();
        for (i, &ch) in chars.iter().enumerate() {
            if ch == '\0' { out.push('\u{FFFD}'); }
            else if (ch as u32) <= 0x1F || ch == '\x7F' || (i == 0 && ch.is_ascii_digit()) || (i == 1 && ch.is_ascii_digit() && chars[0] == '-') {
                out.push_str(&format!("\\{:x} ", ch as u32));
            } else if i == 0 && chars.len() == 1 && ch == '-' {
                out.push_str("\\-");
            } else if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || (ch as u32) >= 0x80 {
                out.push(ch);
            } else {
                out.push('\\');
                out.push(ch);
            }
        }
        Ok(JsVal::Str(out))
    }));
    css_obj.borrow_mut().props.insert("supports".into(), nf(|_, _, a| {
        if a.len() >= 2 {
            let prop = a[0].to_str_val();
            let val = a[1].to_str_val();
            let decls = crate::web::css::parse_decls(&format!("{prop}:{val}"));
            return Ok(JsVal::Bool(!decls.is_empty()));
        }
        let cond = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let inner = cond.trim().trim_start_matches('(').trim_end_matches(')');
        Ok(JsVal::Bool(inner.contains(':') && !crate::web::css::parse_decls(inner).is_empty()))
    }));
    global.borrow_mut().define("CSS".into(), JsVal::Obj(css_obj), false);

    let img_cls = make_native_class(None, protos.html_element_proto.clone(), fn_proto, |c, _, a| {
        if let Some(d) = &c.doc {
            let id = d.borrow_mut().create_element("img", Vec::new());
            if let Some(w) = a.first().filter(|v| !matches!(v, JsVal::Undef)) {
                d.borrow_mut().set_attr(id, "width", &w.to_str_val());
            }
            if let Some(h) = a.get(1).filter(|v| !matches!(v, JsVal::Undef)) {
                d.borrow_mut().set_attr(id, "height", &h.to_str_val());
            }
            return Ok(JsVal::Node(id));
        }
        let o = JsObject::with_proto(c.protos.html_element_proto.clone());
        let mut g = o.borrow_mut();
        g.props.insert("tagName".into(), JsVal::Str("IMG".into()));
        g.props.insert("src".into(), JsVal::Str(String::new()));
        g.props.insert("complete".into(), JsVal::Bool(false));
        drop(g);
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("Image".into(), JsVal::Class(img_cls), false);

    let audio_cls = make_native_class(None, protos.html_element_proto.clone(), fn_proto, |c, _, a| {
        if let Some(d) = &c.doc {
            let id = d.borrow_mut().create_element("audio", Vec::new());
            if let Some(src) = a.first().filter(|v| !matches!(v, JsVal::Undef)) {
                d.borrow_mut().set_attr(id, "src", &src.to_str_val());
            }
            return Ok(JsVal::Node(id));
        }
        let o = JsObject::with_proto(c.protos.html_element_proto.clone());
        let o_play = Rc::downgrade(&o);
        let o_pause = Rc::downgrade(&o);
        let o_load = Rc::downgrade(&o);
        let mut g = o.borrow_mut();
        g.props.insert("tagName".into(), JsVal::Str("AUDIO".into()));
        g.props.insert("src".into(), JsVal::Str(a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_default()));
        g.props.insert("paused".into(), JsVal::Bool(true));
        g.props.insert("currentTime".into(), JsVal::Num(0.0));
        g.props.insert("volume".into(), JsVal::Num(1.0));
        g.props.insert("muted".into(), JsVal::Bool(false));
        g.props.insert("play".into(), nf(move |ctx, _, _| {
            if let Some(obj) = o_play.upgrade() {
                obj.borrow_mut().props.insert("paused".into(), JsVal::Bool(false));
            }
            let p = ctx.new_promise();
            ctx.resolve_promise(&p, JsVal::Undef);
            Ok(JsVal::Promise(p))
        }));
        g.props.insert("pause".into(), nf(move |_, _, _| {
            if let Some(obj) = o_pause.upgrade() {
                obj.borrow_mut().props.insert("paused".into(), JsVal::Bool(true));
            }
            Ok(JsVal::Undef)
        }));
        g.props.insert("load".into(), nf(move |_, _, _| {
            if let Some(obj) = o_load.upgrade() {
                let mut ob = obj.borrow_mut();
                ob.props.insert("paused".into(), JsVal::Bool(true));
                ob.props.insert("currentTime".into(), JsVal::Num(0.0));
            }
            Ok(JsVal::Undef)
        }));
        drop(g);
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("Audio".into(), JsVal::Class(audio_cls), false);

    let option_cls = make_native_class(None, protos.html_element_proto.clone(), fn_proto, |c, _, a| {
        let text = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_default();
        let val = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_else(|| text.clone());
        let selected = a.get(3).is_some_and(JsVal::is_truthy);
        if let Some(d) = &c.doc {
            let mut db = d.borrow_mut();
            let id = db.create_element("option", vec![("value".into(), val.clone())]);
            db.set_text_content(id, &text);
            if selected { db.set_attr(id, "selected", ""); }
            if let Some(el) = db.elem_mut(id) { el.value = val; el.checked = selected; }
            return Ok(JsVal::Node(id));
        }
        let o = JsObject::with_proto(c.protos.html_element_proto.clone());
        let mut g = o.borrow_mut();
        g.props.insert("tagName".into(), JsVal::Str("OPTION".into()));
        g.props.insert("text".into(), JsVal::Str(text));
        g.props.insert("value".into(), JsVal::Str(val));
        g.props.insert("selected".into(), JsVal::Bool(selected));
        drop(g);
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("Option".into(), JsVal::Class(option_cls), false);

    let resp_cls = make_native_class(Some("Response"), protos.response_proto.clone(), fn_proto, |c, _, a| {
        let body_bytes = match a.first() {
            None | Some(JsVal::Null) | Some(JsVal::Undef) => Vec::new(),
            Some(bv) => serialize_fetch_body(c, bv).map(|(b, _)| b).unwrap_or_default(),
        };
        let mut status = 200u16;
        let mut status_text = String::new();
        let mut headers = Vec::new();
        if let Some(JsVal::Obj(init)) = a.get(1) {
            let g = init.borrow();
            if let Some(st) = g.props.get("status") { status = st.to_num().clamp(200.0, 599.0) as u16; }
            if let Some(stt) = g.props.get("statusText") { status_text = stt.to_str_val(); }
            if let Some(h) = g.props.get("headers") {
                match h {
                    JsVal::Obj(ho) => {
                        let hb = ho.borrow();
                        if let Some(store) = &hb.headers_store {
                            headers.extend(store.borrow().iter().cloned());
                        } else {
                            for (k, v) in &hb.props {
                                if !matches!(v, JsVal::Func(_)) && !k.starts_with("__madify_") {
                                    headers.push((k.clone(), v.to_str_val()));
                                }
                            }
                        }
                    }
                    JsVal::Arr(ha) => for row in ha.borrow().elems.iter() {
                        if let JsVal::Arr(pair) = row {
                            let pb = pair.borrow();
                            if let (Some(k), Some(v)) = (pb.elems.first(), pb.elems.get(1)) {
                                headers.push((k.to_str_val(), v.to_str_val()));
                            }
                        }
                    },
                    _ => {}
                }
            }
        }
        let ct = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.clone()).unwrap_or_default();
        Ok(make_response_obj(HttpResponse {
            final_url: String::new(),
            status,
            status_text,
            headers,
            content_type: ct,
            content_disposition: String::new(),
            content_length: Some(body_bytes.len() as u64),
            content_range: String::new(),
            redirected: false,
            body: body_bytes,
        }, &c.protos))
    });
    resp_cls.statics.borrow_mut().props.insert("json".into(), nf(|c, _, a| {
        let data = a.first().map(JsVal::to_json).unwrap_or(Value::Null);
        let body = serde_json::to_vec(&data).unwrap_or_else(|_| b"null".to_vec());
        let status = match a.get(1) {
            Some(JsVal::Obj(init)) => init.borrow().props.get("status").map_or(200, |v| v.to_num().clamp(200.0, 599.0) as u16),
            _ => 200,
        };
        Ok(make_response_obj(HttpResponse {
            final_url: String::new(),
            status,
            status_text: String::new(),
            headers: vec![("content-type".into(), "application/json".into())],
            content_type: "application/json".into(),
            content_disposition: String::new(),
            content_length: Some(body.len() as u64),
            content_range: String::new(),
            redirected: false,
            body,
        }, &c.protos))
    }));
    global.borrow_mut().define("Response".into(), JsVal::Class(resp_cls), false);

    let req_cls = make_native_class(Some("Request"), protos.request_proto.clone(), fn_proto, |c, _, a| {
        let o = JsObject::with_proto(c.protos.request_proto.clone());
        let (url, mut method, mut headers) = match a.first() {
            Some(JsVal::Obj(src)) => {
                let g = src.borrow();
                let u = g.props.get("url").map(JsVal::to_str_val).unwrap_or_default();
                let m = g.props.get("method").map(JsVal::to_str_val).unwrap_or_else(|| "GET".into());
                let h = g.props.get("headers").cloned().unwrap_or_else(|| make_headers_obj(Vec::new()));
                (u, m, h)
            }
            Some(v) => {
                let raw = v.to_str_val();
                let resolved = ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw)).map(|u| u.raw).unwrap_or(raw);
                (resolved, "GET".into(), make_headers_obj(Vec::new()))
            }
            None => (String::new(), "GET".into(), make_headers_obj(Vec::new())),
        };
        let mut creds = "same-origin".to_string();
        let mut redir = "follow".to_string();
        if let Some(JsVal::Obj(init)) = a.get(1) {
            let g = init.borrow();
            if let Some(m) = g.props.get("method") { method = m.to_str_val().to_ascii_uppercase(); }
            if let Some(cr) = g.props.get("credentials") { creds = cr.to_str_val(); }
            if let Some(rd) = g.props.get("redirect") { redir = rd.to_str_val(); }
            if let Some(h) = g.props.get("headers") {
                let mut pairs = Vec::new();
                match h {
                    JsVal::Obj(ho) => {
                        let hb = ho.borrow();
                        if let Some(store) = &hb.headers_store { pairs.extend(store.borrow().iter().cloned()); }
                        else {
                            for (k, v) in &hb.props {
                                if !matches!(v, JsVal::Func(_)) && !k.starts_with("__madify_") { pairs.push((k.clone(), v.to_str_val())); }
                            }
                        }
                    }
                    JsVal::Arr(ha) => for row in ha.borrow().elems.iter() {
                        if let JsVal::Arr(pair) = row {
                            let pb = pair.borrow();
                            if let (Some(k), Some(v)) = (pb.elems.first(), pb.elems.get(1)) { pairs.push((k.to_str_val(), v.to_str_val())); }
                        }
                    },
                    _ => {}
                }
                headers = make_headers_obj(pairs);
            }
        }
        let mut g = o.borrow_mut();
        g.props.insert("url".into(), JsVal::Str(url));
        g.props.insert("method".into(), JsVal::Str(method));
        g.props.insert("headers".into(), headers);
        g.props.insert("credentials".into(), JsVal::Str(creds));
        g.props.insert("redirect".into(), JsVal::Str(redir));
        g.props.insert("bodyUsed".into(), JsVal::Bool(false));
        drop(g);
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("Request".into(), JsVal::Class(req_cls), false);

    // MutationObserver
    let mo_proto = JsObject::with_proto(protos.object_proto.clone());
    {
        let mut mp = mo_proto.borrow_mut();
        mp.props.insert("observe".into(), nf(|c, this, a| {
            let Some(id) = observer_id_of(&this) else { return Ok(JsVal::Undef) };
            let target_id = match a.first() {
                Some(JsVal::Node(nid)) => *nid,
                Some(JsVal::Obj(o)) if o.borrow().props.contains_key("__madify_doc") => {
                    match &c.doc {
                        Some(d) => d.borrow().root,
                        None => return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "MutationObserver.observe target must be a Node"))),
                    }
                }
                _ => {
                    return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "MutationObserver.observe target must be a Node")));
                }
            };
            let mut init = MutationObserverInit::default();
            if let Some(JsVal::Obj(opts)) = a.get(1) {
                let g = opts.borrow();
                init.child_list = g.props.get("childList").is_some_and(JsVal::is_truthy);
                init.attributes = g.props.get("attributes").is_some_and(JsVal::is_truthy);
                init.character_data = g.props.get("characterData").is_some_and(JsVal::is_truthy);
                init.subtree = g.props.get("subtree").is_some_and(JsVal::is_truthy);
                init.attribute_old_value = g.props.get("attributeOldValue").is_some_and(JsVal::is_truthy);
                init.character_data_old_value = g.props.get("characterDataOldValue").is_some_and(JsVal::is_truthy);
                if g.props.contains_key("attributeOldValue") && !g.props.contains_key("attributes") {
                    init.attributes = true;
                }
                if g.props.contains_key("characterDataOldValue") && !g.props.contains_key("characterData") {
                    init.character_data = true;
                }
                if let Some(JsVal::Arr(arr)) = g.props.get("attributeFilter") {
                    init.attribute_filter = Some(arr.borrow().elems.iter().map(JsVal::to_str_val).collect());
                    if !g.props.contains_key("attributes") {
                        init.attributes = true;
                    }
                }
            }
            if !init.child_list && !init.attributes && !init.character_data {
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "MutationObserverInit must enable childList, attributes, or characterData")));
            }
            let cur_ver = c.doc.as_ref().map(|d| d.borrow().mutation_ver).unwrap_or(0);
            if let Some(entry) = c.mutation_observers.get_mut(&id) {
                if let Some((_, existing)) = entry.targets.iter_mut().find(|(tid, _)| *tid == target_id) {
                    *existing = init;
                } else {
                    entry.targets.push((target_id, init));
                }
                entry.active = true;
                entry.last_ver = cur_ver;
            }
            update_mutation_logging(c);
            Ok(JsVal::Undef)
        }));
        mp.props.insert("disconnect".into(), nf(|c, this, _| {
            if let Some(id) = observer_id_of(&this) {
                if let Some(entry) = c.mutation_observers.get_mut(&id) {
                    entry.active = false;
                    entry.targets.clear();
                    entry.pending.clear();
                }
            }
            update_mutation_logging(c);
            Ok(JsVal::Undef)
        }));
        mp.props.insert("takeRecords".into(), nf(|c, this, _| {
            let Some(id) = observer_id_of(&this) else { return Ok(js_arr_empty()) };
            drain_mutations_into_observers(c);
            let recs = c.mutation_observers.get_mut(&id)
                .map(|entry| std::mem::take(&mut entry.pending))
                .unwrap_or_default();
            Ok(js_arr(recs))
        }));
    }
    let mo_proto_c = mo_proto.clone();
    let mo_cls = make_native_class(Some("MutationObserver"), mo_proto, fn_proto, move |c, _, a| {
        let Some(cb) = a.into_iter().next().filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))) else {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "MutationObserver callback must be a function")));
        };
        let id = c.next_observer_id;
        c.next_observer_id += 1;
        let cur_ver = c.doc.as_ref().map(|d| d.borrow().mutation_ver).unwrap_or(0);
        let o = JsObject::with_proto(mo_proto_c.clone());
        o.borrow_mut().props.insert("__madify_observer_id".into(), JsVal::Num(id as f64));
        let obs = JsVal::Obj(o);
        c.mutation_observers.insert(id, MutationObserverEntry {
            cb,
            observer: obs.clone(),
            targets: Vec::new(),
            last_ver: cur_ver,
            active: false,
            pending: Vec::new(),
        });
        Ok(obs)
    });
    global.borrow_mut().define("MutationObserver".into(), JsVal::Class(mo_cls), false);

    // IntersectionObserver & ResizeObserver
    let io_proto = JsObject::with_proto(protos.object_proto.clone());
    {
        let mut ip = io_proto.borrow_mut();
        ip.props.insert("observe".into(), nf(|c, this, a| {
            let Some(id) = observer_id_of(&this) else { return Ok(JsVal::Undef) };
            if let Some(JsVal::Node(nid)) = a.first() {
                if let Some(entry) = c.intersection_observers.get_mut(&id) {
                    if !entry.targets.contains(nid) { entry.targets.push(*nid); }
                }
            }
            Ok(JsVal::Undef)
        }));
        ip.props.insert("unobserve".into(), nf(|c, this, a| {
            let Some(id) = observer_id_of(&this) else { return Ok(JsVal::Undef) };
            if let Some(JsVal::Node(nid)) = a.first() {
                if let Some(entry) = c.intersection_observers.get_mut(&id) {
                    entry.targets.retain(|x| x != nid);
                    entry.last_state.remove(nid);
                }
            }
            Ok(JsVal::Undef)
        }));
        ip.props.insert("disconnect".into(), nf(|c, this, _| {
            if let Some(id) = observer_id_of(&this) {
                if let Some(entry) = c.intersection_observers.get_mut(&id) {
                    entry.targets.clear();
                    entry.last_state.clear();
                }
            }
            Ok(JsVal::Undef)
        }));
        ip.props.insert("takeRecords".into(), nf(|_, _, _| Ok(js_arr_empty())));
    }
    let io_proto_c = io_proto.clone();
    let io_cls = make_native_class(Some("IntersectionObserver"), io_proto, fn_proto, move |c, _, a| {
        let Some(cb) = a.into_iter().next().filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))) else {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "IntersectionObserver callback must be a function")));
        };
        let id = c.next_observer_id;
        c.next_observer_id += 1;
        let o = JsObject::with_proto(io_proto_c.clone());
        {
            let mut op = o.borrow_mut();
            op.props.insert("__madify_observer_id".into(), JsVal::Num(id as f64));
            op.props.insert("root".into(), JsVal::Null);
            op.props.insert("rootMargin".into(), JsVal::Str("0px 0px 0px 0px".into()));
            op.props.insert("thresholds".into(), js_arr(vec![JsVal::Num(0.0)]));
        }
        let obs = JsVal::Obj(o);
        c.intersection_observers.insert(id, IntersectionObserverEntry {
            cb,
            observer: obs.clone(),
            targets: Vec::new(),
            last_state: HashMap::new(),
        });
        Ok(obs)
    });
    global.borrow_mut().define("IntersectionObserver".into(), JsVal::Class(io_cls), false);

    let ro_proto = JsObject::with_proto(protos.object_proto.clone());
    {
        let mut rp = ro_proto.borrow_mut();
        rp.props.insert("observe".into(), nf(|c, this, a| {
            let Some(id) = observer_id_of(&this) else { return Ok(JsVal::Undef) };
            if let Some(JsVal::Node(nid)) = a.first() {
                if let Some(entry) = c.resize_observers.get_mut(&id) {
                    if !entry.targets.contains(nid) { entry.targets.push(*nid); }
                }
            }
            Ok(JsVal::Undef)
        }));
        rp.props.insert("unobserve".into(), nf(|c, this, a| {
            let Some(id) = observer_id_of(&this) else { return Ok(JsVal::Undef) };
            if let Some(JsVal::Node(nid)) = a.first() {
                if let Some(entry) = c.resize_observers.get_mut(&id) {
                    entry.targets.retain(|x| x != nid);
                    entry.last_size.remove(nid);
                }
            }
            Ok(JsVal::Undef)
        }));
        rp.props.insert("disconnect".into(), nf(|c, this, _| {
            if let Some(id) = observer_id_of(&this) {
                if let Some(entry) = c.resize_observers.get_mut(&id) {
                    entry.targets.clear();
                    entry.last_size.clear();
                }
            }
            Ok(JsVal::Undef)
        }));
    }
    let ro_proto_c = ro_proto.clone();
    let ro_cls = make_native_class(Some("ResizeObserver"), ro_proto, fn_proto, move |c, _, a| {
        let Some(cb) = a.into_iter().next().filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))) else {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "ResizeObserver callback must be a function")));
        };
        let id = c.next_observer_id;
        c.next_observer_id += 1;
        let o = JsObject::with_proto(ro_proto_c.clone());
        o.borrow_mut().props.insert("__madify_observer_id".into(), JsVal::Num(id as f64));
        let obs = JsVal::Obj(o);
        c.resize_observers.insert(id, ResizeObserverEntry {
            cb,
            observer: obs.clone(),
            targets: Vec::new(),
            last_size: HashMap::new(),
        });
        Ok(obs)
    });
    global.borrow_mut().define("ResizeObserver".into(), JsVal::Class(ro_cls), false);

    // AbortSignal & AbortController
    let sig_proto = JsObject::with_proto(protos.event_target_proto.clone());
    let sig_cls = make_native_class(Some("AbortSignal"), sig_proto.clone(), fn_proto, |c, _, _| {
        Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Illegal constructor")))
    });
    let sig_proto_s = sig_proto.clone();
    sig_cls.statics.borrow_mut().props.insert("abort".into(), nf(move |c, _, a| {
        let reason = a.into_iter().next()
            .filter(|v| !matches!(v, JsVal::Undef))
            .unwrap_or_else(|| make_error_obj_with_proto(c.protos.error_proto.clone(), "AbortError", "The operation was aborted."));
        let (_, sig) = make_abort_signal(c, sig_proto_s.clone(), true, reason);
        Ok(sig)
    }));
    let sig_proto_t = sig_proto.clone();
    sig_cls.statics.borrow_mut().props.insert("timeout".into(), nf(move |c, _, a| {
        let delay = a.first().map_or(0.0, JsVal::to_num).max(0.0) as u64;
        let (aid, sig) = make_abort_signal(c, sig_proto_t.clone(), false, JsVal::Undef);
        let id = c.next_timer_id;
        c.next_timer_id += 1;
        let cb = nf(move |c2, _, _| {
            let err = make_error_obj_with_proto(c2.protos.error_proto.clone(), "TimeoutError", "signal timed out");
            trigger_abort(c2, aid, Some(err));
            Ok(JsVal::Undef)
        });
        c.timers.insert(id, JsTimer { due: Instant::now() + Duration::from_millis(delay), interval_ms: None, cb, args: Vec::new() });
        Ok(sig)
    }));
    let sig_proto_any = sig_proto.clone();
    sig_cls.statics.borrow_mut().props.insert("any".into(), nf(move |c, _, a| {
        let list = match a.first() {
            Some(v) => iter_or_array_like_ctx(c, v)?,
            None => Vec::new(),
        };
        for item in &list {
            if let JsVal::Obj(o) = item {
                if let Some(aid) = o.borrow().props.get("__madify_abort_id").map(|v| v.to_num() as u64) {
                    if let Some(st) = c.abort_states.get(&aid) {
                        if st.aborted {
                            let reason = st.reason.clone();
                            let (_, sig) = make_abort_signal(c, sig_proto_any.clone(), true, reason);
                            return Ok(sig);
                        }
                    }
                }
            }
        }
        let (out_aid, out_sig) = make_abort_signal(c, sig_proto_any.clone(), false, JsVal::Undef);
        for item in &list {
            if let JsVal::Obj(o) = item {
                if let Some(src_aid) = o.borrow().props.get("__madify_abort_id").map(|v| v.to_num() as u64) {
                    let cb = nf(move |c2, _, _| {
                        let reason = c2.abort_states.get(&src_aid).map(|s| s.reason.clone());
                        trigger_abort(c2, out_aid, reason);
                        Ok(JsVal::Undef)
                    });
                    if let Some(st) = c.abort_states.get_mut(&src_aid) {
                        st.listeners.push(cb);
                    }
                }
            }
        }
        Ok(out_sig)
    }));
    global.borrow_mut().define("AbortSignal".into(), JsVal::Class(sig_cls), false);

    let ctrl_proto = JsObject::with_proto(protos.object_proto.clone());
    ctrl_proto.borrow_mut().props.insert("abort".into(), nf(|c, this, a| {
        let aid = match this {
            JsVal::Obj(o) => o.borrow().props.get("__madify_abort_id").map(|v| v.to_num() as u64),
            _ => None,
        };
        if let Some(id) = aid {
            trigger_abort(c, id, a.into_iter().next());
        }
        Ok(JsVal::Undef)
    }));
    let ctrl_proto_c = ctrl_proto.clone();
    let sig_proto_c = sig_proto;
    let ctrl_cls = make_native_class(Some("AbortController"), ctrl_proto, fn_proto, move |c, _, _| {
        let (aid, sig) = make_abort_signal(c, sig_proto_c.clone(), false, JsVal::Undef);
        let o = JsObject::with_proto(ctrl_proto_c.clone());
        {
            let mut op = o.borrow_mut();
            op.props.insert("signal".into(), sig);
            op.props.insert("__madify_abort_id".into(), JsVal::Num(aid as f64));
        }
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("AbortController".into(), JsVal::Class(ctrl_cls), false);

    // ArrayBuffer, TypedArrays (Int8..Float64), DataView, TextEncoder, TextDecoder, Blob, Intl
    let ab_proto = protos.array_buffer_proto.clone();
    let ab_weak = Rc::downgrade(&ab_proto);
    set_non_enum(&ab_proto, "slice", nf(move |c, this, a| {
        let Some(abp) = ab_weak.upgrade() else { return Ok(JsVal::Undef) };
        let Some(src_buf) = (match this { JsVal::Obj(o) => o.borrow().buffer.clone(), _ => None }) else {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Not an ArrayBuffer")));
        };
        let b = src_buf.borrow();
        let len = b.len() as i64;
        let s = norm_idx(a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), len);
        let e = norm_idx(a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(len, |v| v.to_num() as i64), len);
        let sliced = if e > s { b[s..e].to_vec() } else { Vec::new() };
        Ok(make_array_buffer_obj(Rc::new(RefCell::new(sliced)), abp))
    }));
    let ab_proto_c = ab_proto.clone();
    let ab_cls = make_native_class(Some("ArrayBuffer"), ab_proto.clone(), fn_proto, move |c, _, a| {
        let n = a.first().map_or(0.0, JsVal::to_num);
        if !n.is_finite() || n < 0.0 || n > 67_108_864.0 {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Invalid array buffer length")));
        }
        Ok(make_array_buffer_obj(Rc::new(RefCell::new(vec![0u8; n as usize])), ab_proto_c.clone()))
    });
    ab_cls.statics.borrow_mut().props.insert("isView".into(), nf(|_, _, a| Ok(JsVal::Bool(match a.first() {
        Some(JsVal::Obj(o)) => { let g = o.borrow(); g.typed_kind.is_some() || g.data_view }
        _ => false,
    }))));
    global.borrow_mut().define("ArrayBuffer".into(), JsVal::Class(ab_cls), false);

    let u8_proto = install_typed_arrays_and_dataview(global, &protos, &ab_proto);
    install_intl(global, &protos);

    let te_proto = JsObject::with_proto(protos.object_proto.clone());
    let ab_proto_te = ab_proto.clone();
    set_non_enum(&te_proto, "encode", nf(move |_, _, a| {
        let bytes = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_default().into_bytes();
        let len = bytes.len();
        let buf = Rc::new(RefCell::new(bytes));
        let ab = make_array_buffer_obj(buf.clone(), ab_proto_te.clone());
        Ok(make_typed_array_obj(TypedArrayKind::Uint8, buf, 0, len, ab, u8_proto.clone()))
    }));
    let te_proto_c = te_proto.clone();
    let te_cls = make_native_class(Some("TextEncoder"), te_proto, fn_proto, move |_, _, _| {
        let o = JsObject::with_proto(te_proto_c.clone());
        o.borrow_mut().props.insert("encoding".into(), JsVal::Str("utf-8".into()));
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("TextEncoder".into(), JsVal::Class(te_cls), false);

    let td_proto = JsObject::with_proto(protos.object_proto.clone());
    set_non_enum(&td_proto, "decode", nf(|c, this, a| {
        let Some(input) = a.first().filter(|v| !matches!(v, JsVal::Undef)) else {
            return Ok(JsVal::Str(String::new()));
        };
        let bytes = extract_bytes(input).ok_or_else(|| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Invalid buffer")))?;
        let enc = match this {
            JsVal::Obj(o) => o.borrow().props.get("encoding").map(JsVal::to_str_val).unwrap_or_else(|| "utf-8".into()),
            _ => "utf-8".into(),
        };
        let text = if enc == "iso-8859-1" || enc == "latin1" {
            bytes.iter().map(|&b| b as char).collect()
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        Ok(JsVal::Str(text))
    }));
    let td_proto_c = td_proto.clone();
    let td_cls = make_native_class(Some("TextDecoder"), td_proto, fn_proto, move |c, _, a| {
        let raw = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_else(|| "utf-8".into()).to_ascii_lowercase();
        let encoding = match raw.as_str() {
            "utf8" | "utf-8" | "" => "utf-8",
            "latin1" | "iso-8859-1" | "windows-1252" => "iso-8859-1",
            "ascii" | "us-ascii" => "utf-8",
            other => return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", &format!("Unsupported encoding: {other}")))),
        };
        let o = JsObject::with_proto(td_proto_c.clone());
        o.borrow_mut().props.insert("encoding".into(), JsVal::Str(encoding.into()));
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("TextDecoder".into(), JsVal::Class(td_cls), false);

    let blob_proto = protos.blob_proto.clone();
    let blob_weak = Rc::downgrade(&blob_proto);
    let ab_proto_blob = ab_proto;
    {
        set_non_enum(&blob_proto, "text", nf(|c, this, _| {
            let p = c.new_promise();
            let bytes = match this { JsVal::Obj(o) => o.borrow().buffer.as_ref().map(|b| b.borrow().clone()).unwrap_or_default(), _ => Vec::new() };
            c.resolve_promise(&p, JsVal::Str(String::from_utf8_lossy(&bytes).into_owned()));
            Ok(JsVal::Promise(p))
        }));
        set_non_enum(&blob_proto, "arrayBuffer", nf(move |c, this, _| {
            let p = c.new_promise();
            let bytes = match this { JsVal::Obj(o) => o.borrow().buffer.as_ref().map(|b| b.borrow().clone()).unwrap_or_default(), _ => Vec::new() };
            c.resolve_promise(&p, make_array_buffer_obj(Rc::new(RefCell::new(bytes)), ab_proto_blob.clone()));
            Ok(JsVal::Promise(p))
        }));
        set_non_enum(&blob_proto, "slice", nf(move |_, this, a| {
            let Some(bp_rc) = blob_weak.upgrade() else { return Ok(JsVal::Undef) };
            let bytes = match this { JsVal::Obj(o) => o.borrow().buffer.as_ref().map(|b| b.borrow().clone()).unwrap_or_default(), _ => Vec::new() };
            let len = bytes.len() as i64;
            let s = norm_idx(a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), len);
            let e = norm_idx(a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(len, |v| v.to_num() as i64), len);
            let mime = a.get(2).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_default().to_ascii_lowercase();
            let sliced = if e > s { bytes[s..e].to_vec() } else { Vec::new() };
            Ok(make_blob_obj(sliced, mime, bp_rc))
        }));
    }
    let blob_proto_c = blob_proto.clone();
    let blob_cls = make_native_class(Some("Blob"), blob_proto, fn_proto, move |c, _, a| {
        let mut bytes = Vec::new();
        if let Some(parts) = a.first().filter(|v| !matches!(v, JsVal::Undef)) {
            for part in iter_to_vec_ctx(c, parts)? {
                if let Some(b) = extract_bytes(&part) {
                    bytes.extend(b);
                } else {
                    bytes.extend(part.to_str_val().into_bytes());
                }
            }
        }
        let mime = match a.get(1) {
            Some(JsVal::Obj(o)) => o.borrow().props.get("type").map(JsVal::to_str_val).unwrap_or_default().to_ascii_lowercase(),
            _ => String::new(),
        };
        Ok(make_blob_obj(bytes, mime, blob_proto_c.clone()))
    });
    global.borrow_mut().define("Blob".into(), JsVal::Class(blob_cls), false);

    // FormData
    let fd_proto = JsObject::with_proto(protos.object_proto.clone());
    {
        let fd_val_of = |entry: &FormEntry, blob_proto: &Rc<RefCell<JsObject>>| -> JsVal {
            match entry {
                FormEntry::Str(s) => JsVal::Str(s.clone()),
                FormEntry::Blob(bytes, mime, filename) => {
                    let b = make_blob_obj(bytes.clone(), mime.clone(), blob_proto.clone());
                    if let JsVal::Obj(bo) = &b {
                        bo.borrow_mut().props.insert("name".into(), JsVal::Str(filename.clone()));
                    }
                    b
                }
            }
        };
        let parse_fd_entry = |val: JsVal, fname: Option<&JsVal>| -> FormEntry {
            if let JsVal::Obj(o) = &val {
                let g = o.borrow();
                if let Some(buf) = &g.buffer {
                    if g.props.contains_key("size") && g.props.contains_key("type") {
                        let bytes = buf.borrow().clone();
                        let mime = g.props.get("type").map(JsVal::to_str_val).unwrap_or_default();
                        let nm = fname.filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val)
                            .or_else(|| g.props.get("name").map(JsVal::to_str_val))
                            .unwrap_or_else(|| "blob".into());
                        return FormEntry::Blob(bytes, mime, nm);
                    }
                }
            }
            FormEntry::Str(val.to_str_val())
        };
        let make_seq_iter = |items: Vec<JsVal>, obj_proto: Rc<RefCell<JsObject>>| -> JsVal {
            let idx = Rc::new(Cell::new(0usize));
            let items = Rc::new(items);
            let it = JsObject::with_proto(obj_proto.clone());
            let it_idx = idx;
            let it_items = items;
            set_non_enum(&it, "next", nf(move |c, _, _| {
                let i = it_idx.get();
                let step = JsObject::with_proto(c.protos.object_proto.clone());
                if i < it_items.len() {
                    it_idx.set(i + 1);
                    step.borrow_mut().props.insert("value".into(), it_items[i].clone());
                    step.borrow_mut().props.insert("done".into(), JsVal::Bool(false));
                } else {
                    step.borrow_mut().props.insert("value".into(), JsVal::Undef);
                    step.borrow_mut().props.insert("done".into(), JsVal::Bool(true));
                }
                Ok(JsVal::Obj(step))
            }));
            set_non_enum_sym(&it, SYM_ITERATOR, nf(|_, this, _| Ok(this)));
            JsVal::Obj(it)
        };

        set_non_enum(&fd_proto, "append", nf(move |_, this, a| {
            let Some(store) = (match this { JsVal::Obj(o) => o.borrow().form_data_store.clone(), _ => None }) else { return Ok(JsVal::Undef) };
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let v = a.get(1).cloned().unwrap_or(JsVal::Undef);
            store.borrow_mut().push((k, parse_fd_entry(v, a.get(2))));
            Ok(JsVal::Undef)
        }));
        set_non_enum(&fd_proto, "set", nf(move |_, this, a| {
            let Some(store) = (match this { JsVal::Obj(o) => o.borrow().form_data_store.clone(), _ => None }) else { return Ok(JsVal::Undef) };
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let v = a.get(1).cloned().unwrap_or(JsVal::Undef);
            let entry = parse_fd_entry(v, a.get(2));
            let mut g = store.borrow_mut();
            if let Some(pos) = g.iter().position(|(ek, _)| ek == &k) {
                g[pos].1 = entry;
                let mut i = pos + 1;
                while i < g.len() {
                    if g[i].0 == k { g.remove(i); } else { i += 1; }
                }
            } else {
                g.push((k, entry));
            }
            Ok(JsVal::Undef)
        }));
        set_non_enum(&fd_proto, "get", nf(move |c, this, a| {
            let Some(store) = (match this { JsVal::Obj(o) => o.borrow().form_data_store.clone(), _ => None }) else { return Ok(JsVal::Null) };
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let bp = &c.protos.blob_proto;
            let res = store.borrow().iter().find(|(ek, _)| ek == &k).map(|(_, v)| fd_val_of(v, bp)).unwrap_or(JsVal::Null);
            Ok(res)
        }));
        set_non_enum(&fd_proto, "getAll", nf(move |c, this, a| {
            let Some(store) = (match this { JsVal::Obj(o) => o.borrow().form_data_store.clone(), _ => None }) else { return Ok(js_arr_empty()) };
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let bp = &c.protos.blob_proto;
            let list = store.borrow().iter().filter(|(ek, _)| ek == &k).map(|(_, v)| fd_val_of(v, bp)).collect();
            Ok(js_arr(list))
        }));
        set_non_enum(&fd_proto, "has", nf(|_, this, a| {
            let Some(store) = (match this { JsVal::Obj(o) => o.borrow().form_data_store.clone(), _ => None }) else { return Ok(JsVal::Bool(false)) };
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let found = store.borrow().iter().any(|(ek, _)| ek == &k);
            Ok(JsVal::Bool(found))
        }));
        set_non_enum(&fd_proto, "delete", nf(|_, this, a| {
            let Some(store) = (match this { JsVal::Obj(o) => o.borrow().form_data_store.clone(), _ => None }) else { return Ok(JsVal::Undef) };
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            store.borrow_mut().retain(|(ek, _)| ek != &k);
            Ok(JsVal::Undef)
        }));
        set_non_enum(&fd_proto, "entries", nf(move |c, this, _| {
            let store = match this { JsVal::Obj(o) => o.borrow().form_data_store.clone(), _ => None };
            let bp = &c.protos.blob_proto;
            let items = store.map(|s| s.borrow().iter().map(|(k, v)| js_arr(vec![JsVal::Str(k.clone()), fd_val_of(v, bp)])).collect()).unwrap_or_default();
            Ok(make_seq_iter(items, c.protos.object_proto.clone()))
        }));
        set_non_enum(&fd_proto, "keys", nf(move |c, this, _| {
            let store = match this { JsVal::Obj(o) => o.borrow().form_data_store.clone(), _ => None };
            let items = store.map(|s| s.borrow().iter().map(|(k, _)| JsVal::Str(k.clone())).collect()).unwrap_or_default();
            Ok(make_seq_iter(items, c.protos.object_proto.clone()))
        }));
        set_non_enum(&fd_proto, "values", nf(move |c, this, _| {
            let store = match this { JsVal::Obj(o) => o.borrow().form_data_store.clone(), _ => None };
            let bp = &c.protos.blob_proto;
            let items = store.map(|s| s.borrow().iter().map(|(_, v)| fd_val_of(v, bp)).collect()).unwrap_or_default();
            Ok(make_seq_iter(items, c.protos.object_proto.clone()))
        }));
        set_non_enum(&fd_proto, "forEach", nf(move |c, this, a| {
            let Some(cb) = a.first().cloned() else { return Ok(JsVal::Undef) };
            let this_arg = a.get(1).cloned().unwrap_or(JsVal::Undef);
            let Some(store) = (match &this { JsVal::Obj(o) => o.borrow().form_data_store.clone(), _ => None }) else { return Ok(JsVal::Undef) };
            let snap = store.borrow().clone();
            for (k, v) in snap {
                let jv = fd_val_of(&v, &c.protos.blob_proto);
                let _ = call_val(c, &cb, this_arg.clone(), vec![jv, JsVal::Str(k), this.clone()])?;
            }
            Ok(JsVal::Undef)
        }));
        set_non_enum_sym(&fd_proto, SYM_ITERATOR, nf(move |c, this, _| {
            let store = match this { JsVal::Obj(o) => o.borrow().form_data_store.clone(), _ => None };
            let bp = &c.protos.blob_proto;
            let items = store.map(|s| s.borrow().iter().map(|(k, v)| js_arr(vec![JsVal::Str(k.clone()), fd_val_of(v, bp)])).collect()).unwrap_or_default();
            Ok(make_seq_iter(items, c.protos.object_proto.clone()))
        }));
    }
    let fd_proto_c = fd_proto.clone();
    let fd_cls = make_native_class(Some("FormData"), fd_proto, fn_proto, move |c, _, a| {
        let mut entries = Vec::new();
        if let Some(JsVal::Node(form_id)) = a.first() {
            if let Some(d) = &c.doc {
                for (k, v) in d.borrow().collect_form_data(*form_id, None) {
                    entries.push((k, FormEntry::Str(v)));
                }
            }
        }
        let o = JsObject::with_proto(fd_proto_c.clone());
        o.borrow_mut().form_data_store = Some(Rc::new(RefCell::new(entries)));
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("FormData".into(), JsVal::Class(fd_cls), false);

    // Real async fetch(url, init) -> Promise<Response>
    global.borrow_mut().define("fetch".into(), nf(|c, _, a| {
        let raw_url = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let resolved = ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw_url)).map(|u| u.raw).unwrap_or(raw_url);
        let mut method = "GET".to_string();
        let mut headers = Vec::new();
        let mut body_val: Option<JsVal> = None;
        let mut redirect = RedirectMode::Follow;
        let mut credentials = CredentialsMode::SameOrigin;
        let mut signal_id: Option<u64> = None;
        if let Some(JsVal::Obj(init)) = a.get(1) {
            let g = init.borrow();
            if let Some(JsVal::Obj(sig)) = g.props.get("signal") {
                signal_id = sig.borrow().props.get("__madify_abort_id").map(|v| v.to_num() as u64);
            }
            if let Some(m) = g.props.get("method") { method = m.to_str_val().to_ascii_uppercase(); }
            if let Some(h) = g.props.get("headers") {
                match h {
                    JsVal::Obj(ho) => {
                        let hb = ho.borrow();
                        if let Some(store) = &hb.headers_store {
                            headers.extend(store.borrow().iter().cloned());
                        } else {
                            for (k, v) in &hb.props {
                                if !matches!(v, JsVal::Func(_)) && !k.starts_with("__madify_") {
                                    headers.push((k.clone(), v.to_str_val()));
                                }
                            }
                        }
                    }
                    JsVal::Arr(ha) => for row in ha.borrow().elems.iter() {
                        if let JsVal::Arr(pair) = row {
                            let pb = pair.borrow();
                            if let (Some(k), Some(v)) = (pb.elems.first(), pb.elems.get(1)) { headers.push((k.to_str_val(), v.to_str_val())); }
                        }
                    },
                    _ => {}
                }
            }
            body_val = g.props.get("body").filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)).cloned();
            if let Some(r) = g.props.get("redirect") {
                redirect = match r.to_str_val().as_str() { "manual" => RedirectMode::Manual, "error" => RedirectMode::Error, _ => RedirectMode::Follow };
            }
            if let Some(cr) = g.props.get("credentials") {
                credentials = match cr.to_str_val().as_str() { "omit" => CredentialsMode::Omit, "include" => CredentialsMode::Include, _ => CredentialsMode::SameOrigin };
            }
        }
        let mut body = None;
        if let Some(bv) = body_val {
            if let Some((bytes, ct)) = serialize_fetch_body(c, &bv) {
                if let Some(ct_s) = ct {
                    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                        headers.push(("Content-Type".into(), ct_s));
                    }
                }
                body = Some(bytes);
            }
        }
        if let Some(aid) = signal_id {
            let aborted_reason = c.abort_states.get(&aid).filter(|s| s.aborted).map(|s| s.reason.clone());
            if let Some(reason) = aborted_reason {
                let p = c.new_promise();
                c.reject_promise(&p, abort_err_for(&reason));
                return Ok(JsVal::Promise(p));
            }
        }
        if resolved.starts_with("blob:") {
            let p = c.new_promise();
            match resolve_blob_url_from_ctx(c, &resolved) {
                Some((bytes, mime)) => {
                    let obj = make_response_obj(blob_http_response(resolved, bytes, mime), &c.protos);
                    c.resolve_promise(&p, obj);
                }
                None => {
                    let e = make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Failed to fetch blob URL (not found or revoked)");
                    c.reject_promise(&p, e);
                }
            }
            return Ok(JsVal::Promise(p));
        }
        let id = c.next_fetch_id;
        c.next_fetch_id += 1;
        let p = c.new_promise();
        c.pending_fetch_promises.insert(id, p.clone());
        if let Some(aid) = signal_id {
            if let Some(st) = c.abort_states.get_mut(&aid) {
                st.fetch_ids.push(id);
            }
        }
        c.pending_fetches.push(PendingFetch { fetch_id: id, url: resolved, method, headers, body, redirect, credentials });
        Ok(JsVal::Promise(p))
    }), false);

    // XMLHttpRequest (async + sync)
    let xhr_proto = JsObject::with_proto(protos.event_target_proto.clone());
    {
        set_non_enum(&xhr_proto, "open", nf(|c, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Undef) };
            let method = a.first().map(JsVal::to_str_val).unwrap_or_else(|| "GET".into()).to_ascii_uppercase();
            let raw_url = a.get(1).map(JsVal::to_str_val).unwrap_or_default();
            let resolved = ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw_url)).map(|u| u.raw).unwrap_or(raw_url);
            let is_async = a.get(2).map_or(true, JsVal::is_truthy);
            {
                let mut g = o.borrow_mut();
                g.props.insert("__madify_xhr_method".into(), JsVal::Str(method));
                g.props.insert("__madify_xhr_url".into(), JsVal::Str(resolved));
                g.props.insert("__madify_xhr_async".into(), JsVal::Bool(is_async));
                g.props.insert("__madify_xhr_req_hdrs".into(), js_arr_empty());
                g.props.insert("readyState".into(), JsVal::Num(1.0));
                g.props.insert("status".into(), JsVal::Num(0.0));
                g.props.insert("statusText".into(), JsVal::Str(String::new()));
                g.props.insert("responseText".into(), JsVal::Str(String::new()));
                g.props.insert("response".into(), JsVal::Str(String::new()));
                g.headers_store = None;
            }
            let eo = JsObject::with_proto(c.protos.event_proto.clone());
            eo.borrow_mut().props.insert("type".into(), JsVal::Str("readystatechange".into()));
            fire_obj_event(c, &o, "readystatechange", JsVal::Obj(eo));
            Ok(JsVal::Undef)
        }));
        set_non_enum(&xhr_proto, "setRequestHeader", nf(|_, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Undef) };
            if let (Some(k), Some(v)) = (a.first(), a.get(1)) {
                if let Some(JsVal::Arr(arr)) = o.borrow().props.get("__madify_xhr_req_hdrs").cloned() {
                    arr.borrow_mut().elems.push(js_arr(vec![JsVal::Str(k.to_str_val()), JsVal::Str(v.to_str_val())]));
                }
            }
            Ok(JsVal::Undef)
        }));
        set_non_enum(&xhr_proto, "overrideMimeType", nf(|_, this, a| {
            if let (JsVal::Obj(o), Some(m)) = (this, a.first()) {
                o.borrow_mut().props.insert("__madify_xhr_mime".into(), JsVal::Str(m.to_str_val()));
            }
            Ok(JsVal::Undef)
        }));
        set_non_enum(&xhr_proto, "getResponseHeader", nf(|_, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Null) };
            let name = a.first().map(JsVal::to_str_val).unwrap_or_default().to_ascii_lowercase();
            let store = o.borrow().headers_store.clone();
            let Some(st) = store else { return Ok(JsVal::Null) };
            let matched: Vec<String> = st.borrow().iter().filter(|(k, _)| k.eq_ignore_ascii_case(&name)).map(|(_, v)| v.clone()).collect();
            Ok(if matched.is_empty() { JsVal::Null } else { JsVal::Str(matched.join(", ")) })
        }));
        set_non_enum(&xhr_proto, "getAllResponseHeaders", nf(|_, this, _| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Str(String::new())) };
            let store = o.borrow().headers_store.clone();
            let Some(st) = store else { return Ok(JsVal::Str(String::new())) };
            let s: String = st.borrow().iter().map(|(k, v)| format!("{}: {v}\r\n", k.to_ascii_lowercase())).collect();
            Ok(JsVal::Str(s))
        }));
        set_non_enum(&xhr_proto, "abort", nf(|c, this, _| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Undef) };
            let fid = o.borrow_mut().props.remove("__madify_xhr_fetch_id").map(|v| v.to_num() as u64);
            if let Some(id) = fid {
                c.pending_xhr.remove(&id);
                c.pending_fetches.retain(|f| f.fetch_id != id);
            }
            o.borrow_mut().props.insert("readyState".into(), JsVal::Num(0.0));
            let eo = JsObject::with_proto(c.protos.event_proto.clone());
            eo.borrow_mut().props.insert("type".into(), JsVal::Str("abort".into()));
            fire_obj_event(c, &o, "abort", JsVal::Obj(eo));
            let eo2 = JsObject::with_proto(c.protos.event_proto.clone());
            eo2.borrow_mut().props.insert("type".into(), JsVal::Str("loadend".into()));
            fire_obj_event(c, &o, "loadend", JsVal::Obj(eo2));
            Ok(JsVal::Undef)
        }));
        set_non_enum(&xhr_proto, "send", nf(|c, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Undef) };
            let (method, url, is_async, with_creds, raw_hdrs) = {
                let g = o.borrow();
                let m = g.props.get("__madify_xhr_method").map(JsVal::to_str_val).unwrap_or_else(|| "GET".into());
                let u = g.props.get("__madify_xhr_url").map(JsVal::to_str_val).unwrap_or_default();
                let asy = g.props.get("__madify_xhr_async").map_or(true, JsVal::is_truthy);
                let wc = g.props.get("withCredentials").is_some_and(JsVal::is_truthy);
                let hdrs = g.props.get("__madify_xhr_req_hdrs").cloned();
                (m, u, asy, wc, hdrs)
            };
            let mut headers = Vec::new();
            if let Some(JsVal::Arr(arr)) = raw_hdrs {
                for row in arr.borrow().elems.iter() {
                    if let JsVal::Arr(pair) = row {
                        let pb = pair.borrow();
                        if let (Some(k), Some(v)) = (pb.elems.first(), pb.elems.get(1)) {
                            headers.push((k.to_str_val(), v.to_str_val()));
                        }
                    }
                }
            }
            let body = if let Some(bv) = a.first().filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)) {
                if let Some((bytes, ct)) = serialize_fetch_body(c, bv) {
                    if let Some(ct_s) = ct {
                        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                            headers.push(("Content-Type".into(), ct_s));
                        }
                    }
                    Some(bytes)
                } else { None }
            } else { None };
            if url.starts_with("blob:") {
                let res = match resolve_blob_url_from_ctx(c, &url) {
                    Some((bytes, mime)) => Ok(blob_http_response(url, bytes, mime)),
                    None => Err(NetErr { code: 0 }),
                };
                apply_xhr_response(c, &o, res);
                return Ok(JsVal::Undef);
            }
            let credentials = if with_creds { CredentialsMode::Include } else { CredentialsMode::SameOrigin };
            if is_async {
                let id = c.next_fetch_id;
                c.next_fetch_id += 1;
                o.borrow_mut().props.insert("__madify_xhr_fetch_id".into(), JsVal::Num(id as f64));
                c.pending_xhr.insert(id, o);
                c.pending_fetches.push(PendingFetch {
                    fetch_id: id,
                    url,
                    method,
                    headers,
                    body,
                    redirect: RedirectMode::Follow,
                    credentials,
                });
            } else {
                let req = HttpRequest { method, url, body, headers, redirect: RedirectMode::Follow, credentials };
                let jar = c.jar.clone().unwrap_or_else(|| CookieJar::new(None));
                let initiator = ParsedUrl::parse(&c.page_url).map(|u| u.origin());
                let res = net::fetch(&req, &jar, c.ext.as_deref(), c.adblock, initiator.as_deref(), "xmlhttprequest", &|| { net::record_blocked(); });
                apply_xhr_response(c, &o, res);
            }
            Ok(JsVal::Undef)
        }));
    }
    let xhr_proto_c = xhr_proto.clone();
    let xhr_cls = make_native_class(Some("XMLHttpRequest"), xhr_proto, fn_proto, move |c, _, _| {
        let o = JsObject::with_proto(xhr_proto_c.clone());
        let upload = JsObject::with_proto(c.protos.event_target_proto.clone());
        let mut g = o.borrow_mut();
        g.props.insert("readyState".into(), JsVal::Num(0.0));
        g.props.insert("status".into(), JsVal::Num(0.0));
        g.props.insert("statusText".into(), JsVal::Str(String::new()));
        g.props.insert("responseURL".into(), JsVal::Str(String::new()));
        g.props.insert("responseText".into(), JsVal::Str(String::new()));
        g.props.insert("response".into(), JsVal::Str(String::new()));
        g.props.insert("responseType".into(), JsVal::Str(String::new()));
        g.props.insert("withCredentials".into(), JsVal::Bool(false));
        g.props.insert("timeout".into(), JsVal::Num(0.0));
        g.props.insert("upload".into(), JsVal::Obj(upload));
        g.props.insert("UNSENT".into(), JsVal::Num(0.0));
        g.props.insert("OPENED".into(), JsVal::Num(1.0));
        g.props.insert("HEADERS_RECEIVED".into(), JsVal::Num(2.0));
        g.props.insert("LOADING".into(), JsVal::Num(3.0));
        g.props.insert("DONE".into(), JsVal::Num(4.0));
        drop(g);
        Ok(JsVal::Obj(o))
    });
    {
        let mut sp = xhr_cls.statics.borrow_mut();
        sp.props.insert("UNSENT".into(), JsVal::Num(0.0));
        sp.props.insert("OPENED".into(), JsVal::Num(1.0));
        sp.props.insert("HEADERS_RECEIVED".into(), JsVal::Num(2.0));
        sp.props.insert("LOADING".into(), JsVal::Num(3.0));
        sp.props.insert("DONE".into(), JsVal::Num(4.0));
    }
    global.borrow_mut().define("XMLHttpRequest".into(), JsVal::Class(xhr_cls), false);

    // WebSocket
    let ws_proto = JsObject::with_proto(protos.event_target_proto.clone());
    {
        set_non_enum(&ws_proto, "send", nf(|c, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Undef) };
            let (ws_id, rs) = {
                let g = o.borrow();
                (
                    g.props.get("__madify_ws_id").map(|v| v.to_num() as u64).unwrap_or(0),
                    g.props.get("readyState").map_or(0.0, JsVal::to_num),
                )
            };
            if rs as i32 != 1 {
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "InvalidStateError", "WebSocket is not open")));
            }
            if ws_id == 0 { return Ok(JsVal::Undef); }
            let Some(data) = a.into_iter().next() else { return Ok(JsVal::Undef) };
            if let Some(bytes) = match &data {
                JsVal::Obj(bo) => {
                    let g = bo.borrow();
                    g.buffer.as_ref().map(|buf| {
                        let b = buf.borrow();
                        match g.byte_view {
                            Some((off, len)) => b[off.min(b.len())..off.saturating_add(len).min(b.len())].to_vec(),
                            None => b.clone(),
                        }
                    })
                }
                _ => None,
            } {
                c.out_ws_cmds.push(OutWsCmd::SendBinary { ws_id, data: bytes });
            } else {
                c.out_ws_cmds.push(OutWsCmd::SendText { ws_id, text: data.to_str_val() });
            }
            Ok(JsVal::Undef)
        }));
        set_non_enum(&ws_proto, "close", nf(|c, this, a| {
            let JsVal::Obj(o) = this else { return Ok(JsVal::Undef) };
            let ws_id = o.borrow().props.get("__madify_ws_id").map(|v| v.to_num() as u64).unwrap_or(0);
            let code = a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(1000, |v| v.to_num() as u16);
            let reason = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_default();
            o.borrow_mut().props.insert("readyState".into(), JsVal::Num(2.0));
            if ws_id != 0 {
                c.out_ws_cmds.push(OutWsCmd::Close { ws_id, code, reason });
            }
            Ok(JsVal::Undef)
        }));
    }
    let ws_proto_c = ws_proto.clone();
    let ws_cls = make_native_class(Some("WebSocket"), ws_proto, fn_proto, move |c, _, a| {
        let raw_url = a.first().map(JsVal::to_str_val).unwrap_or_default();
        if raw_url.is_empty() {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "SyntaxError", "Invalid WebSocket URL")));
        }
        let protocols = match a.get(1) {
            Some(JsVal::Str(s)) => vec![s.clone()],
            Some(JsVal::Arr(arr)) => arr.borrow().elems.iter().map(JsVal::to_str_val).collect(),
            _ => Vec::new(),
        };
        let ws_id = c.next_ws_id;
        c.next_ws_id += 1;
        let o = JsObject::with_proto(ws_proto_c.clone());
        {
            let mut g = o.borrow_mut();
            g.props.insert("__madify_ws_id".into(), JsVal::Num(ws_id as f64));
            g.props.insert("url".into(), JsVal::Str(raw_url.clone()));
            g.props.insert("readyState".into(), JsVal::Num(0.0));
            g.props.insert("protocol".into(), JsVal::Str(String::new()));
            g.props.insert("binaryType".into(), JsVal::Str("blob".into()));
            g.props.insert("CONNECTING".into(), JsVal::Num(0.0));
            g.props.insert("OPEN".into(), JsVal::Num(1.0));
            g.props.insert("CLOSING".into(), JsVal::Num(2.0));
            g.props.insert("CLOSED".into(), JsVal::Num(3.0));
        }
        let origin = ParsedUrl::parse(&c.page_url).map(|u| u.origin());
        c.ws_sockets.insert(ws_id, o.clone());
        c.out_ws_cmds.push(OutWsCmd::Connect { ws_id, url: raw_url, protocols, origin });
        Ok(JsVal::Obj(o))
    });
    {
        let mut sp = ws_cls.statics.borrow_mut();
        sp.props.insert("CONNECTING".into(), JsVal::Num(0.0));
        sp.props.insert("OPEN".into(), JsVal::Num(1.0));
        sp.props.insert("CLOSING".into(), JsVal::Num(2.0));
        sp.props.insert("CLOSED".into(), JsVal::Num(3.0));
    }
    global.borrow_mut().define("WebSocket".into(), JsVal::Class(ws_cls), false);

    // DOMParser
    let dp_proto = JsObject::with_proto(protos.object_proto.clone());
    set_non_enum(&dp_proto, "parseFromString", nf(|c, _, a| {
        let src = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let doc = Rc::new(RefCell::new(html::parse_html(&src)));
        let root = doc.borrow().root;
        Ok(make_extra_doc_obj(doc, root, &c.protos))
    }));
    let dp_proto_c = dp_proto.clone();
    let dp_cls = make_native_class(Some("DOMParser"), dp_proto, fn_proto, move |_, _, _| {
        Ok(JsVal::Obj(JsObject::with_proto(dp_proto_c.clone())))
    });
    global.borrow_mut().define("DOMParser".into(), JsVal::Class(dp_cls), false);

    // history
    let history = JsObject::with_proto(protos.object_proto.clone());
    {
        let mut hp = history.borrow_mut();
        hp.getters.insert("length".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| Ok(JsVal::Num(c.history_stack.len() as f64))))));
        hp.getters.insert("state".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(c.history_stack.get(c.history_idx).map(|(_, s)| s.clone()).unwrap_or(JsVal::Null))
        }))));
        hp.props.insert("pushState".into(), nf(|c, _, a| {
            let state = a.first().cloned().unwrap_or(JsVal::Null);
            let url = a.get(2).filter(|v| !matches!(v, JsVal::Undef | JsVal::Null))
                .map(|u| {
                    let raw = u.to_str_val();
                    ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw)).map(|p| p.raw).unwrap_or(raw)
                })
                .unwrap_or_else(|| c.page_url.clone());
            c.history_stack.truncate(c.history_idx + 1);
            c.history_stack.push((url.clone(), state));
            c.history_idx = c.history_stack.len() - 1;
            c.page_url = url.clone();
            c.out_actions.push(OutAction::HistoryPush(url));
            Ok(JsVal::Undef)
        }));
        hp.props.insert("replaceState".into(), nf(|c, _, a| {
            let state = a.first().cloned().unwrap_or(JsVal::Null);
            let url = a.get(2).filter(|v| !matches!(v, JsVal::Undef | JsVal::Null))
                .map(|u| {
                    let raw = u.to_str_val();
                    ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw)).map(|p| p.raw).unwrap_or(raw)
                })
                .unwrap_or_else(|| c.page_url.clone());
            if let Some(slot) = c.history_stack.get_mut(c.history_idx) {
                *slot = (url.clone(), state);
            } else {
                c.history_stack.push((url.clone(), state));
                c.history_idx = c.history_stack.len() - 1;
            }
            c.page_url = url.clone();
            c.out_actions.push(OutAction::HistoryReplace(url));
            Ok(JsVal::Undef)
        }));
        hp.props.insert("back".into(), nf(|c, _, _| {
            c.out_actions.push(OutAction::HistoryGo(-1));
            Ok(JsVal::Undef)
        }));
        hp.props.insert("forward".into(), nf(|c, _, _| {
            c.out_actions.push(OutAction::HistoryGo(1));
            Ok(JsVal::Undef)
        }));
        hp.props.insert("go".into(), nf(|c, _, a| {
            let d = a.first().map_or(0, |v| v.to_num() as i32);
            if d != 0 { c.out_actions.push(OutAction::HistoryGo(d)); }
            Ok(JsVal::Undef)
        }));
    }
    global.borrow_mut().define("history".into(), JsVal::Obj(history), false);

    // window open/close, viewport, scroll, getComputedStyle, matchMedia, customElements
    if let Some(JsVal::Obj(win_o)) = global.borrow().get("window") {
        let mut wg = win_o.borrow_mut();
        wg.getters.insert("innerWidth".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(0.0, |b| b.borrow().vw as f64)))
        }))));
        wg.getters.insert("innerHeight".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(0.0, |b| b.borrow().vh as f64)))
        }))));
        wg.getters.insert("outerWidth".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(0.0, |b| b.borrow().vw as f64)))
        }))));
        wg.getters.insert("outerHeight".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(0.0, |b| b.borrow().vh as f64)))
        }))));
        wg.getters.insert("scrollX".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(0.0, |b| b.borrow().scroll_x as f64)))
        }))));
        wg.getters.insert("scrollY".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(0.0, |b| b.borrow().scroll_y as f64)))
        }))));
        wg.getters.insert("pageXOffset".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(0.0, |b| b.borrow().scroll_x as f64)))
        }))));
        wg.getters.insert("pageYOffset".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Num(c.layout_bridge.as_ref().map_or(0.0, |b| b.borrow().scroll_y as f64)))
        }))));
        wg.getters.insert("devicePixelRatio".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            let dpr = c.layout_bridge.as_ref().map_or(1.0, |b| {
                let d = b.borrow().dpr;
                if d > 0.0 { d as f64 } else { 1.0 }
            });
            Ok(JsVal::Num(dpr))
        }))));
        wg.getters.insert("origin".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Str(ParsedUrl::parse(&c.page_url).map(|p| p.origin()).unwrap_or_else(|| "null".into())))
        }))));
        wg.getters.insert("isSecureContext".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            let secure = ParsedUrl::parse(&c.page_url).is_some_and(|p| {
                matches!(p.scheme.as_str(), "https" | "chrome-extension")
                    || (p.scheme == "http" && matches!(p.host.as_str(), "localhost" | "127.0.0.1" | "::1"))
            });
            Ok(JsVal::Bool(secure))
        }))));
    }
    global.borrow_mut().define("postMessage".into(), nf(|c, _, a| {
        let data = a.first().cloned().unwrap_or(JsVal::Undef);
        c.microtasks.push_back(Microtask::Call {
            func: nf(move |ctx, _, _| {
                let origin = ParsedUrl::parse(&ctx.page_url).map(|p| p.origin()).unwrap_or_else(|| "null".into());
                let src = ctx.global.borrow().get("window").unwrap_or(JsVal::Null);
                let ts = ctx.start_instant.elapsed().as_secs_f64() * 1000.0;
                let ev = JsObject::with_proto(ctx.protos.message_event_proto.clone());
                {
                    let mut eg = ev.borrow_mut();
                    eg.props.insert("type".into(), JsVal::Str("message".into()));
                    eg.props.insert("data".into(), data.clone());
                    eg.props.insert("origin".into(), JsVal::Str(origin));
                    eg.props.insert("source".into(), src);
                    eg.props.insert("lastEventId".into(), JsVal::Str(String::new()));
                    eg.props.insert("bubbles".into(), JsVal::Bool(false));
                    eg.props.insert("cancelable".into(), JsVal::Bool(false));
                    eg.props.insert("defaultPrevented".into(), JsVal::Bool(false));
                    eg.props.insert("eventPhase".into(), JsVal::Num(0.0));
                    eg.props.insert("isTrusted".into(), JsVal::Bool(true));
                    eg.props.insert("timeStamp".into(), JsVal::Num(ts));
                }
                dispatch_node_event_obj(ctx, WINDOW_NODE_ID, &ev);
                Ok(JsVal::Undef)
            }),
            this: JsVal::Undef,
            args: Vec::new(),
            next: None,
        });
        Ok(JsVal::Undef)
    }), false);
    global.borrow_mut().define("open".into(), nf(|c, _, a| {
        if !(c.in_user_gesture || c.ext_id.is_some()) {
            return Ok(JsVal::Null);
        }
        let raw = a.first().filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)).map(JsVal::to_str_val).unwrap_or_default();
        let resolved = if raw.is_empty() {
            "about:blank".to_string()
        } else {
            ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw)).map(|u| u.raw).unwrap_or(raw)
        };
        c.out_actions.push(OutAction::OpenTab(resolved));
        let stub = JsObject::with_proto(c.protos.object_proto.clone());
        let stub_weak = Rc::downgrade(&stub);
        {
            let mut sg = stub.borrow_mut();
            sg.props.insert("closed".into(), JsVal::Bool(false));
            sg.props.insert("close".into(), nf(move |_, _, _| {
                if let Some(o) = stub_weak.upgrade() {
                    o.borrow_mut().props.insert("closed".into(), JsVal::Bool(true));
                }
                Ok(JsVal::Undef)
            }));
        }
        Ok(JsVal::Obj(stub))
    }), false);
    global.borrow_mut().define("close".into(), nf(|c, _, _| {
        if c.opened_by_script || c.caller_tab_id == Some(u64::MAX) || c.ext_id.is_some() {
            c.out_actions.push(OutAction::CloseTab);
        }
        Ok(JsVal::Undef)
    }), false);
    global.borrow_mut().define("scrollTo".into(), nf(|c, _, a| {
        let Some(b_rc) = c.layout_bridge.clone() else { return Ok(JsVal::Undef) };
        let mut b = b_rc.borrow_mut();
        let (x, y) = match a.first() {
            Some(JsVal::Obj(o)) => {
                let g = o.borrow();
                (
                    g.props.get("left").map_or(b.scroll_x, |v| v.to_num() as f32),
                    g.props.get("top").map_or(b.scroll_y, |v| v.to_num() as f32),
                )
            }
            _ => (
                a.first().map_or(b.scroll_x, |v| v.to_num() as f32),
                a.get(1).map_or(b.scroll_y, |v| v.to_num() as f32),
            ),
        };
        b.scroll_x = x.max(0.0);
        b.scroll_y = y.max(0.0);
        b.pending_scroll = Some((b.scroll_x, b.scroll_y));
        Ok(JsVal::Undef)
    }), false);
    global.borrow_mut().define("scrollBy".into(), nf(|c, _, a| {
        let Some(b_rc) = c.layout_bridge.clone() else { return Ok(JsVal::Undef) };
        let mut b = b_rc.borrow_mut();
        let (dx, dy) = match a.first() {
            Some(JsVal::Obj(o)) => {
                let g = o.borrow();
                (
                    g.props.get("left").map_or(0.0, |v| v.to_num() as f32),
                    g.props.get("top").map_or(0.0, |v| v.to_num() as f32),
                )
            }
            _ => (
                a.first().map_or(0.0, |v| v.to_num() as f32),
                a.get(1).map_or(0.0, |v| v.to_num() as f32),
            ),
        };
        b.scroll_x = (b.scroll_x + dx).max(0.0);
        b.scroll_y = (b.scroll_y + dy).max(0.0);
        b.pending_scroll = Some((b.scroll_x, b.scroll_y));
        Ok(JsVal::Undef)
    }), false);
    global.borrow_mut().define("getComputedStyle".into(), nf(|c, _, a| {
        let st = match (a.first(), &c.layout_bridge) {
            (Some(JsVal::Node(nid)), Some(b_rc)) => b_rc.borrow().styles.get(nid.0).cloned().unwrap_or_default(),
            _ => ComputedStyle::default(),
        };
        let rect = match (a.first(), &c.layout_bridge) {
            (Some(JsVal::Node(nid)), Some(b_rc)) => b_rc.borrow().node_rects.get(nid).copied(),
            _ => None,
        };
        Ok(computed_style_to_obj(&st, &c.protos.object_proto, rect))
    }), false);
    global.borrow_mut().define("matchMedia".into(), nf(|c, _, a| {
        let query = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let (dark, vw, vh) = c.layout_bridge.as_ref()
            .map(|b| { let br = b.borrow(); (br.dark, br.vw, br.vh) })
            .unwrap_or((false, 0.0, 0.0));
        let matches = css::media_matches(&query, dark, vw, vh);
        let mql = JsObject::with_proto(c.protos.event_target_proto.clone());
        {
            let mut g = mql.borrow_mut();
            g.props.insert("matches".into(), JsVal::Bool(matches));
            g.props.insert("media".into(), JsVal::Str(query));
            g.props.insert("addListener".into(), nf(|ctx, this, la| {
                if let Some(cb) = la.first() { add_event_listener_on(ctx, &this, "change".into(), cb.clone(), None); }
                Ok(JsVal::Undef)
            }));
            g.props.insert("removeListener".into(), nf(|ctx, this, la| {
                if let Some(cb) = la.first() { remove_event_listener_on(ctx, &this, "change", cb, None); }
                Ok(JsVal::Undef)
            }));
        }
        Ok(JsVal::Obj(mql))
    }), false);

    let ce_reg = JsObject::with_proto(protos.object_proto.clone());
    {
        let mut cg = ce_reg.borrow_mut();
        cg.props.insert("define".into(), nf(|c, _, a| {
            let Some(raw_name) = a.first().map(JsVal::to_str_val) else { return Ok(JsVal::Undef) };
            let name = raw_name.to_ascii_lowercase();
            let Some(ctor) = a.get(1).cloned().filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))) else {
                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "customElements.define constructor must be a function")));
            };
            let observed_attrs = match get_prop(c, &ctor, "observedAttributes") {
                Ok(JsVal::Arr(arr)) => arr.borrow().elems.iter().map(JsVal::to_str_val).collect(),
                _ => Vec::new(),
            };
            c.custom_elements.insert(name.clone(), CustomElemDef { ctor: ctor.clone(), observed_attrs });
            if let Some(waiters) = c.custom_elem_waiters.remove(&name) {
                for p in waiters { c.resolve_promise(&p, ctor.clone()); }
            }
            if let Some(doc_rc) = c.doc.clone() {
                let ids: Vec<NodeId> = {
                    let db = doc_rc.borrow();
                    db.get_elements_by_tag_name(db.root, &name)
                };
                for nid in ids {
                    notify_custom_elem_connected(c, nid);
                }
            }
            Ok(JsVal::Undef)
        }));
        cg.props.insert("get".into(), nf(|c, _, a| {
            let name = a.first().map(JsVal::to_str_val).unwrap_or_default().to_ascii_lowercase();
            Ok(c.custom_elements.get(&name).map(|d| d.ctor.clone()).unwrap_or(JsVal::Undef))
        }));
        cg.props.insert("whenDefined".into(), nf(|c, _, a| {
            let name = a.first().map(JsVal::to_str_val).unwrap_or_default().to_ascii_lowercase();
            let p = c.new_promise();
            if let Some(def) = c.custom_elements.get(&name) {
                let ctor = def.ctor.clone();
                c.resolve_promise(&p, ctor);
            } else {
                c.custom_elem_waiters.entry(name).or_default().push(p.clone());
            }
            Ok(JsVal::Promise(p))
        }));
        cg.props.insert("upgrade".into(), nf(|c, _, a| {
            let Some(JsVal::Node(root_id)) = a.first() else { return Ok(JsVal::Undef) };
            let Some(doc_rc) = c.doc.clone() else { return Ok(JsVal::Undef) };
            let mut stack = vec![*root_id];
            let mut matched = Vec::new();
            {
                let db = doc_rc.borrow();
                while let Some(nid) = stack.pop() {
                    if let Some(el) = db.elem(nid) {
                        if c.custom_elements.contains_key(&el.tag) {
                            matched.push(nid);
                        }
                    }
                    for ch in db.children_of(nid).into_iter().rev() {
                        stack.push(ch);
                    }
                }
            }
            for nid in matched {
                notify_custom_elem_connected(c, nid);
            }
            Ok(JsVal::Undef)
        }));
    }
    global.borrow_mut().define("customElements".into(), JsVal::Obj(ce_reg), false);

    // importScripts (for MV3 classic service workers adapted by crx::adapt)
    global.borrow_mut().define("importScripts".into(), nf(|c, _, a| {
        let (Some(rt), Some(eid)) = (c.ext.clone(), c.ext_id.clone()) else { return Ok(JsVal::Undef) };
        let g_env = c.global.clone();
        let base = ParsedUrl::parse(&c.page_url);
        for arg in a {
            let spec = arg.to_str_val();
            let resolved = base.as_ref().and_then(|b| b.resolve(&spec)).map(|u| u.raw).unwrap_or(spec);
            let raw_path = ParsedUrl::parse(&resolved)
                .map(|u| u.path)
                .unwrap_or_else(|| resolved.trim_start_matches("chrome-extension://").split_once('/').map(|(_, r)| r).unwrap_or(&resolved).to_string());
            let decoded = percent_decode(raw_path.trim_start_matches('/'));
            let Some((bytes, _)) = rt.read_file(&eid, &decoded) else {
                return Err(JsErr::Throw(make_error_obj_with_proto(
                    c.protos.error_proto.clone(),
                    "Error",
                    &format!("importScripts: failed to load '{decoded}'"),
                )));
            };
            let code = String::from_utf8(bytes).map_err(|_| {
                JsErr::Throw(make_error_obj_with_proto(
                    c.protos.error_proto.clone(),
                    "Error",
                    &format!("importScripts: invalid UTF-8 in '{decoded}'"),
                ))
            })?;
            let toks = lex_spanned_at(&code, 0).map_err(|e| {
                JsErr::Throw(make_error_obj_with_proto(
                    c.protos.error_proto.clone(),
                    "SyntaxError",
                    &format!("importScripts('{decoded}'): {e}"),
                ))
            })?;
            let stmts = Parser::with_source(toks, &code).parse_program().map_err(|e| {
                JsErr::Throw(make_error_obj_with_proto(
                    c.protos.error_proto.clone(),
                    "SyntaxError",
                    &format!("importScripts('{decoded}'): {e}"),
                ))
            })?;
            hoist_decls(&g_env, &stmts, None);
            exec_block(c, &g_env, &stmts, None)?;
            drain_microtasks_ctx(c);
        }
        Ok(JsVal::Undef)
    }), false);

    let loc = make_obj();
    {
        let mut lp = loc.borrow_mut();
        lp.getters.insert("href".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| Ok(JsVal::Str(c.page_url.clone()))))));
        lp.setters.insert("href".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, a| {
            if let Some(u) = a.first() {
                let raw = u.to_str_val();
                let target = ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw)).map(|p| p.raw).unwrap_or(raw);
                c.nav_request = Some(target);
            }
            Ok(JsVal::Undef)
        }))));
        lp.getters.insert("protocol".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Str(ParsedUrl::parse(&c.page_url).map(|p| format!("{}:", p.scheme)).unwrap_or_default()))
        }))));
        lp.getters.insert("hostname".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Str(ParsedUrl::parse(&c.page_url).map(|p| p.host).unwrap_or_default()))
        }))));
        lp.getters.insert("host".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Str(ParsedUrl::parse(&c.page_url).map(|p| match p.port { Some(port) => format!("{}:{port}", p.host), None => p.host }).unwrap_or_default()))
        }))));
        lp.getters.insert("port".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Str(ParsedUrl::parse(&c.page_url).and_then(|p| p.port).map(|n| n.to_string()).unwrap_or_default()))
        }))));
        lp.getters.insert("pathname".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Str(ParsedUrl::parse(&c.page_url).map(|p| p.path).unwrap_or_default()))
        }))));
        lp.setters.insert("pathname".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, a| {
            if let Some(v) = a.first() {
                let raw = v.to_str_val();
                let path = if raw.starts_with('/') { raw } else { format!("/{raw}") };
                let next = if let Some(p) = ParsedUrl::parse(&c.page_url) {
                    let mut s = format!("{}{}", p.origin(), path);
                    if let Some(q) = p.query.as_deref().filter(|s| !s.is_empty()) {
                        s.push('?');
                        s.push_str(q);
                    }
                    if let Some(f) = p.fragment.as_deref().filter(|s| !s.is_empty()) {
                        s.push('#');
                        s.push_str(f);
                    }
                    s
                } else {
                    path
                };
                c.out_actions.push(OutAction::Navigate { url: next, replace: false });
            }
            Ok(JsVal::Undef)
        }))));
        lp.getters.insert("search".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Str(ParsedUrl::parse(&c.page_url).and_then(|p| p.query).filter(|s| !s.is_empty()).map(|q| format!("?{q}")).unwrap_or_default()))
        }))));
        lp.setters.insert("search".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, a| {
            if let Some(v) = a.first() {
                let raw = v.to_str_val();
                let q = raw.strip_prefix('?').unwrap_or(&raw);
                let next = if let Some(p) = ParsedUrl::parse(&c.page_url) {
                    let mut s = format!("{}{}", p.origin(), p.path);
                    if !q.is_empty() {
                        s.push('?');
                        s.push_str(q);
                    }
                    if let Some(f) = p.fragment.as_deref().filter(|s| !s.is_empty()) {
                        s.push('#');
                        s.push_str(f);
                    }
                    s
                } else {
                    raw
                };
                c.out_actions.push(OutAction::Navigate { url: next, replace: false });
            }
            Ok(JsVal::Undef)
        }))));
        lp.getters.insert("hash".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Str(ParsedUrl::parse(&c.page_url).and_then(|p| p.fragment).filter(|s| !s.is_empty()).map(|f| format!("#{f}")).unwrap_or_default()))
        }))));
        lp.setters.insert("hash".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, a| {
            if let Some(v) = a.first() {
                let raw = v.to_str_val();
                let frag = raw.strip_prefix('#').unwrap_or(&raw);
                let base = c.page_url.split('#').next().unwrap_or(&c.page_url);
                let next = if frag.is_empty() { base.to_string() } else { format!("{base}#{frag}") };
                c.page_url = next.clone();
                c.out_actions.push(OutAction::HashChange(next));
            }
            Ok(JsVal::Undef)
        }))));
        lp.getters.insert("origin".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Str(ParsedUrl::parse(&c.page_url).map(|p| p.origin()).unwrap_or_default()))
        }))));
        lp.props.insert("assign".into(), nf(|c, _, a| {
            if let Some(u) = a.first() {
                let raw = u.to_str_val();
                c.nav_request = Some(ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw)).map(|p| p.raw).unwrap_or(raw));
            }
            Ok(JsVal::Undef)
        }));
        lp.props.insert("replace".into(), nf(|c, _, a| {
            if let Some(u) = a.first() {
                let raw = u.to_str_val();
                let target = ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw)).map(|p| p.raw).unwrap_or(raw);
                c.out_actions.push(OutAction::Navigate { url: target, replace: true });
            }
            Ok(JsVal::Undef)
        }));
        lp.props.insert("reload".into(), nf(|c, _, _| {
            c.out_actions.push(OutAction::Reload);
            Ok(JsVal::Undef)
        }));
        lp.props.insert("toString".into(), nf(|c, _, _| Ok(JsVal::Str(c.page_url.clone()))));
    }
    global.borrow_mut().define("location".into(), JsVal::Obj(loc.clone()), false);

    if ctx.doc.is_some() {
        let doc_obj = JsObject::with_proto(protos.node_proto.clone());
        {
            let mut dp = doc_obj.borrow_mut();
            dp.props.insert("__madify_doc".into(), JsVal::Bool(true));
            dp.getters.insert("readyState".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| Ok(JsVal::Str(c.ready_state.clone()))))));
            dp.getters.insert("URL".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| Ok(JsVal::Str(c.page_url.clone()))))));
            dp.getters.insert("documentURI".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| Ok(JsVal::Str(c.page_url.clone()))))));
            dp.props.insert("visibilityState".into(), JsVal::Str("visible".into()));
            dp.props.insert("hidden".into(), JsVal::Bool(false));
            dp.props.insert("referrer".into(), JsVal::Str(String::new()));
            dp.props.insert("characterSet".into(), JsVal::Str("UTF-8".into()));
            dp.props.insert("compatMode".into(), JsVal::Str("CSS1Compat".into()));
            dp.props.insert("nodeType".into(), JsVal::Num(9.0));
            dp.props.insert("nodeName".into(), JsVal::Str("#document".into()));
            dp.props.insert("currentScript".into(), JsVal::Null);
            dp.getters.insert("activeElement".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
                if let Some(nid) = c.layout_bridge.as_ref().and_then(|b| b.borrow().focused_node) {
                    return Ok(JsVal::Node(nid));
                }
                Ok(c.doc.as_ref().and_then(|d| d.borrow().body()).map(JsVal::Node).unwrap_or(JsVal::Null))
            }))));
            dp.getters.insert("scrollingElement".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
                Ok(c.doc.as_ref().and_then(|d| d.borrow().document_element()).map(JsVal::Node).unwrap_or(JsVal::Null))
            }))));
            dp.getters.insert("defaultView".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
                Ok(c.global.borrow().get("window").unwrap_or(JsVal::Null))
            }))));
            dp.getters.insert("forms".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
                let list = c.doc.as_ref().map(|d| { let db = d.borrow(); db.get_elements_by_tag_name(db.root, "form").into_iter().map(JsVal::Node).collect() }).unwrap_or_default();
                Ok(js_arr(list))
            }))));
            dp.getters.insert("images".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
                let list = c.doc.as_ref().map(|d| { let db = d.borrow(); db.get_elements_by_tag_name(db.root, "img").into_iter().map(JsVal::Node).collect() }).unwrap_or_default();
                Ok(js_arr(list))
            }))));
            dp.getters.insert("links".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
                let list = c.doc.as_ref().map(|d| { let db = d.borrow(); db.query_selector_all(db.root, "a[href]").into_iter().map(JsVal::Node).collect() }).unwrap_or_default();
                Ok(js_arr(list))
            }))));
            dp.getters.insert("scripts".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
                let list = c.doc.as_ref().map(|d| { let db = d.borrow(); db.get_elements_by_tag_name(db.root, "script").into_iter().map(JsVal::Node).collect() }).unwrap_or_default();
                Ok(js_arr(list))
            }))));
            dp.props.insert("contains".into(), nf(|c, _, a| {
                let Some(JsVal::Node(other)) = a.first() else { return Ok(JsVal::Bool(false)) };
                Ok(JsVal::Bool(c.doc.as_ref().is_some_and(|d| { let db = d.borrow(); is_node_descendant_or_self(&db, db.root, *other) })))
            }));
            dp.props.insert("write".into(), nf(|c, _, a| {
                let html_s: String = a.iter().map(JsVal::to_str_val).collect();
                if let Some(d) = &c.doc {
                    let body = d.borrow().body();
                    if let Some(bid) = body {
                        let frag_doc = html::parse_html(&html_s);
                        let cur = d.borrow().inner_html(bid);
                        let _ = frag_doc;
                        d.borrow_mut().set_inner_html(bid, &format!("{cur}{html_s}"));
                    }
                }
                Ok(JsVal::Undef)
            }));
            dp.props.insert("location".into(), JsVal::Obj(loc));
            dp.getters.insert("fullscreenElement".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
                Ok(c.fullscreen_el.map(JsVal::Node).unwrap_or(JsVal::Null))
            }))));
            dp.getters.insert("pictureInPictureElement".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
                Ok(c.pip_el.map(JsVal::Node).unwrap_or(JsVal::Null))
            }))));
            dp.props.insert("exitFullscreen".into(), nf(|c, _, _| {
                c.fullscreen_el = None;
                c.out_media_cmds.push(OutMediaCmd::ExitFullscreen);
                let p = c.new_promise();
                c.resolve_promise(&p, JsVal::Undef);
                Ok(JsVal::Promise(p))
            }));
            dp.props.insert("getElementById".into(), nf(|c, _, a| {
                let id = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(c.doc.as_ref().and_then(|d| d.borrow().get_element_by_id(&id)).map(JsVal::Node).unwrap_or(JsVal::Null))
            }));
            dp.props.insert("querySelector".into(), nf(|c, _, a| {
                let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(c.doc.as_ref().and_then(|d| { let db = d.borrow(); db.query_selector(db.root, &sel) }).map(JsVal::Node).unwrap_or(JsVal::Null))
            }));
            dp.props.insert("querySelectorAll".into(), nf(|c, _, a| {
                let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let list = c.doc.as_ref().map(|d| { let db = d.borrow(); db.query_selector_all(db.root, &sel).into_iter().map(JsVal::Node).collect() }).unwrap_or_default();
                Ok(js_arr(list))
            }));
            dp.props.insert("getElementsByTagName".into(), nf(|c, _, a| {
                let tag = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let list = c.doc.as_ref().map(|d| { let db = d.borrow(); db.get_elements_by_tag_name(db.root, &tag).into_iter().map(JsVal::Node).collect() }).unwrap_or_default();
                Ok(js_arr(list))
            }));
            dp.props.insert("getElementsByClassName".into(), nf(|c, _, a| {
                let cls = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let list = c.doc.as_ref().map(|d| { let db = d.borrow(); db.get_elements_by_class_name(db.root, &cls).into_iter().map(JsVal::Node).collect() }).unwrap_or_default();
                Ok(js_arr(list))
            }));
            dp.props.insert("createElement".into(), nf(|c, _, a| {
                let tag = a.first().map(JsVal::to_str_val).unwrap_or_else(|| "div".into());
                Ok(c.doc.as_ref().map(|d| JsVal::Node(d.borrow_mut().create_element(&tag, Vec::new()))).unwrap_or(JsVal::Null))
            }));
            dp.props.insert("createElementNS".into(), nf(|c, _, a| {
                let ns = a.first().filter(|v| !matches!(v, JsVal::Null | JsVal::Undef)).map(JsVal::to_str_val);
                let tag = a.get(1).map(JsVal::to_str_val).unwrap_or_else(|| "div".into());
                Ok(c.doc.as_ref().map(|d| JsVal::Node(d.borrow_mut().create_element_ns(ns.as_deref(), &tag))).unwrap_or(JsVal::Null))
            }));
            dp.props.insert("createTextNode".into(), nf(|c, _, a| {
                let txt = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(c.doc.as_ref().map(|d| JsVal::Node(d.borrow_mut().create_text(&txt))).unwrap_or(JsVal::Null))
            }));
            dp.props.insert("createComment".into(), nf(|c, _, a| {
                let txt = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(c.doc.as_ref().map(|d| JsVal::Node(d.borrow_mut().create_comment(&txt))).unwrap_or(JsVal::Null))
            }));
            dp.props.insert("createDocumentFragment".into(), nf(|c, _, _| {
                Ok(c.doc.as_ref().map(|d| JsVal::Node(d.borrow_mut().create_document_fragment())).unwrap_or(JsVal::Null))
            }));
        }
        global.borrow_mut().define("document".into(), JsVal::Obj(doc_obj), false);
    }
}

fn make_event_obj(event_name: &str) -> JsVal {
    let ev = event_name.to_string();
    let o = make_obj();
    let e1 = ev.clone();
    o.borrow_mut().props.insert("addListener".into(), nf(move |c, _, a| {
        if let Some(cb) = a.into_iter().next() { c.ext_listeners.entry(e1.clone()).or_default().push(cb); }
        Ok(JsVal::Undef)
    }));
    let e2 = ev.clone();
    o.borrow_mut().props.insert("removeListener".into(), nf(move |c, _, a| {
        if let Some(cb) = a.first() {
            if let Some(list) = c.ext_listeners.get_mut(&e2) { list.retain(|x| !strict_eq(x, cb)); }
        }
        Ok(JsVal::Undef)
    }));
    let e3 = ev;
    o.borrow_mut().props.insert("hasListener".into(), nf(move |c, _, a| {
        let has = a.first().is_some_and(|cb| c.ext_listeners.get(&e3).is_some_and(|l| l.iter().any(|x| strict_eq(x, cb))));
        Ok(JsVal::Bool(has))
    }));
    JsVal::Obj(o)
}

fn normalize_int_json(v: Value) -> Value {
    match v {
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if f.is_finite() && f.fract() == 0.0 && f >= 0.0 && f <= u64::MAX as f64 {
                    return Value::Number(serde_json::Number::from(f as u64));
                }
                if f.is_finite() && f.fract() == 0.0 && f >= i64::MIN as f64 && f <= i64::MAX as f64 {
                    return Value::Number(serde_json::Number::from(f as i64));
                }
            }
            Value::Number(n)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(normalize_int_json).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, val)| (k, normalize_int_json(val))).collect()),
        other => other,
    }
}

fn js_val_to_int_json(v: &JsVal) -> Value {
    normalize_int_json(v.to_json())
}

fn is_deferred_rpc(method: &str) -> bool {
    matches!(
        method,
        "tabs.create"
            | "tabs.update"
            | "scripting.executeScript"
            | "downloads.download"
            | "bookmarks.create"
            | "bookmarks.remove"
            | "tabs.captureVisibleTab"
            | "windows.create"
            | "tabs.duplicate"
            | "tabs.move"
            | "tabs.discard"
            | "tabs.getZoom"
            | "tabs.setZoom"
    )
}

fn is_extension_id_str(s: &str, self_ext_id: &str) -> bool {
    if !self_ext_id.is_empty() && s == self_ext_id {
        return true;
    }
    s.len() == 32 && s.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

fn wire_promise_callback(c: &mut JsCtx, p: &PromiseHandle, cb: JsVal) {
    let cb_ok = cb.clone();
    let on_ok = nf(move |ctx, _, args| {
        ctx.last_error = None;
        let v = args.into_iter().next().unwrap_or(JsVal::Undef);
        let _ = call_val(ctx, &cb_ok, JsVal::Undef, vec![v]);
        ctx.last_error = None;
        Ok(JsVal::Undef)
    });
    let cb_err = cb;
    let on_err = nf(move |ctx, _, args| {
        let msg = args.first().map(|v| {
            if let JsVal::Obj(o) = v {
                o.borrow().props.get("message").map(JsVal::to_str_val).unwrap_or_else(|| v.to_str_val())
            } else {
                v.to_str_val()
            }
        }).unwrap_or_default();
        ctx.last_error = Some(msg);
        let _ = call_val(ctx, &cb_err, JsVal::Undef, vec![JsVal::Undef]);
        ctx.last_error = None;
        Ok(JsVal::Undef)
    });
    c.promise_then(p, Some(on_ok), Some(on_err));
}

fn make_runtime_send_message_fn(ext_id: String, from_user_script: bool) -> JsVal {
    nf(move |c, _, mut a| {
        let cb = if a.last().is_some_and(is_callable) { a.pop() } else { None };
        let msg = if a.len() >= 2
            && !is_callable(&a[1])
            && matches!(&a[0], JsVal::Str(s) if is_extension_id_str(s, &ext_id))
        {
            a[1].to_json()
        } else {
            a.first().map(JsVal::to_json).unwrap_or(Value::Null)
        };
        let p = c.new_promise();
        if let Some(f) = cb {
            wire_promise_callback(c, &p, f);
        }
        c.out_ext_msgs.push(OutExtMsg::RuntimeSend {
            ext_id: ext_id.clone(),
            message: msg,
            reply: p.clone(),
            from_user_script,
        });
        Ok(JsVal::Promise(p))
    })
}

fn make_runtime_connect_fn(ext_id: String, from_user_script: bool) -> JsVal {
    nf(move |c, _, a| {
        let name = a.first().and_then(|v| if let JsVal::Obj(o) = v { o.borrow().props.get("name").map(JsVal::to_str_val) } else { None }).unwrap_or_default();
        let port_id = PORT_SEQ.fetch_add(1, Ordering::Relaxed);
        let port = make_port_obj(c, ext_id.clone(), port_id, name.clone(), None, false);
        c.out_ext_msgs.push(OutExtMsg::PortConnect {
            ext_id: ext_id.clone(),
            port_id,
            name,
            from_user_script,
        });
        Ok(port)
    })
}

fn build_user_script_messaging_api(global: &EnvRef, ext_id: &str) {
    let chrome = make_obj();
    let runtime = make_obj();
    let eid_s = ext_id.to_string();
    {
        let mut r = runtime.borrow_mut();
        r.props.insert("sendMessage".into(), make_runtime_send_message_fn(eid_s.clone(), true));
        r.props.insert("connect".into(), make_runtime_connect_fn(eid_s, true));
        r.getters.insert("lastError".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(c.last_error.as_ref().map(|m| make_error_obj("Error", m)).unwrap_or(JsVal::Null))
        }))));
    }
    chrome.borrow_mut().props.insert("runtime".into(), JsVal::Obj(runtime));
    global.borrow_mut().define("chrome".into(), JsVal::Obj(chrome), false);
}

fn build_chrome_api(global: &EnvRef, rt: Arc<ExtRuntime>, ext_id: &str) {
    global.borrow_mut().define("__madify_native_ext__".into(), JsVal::Bool(true), false);
    if let Some(JsVal::Obj(w)) = global.borrow().get("window") {
        w.borrow_mut().props.insert("__madify_native_ext__".into(), JsVal::Bool(true));
    }
    let chrome = make_obj();
    let eid_s = ext_id.to_string();

    let mk_rpc = |rt: Arc<ExtRuntime>, eid: String, method: &'static str, pack: fn(Vec<JsVal>) -> Value| -> JsVal {
        nf(move |c, _, mut args| {
            let cb = if args.last().is_some_and(is_callable) { args.pop() } else { None };
            let payload = pack(args);
            let rid = if is_deferred_rpc(method) {
                NEXT_HOST_RPC_ID.fetch_add(1, Ordering::Relaxed)
            } else {
                0
            };
            let mut emitted = Vec::new();
            let res = rt.handle_rpc_with_reply(&eid, method, payload, c.caller_tab_id, rid, &mut |cmd| emitted.push(cmd));
            c.host_cmds.extend(emitted);
            let p = c.new_promise();
            match res {
                Ok(Some(v)) => {
                    c.last_error = None;
                    let jv = JsVal::from_json_with_protos(&v, &c.protos);
                    if let Some(f) = cb {
                        let _ = call_val(c, &f, JsVal::Undef, vec![jv.clone()]);
                        c.last_error = None;
                    }
                    c.resolve_promise(&p, jv);
                }
                Ok(None) => {
                    c.pending_host_rpcs.insert(rid, p.clone());
                    if let Some(f) = cb {
                        wire_promise_callback(c, &p, f);
                    }
                }
                Err(e) => {
                    c.last_error = Some(e.clone());
                    if let Some(f) = cb {
                        let _ = call_val(c, &f, JsVal::Undef, vec![JsVal::Undef]);
                        c.last_error = None;
                    }
                    c.reject_promise(&p, make_error_obj_with_proto(c.protos.error_proto.clone(), "Error", &e));
                }
            }
            Ok(JsVal::Promise(p))
        })
    };
    let obj0 = |a: Vec<JsVal>| a.first().map(JsVal::to_json).unwrap_or(json!({}));
    let id0 = |a: Vec<JsVal>| json!({ "tabId": a.first().map(js_val_to_int_json).unwrap_or(Value::Null) });
    let empty_o = |_: Vec<JsVal>| json!({});

    // runtime
    let runtime = make_obj();
    {
        let mut r = runtime.borrow_mut();
        r.props.insert("id".into(), JsVal::Str(eid_s.clone()));
        let rt1 = rt.clone(); let e1 = eid_s.clone();
        r.props.insert("getManifest".into(), nf(move |c, _, _| {
            Ok(rt1.meta(&e1).map(|m| JsVal::from_json_with_protos(&m.manifest, &c.protos)).unwrap_or(JsVal::Null))
        }));
        let e2 = eid_s.clone();
        r.props.insert("getURL".into(), nf(move |_, _, a| {
            let p = a.first().map(JsVal::to_str_val).unwrap_or_default();
            Ok(JsVal::Str(format!("chrome-extension://{e2}/{}", p.trim_start_matches('/'))))
        }));
        r.props.insert("openOptionsPage".into(), mk_rpc(rt.clone(), eid_s.clone(), "runtime.openOptionsPage", empty_o));
        r.props.insert("getPlatformInfo".into(), mk_rpc(rt.clone(), eid_s.clone(), "runtime.getPlatformInfo", empty_o));
        r.props.insert("reload".into(), mk_rpc(rt.clone(), eid_s.clone(), "runtime.reload", empty_o));
        r.props.insert("sendMessage".into(), make_runtime_send_message_fn(eid_s.clone(), false));
        r.props.insert("connect".into(), make_runtime_connect_fn(eid_s.clone(), false));
        for ev in ["onMessage", "onConnect", "onUserScriptMessage", "onUserScriptConnect", "onInstalled", "onStartup"] {
            r.props.insert(ev.into(), make_event_obj(&format!("runtime.{ev}")));
        }
        r.getters.insert("lastError".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(c.last_error.as_ref().map(|m| make_error_obj("Error", m)).unwrap_or(JsVal::Null))
        }))));
    }
    chrome.borrow_mut().props.insert("runtime".into(), JsVal::Obj(runtime));

    // storage
    let storage = make_obj();
    for area in ["local", "sync", "session"] {
        let ao = make_obj();
        for (js_name, rpc_name) in [
            ("get", "storage.get"),
            ("set", "storage.set"),
            ("remove", "storage.remove"),
            ("clear", "storage.clear"),
            ("getBytesInUse", "storage.getBytesInUse"),
        ] {
            let rt_c = rt.clone(); let eid_c = eid_s.clone(); let area_s = area.to_string();
            ao.borrow_mut().props.insert(js_name.into(), nf(move |c, _, mut a| {
                let cb = if a.last().is_some_and(is_callable) { a.pop() } else { None };
                let payload = match js_name {
                    "get" | "getBytesInUse" => json!({ "area": area_s, "keys": a.first().map(JsVal::to_json).unwrap_or(Value::Null) }),
                    "set" => json!({ "area": area_s, "items": a.first().map(JsVal::to_json).unwrap_or(json!({})) }),
                    "remove" => json!({ "area": area_s, "keys": a.first().map(JsVal::to_json).unwrap_or(json!([])) }),
                    _ => json!({ "area": area_s }),
                };
                let mut emitted = Vec::new();
                let res = rt_c.handle_rpc(&eid_c, rpc_name, payload, &mut |cmd| emitted.push(cmd));
                c.host_cmds.extend(emitted);
                let p = c.new_promise();
                match res {
                    Ok(v) => {
                        c.last_error = None;
                        let jv = JsVal::from_json_with_protos(&v, &c.protos);
                        if let Some(f) = cb {
                            let _ = call_val(c, &f, JsVal::Undef, vec![jv.clone()]);
                            c.last_error = None;
                        }
                        c.resolve_promise(&p, jv);
                    }
                    Err(e) => {
                        c.last_error = Some(e.clone());
                        if let Some(f) = cb {
                            let _ = call_val(c, &f, JsVal::Undef, vec![JsVal::Undef]);
                            c.last_error = None;
                        }
                        c.reject_promise(&p, make_error_obj_with_proto(c.protos.error_proto.clone(), "Error", &e));
                    }
                }
                Ok(JsVal::Promise(p))
            }));
        }
        ao.borrow_mut().props.insert("onChanged".into(), make_event_obj(&format!("storage.{area}.onChanged")));
        storage.borrow_mut().props.insert(area.into(), JsVal::Obj(ao));
    }
    storage.borrow_mut().props.insert("onChanged".into(), make_event_obj("storage.onChanged"));
    chrome.borrow_mut().props.insert("storage".into(), JsVal::Obj(storage));

    // tabs
    let tabs = make_obj();
    tabs.borrow_mut().props.insert("query".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.query", obj0));
    tabs.borrow_mut().props.insert("get".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.get", id0));
    tabs.borrow_mut().props.insert("getCurrent".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.getCurrent", empty_o));
    tabs.borrow_mut().props.insert("create".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.create", obj0));
    tabs.borrow_mut().props.insert("update".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.update", |a| {
        if a.len() >= 2 {
            let mut o = a[1].to_json();
            if let Some(m) = o.as_object_mut() { m.insert("tabId".into(), a[0].to_json()); }
            o
        } else { a.first().map(JsVal::to_json).unwrap_or(json!({})) }
    }));
    tabs.borrow_mut().props.insert("remove".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.remove", |a| json!({ "tabIds": a.first().map(JsVal::to_json).unwrap_or(Value::Null) })));
    tabs.borrow_mut().props.insert("reload".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.reload", id0));
    tabs.borrow_mut().props.insert("goBack".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.goBack", id0));
    tabs.borrow_mut().props.insert("goForward".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.goForward", id0));
    tabs.borrow_mut().props.insert("duplicate".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.duplicate", id0));
    tabs.borrow_mut().props.insert("move".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.move", |a| {
        json!({
            "tabIds": a.first().map(js_val_to_int_json).unwrap_or(Value::Null),
            "moveProperties": a.get(1).map(js_val_to_int_json).unwrap_or(json!({}))
        })
    }));
    tabs.borrow_mut().props.insert("discard".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.discard", id0));
    tabs.borrow_mut().props.insert("getZoom".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.getZoom", id0));
    tabs.borrow_mut().props.insert("setZoom".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.setZoom", |a| {
        if a.len() >= 2 {
            json!({ "tabId": js_val_to_int_json(&a[0]), "zoomFactor": a[1].to_json() })
        } else {
            json!({ "zoomFactor": a.first().map(JsVal::to_json).unwrap_or(Value::Null) })
        }
    }));
    tabs.borrow_mut().props.insert("detectLanguage".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.detectLanguage", id0));
    tabs.borrow_mut().props.insert("captureVisibleTab".into(), mk_rpc(rt.clone(), eid_s.clone(), "tabs.captureVisibleTab", |a| {
        match (a.first(), a.get(1)) {
            (Some(JsVal::Obj(o)), _) => json!({ "options": JsVal::Obj(o.clone()).to_json() }),
            (Some(w), Some(JsVal::Obj(o))) => json!({ "windowId": w.to_json(), "options": JsVal::Obj(o.clone()).to_json() }),
            (Some(w), _) => json!({ "windowId": w.to_json() }),
            _ => json!({}),
        }
    }));
    let et = eid_s.clone();
    tabs.borrow_mut().props.insert("sendMessage".into(), nf(move |c, _, mut a| {
        let cb = if a.last().is_some_and(is_callable) { a.pop() } else { None };
        let tab_id = a.first().map(JsVal::to_num).unwrap_or(0.0) as u64;
        let msg = a.get(1).map(JsVal::to_json).unwrap_or(Value::Null);
        let p = c.new_promise();
        if let Some(f) = cb {
            wire_promise_callback(c, &p, f);
        }
        c.out_ext_msgs.push(OutExtMsg::TabSend { ext_id: et.clone(), tab_id, message: msg, reply: p.clone() });
        Ok(JsVal::Promise(p))
    }));
    let etc = eid_s.clone();
    tabs.borrow_mut().props.insert("connect".into(), nf(move |c, _, a| {
        let tab_id = a.first().map(JsVal::to_num).unwrap_or(0.0) as u64;
        let name = a.get(1).and_then(|v| if let JsVal::Obj(o) = v { o.borrow().props.get("name").map(JsVal::to_str_val) } else { None }).unwrap_or_default();
        let port_id = PORT_SEQ.fetch_add(1, Ordering::Relaxed);
        let port = make_port_obj(c, etc.clone(), port_id, name.clone(), None, true);
        c.out_ext_msgs.push(OutExtMsg::TabConnect { ext_id: etc.clone(), tab_id, name, port_id });
        Ok(port)
    }));
    for ev in ["onUpdated", "onActivated", "onCreated", "onRemoved", "onMoved", "onZoomChange"] {
        tabs.borrow_mut().props.insert(ev.into(), make_event_obj(&format!("tabs.{ev}")));
    }
    chrome.borrow_mut().props.insert("tabs".into(), JsVal::Obj(tabs));

    // windows
    let wins = make_obj();
    for (m, rn) in [
        ("getCurrent", "windows.getCurrent"),
        ("getLastFocused", "windows.getLastFocused"),
        ("getAll", "windows.getAll"),
        ("create", "windows.create"),
    ] {
        wins.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
    wins.borrow_mut().props.insert("get".into(), mk_rpc(rt.clone(), eid_s.clone(), "windows.get", |a| {
        let mut out = serde_json::Map::new();
        if let Some(id) = a.first() {
            out.insert("windowId".into(), js_val_to_int_json(id));
        }
        if let Some(JsVal::Obj(info)) = a.get(1) {
            let j = JsVal::Obj(info.clone()).to_json();
            if let Some(pop) = j.get("populate") {
                out.insert("populate".into(), pop.clone());
            }
            if let Some(wt) = j.get("windowTypes") {
                out.insert("windowTypes".into(), wt.clone());
            }
        }
        Value::Object(out)
    }));
    chrome.borrow_mut().props.insert("windows".into(), JsVal::Obj(wins));

    // scripting & userScripts
    let scr = make_obj();
    scr.borrow_mut().props.insert("executeScript".into(), mk_rpc(rt.clone(), eid_s.clone(), "scripting.executeScript", |a| {
        let Some(JsVal::Obj(o)) = a.first() else { return json!({}) };
        let mut val = JsVal::Obj(o.clone()).to_json();
        if let Some(JsVal::Func(f)) = o.borrow().props.get("func") {
            if let JsFunc::User { source, .. } = f.as_ref() {
                if !source.is_empty() {
                    if let Some(m) = val.as_object_mut() {
                        m.insert("func".into(), Value::String(source.clone()));
                    }
                }
            }
        }
        val
    }));
    for (m, rn) in [
        ("insertCSS", "scripting.insertCSS"),
        ("removeCSS", "scripting.removeCSS"),
        ("registerContentScripts", "scripting.registerContentScripts"),
        ("updateContentScripts", "scripting.updateContentScripts"),
        ("unregisterContentScripts", "scripting.unregisterContentScripts"),
        ("getRegisteredContentScripts", "scripting.getRegisteredContentScripts"),
    ] {
        scr.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
    chrome.borrow_mut().props.insert("scripting".into(), JsVal::Obj(scr));

    let us = make_obj();
    for (m, rn) in [
        ("register", "userScripts.register"),
        ("unregister", "userScripts.unregister"),
        ("update", "userScripts.update"),
        ("getScripts", "userScripts.getScripts"),
        ("configureWorld", "userScripts.configureWorld"),
        ("resetWorldConfiguration", "userScripts.resetWorldConfiguration"),
        ("getWorldConfigurations", "userScripts.getWorldConfigurations"),
    ] {
        us.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
    let ew = make_obj();
    ew.borrow_mut().props.insert("MAIN".into(), JsVal::Str("MAIN".into()));
    ew.borrow_mut().props.insert("USER_SCRIPT".into(), JsVal::Str("USER_SCRIPT".into()));
    us.borrow_mut().props.insert("ExecutionWorld".into(), JsVal::Obj(ew));
    chrome.borrow_mut().props.insert("userScripts".into(), JsVal::Obj(us));

    // declarativeNetRequest
    let dnr = make_obj();
    for (m, rn) in [
        ("getDynamicRules", "declarativeNetRequest.getDynamicRules"),
        ("updateDynamicRules", "declarativeNetRequest.updateDynamicRules"),
        ("getSessionRules", "declarativeNetRequest.getSessionRules"),
        ("updateSessionRules", "declarativeNetRequest.updateSessionRules"),
        ("getEnabledRulesets", "declarativeNetRequest.getEnabledRulesets"),
        ("updateEnabledRulesets", "declarativeNetRequest.updateEnabledRulesets"),
        ("isRegexSupported", "declarativeNetRequest.isRegexSupported"),
    ] {
        dnr.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
    let mk_enum = |pairs: &[(&str, &str)]| -> JsVal {
        let o = make_obj();
        let mut g = o.borrow_mut();
        for &(k, v) in pairs {
            g.props.insert(k.into(), JsVal::Str(v.into()));
        }
        drop(g);
        JsVal::Obj(o)
    };
    dnr.borrow_mut().props.insert("RuleActionType".into(), mk_enum(&[
        ("BLOCK", "block"),
        ("REDIRECT", "redirect"),
        ("ALLOW", "allow"),
        ("UPGRADE_SCHEME", "upgradeScheme"),
        ("MODIFY_HEADERS", "modifyHeaders"),
        ("ALLOW_ALL_REQUESTS", "allowAllRequests"),
    ]));
    dnr.borrow_mut().props.insert("ResourceType".into(), mk_enum(&[
        ("MAIN_FRAME", "main_frame"),
        ("SUB_FRAME", "sub_frame"),
        ("STYLESHEET", "stylesheet"),
        ("SCRIPT", "script"),
        ("IMAGE", "image"),
        ("FONT", "font"),
        ("OBJECT", "object"),
        ("XMLHTTPREQUEST", "xmlhttprequest"),
        ("PING", "ping"),
        ("CSP_REPORT", "csp_report"),
        ("MEDIA", "media"),
        ("WEBSOCKET", "websocket"),
        ("WEBTRANSPORT", "webtransport"),
        ("WEBBUNDLE", "webbundle"),
        ("OTHER", "other"),
    ]));
    dnr.borrow_mut().props.insert("HeaderOperation".into(), mk_enum(&[
        ("APPEND", "append"),
        ("SET", "set"),
        ("REMOVE", "remove"),
    ]));
    dnr.borrow_mut().props.insert("DomainType".into(), mk_enum(&[
        ("FIRST_PARTY", "firstParty"),
        ("THIRD_PARTY", "thirdParty"),
    ]));
    chrome.borrow_mut().props.insert("declarativeNetRequest".into(), JsVal::Obj(dnr));

    // action
    let act = make_obj();
    let tab_or_obj = |a: Vec<JsVal>| match a.first() {
        Some(JsVal::Obj(o)) => js_val_to_int_json(&JsVal::Obj(o.clone())),
        Some(v) if !matches!(v, JsVal::Undef | JsVal::Null) => json!({ "tabId": js_val_to_int_json(v) }),
        _ => json!({}),
    };
    for (m, rn) in [
        ("setBadgeText", "action.setBadgeText"), ("getBadgeText", "action.getBadgeText"),
        ("setBadgeBackgroundColor", "action.setBadgeBackgroundColor"), ("getBadgeBackgroundColor", "action.getBadgeBackgroundColor"),
        ("setBadgeTextColor", "action.setBadgeTextColor"),
        ("getBadgeTextColor", "action.getBadgeTextColor"),
        ("setTitle", "action.setTitle"), ("getTitle", "action.getTitle"),
        ("setPopup", "action.setPopup"), ("getPopup", "action.getPopup"),
        ("openPopup", "action.openPopup"),
    ] {
        act.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
    for (m, rn) in [
        ("enable", "action.enable"),
        ("disable", "action.disable"),
        ("isEnabled", "action.isEnabled"),
    ] {
        act.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, tab_or_obj));
    }
    act.borrow_mut().props.insert("onClicked".into(), make_event_obj("action.onClicked"));
    chrome.borrow_mut().props.insert("browserAction".into(), JsVal::Obj(act.clone()));
    chrome.borrow_mut().props.insert("pageAction".into(), JsVal::Obj(act.clone()));
    chrome.borrow_mut().props.insert("action".into(), JsVal::Obj(act));

    // alarms
    let alarms = make_obj();
    alarms.borrow_mut().props.insert("create".into(), mk_rpc(rt.clone(), eid_s.clone(), "alarms.create", |a| {
        if a.len() >= 2 { json!({ "name": a[0].to_str_val(), "alarmInfo": a[1].to_json() }) }
        else { json!({ "name": "", "alarmInfo": a.first().map(JsVal::to_json).unwrap_or(json!({})) }) }
    }));
    alarms.borrow_mut().props.insert("get".into(), mk_rpc(rt.clone(), eid_s.clone(), "alarms.get", |a| json!({ "name": a.first().map(JsVal::to_str_val).unwrap_or_default() })));
    alarms.borrow_mut().props.insert("getAll".into(), mk_rpc(rt.clone(), eid_s.clone(), "alarms.getAll", empty_o));
    alarms.borrow_mut().props.insert("clear".into(), mk_rpc(rt.clone(), eid_s.clone(), "alarms.clear", |a| json!({ "name": a.first().map(JsVal::to_str_val).unwrap_or_default() })));
    alarms.borrow_mut().props.insert("clearAll".into(), mk_rpc(rt.clone(), eid_s.clone(), "alarms.clearAll", empty_o));
    alarms.borrow_mut().props.insert("onAlarm".into(), make_event_obj("alarms.onAlarm"));
    chrome.borrow_mut().props.insert("alarms".into(), JsVal::Obj(alarms));

    // permissions, cookies, downloads, contextMenus, notifications, webNavigation, webRequest
    let perms = make_obj();
    for (m, rn) in [("contains", "permissions.contains"), ("request", "permissions.request"), ("remove", "permissions.remove"), ("getAll", "permissions.getAll")] {
        perms.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
    for ev in ["onAdded", "onRemoved"] {
        perms.borrow_mut().props.insert(ev.into(), make_event_obj(&format!("permissions.{ev}")));
    }
    chrome.borrow_mut().props.insert("permissions".into(), JsVal::Obj(perms));

    let cookies = make_obj();
    for (m, rn) in [("get", "cookies.get"), ("getAll", "cookies.getAll"), ("set", "cookies.set"), ("remove", "cookies.remove")] {
        cookies.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
    cookies.borrow_mut().props.insert("onChanged".into(), make_event_obj("cookies.onChanged"));
    chrome.borrow_mut().props.insert("cookies".into(), JsVal::Obj(cookies));

    let dl = make_obj();
    dl.borrow_mut().props.insert("download".into(), mk_rpc(rt.clone(), eid_s.clone(), "downloads.download", obj0));
    dl.borrow_mut().props.insert("search".into(), mk_rpc(rt.clone(), eid_s.clone(), "downloads.search", obj0));
    dl.borrow_mut().props.insert("pause".into(), mk_rpc(rt.clone(), eid_s.clone(), "downloads.pause", |a| json!({ "downloadId": a.first().map(JsVal::to_json).unwrap_or(Value::Null) })));
    dl.borrow_mut().props.insert("resume".into(), mk_rpc(rt.clone(), eid_s.clone(), "downloads.resume", |a| json!({ "downloadId": a.first().map(JsVal::to_json).unwrap_or(Value::Null) })));
    dl.borrow_mut().props.insert("cancel".into(), mk_rpc(rt.clone(), eid_s.clone(), "downloads.cancel", |a| json!({ "downloadId": a.first().map(JsVal::to_json).unwrap_or(Value::Null) })));
    chrome.borrow_mut().props.insert("downloads".into(), JsVal::Obj(dl));

    let bm = make_obj();
    bm.borrow_mut().props.insert("getTree".into(), mk_rpc(rt.clone(), eid_s.clone(), "bookmarks.getTree", empty_o));
    bm.borrow_mut().props.insert("getSubTree".into(), mk_rpc(rt.clone(), eid_s.clone(), "bookmarks.getSubTree", |a| json!({ "id": a.first().map(JsVal::to_json).unwrap_or(Value::Null) })));
    bm.borrow_mut().props.insert("search".into(), mk_rpc(rt.clone(), eid_s.clone(), "bookmarks.search", obj0));
    bm.borrow_mut().props.insert("create".into(), mk_rpc(rt.clone(), eid_s.clone(), "bookmarks.create", obj0));
    bm.borrow_mut().props.insert("remove".into(), mk_rpc(rt.clone(), eid_s.clone(), "bookmarks.remove", |a| json!({ "id": a.first().map(JsVal::to_json).unwrap_or(Value::Null) })));
    chrome.borrow_mut().props.insert("bookmarks".into(), JsVal::Obj(bm));

    let hist = make_obj();
    hist.borrow_mut().props.insert("search".into(), mk_rpc(rt.clone(), eid_s.clone(), "history.search", obj0));
    hist.borrow_mut().props.insert("deleteUrl".into(), mk_rpc(rt.clone(), eid_s.clone(), "history.deleteUrl", obj0));
    hist.borrow_mut().props.insert("deleteAll".into(), mk_rpc(rt.clone(), eid_s.clone(), "history.deleteAll", empty_o));
    chrome.borrow_mut().props.insert("history".into(), JsVal::Obj(hist));

    let cm = make_obj();
    cm.borrow_mut().props.insert("create".into(), mk_rpc(rt.clone(), eid_s.clone(), "contextMenus.create", obj0));
    cm.borrow_mut().props.insert("update".into(), mk_rpc(rt.clone(), eid_s.clone(), "contextMenus.update", |a| {
        json!({ "id": a.first().map(JsVal::to_str_val).unwrap_or_default(), "updateProperties": a.get(1).map(JsVal::to_json).unwrap_or(json!({})) })
    }));
    cm.borrow_mut().props.insert("remove".into(), mk_rpc(rt.clone(), eid_s.clone(), "contextMenus.remove", |a| json!({ "menuItemId": a.first().map(JsVal::to_str_val).unwrap_or_default() })));
    cm.borrow_mut().props.insert("removeAll".into(), mk_rpc(rt.clone(), eid_s.clone(), "contextMenus.removeAll", empty_o));
    cm.borrow_mut().props.insert("onClicked".into(), make_event_obj("contextMenus.onClicked"));
    chrome.borrow_mut().props.insert("contextMenus".into(), JsVal::Obj(cm));

    let notif = make_obj();
    notif.borrow_mut().props.insert("create".into(), mk_rpc(rt.clone(), eid_s.clone(), "notifications.create", |a| {
        if a.len() >= 2 { json!({ "notificationId": a[0].to_str_val(), "options": a[1].to_json() }) }
        else { json!({ "notificationId": "", "options": a.first().map(JsVal::to_json).unwrap_or(json!({})) }) }
    }));
    notif.borrow_mut().props.insert("clear".into(), mk_rpc(rt.clone(), eid_s.clone(), "notifications.clear", |a| json!({ "notificationId": a.first().map(JsVal::to_str_val).unwrap_or_default() })));
    notif.borrow_mut().props.insert("getAll".into(), mk_rpc(rt.clone(), eid_s.clone(), "notifications.getAll", empty_o));
    chrome.borrow_mut().props.insert("notifications".into(), JsVal::Obj(notif));

    let wn = make_obj();
    for ev in [
        "onBeforeNavigate", "onCommitted", "onDOMContentLoaded", "onCompleted",
        "onHistoryStateUpdated", "onReferenceFragmentUpdated", "onErrorOccurred",
    ] {
        wn.borrow_mut().props.insert(ev.into(), make_event_obj(&format!("webNavigation.{ev}")));
    }
    chrome.borrow_mut().props.insert("webNavigation".into(), JsVal::Obj(wn));

    let wr = make_obj();
    for ev in [
        "onBeforeRequest", "onBeforeSendHeaders", "onHeadersReceived",
        "onBeforeRedirect", "onCompleted", "onErrorOccurred",
    ] {
        let key = format!("webRequest.{ev}");
        let evo = make_obj();
        let k1 = key.clone(); let rt1 = rt.clone(); let e1 = eid_s.clone();
        evo.borrow_mut().props.insert("addListener".into(), nf(move |c, _, a| {
            let Some(cb) = a.first().cloned() else { return Ok(JsVal::Undef) };
            c.ext_listeners.entry(k1.clone()).or_default().push(cb);
            let (urls, types, tab_id) = match a.get(1) {
                Some(JsVal::Obj(fo)) => {
                    let j = JsVal::Obj(fo.clone()).to_json();
                    let urls = match j.get("urls") {
                        Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_str).map(String::from).collect(),
                        Some(Value::String(s)) => vec![s.clone()],
                        _ => Vec::new(),
                    };
                    let types = match j.get("types") {
                        Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_str).map(String::from).collect(),
                        Some(Value::String(s)) => vec![s.clone()],
                        _ => Vec::new(),
                    };
                    let tab_id = j.get("tabId").and_then(|v| {
                        let n = v.as_f64()?;
                        if n >= 0.0 && n.is_finite() { Some(n as u64) } else { None }
                    });
                    (urls, types, tab_id)
                }
                _ => (Vec::new(), Vec::new(), None),
            };
            rt1.add_web_request_listener(&e1, ev, urls, types, tab_id);
            Ok(JsVal::Undef)
        }));
        let k2 = key.clone(); let rt2 = rt.clone(); let e2 = eid_s.clone();
        evo.borrow_mut().props.insert("removeListener".into(), nf(move |c, _, a| {
            if let Some(cb) = a.first() {
                if let Some(list) = c.ext_listeners.get_mut(&k2) {
                    list.retain(|x| !strict_eq(x, cb));
                }
                if c.ext_listeners.get(&k2).is_none_or(Vec::is_empty) {
                    rt2.remove_web_request_listeners(&e2, ev);
                }
            }
            Ok(JsVal::Undef)
        }));
        let k3 = key;
        evo.borrow_mut().props.insert("hasListener".into(), nf(move |c, _, a| {
            let has = a.first().is_some_and(|cb| c.ext_listeners.get(&k3).is_some_and(|l| l.iter().any(|x| strict_eq(x, cb))));
            Ok(JsVal::Bool(has))
        }));
        wr.borrow_mut().props.insert(ev.into(), JsVal::Obj(evo));
    }
    chrome.borrow_mut().props.insert("webRequest".into(), JsVal::Obj(wr));

    let i18n = make_obj();
    let rt_i1 = rt.clone(); let ei1 = eid_s.clone();
    i18n.borrow_mut().props.insert("getMessage".into(), nf(move |_, _, a| {
        let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let subs: Vec<String> = match a.get(1) {
            Some(JsVal::Arr(arr)) => arr.borrow().elems.iter().map(JsVal::to_str_val).collect(),
            Some(v) if !matches!(v, JsVal::Undef | JsVal::Null) => vec![v.to_str_val()],
            _ => Vec::new(),
        };
        Ok(JsVal::Str(rt_i1.i18n_message(&ei1, &k, &subs)))
    }));
    let rt_i2 = rt.clone();
    i18n.borrow_mut().props.insert("getUILanguage".into(), nf(move |_, _, _| Ok(JsVal::Str(rt_i2.locale()))));
    chrome.borrow_mut().props.insert("i18n".into(), JsVal::Obj(i18n));

    for (ns, method, full) in [
        ("tabCapture", "capture", "tabCapture.capture"),
        ("debugger", "attach", "debugger.attach"),
        ("proxy", "settings", "proxy.settings"),
        ("nativeMessaging", "sendNativeMessage", "nativeMessaging.sendNativeMessage"),
    ] {
        let o = make_obj();
        o.borrow_mut().props.insert(method.into(), mk_rpc(rt.clone(), eid_s.clone(), full, obj0));
        chrome.borrow_mut().props.insert(ns.into(), JsVal::Obj(o));
    }

    global.borrow_mut().define("chrome".into(), JsVal::Obj(chrome.clone()), false);
    global.borrow_mut().define("browser".into(), JsVal::Obj(chrome), false);
}

fn js_parse_int(args: &[JsVal]) -> f64 {
    let s = args.first().map(JsVal::to_str_val).unwrap_or_default();
    let mut t = s.trim_start();
    let neg = if let Some(rest) = t.strip_prefix('-') {
        t = rest;
        true
    } else if let Some(rest) = t.strip_prefix('+') {
        t = rest;
        false
    } else {
        false
    };
    let raw_radix = match args.get(1) {
        None | Some(JsVal::Undef) => 0,
        Some(v) => {
            let n = v.to_num();
            if n.is_nan() || !n.is_finite() { 0 } else { n as i32 as i64 }
        }
    };
    let radix = if raw_radix == 0 {
        if let Some(rest) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
            t = rest;
            16u32
        } else {
            10u32
        }
    } else if (2..=36).contains(&raw_radix) {
        if raw_radix == 16 {
            t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
        }
        raw_radix as u32
    } else {
        return f64::NAN;
    };
    let mut acc = 0.0f64;
    let mut found = false;
    for ch in t.chars() {
        let Some(d) = ch.to_digit(radix) else { break };
        acc = acc * radix as f64 + d as f64;
        found = true;
    }
    if !found { f64::NAN } else if neg { -acc } else { acc }
}

fn js_parse_float(args: &[JsVal]) -> f64 {
    let s = args.first().map(JsVal::to_str_val).unwrap_or_default();
    let t = s.trim_start();
    if t.starts_with("Infinity") || t.starts_with("+Infinity") { return f64::INFINITY; }
    if t.starts_with("-Infinity") { return f64::NEG_INFINITY; }
    let bytes = t.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && matches!(bytes[i], b'+' | b'-') { i += 1; }
    let mut has_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() { has_digit = true; i += 1; }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() { has_digit = true; i += 1; }
    }
    if !has_digit { return f64::NAN; }
    let mut end = i;
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let mut j = i + 1;
        if j < bytes.len() && matches!(bytes[j], b'+' | b'-') { j += 1; }
        let exp_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() { j += 1; }
        if j > exp_start { end = j; }
    }
    t[..end].parse::<f64>().unwrap_or(f64::NAN)
}

fn encode_uri(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'a'..=b'z'
            | b'A'..=b'Z'
            | b'0'..=b'9'
            | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            | b';' | b',' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b'#' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn decode_uri(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let hex = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(hi), Some(lo)) = (hex(b[i + 1]), hex(b[i + 2])) {
                let byte = (hi << 4) | lo;
                if matches!(byte, b';' | b',' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b'#') {
                    out.extend_from_slice(&b[i..i + 3]);
                } else {
                    out.push(byte);
                }
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + if m <= 2 { 1 } else { 0 }, m as u32, d as u32)
}

fn parse_date_str(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() { return f64::NAN; }
    let (date_part, rest) = match t.find(['T', 't', ' ']) {
        Some(idx) => (&t[..idx], &t[idx + 1..]),
        None => (t, ""),
    };
    let mut dp = date_part.split('-');
    let Some(y) = dp.next().and_then(|v| v.parse::<i64>().ok()) else { return f64::NAN };
    let m = match dp.next() {
        Some(v) => match v.parse::<u32>() { Ok(n) if (1..=12).contains(&n) => n, _ => return f64::NAN },
        None => 1,
    };
    let d = match dp.next() {
        Some(v) => match v.parse::<u32>() { Ok(n) if (1..=31).contains(&n) => n, _ => return f64::NAN },
        None => 1,
    };
    if dp.next().is_some() { return f64::NAN; }

    let (mut h, mut min, mut sec, mut ms) = (0i64, 0i64, 0i64, 0i64);
    let mut tz_offset_ms = 0i64;
    if !rest.is_empty() {
        let (time_part, tz_part) = if let Some(stripped) = rest.strip_suffix(['Z', 'z']) {
            (stripped, "")
        } else if let Some(pos) = rest.rfind(['+', '-']) {
            (&rest[..pos], &rest[pos..])
        } else {
            (rest, "")
        };
        let mut tp = time_part.split(':');
        h = match tp.next().and_then(|v| v.parse::<i64>().ok()) { Some(n) if (0..=24).contains(&n) => n, _ => return f64::NAN };
        if let Some(ms_s) = tp.next() {
            min = match ms_s.parse::<i64>() { Ok(n) if (0..=59).contains(&n) => n, _ => return f64::NAN };
        }
        if let Some(sec_s) = tp.next() {
            let (si, sf) = sec_s.split_once('.').unwrap_or((sec_s, ""));
            sec = match si.parse::<i64>() { Ok(n) if (0..=59).contains(&n) => n, _ => return f64::NAN };
            if !sf.is_empty() {
                let mut digits = sf.chars().take(3).collect::<String>();
                while digits.len() < 3 { digits.push('0'); }
                ms = match digits.parse::<i64>() { Ok(n) => n, _ => return f64::NAN };
            }
        }
        if !tz_part.is_empty() {
            let sign = if tz_part.starts_with('-') { -1i64 } else { 1i64 };
            let mag = &tz_part[1..];
            let (th, tm) = if let Some((a, b)) = mag.split_once(':') { (a, b) }
                           else if mag.len() == 4 { (&mag[..2], &mag[2..]) }
                           else { (mag, "0") };
            let (Ok(th_n), Ok(tm_n)) = (th.parse::<i64>(), tm.parse::<i64>()) else { return f64::NAN };
            tz_offset_ms = sign * (th_n * 3_600_000 + tm_n * 60_000);
        }
    }
    let days = days_from_civil(y, m, d);
    (days * 86_400_000 + h * 3_600_000 + min * 60_000 + sec * 1_000 + ms - tz_offset_ms) as f64
}

fn apply_prop_descriptor(o: &Rc<RefCell<JsObject>>, key: &str, desc: &Rc<RefCell<JsObject>>) {
    let (val, getter, setter, enumerable) = {
        let d = desc.borrow();
        (
            d.props.get("value").cloned(),
            match d.props.get("get") { Some(JsVal::Func(g)) => Some(g.clone()), _ => None },
            match d.props.get("set") { Some(JsVal::Func(s)) => Some(s.clone()), _ => None },
            d.props.get("enumerable").map(JsVal::is_truthy),
        )
    };
    let mut og = o.borrow_mut();
    if let Some(v) = val { og.props.insert(key.to_string(), v); }
    if let Some(g) = getter { og.getters.insert(key.to_string(), g); }
    if let Some(s) = setter { og.setters.insert(key.to_string(), s); }
    if let Some(en) = enumerable {
        if en { og.non_enum.remove(key); } else { og.non_enum.insert(key.to_string()); }
    }
}

fn get_own_prop_desc(ctx: &mut JsCtx, target: &JsVal, key: &JsVal) -> Result<JsVal, JsErr> {
    if let JsVal::Proxy(p) = target {
        return proxy_get_own_desc(ctx, p, key);
    }
    match (target, key) {
        (JsVal::Obj(o), JsVal::Symbol(sid, _)) => {
            if let Some(v) = o.borrow().sym_props.get(sid).cloned() {
                let desc = make_obj_ctx(ctx);
                let mut dp = desc.borrow_mut();
                dp.props.insert("value".into(), v);
                dp.props.insert("writable".into(), JsVal::Bool(true));
                dp.props.insert("enumerable".into(), JsVal::Bool(true));
                dp.props.insert("configurable".into(), JsVal::Bool(true));
                drop(dp);
                return Ok(JsVal::Obj(desc));
            }
        }
        (JsVal::Obj(o), k) => {
            let ks = k.to_str_val();
            let g = o.borrow();
            let getter = g.getters.get(&ks).cloned();
            let setter = g.setters.get(&ks).cloned();
            let is_enum = !g.non_enum.contains(&ks) && !ks.starts_with("__madify_");
            if getter.is_some() || setter.is_some() {
                drop(g);
                let desc = make_obj_ctx(ctx);
                let mut dp = desc.borrow_mut();
                dp.props.insert("get".into(), getter.map(JsVal::Func).unwrap_or(JsVal::Undef));
                dp.props.insert("set".into(), setter.map(JsVal::Func).unwrap_or(JsVal::Undef));
                dp.props.insert("enumerable".into(), JsVal::Bool(is_enum));
                dp.props.insert("configurable".into(), JsVal::Bool(true));
                drop(dp);
                return Ok(JsVal::Obj(desc));
            }
            if let Some(v) = g.props.get(&ks).cloned() {
                drop(g);
                let desc = make_obj_ctx(ctx);
                let mut dp = desc.borrow_mut();
                dp.props.insert("value".into(), v);
                dp.props.insert("writable".into(), JsVal::Bool(true));
                dp.props.insert("enumerable".into(), JsVal::Bool(is_enum));
                dp.props.insert("configurable".into(), JsVal::Bool(true));
                drop(dp);
                return Ok(JsVal::Obj(desc));
            }
        }
        (JsVal::Arr(ar), k) => {
            let ks = k.to_str_val();
            let g = ar.borrow();
            let val_opt = if ks == "length" {
                Some((JsVal::Num(g.elems.len() as f64), false))
            } else if let Ok(i) = ks.parse::<usize>() {
                g.elems.get(i).cloned().map(|v| (v, true))
            } else {
                g.get_prop(&ks).cloned().map(|v| (v, true))
            };
            drop(g);
            if let Some((v, en)) = val_opt {
                let desc = make_obj_ctx(ctx);
                let mut dp = desc.borrow_mut();
                dp.props.insert("value".into(), v);
                dp.props.insert("writable".into(), JsVal::Bool(true));
                dp.props.insert("enumerable".into(), JsVal::Bool(en));
                dp.props.insert("configurable".into(), JsVal::Bool(true));
                drop(dp);
                return Ok(JsVal::Obj(desc));
            }
        }
        _ => {}
    }
    Ok(JsVal::Undef)
}

fn own_keys_of(ctx: &mut JsCtx, target: &JsVal) -> Result<Vec<JsVal>, JsErr> {
    match target {
        JsVal::Proxy(p) => proxy_own_keys(ctx, p),
        JsVal::Obj(o) => {
            let g = o.borrow();
            let mut out: Vec<JsVal> = g.props.keys().filter(|k| !k.starts_with("__madify_")).map(|k| JsVal::Str(k.clone())).collect();
            for k in g.getters.keys().chain(g.setters.keys()) {
                let kv = JsVal::Str(k.clone());
                if !k.starts_with("__madify_") && !out.iter().any(|x| strict_eq(x, &kv)) { out.push(kv); }
            }
            for &sid in g.sym_props.keys() { out.push(JsVal::Symbol(sid, None)); }
            Ok(out)
        }
        JsVal::Arr(ar) => {
            let g = ar.borrow();
            let mut out: Vec<JsVal> = (0..g.elems.len()).map(|i| JsVal::Str(i.to_string())).collect();
            out.push(JsVal::Str("length".into()));
            if let Some(props) = &g.props {
                for k in props.keys() { out.push(JsVal::Str(k.clone())); }
            }
            if let Some(syms) = &g.sym_props {
                for &sid in syms.keys() { out.push(JsVal::Symbol(sid, None)); }
            }
            Ok(out)
        }
        _ => Ok(Vec::new()),
    }
}

fn proxy_check_trap(ctx: &mut JsCtx, p: &Rc<RefCell<JsProxy>>, name: &str) -> Result<(JsVal, Option<JsVal>), JsErr> {
    let (target, handler, revoked) = {
        let g = p.borrow();
        (g.target.clone(), g.handler.clone(), g.revoked)
    };
    if revoked {
        return Err(JsErr::Throw(make_error_obj_with_proto(
            ctx.protos.error_proto.clone(),
            "TypeError",
            &format!("Cannot perform '{name}' on a proxy that has been revoked"),
        )));
    }
    let trap = get_obj_prop(ctx, &handler, name, JsVal::Obj(handler.clone()))?;
    let trap_opt = if matches!(trap, JsVal::Func(_) | JsVal::Class(_)) { Some(trap) } else { None };
    Ok((target, trap_opt))
}

fn proxy_get(ctx: &mut JsCtx, p: &Rc<RefCell<JsProxy>>, key: &JsVal, recv: JsVal) -> Result<JsVal, JsErr> {
    let (target, trap) = proxy_check_trap(ctx, p, "get")?;
    if let Some(tf) = trap {
        let handler = JsVal::Obj(p.borrow().handler.clone());
        call_val(ctx, &tf, handler, vec![target, key.clone(), recv])
    } else {
        get_prop_val(ctx, &target, key)
    }
}

fn proxy_set(ctx: &mut JsCtx, p: &Rc<RefCell<JsProxy>>, key: &JsVal, val: JsVal, recv: JsVal) -> Result<JsVal, JsErr> {
    let (target, trap) = proxy_check_trap(ctx, p, "set")?;
    if let Some(tf) = trap {
        let handler = JsVal::Obj(p.borrow().handler.clone());
        let ok = call_val(ctx, &tf, handler, vec![target, key.clone(), val, recv])?.is_truthy();
        Ok(JsVal::Bool(ok))
    } else {
        set_prop_val(ctx, &target, key, val)?;
        Ok(JsVal::Bool(true))
    }
}

fn proxy_has(ctx: &mut JsCtx, p: &Rc<RefCell<JsProxy>>, key: &JsVal) -> Result<bool, JsErr> {
    let (target, trap) = proxy_check_trap(ctx, p, "has")?;
    if let Some(tf) = trap {
        let handler = JsVal::Obj(p.borrow().handler.clone());
        Ok(call_val(ctx, &tf, handler, vec![target, key.clone()])?.is_truthy())
    } else {
        has_prop_val(ctx, &target, key)
    }
}

fn proxy_delete(ctx: &mut JsCtx, p: &Rc<RefCell<JsProxy>>, key: &JsVal) -> Result<bool, JsErr> {
    let (target, trap) = proxy_check_trap(ctx, p, "deleteProperty")?;
    if let Some(tf) = trap {
        let handler = JsVal::Obj(p.borrow().handler.clone());
        Ok(call_val(ctx, &tf, handler, vec![target, key.clone()])?.is_truthy())
    } else {
        delete_prop_val(ctx, &target, key)
    }
}

fn proxy_own_keys(ctx: &mut JsCtx, p: &Rc<RefCell<JsProxy>>) -> Result<Vec<JsVal>, JsErr> {
    let (target, trap) = proxy_check_trap(ctx, p, "ownKeys")?;
    if let Some(tf) = trap {
        let handler = JsVal::Obj(p.borrow().handler.clone());
        let res = call_val(ctx, &tf, handler, vec![target])?;
        iter_to_vec_ctx(ctx, &res)
    } else {
        own_keys_of(ctx, &target)
    }
}

fn proxy_get_own_desc(ctx: &mut JsCtx, p: &Rc<RefCell<JsProxy>>, key: &JsVal) -> Result<JsVal, JsErr> {
    let (target, trap) = proxy_check_trap(ctx, p, "getOwnPropertyDescriptor")?;
    if let Some(tf) = trap {
        let handler = JsVal::Obj(p.borrow().handler.clone());
        call_val(ctx, &tf, handler, vec![target, key.clone()])
    } else {
        get_own_prop_desc(ctx, &target, key)
    }
}

fn proxy_get_proto(ctx: &mut JsCtx, p: &Rc<RefCell<JsProxy>>) -> Result<JsVal, JsErr> {
    let (target, trap) = proxy_check_trap(ctx, p, "getPrototypeOf")?;
    if let Some(tf) = trap {
        let handler = JsVal::Obj(p.borrow().handler.clone());
        call_val(ctx, &tf, handler, vec![target])
    } else {
        Ok(proto_of_val(ctx, &target)?.map(JsVal::Obj).unwrap_or(JsVal::Null))
    }
}

fn proxy_set_proto(ctx: &mut JsCtx, p: &Rc<RefCell<JsProxy>>, proto_val: JsVal) -> Result<bool, JsErr> {
    let (target, trap) = proxy_check_trap(ctx, p, "setPrototypeOf")?;
    if let Some(tf) = trap {
        let handler = JsVal::Obj(p.borrow().handler.clone());
        Ok(call_val(ctx, &tf, handler, vec![target, proto_val])?.is_truthy())
    } else if let JsVal::Obj(o) = target {
        match proto_val {
            JsVal::Obj(np) => Ok(set_proto_checked(&o, Some(np)).is_ok()),
            JsVal::Null => { o.borrow_mut().proto = None; Ok(true) }
            _ => Ok(false),
        }
    } else {
        Ok(false)
    }
}

fn typed_array_ctx_info(this: &JsVal, err_proto: &Rc<RefCell<JsObject>>) -> Result<(TypedArrayKind, Rc<RefCell<Vec<u8>>>, usize, usize, JsVal), JsErr> {
    let JsVal::Obj(o) = this else { return Err(JsErr::Throw(make_error_obj_with_proto(err_proto.clone(), "TypeError", "Not a TypedArray"))) };
    let g = o.borrow();
    let (Some(kind), Some(buf), Some((off, byte_len))) = (g.typed_kind, g.buffer.clone(), g.byte_view) else {
        return Err(JsErr::Throw(make_error_obj_with_proto(err_proto.clone(), "TypeError", "Not a TypedArray")));
    };
    let elem_len = byte_len / kind.elem_size();
    let ab = g.props.get("buffer").cloned().unwrap_or(JsVal::Undef);
    Ok((kind, buf, off, elem_len, ab))
}

fn install_typed_arrays_and_dataview(
    global: &EnvRef,
    protos: &Intrinsics,
    ab_proto: &Rc<RefCell<JsObject>>,
) -> Rc<RefCell<JsObject>> {
    let ta_proto = &protos.typed_array_proto;
    let fn_proto = &protos.function_proto;
    let mut sub_protos: HashMap<TypedArrayKind, Rc<RefCell<JsObject>>> = HashMap::new();
    let all_kinds = [
        TypedArrayKind::Int8,
        TypedArrayKind::Uint8,
        TypedArrayKind::Uint8Clamped,
        TypedArrayKind::Int16,
        TypedArrayKind::Uint16,
        TypedArrayKind::Int32,
        TypedArrayKind::Uint32,
        TypedArrayKind::Float32,
        TypedArrayKind::Float64,
    ];
    for kind in all_kinds {
        let sp = JsObject::with_proto(ta_proto.clone());
        set_non_enum(&sp, "BYTES_PER_ELEMENT", JsVal::Num(kind.elem_size() as f64));
        sub_protos.insert(kind, sp);
    }

    let sp_sub = sub_protos.clone();
    set_non_enum(ta_proto, "subarray", nf(move |c, this, a| {
        let (kind, buf, off, elem_len, ab_obj) = typed_array_ctx_info(&this, &c.protos.error_proto)?;
        let s = norm_idx(a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), elem_len as i64);
        let e = norm_idx(a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(elem_len as i64, |v| v.to_num() as i64), elem_len as i64);
        let sz = kind.elem_size();
        Ok(make_typed_array_obj(kind, buf, off + s * sz, e.saturating_sub(s), ab_obj, sp_sub[&kind].clone()))
    }));
    let sp_slc = sub_protos.clone();
    let ab_slc = ab_proto.clone();
    set_non_enum(ta_proto, "slice", nf(move |c, this, a| {
        let (kind, buf, off, elem_len, _) = typed_array_ctx_info(&this, &c.protos.error_proto)?;
        let s = norm_idx(a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), elem_len as i64);
        let e = norm_idx(a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(elem_len as i64, |v| v.to_num() as i64), elem_len as i64);
        let sz = kind.elem_size();
        let copied = if e > s { buf.borrow()[off + s * sz..off + e * sz].to_vec() } else { Vec::new() };
        let new_len = copied.len() / sz;
        let new_buf = Rc::new(RefCell::new(copied));
        let new_ab = make_array_buffer_obj(new_buf.clone(), ab_slc.clone());
        Ok(make_typed_array_obj(kind, new_buf, 0, new_len, new_ab, sp_slc[&kind].clone()))
    }));
    set_non_enum(ta_proto, "set", nf(|c, this, a| {
        let (kind, dst_buf, dst_off, dst_len, _) = typed_array_ctx_info(&this, &c.protos.error_proto)?;
        let rel = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(0.0, JsVal::to_num);
        if !rel.is_finite() || rel < 0.0 {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "offset is out of bounds")));
        }
        let rel_u = rel as usize;
        let Some(src) = a.first() else { return Ok(JsVal::Undef) };
        let vals: Vec<f64> = if let JsVal::Obj(so) = src {
            if let Ok((sk, sbuf, soff, slen, _)) = typed_array_ctx_info(src, &c.protos.error_proto) {
                let b = sbuf.borrow();
                (0..slen).filter_map(|i| sk.read(&b, soff + i * sk.elem_size())).collect()
            } else {
                let _ = so;
                iter_to_vec_ctx(c, src)?.iter().map(JsVal::to_num).collect()
            }
        } else {
            iter_to_vec_ctx(c, src)?.iter().map(JsVal::to_num).collect()
        };
        if rel_u.checked_add(vals.len()).is_none_or(|end| end > dst_len) {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Source is too large")));
        }
        let sz = kind.elem_size();
        let mut b = dst_buf.borrow_mut();
        for (i, v) in vals.into_iter().enumerate() {
            kind.write(&mut b, dst_off + (rel_u + i) * sz, v);
        }
        Ok(JsVal::Undef)
    }));
    set_non_enum(ta_proto, "fill", nf(|c, this, a| {
        let (kind, buf, off, elem_len, _) = typed_array_ctx_info(&this, &c.protos.error_proto)?;
        let val = a.first().map_or(0.0, JsVal::to_num);
        let s = norm_idx(a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), elem_len as i64);
        let e = norm_idx(a.get(2).filter(|v| !matches!(v, JsVal::Undef)).map_or(elem_len as i64, |v| v.to_num() as i64), elem_len as i64);
        let sz = kind.elem_size();
        let mut b = buf.borrow_mut();
        for i in s..e { kind.write(&mut b, off + i * sz, val); }
        Ok(this)
    }));
    set_non_enum(ta_proto, "forEach", nf(|c, this, a| {
        let (kind, buf, off, elem_len, _) = typed_array_ctx_info(&this, &c.protos.error_proto)?;
        let Some(cb) = a.first() else { return Ok(JsVal::Undef) };
        let sz = kind.elem_size();
        for i in 0..elem_len {
            let v = kind.read(&buf.borrow(), off + i * sz).unwrap_or(0.0);
            call_val(c, cb, JsVal::Undef, vec![JsVal::Num(v), JsVal::Num(i as f64), this.clone()])?;
        }
        Ok(JsVal::Undef)
    }));
    let sp_map = sub_protos.clone();
    let ab_map = ab_proto.clone();
    set_non_enum(ta_proto, "map", nf(move |c, this, a| {
        let (kind, buf, off, elem_len, _) = typed_array_ctx_info(&this, &c.protos.error_proto)?;
        let Some(cb) = a.first() else { return Ok(this) };
        let sz = kind.elem_size();
        let new_buf = Rc::new(RefCell::new(vec![0u8; elem_len * sz]));
        for i in 0..elem_len {
            let v = kind.read(&buf.borrow(), off + i * sz).unwrap_or(0.0);
            let mapped = call_val(c, cb, JsVal::Undef, vec![JsVal::Num(v), JsVal::Num(i as f64), this.clone()])?.to_num();
            kind.write(&mut new_buf.borrow_mut(), i * sz, mapped);
        }
        let ab = make_array_buffer_obj(new_buf.clone(), ab_map.clone());
        Ok(make_typed_array_obj(kind, new_buf, 0, elem_len, ab, sp_map[&kind].clone()))
    }));
    set_non_enum_sym(ta_proto, SYM_ITERATOR, nf(|c, this, _| {
        let (kind, buf, off, elem_len, _) = typed_array_ctx_info(&this, &c.protos.error_proto)?;
        let b = buf.borrow();
        let sz = kind.elem_size();
        let items: Vec<JsVal> = (0..elem_len).map(|i| JsVal::Num(kind.read(&b, off + i * sz).unwrap_or(0.0))).collect();
        Ok(make_array_iterator(c, items))
    }));

    for kind in all_kinds {
        let sp = sub_protos[&kind].clone();
        let sp_c = sp.clone();
        let ab_c = ab_proto.clone();
        let sz = kind.elem_size();
        let cls = make_native_class(Some(kind.tag()), sp.clone(), fn_proto, move |c, _, a| {
            match a.first() {
                None | Some(JsVal::Undef) => {
                    let buf = Rc::new(RefCell::new(Vec::new()));
                    let ab = make_array_buffer_obj(buf.clone(), ab_c.clone());
                    Ok(make_typed_array_obj(kind, buf, 0, 0, ab, sp_c.clone()))
                }
                Some(JsVal::Num(n)) => {
                    if !n.is_finite() || *n < 0.0 || (*n as usize).saturating_mul(sz) > 67_108_864 {
                        return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Invalid typed array length")));
                    }
                    let len = *n as usize;
                    let buf = Rc::new(RefCell::new(vec![0u8; len * sz]));
                    let ab = make_array_buffer_obj(buf.clone(), ab_c.clone());
                    Ok(make_typed_array_obj(kind, buf, 0, len, ab, sp_c.clone()))
                }
                Some(first) => {
                    if let JsVal::Obj(o) = first {
                        let ab_buf = {
                            let g = o.borrow();
                            if g.byte_view.is_none() && !g.data_view { g.buffer.clone() } else { None }
                        };
                        if let Some(buf) = ab_buf {
                            let ab_len = buf.borrow().len();
                            let off = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(0.0, JsVal::to_num);
                            if !off.is_finite() || off < 0.0 || (off as usize) > ab_len || (off as usize) % sz != 0 {
                                return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Start offset is outside bounds or misaligned")));
                            }
                            let off_u = off as usize;
                            let len = match a.get(2).filter(|v| !matches!(v, JsVal::Undef)) {
                                Some(v) => {
                                    let l = v.to_num();
                                    if !l.is_finite() || l < 0.0 || off_u.saturating_add((l as usize).saturating_mul(sz)) > ab_len {
                                        return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Invalid typed array length")));
                                    }
                                    l as usize
                                }
                                None => (ab_len - off_u) / sz,
                            };
                            return Ok(make_typed_array_obj(kind, buf, off_u, len, first.clone(), sp_c.clone()));
                        }
                    }
                    let items: Vec<f64> = if let Ok((sk, sbuf, soff, slen, _)) = typed_array_ctx_info(first, &c.protos.error_proto) {
                        let b = sbuf.borrow();
                        (0..slen).filter_map(|i| sk.read(&b, soff + i * sk.elem_size())).collect()
                    } else {
                        iter_to_vec_ctx(c, first)?.iter().map(JsVal::to_num).collect()
                    };
                    let len = items.len();
                    let buf = Rc::new(RefCell::new(vec![0u8; len * sz]));
                    {
                        let mut b = buf.borrow_mut();
                        for (i, v) in items.into_iter().enumerate() { kind.write(&mut b, i * sz, v); }
                    }
                    let ab = make_array_buffer_obj(buf.clone(), ab_c.clone());
                    Ok(make_typed_array_obj(kind, buf, 0, len, ab, sp_c.clone()))
                }
            }
        });
        cls.statics.borrow_mut().props.insert("BYTES_PER_ELEMENT".into(), JsVal::Num(sz as f64));
        let sp_from = sp;
        let ab_from = ab_proto.clone();
        cls.statics.borrow_mut().props.insert("from".into(), nf(move |c, _, a| {
            let Some(src) = a.first() else {
                let buf = Rc::new(RefCell::new(Vec::new()));
                let ab = make_array_buffer_obj(buf.clone(), ab_from.clone());
                return Ok(make_typed_array_obj(kind, buf, 0, 0, ab, sp_from.clone()));
            };
            let items: Vec<JsVal> = if let Ok((sk, sbuf, soff, slen, _)) = typed_array_ctx_info(src, &c.protos.error_proto) {
                let b = sbuf.borrow();
                (0..slen).map(|i| JsVal::Num(sk.read(&b, soff + i * sk.elem_size()).unwrap_or(0.0))).collect()
            } else {
                iter_to_vec_ctx(c, src)?
            };
            let map_fn = a.get(1).filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_)));
            let len = items.len();
            let buf = Rc::new(RefCell::new(vec![0u8; len * sz]));
            for (i, item) in items.into_iter().enumerate() {
                let v = match map_fn {
                    Some(f) => call_val(c, f, JsVal::Undef, vec![item, JsVal::Num(i as f64)])?,
                    None => item,
                };
                kind.write(&mut buf.borrow_mut(), i * sz, v.to_num());
            }
            let ab = make_array_buffer_obj(buf.clone(), ab_from.clone());
            Ok(make_typed_array_obj(kind, buf, 0, len, ab, sp_from.clone()))
        }));
        global.borrow_mut().define(kind.tag().into(), JsVal::Class(cls), false);
    }

    // DataView
    let dv_proto = &protos.data_view_proto;
    let dv_view = |this: &JsVal, off_arg: Option<&JsVal>, size: usize, ep: &Rc<RefCell<JsObject>>| -> Result<(Rc<RefCell<Vec<u8>>>, usize), JsErr> {
        let JsVal::Obj(o) = this else { return Err(JsErr::Throw(make_error_obj_with_proto(ep.clone(), "TypeError", "Not a DataView"))) };
        let (buf, off, len) = {
            let g = o.borrow();
            if !g.data_view { return Err(JsErr::Throw(make_error_obj_with_proto(ep.clone(), "TypeError", "Not a DataView"))); }
            let (Some(b), Some((off, len))) = (g.buffer.clone(), g.byte_view) else {
                return Err(JsErr::Throw(make_error_obj_with_proto(ep.clone(), "TypeError", "Not a DataView")));
            };
            (b, off, len)
        };
        let rel = off_arg.map_or(0.0, JsVal::to_num);
        if !rel.is_finite() || rel < 0.0 || (rel as usize).checked_add(size).is_none_or(|e| e > len) {
            return Err(JsErr::Throw(make_error_obj_with_proto(ep.clone(), "RangeError", "Offset is outside the bounds of the DataView")));
        }
        Ok((buf, off + rel as usize))
    };
    macro_rules! dv_get {
        ($name:literal, $size:expr, $ty:ty) => {
            set_non_enum(dv_proto, $name, nf(move |c, this, a| {
                let (buf, pos) = dv_view(&this, a.first(), $size, &c.protos.error_proto)?;
                let le = a.get(1).is_some_and(JsVal::is_truthy);
                let b = buf.borrow();
                let arr: [u8; $size] = b[pos..pos + $size].try_into().unwrap();
                let v = if le { <$ty>::from_le_bytes(arr) } else { <$ty>::from_be_bytes(arr) };
                Ok(JsVal::Num(v as f64))
            }));
        };
    }
    macro_rules! dv_set {
        ($name:literal, $size:expr, $ty:ty, $conv:expr) => {
            set_non_enum(dv_proto, $name, nf(move |c, this, a| {
                let (buf, pos) = dv_view(&this, a.first(), $size, &c.protos.error_proto)?;
                let raw = a.get(1).map_or(0.0, JsVal::to_num);
                let le = a.get(2).is_some_and(JsVal::is_truthy);
                let val: $ty = ($conv)(raw);
                let bytes = if le { val.to_le_bytes() } else { val.to_be_bytes() };
                buf.borrow_mut()[pos..pos + $size].copy_from_slice(&bytes);
                Ok(JsVal::Undef)
            }));
        };
    }
    dv_get!("getInt8", 1, i8);
    dv_get!("getUint8", 1, u8);
    dv_get!("getInt16", 2, i16);
    dv_get!("getUint16", 2, u16);
    dv_get!("getInt32", 4, i32);
    dv_get!("getUint32", 4, u32);
    dv_get!("getFloat32", 4, f32);
    dv_get!("getFloat64", 8, f64);
    dv_set!("setInt8", 1, i8, |n: f64| to_i32_wrap(n) as i8);
    dv_set!("setUint8", 1, u8, |n: f64| to_i32_wrap(n) as u8);
    dv_set!("setInt16", 2, i16, |n: f64| to_i32_wrap(n) as i16);
    dv_set!("setUint16", 2, u16, |n: f64| to_i32_wrap(n) as u16);
    dv_set!("setInt32", 4, i32, to_i32_wrap);
    dv_set!("setUint32", 4, u32, |n: f64| to_i32_wrap(n) as u32);
    dv_set!("setFloat32", 4, f32, |n: f64| n as f32);
    dv_set!("setFloat64", 8, f64, |n: f64| n);

    let dv_proto_c = dv_proto.clone();
    let dv_cls = make_native_class(Some("DataView"), dv_proto.clone(), fn_proto, move |c, _, a| {
        let Some(JsVal::Obj(ab)) = a.first() else {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "First argument to DataView constructor must be an ArrayBuffer")));
        };
        let buf = ab.borrow().buffer.clone().ok_or_else(|| JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "Not an ArrayBuffer")))?;
        let ab_len = buf.borrow().len();
        let off = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(0.0, JsVal::to_num);
        if !off.is_finite() || off < 0.0 || (off as usize) > ab_len {
            return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Start offset is outside bounds")));
        }
        let off_u = off as usize;
        let len = match a.get(2).filter(|v| !matches!(v, JsVal::Undef)) {
            Some(v) => {
                let l = v.to_num();
                if !l.is_finite() || l < 0.0 || off_u.saturating_add(l as usize) > ab_len {
                    return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "RangeError", "Invalid DataView length")));
                }
                l as usize
            }
            None => ab_len - off_u,
        };
        Ok(make_data_view_obj(buf, off_u, len, JsVal::Obj(ab.clone()), dv_proto_c.clone()))
    });
    global.borrow_mut().define("DataView".into(), JsVal::Class(dv_cls), false);

    sub_protos[&TypedArrayKind::Uint8].clone()
}

fn intl_locale_arg(args: &[JsVal]) -> String {
    match args.first() {
        Some(JsVal::Str(s)) if !s.is_empty() => s.clone(),
        Some(JsVal::Arr(ar)) => ar.borrow().elems.first().map(JsVal::to_str_val).filter(|s| !s.is_empty()).unwrap_or_else(|| "en-US".into()),
        _ => "en-US".into(),
    }
}

fn intl_opt_str(args: &[JsVal], key: &str) -> Option<String> {
    if let Some(JsVal::Obj(o)) = args.get(1) {
        o.borrow().props.get(key).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val)
    } else { None }
}

fn intl_opt_num(args: &[JsVal], key: &str) -> Option<f64> {
    if let Some(JsVal::Obj(o)) = args.get(1) {
        o.borrow().props.get(key).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_num).filter(|n| n.is_finite())
    } else { None }
}

fn intl_opt_bool(args: &[JsVal], key: &str) -> Option<bool> {
    if let Some(JsVal::Obj(o)) = args.get(1) {
        o.borrow().props.get(key).filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::is_truthy)
    } else { None }
}

fn format_grouped_int(digits: &str, sep: &str) -> String {
    let chars: Vec<char> = digits.chars().collect();
    let len = chars.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in chars.into_iter().enumerate() {
        if i > 0 && (len - i) % 3 == 0 { out.push_str(sep); }
        out.push(ch);
    }
    out
}

fn intl_format_number(locale: &str, style: &str, currency: &str, min_frac: usize, max_frac: usize, use_grouping: bool, mut val: f64) -> String {
    if val.is_nan() { return "NaN".into(); }
    if val.is_infinite() { return if val > 0.0 { "∞" } else { "-∞" }.into(); }
    let neg = val.is_sign_negative() && val != 0.0;
    if neg { val = -val; }
    if style == "percent" { val *= 100.0; }
    let lang = locale.split(['-', '_']).next().unwrap_or("en").to_ascii_lowercase();
    let (group_sep, dec_sep) = match lang.as_str() {
        "de" | "vi" | "es" | "it" | "pt" | "nl" => (".", ","),
        "fr" | "ru" => (" ", ","),
        _ => (",", "."),
    };
    let factor = 10f64.powi(max_frac.min(12) as i32);
    let rounded = (val * factor).round() / factor;
    let raw = format!("{rounded:.prec$}", prec = max_frac.min(12));
    let (int_part, frac_raw) = raw.split_once('.').unwrap_or((&raw, ""));
    let mut frac = frac_raw.to_string();
    while frac.len() > min_frac && frac.ends_with('0') { frac.pop(); }
    let int_fmt = if use_grouping { format_grouped_int(int_part, group_sep) } else { int_part.to_string() };
    let mut num_str = if frac.is_empty() { int_fmt } else { format!("{int_fmt}{dec_sep}{frac}") };
    if style == "currency" {
        let up = currency.to_ascii_uppercase();
        let sym = match up.as_str() {
            "USD" => "$", "EUR" => "€", "GBP" => "£", "JPY" => "¥", "VND" => "₫", other => other,
        };
        num_str = format!("{sym}{num_str}");
    } else if style == "percent" {
        num_str.push('%');
    }
    if neg { format!("-{num_str}") } else { num_str }
}

fn install_intl(global: &EnvRef, protos: &Intrinsics) {
    let intl = JsObject::with_proto(protos.object_proto.clone());
    let fn_proto = &protos.function_proto;

    // Intl.NumberFormat
    let nf_cls = make_native_class(None, JsObject::with_proto(protos.object_proto.clone()), fn_proto, |c, _, a| {
        let locale = intl_locale_arg(&a);
        let style = intl_opt_str(&a, "style").unwrap_or_else(|| "decimal".into());
        let currency = intl_opt_str(&a, "currency").unwrap_or_else(|| "USD".into());
        let default_min = if style == "currency" && !matches!(currency.as_str(), "JPY" | "VND") { 2 } else { 0 };
        let default_max = if style == "currency" {
            if matches!(currency.as_str(), "JPY" | "VND") { 0 } else { 2 }
        } else if style == "percent" { 0 } else { 3 };
        let min_f = intl_opt_num(&a, "minimumFractionDigits").map(|n| n.max(0.0).min(20.0) as usize).unwrap_or(default_min);
        let max_f = intl_opt_num(&a, "maximumFractionDigits").map(|n| n.max(0.0).min(20.0) as usize).unwrap_or(default_max.max(min_f)).max(min_f);
        let grouping = intl_opt_bool(&a, "useGrouping").unwrap_or(true);
        let o = make_obj_ctx(c);
        let (l1, s1, c1) = (locale.clone(), style.clone(), currency.clone());
        o.borrow_mut().props.insert("format".into(), nf(move |_, _, fa| {
            let v = fa.first().map_or(f64::NAN, JsVal::to_num);
            Ok(JsVal::Str(intl_format_number(&l1, &s1, &c1, min_f, max_f, grouping, v)))
        }));
        o.borrow_mut().props.insert("resolvedOptions".into(), nf(move |c2, _, _| {
            let ro = make_obj_ctx(c2);
            let mut g = ro.borrow_mut();
            g.props.insert("locale".into(), JsVal::Str(locale.clone()));
            g.props.insert("style".into(), JsVal::Str(style.clone()));
            if style == "currency" { g.props.insert("currency".into(), JsVal::Str(currency.clone())); }
            g.props.insert("minimumFractionDigits".into(), JsVal::Num(min_f as f64));
            g.props.insert("maximumFractionDigits".into(), JsVal::Num(max_f as f64));
            g.props.insert("useGrouping".into(), JsVal::Bool(grouping));
            drop(g);
            Ok(JsVal::Obj(ro))
        }));
        Ok(JsVal::Obj(o))
    });
    intl.borrow_mut().props.insert("NumberFormat".into(), JsVal::Class(nf_cls));

    // Intl.DateTimeFormat
    let dtf_cls = make_native_class(None, JsObject::with_proto(protos.object_proto.clone()), fn_proto, |c, _, a| {
        let locale = intl_locale_arg(&a);
        let date_style = intl_opt_str(&a, "dateStyle");
        let time_style = intl_opt_str(&a, "timeStyle");
        let hour12 = intl_opt_bool(&a, "hour12").unwrap_or_else(|| locale.to_ascii_lowercase().starts_with("en-us"));
        let tz = intl_opt_str(&a, "timeZone").unwrap_or_else(|| "UTC".into());
        let month_fmt = intl_opt_str(&a, "month");
        let o = make_obj_ctx(c);
        let (l1, ds1, ts1, mf1) = (locale.clone(), date_style.clone(), time_style.clone(), month_fmt.clone());
        o.borrow_mut().props.insert("format".into(), nf(move |_, _, fa| {
            let ms = match fa.first() {
                None | Some(JsVal::Undef) => now_ms() as f64,
                Some(JsVal::Obj(obj)) => obj.borrow().props.get("__madify_date_ms").map_or_else(|| fa[0].to_num(), JsVal::to_num),
                Some(v) => v.to_num(),
            };
            if !ms.is_finite() { return Ok(JsVal::Str("Invalid Date".into())); }
            let ms_i = ms.trunc() as i64;
            let days = ms_i.div_euclid(86_400_000);
            let tod = ms_i.rem_euclid(86_400_000);
            let (y, m, d) = civil_from_days(days);
            let h = tod / 3_600_000;
            let min = (tod % 3_600_000) / 60_000;
            let sec = (tod % 60_000) / 1_000;
            let months_long = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
            let months_short = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
            let date_str = match mf1.as_deref().or(ds1.as_deref()) {
                Some("long") | Some("full") => format!("{} {d}, {y}", months_long[(m as usize - 1).min(11)]),
                Some("short") | Some("medium") => format!("{} {d}, {y}", months_short[(m as usize - 1).min(11)]),
                _ => {
                    if l1.to_ascii_lowercase().starts_with("en-us") { format!("{m}/{d}/{y}") }
                    else { format!("{d:02}/{m:02}/{y:04}") }
                }
            };
            if let Some(ts) = &ts1 {
                let time_str = if hour12 {
                    let suf = if h >= 12 { "PM" } else { "AM" };
                    let h12 = if h % 12 == 0 { 12 } else { h % 12 };
                    if ts == "short" { format!("{h12}:{min:02} {suf}") } else { format!("{h12}:{min:02}:{sec:02} {suf}") }
                } else if ts == "short" { format!("{h:02}:{min:02}") } else { format!("{h:02}:{min:02}:{sec:02}") };
                Ok(JsVal::Str(if ds1.is_some() { format!("{date_str}, {time_str}") } else { time_str }))
            } else {
                Ok(JsVal::Str(date_str))
            }
        }));
        o.borrow_mut().props.insert("resolvedOptions".into(), nf(move |c2, _, _| {
            let ro = make_obj_ctx(c2);
            let mut g = ro.borrow_mut();
            g.props.insert("locale".into(), JsVal::Str(locale.clone()));
            g.props.insert("timeZone".into(), JsVal::Str(tz.clone()));
            g.props.insert("hour12".into(), JsVal::Bool(hour12));
            if let Some(ref ds) = date_style { g.props.insert("dateStyle".into(), JsVal::Str(ds.clone())); }
            if let Some(ref ts) = time_style { g.props.insert("timeStyle".into(), JsVal::Str(ts.clone())); }
            drop(g);
            Ok(JsVal::Obj(ro))
        }));
        Ok(JsVal::Obj(o))
    });
    intl.borrow_mut().props.insert("DateTimeFormat".into(), JsVal::Class(dtf_cls));

    // Intl.Collator
    let col_cls = make_native_class(None, JsObject::with_proto(protos.object_proto.clone()), fn_proto, |c, _, a| {
        let locale = intl_locale_arg(&a);
        let sensitivity = intl_opt_str(&a, "sensitivity").unwrap_or_else(|| "variant".into());
        let numeric = intl_opt_bool(&a, "numeric").unwrap_or(false);
        let o = make_obj_ctx(c);
        let s1 = sensitivity.clone();
        o.borrow_mut().props.insert("compare".into(), nf(move |_, _, ca| {
            let sa = ca.first().map(JsVal::to_str_val).unwrap_or_default();
            let sb = ca.get(1).map(JsVal::to_str_val).unwrap_or_default();
            let ord = if numeric {
                natural_cmp(&sa, &sb, s1 == "base" || s1 == "accent")
            } else if s1 == "base" || s1 == "accent" {
                sa.to_lowercase().cmp(&sb.to_lowercase())
            } else {
                sa.cmp(&sb)
            };
            Ok(JsVal::Num(match ord { std::cmp::Ordering::Less => -1.0, std::cmp::Ordering::Equal => 0.0, std::cmp::Ordering::Greater => 1.0 }))
        }));
        o.borrow_mut().props.insert("resolvedOptions".into(), nf(move |c2, _, _| {
            let ro = make_obj_ctx(c2);
            let mut g = ro.borrow_mut();
            g.props.insert("locale".into(), JsVal::Str(locale.clone()));
            g.props.insert("sensitivity".into(), JsVal::Str(sensitivity.clone()));
            g.props.insert("numeric".into(), JsVal::Bool(numeric));
            drop(g);
            Ok(JsVal::Obj(ro))
        }));
        Ok(JsVal::Obj(o))
    });
    intl.borrow_mut().props.insert("Collator".into(), JsVal::Class(col_cls));

    // Intl.PluralRules
    let pr_cls = make_native_class(None, JsObject::with_proto(protos.object_proto.clone()), fn_proto, |c, _, a| {
        let locale = intl_locale_arg(&a);
        let ptype = intl_opt_str(&a, "type").unwrap_or_else(|| "cardinal".into());
        let o = make_obj_ctx(c);
        let (l1, t1) = (locale.clone(), ptype.clone());
        o.borrow_mut().props.insert("select".into(), nf(move |_, _, pa| {
            let n = pa.first().map_or(0.0, JsVal::to_num);
            let lang = l1.split(['-', '_']).next().unwrap_or("en").to_ascii_lowercase();
            let cat = if t1 == "ordinal" {
                let i = n.abs().trunc() as i64;
                if lang == "en" {
                    let m100 = i % 100;
                    match (i % 10, m100) {
                        (1, m) if m != 11 => "one",
                        (2, m) if m != 12 => "two",
                        (3, m) if m != 13 => "few",
                        _ => "other",
                    }
                } else { "other" }
            } else {
                match lang.as_str() {
                    "ja" | "zh" | "ko" | "vi" => "other",
                    "fr" => if (0.0..2.0).contains(&n.abs()) { "one" } else { "other" },
                    _ => if (n - 1.0).abs() == 0.0 { "one" } else { "other" },
                }
            };
            Ok(JsVal::Str(cat.into()))
        }));
        o.borrow_mut().props.insert("resolvedOptions".into(), nf(move |c2, _, _| {
            let ro = make_obj_ctx(c2);
            ro.borrow_mut().props.insert("locale".into(), JsVal::Str(locale.clone()));
            ro.borrow_mut().props.insert("type".into(), JsVal::Str(ptype.clone()));
            Ok(JsVal::Obj(ro))
        }));
        Ok(JsVal::Obj(o))
    });
    intl.borrow_mut().props.insert("PluralRules".into(), JsVal::Class(pr_cls));

    // Intl.RelativeTimeFormat
    let rtf_cls = make_native_class(None, JsObject::with_proto(protos.object_proto.clone()), fn_proto, |c, _, a| {
        let locale = intl_locale_arg(&a);
        let numeric = intl_opt_str(&a, "numeric").unwrap_or_else(|| "always".into());
        let style = intl_opt_str(&a, "style").unwrap_or_else(|| "long".into());
        let o = make_obj_ctx(c);
        let (n1, s1) = (numeric.clone(), style.clone());
        o.borrow_mut().props.insert("format".into(), nf(move |_, _, ra| {
            let val = ra.first().map_or(0.0, JsVal::to_num);
            let raw_unit = ra.get(1).map(JsVal::to_str_val).unwrap_or_else(|| "day".into());
            let unit = raw_unit.trim_end_matches('s');
            if n1 == "auto" && val.fract() == 0.0 {
                let iv = val as i64;
                if let Some(word) = match (unit, iv) {
                    ("day", -1) => Some("yesterday"),
                    ("day", 0) => Some("today"),
                    ("day", 1) => Some("tomorrow"),
                    ("week", -1) => Some("last week"),
                    ("week", 0) => Some("this week"),
                    ("week", 1) => Some("next week"),
                    ("month", -1) => Some("last month"),
                    ("month", 0) => Some("this month"),
                    ("month", 1) => Some("next month"),
                    ("year", -1) => Some("last year"),
                    ("year", 0) => Some("this year"),
                    ("year", 1) => Some("next year"),
                    _ => None,
                } {
                    return Ok(JsVal::Str(word.into()));
                }
            }
            let mag = val.abs();
            let ulabel = match (s1.as_str(), unit) {
                ("narrow" | "short", "second") => "sec.",
                ("narrow" | "short", "minute") => "min.",
                ("narrow" | "short", "hour") => "hr.",
                ("narrow" | "short", "day") => "d",
                ("narrow" | "short", "week") => "wk.",
                ("narrow" | "short", "month") => "mo.",
                ("narrow" | "short", "year") => "yr.",
                _ => unit,
            };
            let plural = if s1 == "long" && mag != 1.0 { "s" } else { "" };
            let mstr = JsVal::Num(mag).to_str_val();
            Ok(JsVal::Str(if val < 0.0 { format!("{mstr} {ulabel}{plural} ago") } else { format!("in {mstr} {ulabel}{plural}") }))
        }));
        o.borrow_mut().props.insert("resolvedOptions".into(), nf(move |c2, _, _| {
            let ro = make_obj_ctx(c2);
            ro.borrow_mut().props.insert("locale".into(), JsVal::Str(locale.clone()));
            ro.borrow_mut().props.insert("numeric".into(), JsVal::Str(numeric.clone()));
            ro.borrow_mut().props.insert("style".into(), JsVal::Str(style.clone()));
            Ok(JsVal::Obj(ro))
        }));
        Ok(JsVal::Obj(o))
    });
    intl.borrow_mut().props.insert("RelativeTimeFormat".into(), JsVal::Class(rtf_cls));

    // Intl.ListFormat
    let lf_cls = make_native_class(None, JsObject::with_proto(protos.object_proto.clone()), fn_proto, |c, _, a| {
        let locale = intl_locale_arg(&a);
        let ltype = intl_opt_str(&a, "type").unwrap_or_else(|| "conjunction".into());
        let style = intl_opt_str(&a, "style").unwrap_or_else(|| "long".into());
        let o = make_obj_ctx(c);
        let (t1, s1) = (ltype.clone(), style.clone());
        o.borrow_mut().props.insert("format".into(), nf(move |c2, _, la| {
            let items: Vec<String> = match la.first() {
                Some(v) => iter_to_vec_ctx(c2, v)?.into_iter().map(|x| x.to_str_val()).collect(),
                None => Vec::new(),
            };
            let joiner = match (t1.as_str(), s1.as_str()) {
                ("disjunction", _) => "or",
                ("unit", _) => "",
                (_, "narrow") => "",
                _ => "and",
            };
            let out = match items.len() {
                0 => String::new(),
                1 => items[0].clone(),
                2 if joiner.is_empty() => format!("{}, {}", items[0], items[1]),
                2 => format!("{} {joiner} {}", items[0], items[1]),
                n if joiner.is_empty() => items[..n].join(", "),
                n => format!("{}, {joiner} {}", items[..n - 1].join(", "), items[n - 1]),
            };
            Ok(JsVal::Str(out))
        }));
        o.borrow_mut().props.insert("resolvedOptions".into(), nf(move |c2, _, _| {
            let ro = make_obj_ctx(c2);
            ro.borrow_mut().props.insert("locale".into(), JsVal::Str(locale.clone()));
            ro.borrow_mut().props.insert("type".into(), JsVal::Str(ltype.clone()));
            ro.borrow_mut().props.insert("style".into(), JsVal::Str(style.clone()));
            Ok(JsVal::Obj(ro))
        }));
        Ok(JsVal::Obj(o))
    });
    intl.borrow_mut().props.insert("ListFormat".into(), JsVal::Class(lf_cls));

    global.borrow_mut().define("Intl".into(), JsVal::Obj(intl), false);
}

fn natural_cmp(a: &str, b: &str, ci: bool) -> std::cmp::Ordering {
    let mut ia = a.chars().peekable();
    let mut ib = b.chars().peekable();
    loop {
        match (ia.peek(), ib.peek()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(&ca), Some(&cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(&c) = ia.peek() { if c.is_ascii_digit() { na.push(c); ia.next(); } else { break; } }
                let mut nb = String::new();
                while let Some(&c) = ib.peek() { if c.is_ascii_digit() { nb.push(c); ib.next(); } else { break; } }
                let va = na.trim_start_matches('0');
                let vb = nb.trim_start_matches('0');
                let ord = va.len().cmp(&vb.len()).then_with(|| va.cmp(vb)).then_with(|| na.len().cmp(&nb.len()));
                if ord != std::cmp::Ordering::Equal { return ord; }
            }
            _ => {
                let ca = ia.next().unwrap();
                let cb = ib.next().unwrap();
                let ord = if ci { ca.to_lowercase().cmp(cb.to_lowercase()) } else { ca.cmp(&cb) };
                if ord != std::cmp::Ordering::Equal { return ord; }
            }
        }
    }
}

fn iter_to_vec_ctx(ctx: &mut JsCtx, v: &JsVal) -> Result<Vec<JsVal>, JsErr> {
    match v {
        JsVal::Arr(a) => {
            if let Some(custom_it) = a.borrow().get_sym(SYM_ITERATOR).cloned() {
                return drain_custom_iterator(ctx, &custom_it, v.clone());
            }
            Ok(a.borrow().elems.clone())
        }
        JsVal::Str(s) => Ok(s.chars().map(|c| JsVal::Str(c.to_string())).collect()),
        JsVal::Set(s) => Ok(s.borrow().clone()),
        JsVal::Map(m) => Ok(m.borrow().iter().map(|(k, val)| js_arr(vec![k.clone(), val.clone()])).collect()),
        JsVal::Obj(o) => {
            let iter_fn = get_obj_prop_sym(ctx, o, SYM_ITERATOR, v.clone())?;
            if matches!(iter_fn, JsVal::Func(_) | JsVal::Class(_)) {
                return drain_custom_iterator(ctx, &iter_fn, v.clone());
            }
            if let Ok((kind, buf, off, elem_len, _)) = typed_array_ctx_info(v, &ctx.protos.error_proto) {
                let b = buf.borrow();
                let sz = kind.elem_size();
                return Ok((0..elem_len).map(|i| JsVal::Num(kind.read(&b, off + i * sz).unwrap_or(0.0))).collect());
            }
            Ok(Vec::new())
        }
        _ => Ok(Vec::new()),
    }
}

fn iter_or_array_like_ctx(ctx: &mut JsCtx, v: &JsVal) -> Result<Vec<JsVal>, JsErr> {
    match v {
        JsVal::Arr(_) | JsVal::Str(_) | JsVal::Set(_) | JsVal::Map(_) => iter_to_vec_ctx(ctx, v),
        JsVal::Obj(o) => {
            let iter_fn = get_obj_prop_sym(ctx, o, SYM_ITERATOR, v.clone())?;
            if matches!(iter_fn, JsVal::Func(_) | JsVal::Class(_)) {
                return drain_custom_iterator(ctx, &iter_fn, v.clone());
            }
            if let Ok((kind, buf, off, elem_len, _)) = typed_array_ctx_info(v, &ctx.protos.error_proto) {
                let b = buf.borrow();
                let sz = kind.elem_size();
                return Ok((0..elem_len).map(|i| JsVal::Num(kind.read(&b, off + i * sz).unwrap_or(0.0))).collect());
            }
            let len_v = get_prop(ctx, v, "length")?.to_num();
            let n = if len_v.is_finite() && len_v > 0.0 { len_v.min(1_000_000.0) as usize } else { 0 };
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                out.push(get_prop(ctx, v, &i.to_string())?);
            }
            Ok(out)
        }
        _ => Ok(Vec::new()),
    }
}

fn drain_custom_iterator(ctx: &mut JsCtx, iter_fn: &JsVal, this_val: JsVal) -> Result<Vec<JsVal>, JsErr> {
    let iter_obj = call_val(ctx, iter_fn, this_val, Vec::new())?;
    let mut out = Vec::new();
    loop {
        check_budget(ctx)?;
        let next_fn = get_prop(ctx, &iter_obj, "next")?;
        if !matches!(next_fn, JsVal::Func(_) | JsVal::Class(_)) { break; }
        let step = call_val(ctx, &next_fn, iter_obj.clone(), Vec::new())?;
        if get_prop(ctx, &step, "done")?.is_truthy() { break; }
        out.push(get_prop(ctx, &step, "value")?);
    }
    Ok(out)
}

fn iter_to_vec(v: &JsVal) -> Vec<JsVal> {
    match v {
        JsVal::Arr(a) => a.borrow().elems.clone(),
        JsVal::Str(s) => s.chars().map(|c| JsVal::Str(c.to_string())).collect(),
        JsVal::Set(s) => s.borrow().clone(),
        JsVal::Map(m) => m.borrow().iter().map(|(k, val)| js_arr(vec![k.clone(), val.clone()])).collect(),
        JsVal::Obj(o) => {
            let g = o.borrow();
            match (g.typed_kind, &g.buffer, g.byte_view) {
                (Some(kind), Some(buf), Some((off, byte_len))) => {
                    let b = buf.borrow();
                    let sz = kind.elem_size();
                    (0..byte_len / sz).map(|i| JsVal::Num(kind.read(&b, off + i * sz).unwrap_or(0.0))).collect()
                }
                (None, Some(buf), Some((off, len))) => {
                    let b = buf.borrow();
                    let s = off.min(b.len());
                    let e = off.saturating_add(len).min(b.len());
                    b[s..e].iter().map(|&byte| JsVal::Num(byte as f64)).collect()
                }
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ---------- LEXER ----------

#[derive(Clone, Debug, PartialEq)]
struct TemplateLit {
    cooked: Vec<String>,
    raw: Vec<String>,
    exprs: Vec<Vec<SpannedTok>>,
}

#[derive(Clone, Debug, PartialEq)]
struct SpannedTok {
    tok: Tok,
    start: usize,
    end: usize,
    newline_before: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64), BigInt(i128), Str(String), Ident(String), PrivateIdent(String),
    Regex(String, String), Template(TemplateLit),
    Op(String), Punct(char), Eof,
}

fn is_line_term(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    Ok(lex_spanned_at(src, 0)?.into_iter().map(|s| s.tok).collect())
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphabetic()
}

fn is_ident_cont(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphanumeric() || c == '\u{200C}' || c == '\u{200D}'
}

fn read_ident_unicode_escape(chars: &[(usize, char)], i: &mut usize) -> Option<char> {
    if chars.get(*i).map(|&(_, c)| c) != Some('\\') || chars.get(*i + 1).map(|&(_, c)| c) != Some('u') {
        return None;
    }
    let save = *i;
    *i += 2;
    let ch = if chars.get(*i).map(|&(_, c)| c) == Some('{') {
        *i += 1;
        let s = *i;
        while *i < chars.len() && chars[*i].1 != '}' { *i += 1; }
        let h: String = chars[s..*i].iter().map(|&(_, c)| c).collect();
        if *i < chars.len() { *i += 1; }
        u32::from_str_radix(&h, 16).ok().and_then(char::from_u32)
    } else if *i + 4 <= chars.len() {
        let h: String = chars[*i..*i + 4].iter().map(|&(_, c)| c).collect();
        *i += 4;
        u32::from_str_radix(&h, 16).ok().and_then(char::from_u32)
    } else {
        None
    };
    if ch.is_none() { *i = save; }
    ch
}

fn parse_radix_f64(digits: &str, radix: u32) -> f64 {
    if let Ok(n) = u128::from_str_radix(digits, radix) {
        return n as f64;
    }
    let r = radix as f64;
    let mut acc = 0.0f64;
    for ch in digits.chars() {
        if let Some(d) = ch.to_digit(radix) {
            acc = acc * r + d as f64;
        }
    }
    acc
}

fn lex_spanned_at(src: &str, base: usize) -> Result<Vec<SpannedTok>, String> {
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let byte_at = |idx: usize| -> usize { chars.get(idx).map_or(src.len(), |&(b, _)| b) };
    let mut i = 0usize;
    let mut out = Vec::new();
    let mut can_regex = true;
    let mut saw_nl = false;
    let mut at_line_start = true;
    let mut at_stmt_start = true;
    let mut prev_ident = String::new();
    let mut prev_dot = false;
    let mut next_brace_is_block = false;
    let mut paren_stack: Vec<bool> = Vec::new();
    let mut brace_is_block: Vec<bool> = Vec::new();
    while i < chars.len() {
        let ch = chars[i].1;
        if ch.is_whitespace() || is_line_term(ch) {
            if is_line_term(ch) { saw_nl = true; at_line_start = true; }
            i += 1;
            continue;
        }
        if ch == '/' && i + 1 < chars.len() && chars[i + 1].1 == '/' {
            while i < chars.len() && !is_line_term(chars[i].1) { i += 1; }
            continue;
        }
        if ch == '/' && i + 1 < chars.len() && chars[i + 1].1 == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i].1 == '*' && chars[i + 1].1 == '/') {
                if is_line_term(chars[i].1) { saw_nl = true; at_line_start = true; }
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        if ch == '<' && i + 3 < chars.len() && chars[i + 1].1 == '!' && chars[i + 2].1 == '-' && chars[i + 3].1 == '-' {
            while i < chars.len() && !is_line_term(chars[i].1) { i += 1; }
            continue;
        }
        if at_line_start && ch == '-' && i + 2 < chars.len() && chars[i + 1].1 == '-' && chars[i + 2].1 == '>' {
            while i < chars.len() && !is_line_term(chars[i].1) { i += 1; }
            continue;
        }
        at_line_start = false;
        let tok_start = i;
        let nl = saw_nl;
        saw_nl = false;
        if ch == '/' && can_regex {
            i += 1;
            let mut pat = String::new();
            let mut in_cls = false;
            while i < chars.len() {
                let c = chars[i].1;
                if c == '\\' && i + 1 < chars.len() {
                    pat.push(c); pat.push(chars[i + 1].1); i += 2; continue;
                }
                if c == '[' { in_cls = true; }
                else if c == ']' { in_cls = false; }
                else if c == '/' && !in_cls { i += 1; break; }
                pat.push(c); i += 1;
            }
            let mut flags = String::new();
            while i < chars.len() && chars[i].1.is_ascii_alphabetic() { flags.push(chars[i].1); i += 1; }
            out.push(SpannedTok { tok: Tok::Regex(pat, flags), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
            can_regex = false;
            at_stmt_start = false;
            next_brace_is_block = false;
            prev_ident.clear();
            prev_dot = false;
            continue;
        }
        if ch == '`' {
            let tmpl = lex_template(src, &chars, &mut i, base)?;
            out.push(SpannedTok { tok: Tok::Template(tmpl), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
            can_regex = false;
            at_stmt_start = false;
            next_brace_is_block = false;
            prev_ident.clear();
            prev_dot = false;
            continue;
        }
        if ch == '"' || ch == '\'' {
            let q = ch; i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i].1 != q {
                if chars[i].1 == '\\' && i + 1 < chars.len() { read_escape_into(&chars, &mut i, &mut s); }
                else { s.push(chars[i].1); i += 1; }
            }
            if i < chars.len() { i += 1; }
            out.push(SpannedTok { tok: Tok::Str(s), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
            can_regex = false;
            at_stmt_start = false;
            next_brace_is_block = false;
            prev_ident.clear();
            prev_dot = false;
            continue;
        }
        if ch == '#' && i + 1 < chars.len() && is_ident_start(chars[i + 1].1) {
            i += 1;
            let start = i;
            while i < chars.len() && is_ident_cont(chars[i].1) { i += 1; }
            let name = format!("#{}", &src[byte_at(start)..byte_at(i)]);
            out.push(SpannedTok { tok: Tok::PrivateIdent(name), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
            can_regex = false;
            at_stmt_start = false;
            next_brace_is_block = false;
            prev_ident.clear();
            prev_dot = false;
            continue;
        }
        if ch.is_ascii_digit() || (ch == '.' && chars.get(i + 1).is_some_and(|&(_, c)| c.is_ascii_digit())) {
            let start = i;
            if ch == '0' && i + 1 < chars.len() && matches!(chars[i + 1].1, 'x' | 'X' | 'b' | 'B' | 'o' | 'O') {
                let base_num = match chars[i + 1].1 { 'x' | 'X' => 16, 'b' | 'B' => 2, _ => 8 };
                i += 2;
                let ds = i;
                while i < chars.len() && (chars[i].1.is_digit(base_num) || chars[i].1 == '_') { i += 1; }
                let digits: String = chars[ds..i].iter().filter(|&&(_, c)| c != '_').map(|&(_, c)| c).collect();
                if i < chars.len() && chars[i].1 == 'n' {
                    i += 1;
                    let n = u128::from_str_radix(&digits, base_num).unwrap_or(0) as i128;
                    out.push(SpannedTok { tok: Tok::BigInt(n), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
                } else {
                    let n = parse_radix_f64(&digits, base_num);
                    out.push(SpannedTok { tok: Tok::Num(n), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
                }
            } else {
                let mut is_float = false;
                if ch == '.' {
                    is_float = true;
                    i += 1;
                    while i < chars.len() && (chars[i].1.is_ascii_digit() || chars[i].1 == '_') { i += 1; }
                } else {
                    while i < chars.len() && (chars[i].1.is_ascii_digit() || chars[i].1 == '_') { i += 1; }
                    if i < chars.len() && chars[i].1 == '.' {
                        let next1 = chars.get(i + 1).map(|&(_, c)| c);
                        let next2 = chars.get(i + 2).map(|&(_, c)| c);
                        if next1.is_some_and(|c| c.is_ascii_digit()) {
                            is_float = true;
                            i += 1;
                            while i < chars.len() && (chars[i].1.is_ascii_digit() || chars[i].1 == '_') { i += 1; }
                        } else if next1 == Some('.') && next2 != Some('.') {
                            is_float = true;
                            i += 1;
                        }
                    }
                }
                if i < chars.len() && matches!(chars[i].1, 'e' | 'E') {
                    is_float = true;
                    i += 1;
                    if i < chars.len() && matches!(chars[i].1, '+' | '-') { i += 1; }
                    while i < chars.len() && (chars[i].1.is_ascii_digit() || chars[i].1 == '_') { i += 1; }
                }
                let raw: String = chars[start..i].iter().filter(|&&(_, c)| c != '_').map(|&(_, c)| c).collect();
                if !is_float && i < chars.len() && chars[i].1 == 'n' {
                    i += 1;
                    let n = raw.parse::<i128>().unwrap_or(0);
                    out.push(SpannedTok { tok: Tok::BigInt(n), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
                } else {
                    out.push(SpannedTok { tok: Tok::Num(raw.parse::<f64>().unwrap_or(0.0)), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
                }
            }
            can_regex = false;
            at_stmt_start = false;
            next_brace_is_block = false;
            prev_ident.clear();
            prev_dot = false;
            continue;
        }
        if is_ident_start(ch) || (ch == '\\' && chars.get(i + 1).map(|&(_, c)| c) == Some('u')) {
            let mut word = String::new();
            while i < chars.len() {
                let c = chars[i].1;
                if is_ident_cont(c) {
                    word.push(c);
                    i += 1;
                } else if c == '\\' {
                    if let Some(esc) = read_ident_unicode_escape(&chars, &mut i) {
                        word.push(esc);
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            can_regex = matches!(word.as_str(), "return" | "throw" | "case" | "in" | "of" | "new" | "typeof" | "void" | "delete" | "await" | "yield" | "else" | "do" | "instanceof" | "default");
            next_brace_is_block = !prev_dot && matches!(word.as_str(), "else" | "do" | "try" | "finally" | "static");
            at_stmt_start = !prev_dot && matches!(word.as_str(), "else" | "do");
            prev_ident = if prev_dot { String::new() } else { word.clone() };
            prev_dot = false;
            out.push(SpannedTok { tok: Tok::Ident(word), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
            continue;
        }
        let s4 = &src[byte_at(i)..byte_at((i + 4).min(chars.len()))];
        if s4 == ">>>=" {
            i += 4;
            out.push(SpannedTok { tok: Tok::Op(s4.to_string()), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
            can_regex = true; at_stmt_start = false; next_brace_is_block = false; prev_ident.clear(); prev_dot = false;
            continue;
        }
        let s3 = &src[byte_at(i)..byte_at((i + 3).min(chars.len()))];
        if matches!(s3, "===" | "!==" | "..." | ">>>" | "**=" | "&&=" | "||=" | "??=" | "<<=" | ">>=") {
            i += 3;
            out.push(SpannedTok { tok: Tok::Op(s3.to_string()), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
            can_regex = true; at_stmt_start = false; next_brace_is_block = false; prev_ident.clear(); prev_dot = false;
            continue;
        }
        let s2 = &src[byte_at(i)..byte_at((i + 2).min(chars.len()))];
        if matches!(s2, "==" | "!=" | "<=" | ">=" | "&&" | "||" | "??" | "=>" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "++" | "--" | "?." | "**" | "<<" | ">>") {
            let cr = !matches!(s2, "++" | "--");
            i += 2;
            out.push(SpannedTok { tok: Tok::Op(s2.to_string()), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
            can_regex = cr; at_stmt_start = false; next_brace_is_block = s2 == "=>"; prev_ident.clear(); prev_dot = s2 == "?.";
            continue;
        }
        i += 1;
        if matches!(ch, '(' | ')' | '{' | '}' | '[' | ']' | ',' | ';' | ':' | '.') {
            match ch {
                '(' => {
                    let is_hdr = matches!(prev_ident.as_str(), "if" | "while" | "for" | "with" | "switch" | "catch");
                    paren_stack.push(is_hdr);
                    can_regex = true;
                    at_stmt_start = false;
                    next_brace_is_block = false;
                }
                ')' => {
                    let is_hdr = paren_stack.pop().unwrap_or(false);
                    can_regex = is_hdr;
                    at_stmt_start = is_hdr;
                    next_brace_is_block = is_hdr;
                }
                '{' => {
                    let is_blk = next_brace_is_block || at_stmt_start;
                    brace_is_block.push(is_blk);
                    can_regex = true;
                    at_stmt_start = is_blk;
                    next_brace_is_block = false;
                }
                '}' => {
                    let is_blk = brace_is_block.pop().unwrap_or(true);
                    can_regex = is_blk;
                    at_stmt_start = is_blk;
                    next_brace_is_block = false;
                }
                ';' => {
                    can_regex = true;
                    at_stmt_start = true;
                    next_brace_is_block = false;
                }
                ':' => {
                    can_regex = true;
                    at_stmt_start = false;
                    next_brace_is_block = false;
                }
                ']' => {
                    can_regex = false;
                    at_stmt_start = false;
                    next_brace_is_block = false;
                }
                _ => {
                    can_regex = true;
                    at_stmt_start = false;
                    next_brace_is_block = false;
                }
            }
            prev_dot = ch == '.';
            prev_ident.clear();
            out.push(SpannedTok { tok: Tok::Punct(ch), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
        } else {
            can_regex = true;
            at_stmt_start = false;
            next_brace_is_block = false;
            prev_ident.clear();
            prev_dot = false;
            out.push(SpannedTok { tok: Tok::Op(ch.to_string()), start: base + byte_at(tok_start), end: base + byte_at(i), newline_before: nl });
        }
    }
    let eof_b = base + src.len();
    out.push(SpannedTok { tok: Tok::Eof, start: eof_b, end: eof_b, newline_before: saw_nl });
    Ok(out)
}

fn read_escape_into(chars: &[(usize, char)], i: &mut usize, out: &mut String) {
    *i += 1;
    let esc = chars[*i].1;
    *i += 1;
    match esc {
        '\n' | '\u{2028}' | '\u{2029}' => {}
        '\r' => { if chars.get(*i).map(|&(_, c)| c) == Some('\n') { *i += 1; } }
        'n' => out.push('\n'),
        'r' => out.push('\r'),
        't' => out.push('\t'),
        'b' => out.push('\x08'),
        'f' => out.push('\x0C'),
        'v' => out.push('\x0B'),
        '0' => out.push('\0'),
        '\\' => out.push('\\'),
        '\'' => out.push('\''),
        '"' => out.push('"'),
        '`' => out.push('`'),
        'x' if *i + 2 <= chars.len() => {
            let h: String = chars[*i..*i + 2].iter().map(|&(_, c)| c).collect();
            *i += 2;
            out.push(u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('?'));
        }
        'u' => {
            if chars.get(*i).map(|&(_, c)| c) == Some('{') {
                *i += 1;
                let s = *i;
                while *i < chars.len() && chars[*i].1 != '}' { *i += 1; }
                let h: String = chars[s..*i].iter().map(|&(_, c)| c).collect();
                if *i < chars.len() { *i += 1; }
                out.push(u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('?'));
            } else if *i + 4 <= chars.len() {
                let h: String = chars[*i..*i + 4].iter().map(|&(_, c)| c).collect();
                *i += 4;
                if let Ok(unit) = u16::from_str_radix(&h, 16) {
                    if (0xD800..=0xDBFF).contains(&unit)
                        && chars.get(*i).map(|&(_, c)| c) == Some('\\')
                        && chars.get(*i + 1).map(|&(_, c)| c) == Some('u')
                        && *i + 6 <= chars.len()
                    {
                        let h2: String = chars[*i + 2..*i + 6].iter().map(|&(_, c)| c).collect();
                        if let Ok(low) = u16::from_str_radix(&h2, 16) {
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x10000 + (((unit - 0xD800) as u32) << 10) + ((low - 0xDC00) as u32);
                                if let Some(ch) = char::from_u32(cp) {
                                    *i += 6;
                                    out.push(ch);
                                    return;
                                }
                            }
                        }
                    }
                    out.push(char::from_u32(unit as u32).unwrap_or('\u{FFFD}'));
                } else {
                    out.push('?');
                }
            } else {
                out.push('u');
            }
        }
        other => out.push(other),
    }
}

fn lex_template(src: &str, chars: &[(usize, char)], i: &mut usize, base: usize) -> Result<TemplateLit, String> {
    *i += 1;
    let mut cooked = Vec::new();
    let mut raw = Vec::new();
    let mut exprs = Vec::new();
    let mut cur_cooked = String::new();
    let mut cur_raw = String::new();
    while *i < chars.len() {
        let ch = chars[*i].1;
        if ch == '`' { *i += 1; break; }
        if ch == '\\' && *i + 1 < chars.len() {
            let next_c = chars[*i + 1].1;
            cur_raw.push('\\');
            cur_raw.push(next_c);
            if next_c == 'x' && *i + 3 < chars.len() {
                cur_raw.push(chars[*i + 2].1);
                cur_raw.push(chars[*i + 3].1);
            } else if next_c == 'u' {
                if chars.get(*i + 2).map(|&(_, c)| c) == Some('{') {
                    let mut j = *i + 2;
                    while j < chars.len() && chars[j].1 != '}' { cur_raw.push(chars[j].1); j += 1; }
                    if j < chars.len() { cur_raw.push('}'); }
                } else if *i + 5 < chars.len() {
                    for j in *i + 2..=*i + 5 { cur_raw.push(chars[j].1); }
                }
            }
            read_escape_into(chars, i, &mut cur_cooked);
            continue;
        }
        if ch == '$' && chars.get(*i + 1).map(|&(_, c)| c) == Some('{') {
            cooked.push(std::mem::take(&mut cur_cooked));
            raw.push(std::mem::take(&mut cur_raw).replace("\r\n", "\n").replace('\r', "\n"));
            *i += 2;
            let expr_start = chars.get(*i).map_or(src.len(), |&(b, _)| b);
            let mut depth = 1usize;
            while *i < chars.len() && depth > 0 {
                let c = chars[*i].1;
                if c == '/' && chars.get(*i + 1).map(|&(_, nc)| nc) == Some('/') {
                    while *i < chars.len() && !is_line_term(chars[*i].1) { *i += 1; }
                    continue;
                }
                if c == '/' && chars.get(*i + 1).map(|&(_, nc)| nc) == Some('*') {
                    *i += 2;
                    while *i + 1 < chars.len() && !(chars[*i].1 == '*' && chars[*i + 1].1 == '/') { *i += 1; }
                    *i = (*i + 2).min(chars.len());
                    continue;
                }
                match c {
                    '{' => depth += 1,
                    '}' => { depth -= 1; if depth == 0 { break; } }
                    '"' | '\'' => {
                        let q = c; *i += 1;
                        while *i < chars.len() && chars[*i].1 != q {
                            if chars[*i].1 == '\\' { *i += 1; }
                            *i += 1;
                        }
                    }
                    '`' => { let _ = lex_template(src, chars, i, base)?; continue; }
                    _ => {}
                }
                *i += 1;
            }
            let expr_end = chars.get(*i).map_or(src.len(), |&(b, _)| b);
            if *i < chars.len() { *i += 1; }
            exprs.push(lex_spanned_at(&src[expr_start..expr_end], base + expr_start)?);
            continue;
        }
        cur_cooked.push(ch);
        cur_raw.push(ch);
        *i += 1;
    }
    cooked.push(cur_cooked);
    raw.push(cur_raw.replace("\r\n", "\n").replace('\r', "\n"));
    Ok(TemplateLit { cooked, raw, exprs })
}

// ---------- AST ----------

#[derive(Clone, Debug)]
pub enum ObjPatKey {
    Static(String),
    Computed(Expr),
}

#[derive(Clone, Debug)]
pub enum Pattern {
    Ident(String),
    Arr(Vec<PatElem>),
    Obj(Vec<(ObjPatKey, Pattern, Option<Expr>)>, Option<String>),
}

#[derive(Clone, Debug)]
pub enum PatElem {
    Item(Pattern, Option<Expr>),
    Rest(String),
    Hole,
}

#[derive(Clone, Debug)]
pub struct Param { pub pat: Pattern, pub default: Option<Expr>, pub rest: bool }

#[derive(Clone, Debug)]
pub struct ClassMember {
    pub name: String,
    pub computed_key: Option<Expr>,
    pub is_static: bool,
    pub is_private: bool,
    pub is_gen: bool,
    pub kind: MemberKind,
    pub func: (Vec<Param>, Vec<Stmt>, bool),
    pub init: Option<Expr>,
    pub source: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKind { Method, Get, Set, Field, StaticBlock }

#[derive(Clone, Debug)]
pub enum ImportItem { Default(String), Namespace(String), Named(String, String) }

#[derive(Clone, Debug)]
pub enum Stmt {
    Block(Vec<Stmt>),
    Decl { pat: Pattern, init: Option<Expr>, is_const: bool, is_var: bool },
    Decls(Vec<Stmt>),
    AwaitAssign { target: String, expr: Expr },
    YieldAssign { target: String, expr: Expr, delegate: bool },
    Expr(Expr),
    Return(Option<Expr>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    AsyncWhile { cond: Expr, update: Vec<Stmt>, body: Vec<Stmt>, label: Option<String> },
    DoWhile(Box<Stmt>, Expr),
    For { init: Option<Box<Stmt>>, cond: Option<Expr>, update: Option<Expr>, body: Box<Stmt> },
    ForOf { pat: Pattern, assign_lhs: Option<Expr>, expr: Expr, body: Box<Stmt>, is_in: bool, is_var: bool },
    Switch(Expr, Vec<(Option<Expr>, Vec<Stmt>)>),
    Labeled(String, Box<Stmt>),
    FnDecl { name: String, params: Vec<Param>, body: Vec<Stmt>, is_async: bool, is_gen: bool, source: String },
    ClassDecl { name: String, super_expr: Option<Expr>, members: Vec<ClassMember> },
    Try { body: Vec<Stmt>, catch_pat: Option<Pattern>, catch_body: Option<Vec<Stmt>>, finally_body: Option<Vec<Stmt>> },
    Throw(Expr),
    Break(Option<String>),
    Continue(Option<String>),
    Import { spec: String, items: Vec<ImportItem> },
    ExportDefault(Expr),
    ExportNamed(Vec<(String, String)>),
    ExportDecl(Box<Stmt>),
    ExportReexport { spec: String, all: bool, names: Vec<(String, String)> },
    Empty,
}

#[derive(Clone, Debug)]
pub enum Expr {
    Undef, Null, Bool(bool), Num(f64), BigInt(i128), Str(String),
    Regex(String, String),
    Template(Vec<String>, Vec<Expr>),
    TaggedTemplate(Box<Expr>, Vec<String>, Vec<String>, Vec<Expr>),
    Ident(String),
    This,
    Super,
    NewTarget,
    Arr(Vec<ArrElem>),
    Obj(Vec<ObjProp>),
    Fn { name: Option<String>, params: Vec<Param>, body: Vec<Stmt>, is_async: bool, is_arrow: bool, is_gen: bool, source: String },
    Class { name: Option<String>, super_expr: Option<Box<Expr>>, members: Vec<ClassMember> },
    Member(Box<Expr>, String, bool),
    PrivateMember(Box<Expr>, String, bool),
    PrivateIn(String, Box<Expr>),
    Index(Box<Expr>, Box<Expr>, bool),
    Call(Box<Expr>, Vec<CallArg>, bool),
    New(Box<Expr>, Vec<CallArg>),
    Assign(String, Box<Expr>, Box<Expr>),
    Unary(String, Box<Expr>),
    PostInc(Box<Expr>, bool),
    Binary(String, Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    Seq(Vec<Expr>),
    Await(Box<Expr>),
    Yield(Option<Box<Expr>>, bool),
    DynImport(Box<Expr>),
    ImportMeta,
}

#[derive(Clone, Debug)]
pub enum ArrElem { Val(Expr), Spread(Expr), Hole }
#[derive(Clone, Debug)]
pub enum ObjProp {
    Prop(String, Expr),
    Computed(Expr, Expr),
    Spread(Expr),
    Getter(String, Vec<Param>, Vec<Stmt>, String),
    Setter(String, Vec<Param>, Vec<Stmt>, String),
    ComputedGetter(Expr, Vec<Param>, Vec<Stmt>, String),
    ComputedSetter(Expr, Vec<Param>, Vec<Stmt>, String),
}
#[derive(Clone, Debug)]
pub enum CallArg { Val(Expr), Spread(Expr) }

// ---------- PARSER ----------

struct Parser<'a> {
    tokens: Vec<Tok>,
    spans: Vec<(usize, usize)>,
    newlines: Vec<bool>,
    src: &'a str,
    pos: usize,
}

impl Parser<'static> {
    fn new(tokens: Vec<Tok>) -> Self {
        let len = tokens.len();
        Self { tokens, spans: Vec::new(), newlines: vec![false; len], src: "", pos: 0 }
    }
}

impl<'a> Parser<'a> {
    fn with_source(spanned: Vec<SpannedTok>, src: &'a str) -> Self {
        let mut tokens = Vec::with_capacity(spanned.len());
        let mut spans = Vec::with_capacity(spanned.len());
        let mut newlines = Vec::with_capacity(spanned.len());
        for s in spanned {
            tokens.push(s.tok);
            spans.push((s.start, s.end));
            newlines.push(s.newline_before);
        }
        Self { tokens, spans, newlines, src, pos: 0 }
    }
    fn newline_before(&self) -> bool {
        self.newlines.get(self.pos).copied().unwrap_or(false)
    }
    fn slice_span(&self, start_idx: usize, end_idx: usize) -> String {
        if self.src.is_empty() || start_idx >= end_idx || end_idx == 0 {
            return String::new();
        }
        let Some(&(start, _)) = self.spans.get(start_idx) else { return String::new() };
        let Some(&(_, end)) = self.spans.get(end_idx - 1) else { return String::new() };
        if start <= end && end <= self.src.len() && self.src.is_char_boundary(start) && self.src.is_char_boundary(end) {
            self.src[start..end].to_string()
        } else {
            String::new()
        }
    }
    fn peek(&self) -> &Tok { self.tokens.get(self.pos).unwrap_or(&Tok::Eof) }
    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos < self.tokens.len() { self.pos += 1; }
        t
    }
    fn eat_punct(&mut self, c: char) -> bool {
        if self.peek() == &Tok::Punct(c) { self.pos += 1; true } else { false }
    }
    fn eat_ident(&mut self, s: &str) -> bool {
        if matches!(self.peek(), Tok::Ident(w) if w == s) { self.pos += 1; true } else { false }
    }
    fn eat_op(&mut self, s: &str) -> bool {
        if matches!(self.peek(), Tok::Op(w) if w == s) { self.pos += 1; true } else { false }
    }
    fn expect_ident(&mut self) -> Result<String, String> {
        match self.next() { Tok::Ident(s) => Ok(s), o => Err(format!("expected ident, got {o:?}")) }
    }

    fn parse_program(&mut self) -> Result<Vec<Stmt>, String> {
        let mut stmts = Vec::new();
        while !matches!(self.peek(), Tok::Eof) { stmts.push(self.parse_stmt()?); }
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        if self.eat_punct(';') { return Ok(Stmt::Empty); }
        if self.eat_punct('{') {
            let mut body = Vec::new();
            while !self.eat_punct('}') && !matches!(self.peek(), Tok::Eof) { body.push(self.parse_stmt()?); }
            return Ok(Stmt::Block(body));
        }
        if let Tok::Ident(kw) = self.peek().clone() {
            if self.tokens.get(self.pos + 1) == Some(&Tok::Punct(':'))
                && !matches!(kw.as_str(), "var" | "let" | "const" | "return" | "throw" | "if" | "while" | "do" | "for" | "switch" | "try" | "class" | "function" | "import" | "export" | "break" | "continue")
            {
                self.pos += 2;
                return Ok(Stmt::Labeled(kw, Box::new(self.parse_stmt()?)));
            }
            match kw.as_str() {
                "var" | "let" | "const" => {
                    self.pos += 1;
                    let decl = self.parse_var_decls(&kw)?;
                    let _ = self.eat_punct(';');
                    return Ok(decl);
                }
                "import" => {
                    if self.tokens.get(self.pos + 1) == Some(&Tok::Punct('(')) {
                        let e = self.parse_expr()?; let _ = self.eat_punct(';'); return Ok(Stmt::Expr(e));
                    }
                    return self.parse_import();
                }
                "export" => return self.parse_export(),
                "return" => {
                    self.pos += 1;
                    let e = if self.newline_before() || matches!(self.peek(), Tok::Punct(';') | Tok::Punct('}') | Tok::Eof) {
                        None
                    } else {
                        Some(self.parse_expr()?)
                    };
                    let _ = self.eat_punct(';');
                    return Ok(Stmt::Return(e));
                }
                "break" => {
                    self.pos += 1;
                    let lbl = if !self.newline_before() {
                        if let Tok::Ident(l) = self.peek().clone() { self.pos += 1; Some(l) } else { None }
                    } else { None };
                    let _ = self.eat_punct(';');
                    return Ok(Stmt::Break(lbl));
                }
                "continue" => {
                    self.pos += 1;
                    let lbl = if !self.newline_before() {
                        if let Tok::Ident(l) = self.peek().clone() { self.pos += 1; Some(l) } else { None }
                    } else { None };
                    let _ = self.eat_punct(';');
                    return Ok(Stmt::Continue(lbl));
                }
                "throw" => {
                    self.pos += 1;
                    if self.newline_before() {
                        return Err("Illegal newline after throw".into());
                    }
                    let e = self.parse_expr()?;
                    let _ = self.eat_punct(';');
                    return Ok(Stmt::Throw(e));
                }
                "if" => {
                    self.pos += 1; self.eat_punct('('); let cond = self.parse_expr()?; self.eat_punct(')');
                    let then_b = Box::new(self.parse_stmt()?);
                    let else_b = if self.eat_ident("else") { Some(Box::new(self.parse_stmt()?)) } else { None };
                    return Ok(Stmt::If(cond, then_b, else_b));
                }
                "while" => {
                    self.pos += 1; self.eat_punct('('); let cond = self.parse_expr()?; self.eat_punct(')');
                    return Ok(Stmt::While(cond, Box::new(self.parse_stmt()?)));
                }
                "do" => {
                    self.pos += 1;
                    let body = Box::new(self.parse_stmt()?);
                    self.eat_ident("while"); self.eat_punct('('); let cond = self.parse_expr()?; self.eat_punct(')');
                    let _ = self.eat_punct(';');
                    return Ok(Stmt::DoWhile(body, cond));
                }
                "for" => return self.parse_for(),
                "switch" => return self.parse_switch(),
                "async" if matches!(self.tokens.get(self.pos + 1), Some(Tok::Ident(w)) if w == "function") => {
                    let fn_start = self.pos;
                    self.pos += 2;
                    let is_gen = self.eat_op("*");
                    let name = self.expect_ident()?;
                    let params = self.parse_params()?;
                    let body = self.parse_block_vec()?;
                    let source = self.slice_span(fn_start, self.pos);
                    return Ok(Stmt::FnDecl { name, params, body, is_async: true, is_gen, source });
                }
                "function" => {
                    let fn_start = self.pos;
                    self.pos += 1;
                    let is_gen = self.eat_op("*");
                    let name = self.expect_ident()?;
                    let params = self.parse_params()?;
                    let body = self.parse_block_vec()?;
                    let source = self.slice_span(fn_start, self.pos);
                    return Ok(Stmt::FnDecl { name, params, body, is_async: false, is_gen, source });
                }
                "class" => {
                    self.pos += 1;
                    let name = self.expect_ident()?;
                    let super_expr = if self.eat_ident("extends") { Some(self.parse_unary()?) } else { None };
                    let members = self.parse_class_body()?;
                    return Ok(Stmt::ClassDecl { name, super_expr, members });
                }
                "try" => {
                    self.pos += 1;
                    let body = self.parse_block_vec()?;
                    let (mut catch_pat, mut catch_body, mut finally_body) = (None, None, None);
                    if self.eat_ident("catch") {
                        if self.eat_punct('(') { catch_pat = Some(self.parse_pattern()?); self.eat_punct(')'); }
                        catch_body = Some(self.parse_block_vec()?);
                    }
                    if self.eat_ident("finally") { finally_body = Some(self.parse_block_vec()?); }
                    return Ok(Stmt::Try { body, catch_pat, catch_body, finally_body });
                }
                _ => {}
            }
        }
        let e = self.parse_expr()?;
        let _ = self.eat_punct(';');
        Ok(Stmt::Expr(e))
    }

    fn parse_block_vec(&mut self) -> Result<Vec<Stmt>, String> {
        self.eat_punct('{');
        let mut out = Vec::new();
        while !self.eat_punct('}') && !matches!(self.peek(), Tok::Eof) { out.push(self.parse_stmt()?); }
        Ok(out)
    }

    fn parse_var_decls(&mut self, kw: &str) -> Result<Stmt, String> {
        let mut decls = Vec::new();
        loop {
            let pat = self.parse_pattern()?;
            let init = if self.eat_op("=") { Some(self.parse_assign()?) } else { None };
            decls.push(Stmt::Decl { pat, init, is_const: kw == "const", is_var: kw == "var" });
            if !self.eat_punct(',') { break; }
        }
        Ok(if decls.len() == 1 { decls.pop().unwrap() } else { Stmt::Decls(decls) })
    }

    fn parse_for(&mut self) -> Result<Stmt, String> {
        self.pos += 1;
        self.eat_punct('(');
        if matches!(self.peek(), Tok::Ident(w) if matches!(w.as_str(), "let" | "const" | "var")) {
            let kw = match self.next() { Tok::Ident(s) => s, _ => unreachable!() };
            let pat = self.parse_pattern()?;
            if self.eat_ident("of") {
                let expr = self.parse_expr()?; self.eat_punct(')');
                return Ok(Stmt::ForOf { pat, assign_lhs: None, expr, body: Box::new(self.parse_stmt()?), is_in: false, is_var: kw == "var" });
            }
            if self.eat_ident("in") {
                let expr = self.parse_expr()?; self.eat_punct(')');
                return Ok(Stmt::ForOf { pat, assign_lhs: None, expr, body: Box::new(self.parse_stmt()?), is_in: true, is_var: kw == "var" });
            }
            let first_init = if self.eat_op("=") { Some(self.parse_assign()?) } else { None };
            let mut decls = vec![Stmt::Decl { pat, init: first_init, is_const: kw == "const", is_var: kw == "var" }];
            while self.eat_punct(',') {
                let npat = self.parse_pattern()?;
                let ninit = if self.eat_op("=") { Some(self.parse_assign()?) } else { None };
                decls.push(Stmt::Decl { pat: npat, init: ninit, is_const: kw == "const", is_var: kw == "var" });
            }
            self.eat_punct(';');
            let cond = if !matches!(self.peek(), Tok::Punct(';')) { Some(self.parse_expr()?) } else { None };
            self.eat_punct(';');
            let update = if !matches!(self.peek(), Tok::Punct(')')) { Some(self.parse_expr()?) } else { None };
            self.eat_punct(')');
            let init_stmt = if decls.len() == 1 { decls.pop().unwrap() } else { Stmt::Decls(decls) };
            return Ok(Stmt::For {
                init: Some(Box::new(init_stmt)),
                cond, update, body: Box::new(self.parse_stmt()?),
            });
        }
        let init = if self.eat_punct(';') {
            None
        } else {
            let s = self.parse_expr()?;
            if self.eat_ident("of") {
                let expr = self.parse_expr()?;
                self.eat_punct(')');
                return Ok(Stmt::ForOf {
                    pat: Pattern::Ident(String::new()),
                    assign_lhs: Some(s),
                    expr,
                    body: Box::new(self.parse_stmt()?),
                    is_in: false,
                    is_var: false,
                });
            }
            if !matches!(self.peek(), Tok::Punct(';')) {
                if let Expr::Binary(ref op, ref lhs, ref rhs) = s {
                    if op == "in" && self.eat_punct(')') {
                        return Ok(Stmt::ForOf {
                            pat: Pattern::Ident(String::new()),
                            assign_lhs: Some((**lhs).clone()),
                            expr: (**rhs).clone(),
                            body: Box::new(self.parse_stmt()?),
                            is_in: true,
                            is_var: false,
                        });
                    }
                }
            }
            self.eat_punct(';');
            Some(Box::new(Stmt::Expr(s)))
        };
        let cond = if !matches!(self.peek(), Tok::Punct(';')) { Some(self.parse_expr()?) } else { None };
        self.eat_punct(';');
        let update = if !matches!(self.peek(), Tok::Punct(')')) { Some(self.parse_expr()?) } else { None };
        self.eat_punct(')');
        Ok(Stmt::For { init, cond, update, body: Box::new(self.parse_stmt()?) })
    }

    fn parse_switch(&mut self) -> Result<Stmt, String> {
        self.pos += 1; self.eat_punct('('); let disc = self.parse_expr()?; self.eat_punct(')'); self.eat_punct('{');
        let mut cases = Vec::new();
        while !self.eat_punct('}') && !matches!(self.peek(), Tok::Eof) {
            let label = if self.eat_ident("case") { let e = self.parse_expr()?; self.eat_punct(':'); Some(e) }
                        else if self.eat_ident("default") { self.eat_punct(':'); None }
                        else { break; };
            let mut body = Vec::new();
            while !matches!(self.peek(), Tok::Punct('}') | Tok::Eof) && !matches!(self.peek(), Tok::Ident(w) if w == "case" || w == "default") {
                body.push(self.parse_stmt()?);
            }
            cases.push((label, body));
        }
        Ok(Stmt::Switch(disc, cases))
    }

    fn parse_import(&mut self) -> Result<Stmt, String> {
        self.pos += 1; // import
        if let Tok::Str(spec) = self.peek().clone() {
            self.pos += 1; let _ = self.eat_punct(';');
            return Ok(Stmt::Import { spec, items: Vec::new() });
        }
        let mut items = Vec::new();
        if let Tok::Ident(def) = self.peek().clone() {
            items.push(ImportItem::Default(def)); self.pos += 1;
            let _ = self.eat_punct(',');
        }
        if self.eat_op("*") {
            self.eat_ident("as");
            items.push(ImportItem::Namespace(self.expect_ident()?));
        } else if self.eat_punct('{') {
            while !self.eat_punct('}') && !matches!(self.peek(), Tok::Eof) {
                let imp = self.expect_ident()?;
                let loc = if self.eat_ident("as") { self.expect_ident()? } else { imp.clone() };
                items.push(ImportItem::Named(imp, loc));
                let _ = self.eat_punct(',');
            }
        }
        self.eat_ident("from");
        let spec = match self.next() { Tok::Str(s) => s, o => return Err(format!("expected module path, got {o:?}")) };
        let _ = self.eat_punct(';');
        Ok(Stmt::Import { spec, items })
    }

    fn parse_export(&mut self) -> Result<Stmt, String> {
        self.pos += 1;
        if self.eat_ident("default") {
            let e = self.parse_expr()?; let _ = self.eat_punct(';');
            return Ok(Stmt::ExportDefault(e));
        }
        if self.eat_op("*") {
            self.eat_ident("from");
            let spec = match self.next() { Tok::Str(s) => s, _ => return Err("expected module path".into()) };
            let _ = self.eat_punct(';');
            return Ok(Stmt::ExportReexport { spec, all: true, names: Vec::new() });
        }
        if self.eat_punct('{') {
            let mut names = Vec::new();
            while !self.eat_punct('}') && !matches!(self.peek(), Tok::Eof) {
                let loc = self.expect_ident()?;
                let exp = if self.eat_ident("as") { self.expect_ident()? } else { loc.clone() };
                names.push((loc, exp));
                let _ = self.eat_punct(',');
            }
            if self.eat_ident("from") {
                let spec = match self.next() { Tok::Str(s) => s, _ => return Err("expected module path".into()) };
                let _ = self.eat_punct(';');
                return Ok(Stmt::ExportReexport { spec, all: false, names });
            }
            let _ = self.eat_punct(';');
            return Ok(Stmt::ExportNamed(names));
        }
        Ok(Stmt::ExportDecl(Box::new(self.parse_stmt()?)))
    }

    fn parse_pattern(&mut self) -> Result<Pattern, String> {
        if self.eat_punct('[') {
            let mut elems = Vec::new();
            while !self.eat_punct(']') && !matches!(self.peek(), Tok::Eof) {
                if self.eat_punct(',') { elems.push(PatElem::Hole); continue; }
                if self.eat_op("...") { elems.push(PatElem::Rest(self.expect_ident()?)); let _ = self.eat_punct(','); continue; }
                let pat = self.parse_pattern()?;
                let def = if self.eat_op("=") { Some(self.parse_assign()?) } else { None };
                elems.push(PatElem::Item(pat, def));
                let _ = self.eat_punct(',');
            }
            return Ok(Pattern::Arr(elems));
        }
        if self.eat_punct('{') {
            let mut props = Vec::new();
            let mut rest = None;
            while !self.eat_punct('}') && !matches!(self.peek(), Tok::Eof) {
                if self.eat_op("...") { rest = Some(self.expect_ident()?); let _ = self.eat_punct(','); continue; }
                let key = if self.eat_punct('[') {
                    let ke = self.parse_expr()?;
                    self.eat_punct(']');
                    ObjPatKey::Computed(ke)
                } else {
                    match self.next() {
                        Tok::Ident(s) | Tok::Str(s) => ObjPatKey::Static(s),
                        Tok::Num(n) => ObjPatKey::Static(JsVal::Num(n).to_str_val()),
                        o => return Err(format!("expected pattern key, got {o:?}")),
                    }
                };
                let pat = if self.eat_punct(':') {
                    self.parse_pattern()?
                } else {
                    match &key {
                        ObjPatKey::Static(s) => Pattern::Ident(s.clone()),
                        ObjPatKey::Computed(_) => return Err("computed destructuring key requires ':'".into()),
                    }
                };
                let def = if self.eat_op("=") { Some(self.parse_assign()?) } else { None };
                props.push((key, pat, def));
                let _ = self.eat_punct(',');
            }
            return Ok(Pattern::Obj(props, rest));
        }
        Ok(Pattern::Ident(self.expect_ident()?))
    }

    fn parse_params(&mut self) -> Result<Vec<Param>, String> {
        self.eat_punct('(');
        let mut params = Vec::new();
        while !self.eat_punct(')') && !matches!(self.peek(), Tok::Eof) {
            let rest = self.eat_op("...");
            let pat = self.parse_pattern()?;
            let default = if !rest && self.eat_op("=") { Some(self.parse_assign()?) } else { None };
            params.push(Param { pat, default, rest });
            let _ = self.eat_punct(',');
        }
        Ok(params)
    }

    fn parse_class_body(&mut self) -> Result<Vec<ClassMember>, String> {
        self.eat_punct('{');
        let mut members = Vec::new();
        while !self.eat_punct('}') && !matches!(self.peek(), Tok::Eof) {
            if self.eat_punct(';') { continue; }
            if matches!(self.peek(), Tok::Ident(w) if w == "static") && matches!(self.tokens.get(self.pos + 1), Some(Tok::Punct('{'))) {
                self.pos += 1;
                let block = self.parse_block_vec()?;
                members.push(ClassMember {
                    name: String::new(),
                    computed_key: None,
                    is_static: true,
                    is_private: false,
                    is_gen: false,
                    kind: MemberKind::StaticBlock,
                    func: (Vec::new(), block, false),
                    init: None,
                    source: String::new(),
                });
                continue;
            }
            let is_modifier_ahead = |p: &Parser| {
                !matches!(p.tokens.get(p.pos + 1), Some(Tok::Punct('(' | ';' | '}')))
                    && !matches!(p.tokens.get(p.pos + 1), Some(Tok::Op(op)) if op == "=")
            };
            let is_static = if matches!(self.peek(), Tok::Ident(w) if w == "static") && is_modifier_ahead(self) {
                self.pos += 1; true
            } else { false };
            let is_async = if matches!(self.peek(), Tok::Ident(w) if w == "async") && is_modifier_ahead(self) {
                self.pos += 1; true
            } else { false };
            let is_gen = self.eat_op("*");
            let kind = if !is_gen && matches!(self.peek(), Tok::Ident(w) if w == "get") && is_modifier_ahead(self) {
                self.pos += 1; MemberKind::Get
            } else if !is_gen && matches!(self.peek(), Tok::Ident(w) if w == "set") && is_modifier_ahead(self) {
                self.pos += 1; MemberKind::Set
            } else { MemberKind::Method };
            let (name, computed_key, is_private) = if self.eat_punct('[') {
                let ke = self.parse_expr()?;
                self.eat_punct(']');
                (String::new(), Some(ke), false)
            } else {
                match self.next() {
                    Tok::PrivateIdent(s) => (s, None, true),
                    Tok::Ident(s) | Tok::Str(s) => (s, None, false),
                    Tok::Num(n) => (n.to_string(), None, false),
                    o => return Err(format!("expected class member name, got {o:?}")),
                }
            };
            if self.peek() == &Tok::Punct('(') {
                let params_start = self.pos;
                let params = self.parse_params()?;
                let body = self.parse_block_vec()?;
                let sig_body = self.slice_span(params_start, self.pos);
                let prefix = match (is_async, is_gen) {
                    (true, true) => "async function*",
                    (true, false) => "async function",
                    (false, true) => "function*",
                    (false, false) => "function",
                };
                let source = if sig_body.is_empty() { String::new() } else { format!("{prefix}{sig_body}") };
                members.push(ClassMember { name, computed_key, is_static, is_private, is_gen, kind, func: (params, body, is_async), init: None, source });
            } else {
                let init = if self.eat_op("=") { Some(self.parse_assign()?) } else { None };
                let _ = self.eat_punct(';');
                members.push(ClassMember { name, computed_key, is_static, is_private, is_gen: false, kind: MemberKind::Field, func: (Vec::new(), Vec::new(), false), init, source: String::new() });
            }
        }
        Ok(members)
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        let first = self.parse_assign()?;
        if self.peek() != &Tok::Punct(',') { return Ok(first); }
        let mut exprs = vec![first];
        while self.eat_punct(',') {
            exprs.push(self.parse_assign()?);
        }
        Ok(Expr::Seq(exprs))
    }

    fn parse_assign(&mut self) -> Result<Expr, String> {
        let left = self.parse_cond()?;
        if let Tok::Op(op) = self.peek().clone() {
            if matches!(op.as_str(), "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "**=" | "&=" | "|=" | "^=" | "<<=" | ">>=" | ">>>=" | "&&=" | "||=" | "??=") {
                self.pos += 1;
                let right = self.parse_assign()?;
                return Ok(Expr::Assign(op, Box::new(left), Box::new(right)));
            }
        }
        Ok(left)
    }

    fn parse_cond(&mut self) -> Result<Expr, String> {
        let c = self.parse_binary(1)?;
        if self.eat_op("?") {
            let t = self.parse_assign()?;
            self.eat_punct(':');
            let e = self.parse_assign()?;
            return Ok(Expr::Cond(Box::new(c), Box::new(t), Box::new(e)));
        }
        Ok(c)
    }

    fn parse_binary(&mut self, min_prec: u8) -> Result<Expr, String> {
        let mut left = self.parse_unary()?;
        loop {
            let (op, prec) = match self.peek() {
                Tok::Op(s) => {
                    let p = match s.as_str() {
                        "||" | "??" => 1, "&&" => 2, "|" => 3, "^" => 4, "&" => 5,
                        "==" | "!=" | "===" | "!==" => 6, "<" | "<=" | ">" | ">=" => 7,
                        "<<" | ">>" | ">>>" => 8, "+" | "-" => 9, "*" | "/" | "%" => 10, "**" => 11,
                        _ => 0,
                    };
                    (s.clone(), p)
                }
                Tok::Ident(w) if matches!(w.as_str(), "in" | "instanceof") => (w.clone(), 7),
                _ => (String::new(), 0),
            };
            if prec == 0 || prec < min_prec { break; }
            self.pos += 1;
            let next_min = if op == "**" { prec } else { prec + 1 };
            let right = self.parse_binary(next_min)?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        if let Tok::PrivateIdent(name) = self.peek().clone() {
            if matches!(self.tokens.get(self.pos + 1), Some(Tok::Ident(w)) if w == "in") {
                self.pos += 2;
                let rhs = self.parse_unary()?;
                return Ok(Expr::PrivateIn(name, Box::new(rhs)));
            }
        }
        if let Tok::Op(op) = self.peek().clone() {
            if matches!(op.as_str(), "!" | "-" | "+" | "~" | "++" | "--") {
                self.pos += 1;
                return Ok(Expr::Unary(op, Box::new(self.parse_unary()?)));
            }
        }
        if let Tok::Ident(w) = self.peek().clone() {
            match w.as_str() {
                "typeof" | "void" | "delete" => { self.pos += 1; return Ok(Expr::Unary(w, Box::new(self.parse_unary()?))); }
                "await" => { self.pos += 1; return Ok(Expr::Await(Box::new(self.parse_unary()?))); }
                "yield" => {
                    self.pos += 1;
                    if self.newline_before() || matches!(self.peek(), Tok::Punct(';' | '}' | ')' | ',' | ']' | ':') | Tok::Eof) {
                        return Ok(Expr::Yield(None, false));
                    }
                    let delegate = self.eat_op("*");
                    return Ok(Expr::Yield(Some(Box::new(self.parse_assign()?)), delegate));
                }
                "new" => {
                    self.pos += 1;
                    if self.eat_punct('.') {
                        if self.eat_ident("target") {
                            return self.parse_postfix_tail(Expr::NewTarget);
                        }
                        return Err("expected 'target' after 'new.'".into());
                    }
                    let mut callee = self.parse_primary()?;
                    while self.eat_punct('.') {
                        let name = self.expect_ident()?;
                        callee = Expr::Member(Box::new(callee), name, false);
                    }
                    let args = if self.eat_punct('(') { self.parse_call_args()? } else { Vec::new() };
                    let mut expr = Expr::New(Box::new(callee), args);
                    expr = self.parse_postfix_tail(expr)?;
                    return Ok(expr);
                }
                _ => {}
            }
        }
        let primary = self.parse_primary()?;
        self.parse_postfix_tail(primary)
    }

    fn parse_postfix_tail(&mut self, mut expr: Expr) -> Result<Expr, String> {
        loop {
            if self.eat_punct('.') {
                match self.next() {
                    Tok::PrivateIdent(prop) => expr = Expr::PrivateMember(Box::new(expr), prop, false),
                    Tok::Ident(prop) => expr = Expr::Member(Box::new(expr), prop, false),
                    o => return Err(format!("expected property name, got {o:?}")),
                }
            } else if self.eat_op("?.") {
                if self.eat_punct('[') {
                    let idx = self.parse_expr()?; self.eat_punct(']');
                    expr = Expr::Index(Box::new(expr), Box::new(idx), true);
                } else if self.eat_punct('(') {
                    let args = self.parse_call_args()?;
                    expr = Expr::Call(Box::new(expr), args, true);
                } else {
                    match self.next() {
                        Tok::PrivateIdent(prop) => expr = Expr::PrivateMember(Box::new(expr), prop, true),
                        Tok::Ident(prop) => expr = Expr::Member(Box::new(expr), prop, true),
                        o => return Err(format!("expected property name, got {o:?}")),
                    }
                }
            } else if self.eat_punct('[') {
                let idx = self.parse_expr()?; self.eat_punct(']');
                expr = Expr::Index(Box::new(expr), Box::new(idx), false);
            } else if self.eat_punct('(') {
                let args = self.parse_call_args()?;
                expr = Expr::Call(Box::new(expr), args, false);
            } else if matches!(self.peek(), Tok::Template(_)) && !self.newline_before() {
                if let Tok::Template(tmpl) = self.next() {
                    let mut expr_asts = Vec::with_capacity(tmpl.exprs.len());
                    for toks in tmpl.exprs {
                        expr_asts.push(Parser::with_source(toks, self.src).parse_expr()?);
                    }
                    expr = Expr::TaggedTemplate(Box::new(expr), tmpl.cooked, tmpl.raw, expr_asts);
                }
            } else if !self.newline_before() && self.eat_op("++") {
                expr = Expr::PostInc(Box::new(expr), true);
            } else if !self.newline_before() && self.eat_op("--") {
                expr = Expr::PostInc(Box::new(expr), false);
            } else { break; }
        }
        Ok(expr)
    }

    fn parse_call_args(&mut self) -> Result<Vec<CallArg>, String> {
        let mut args = Vec::new();
        while !self.eat_punct(')') && !matches!(self.peek(), Tok::Eof) {
            if self.eat_op("...") { args.push(CallArg::Spread(self.parse_assign()?)); }
            else { args.push(CallArg::Val(self.parse_assign()?)); }
            let _ = self.eat_punct(',');
        }
        Ok(args)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        if let Tok::Ident(w) = self.peek().clone() {
            if w == "async" && self.is_arrow_ahead_at(self.pos + 1) {
                let fn_start = self.pos;
                self.pos += 1;
                let params = self.parse_arrow_params()?;
                self.eat_op("=>");
                let body = if self.peek() == &Tok::Punct('{') { self.parse_block_vec()? } else { vec![Stmt::Return(Some(self.parse_assign()?))] };
                let source = self.slice_span(fn_start, self.pos);
                return Ok(Expr::Fn { name: None, params, body, is_async: true, is_arrow: true, is_gen: false, source });
            }
            if w == "async" && matches!(self.tokens.get(self.pos + 1), Some(Tok::Ident(f)) if f == "function") {
                let fn_start = self.pos;
                self.pos += 2;
                let is_gen = self.eat_op("*");
                let fn_name = if let Tok::Ident(n) = self.peek().clone() { self.pos += 1; Some(n) } else { None };
                let params = self.parse_params()?;
                let body = self.parse_block_vec()?;
                let source = self.slice_span(fn_start, self.pos);
                return Ok(Expr::Fn { name: fn_name, params, body, is_async: true, is_arrow: false, is_gen, source });
            }
            if self.is_arrow_ahead_at(self.pos) {
                let fn_start = self.pos;
                let params = self.parse_arrow_params()?;
                self.eat_op("=>");
                let body = if self.peek() == &Tok::Punct('{') { self.parse_block_vec()? } else { vec![Stmt::Return(Some(self.parse_assign()?))] };
                let source = self.slice_span(fn_start, self.pos);
                return Ok(Expr::Fn { name: None, params, body, is_async: false, is_arrow: true, is_gen: false, source });
            }
        }
        if self.peek() == &Tok::Punct('(') && self.is_arrow_ahead_at(self.pos) {
            let fn_start = self.pos;
            let params = self.parse_params()?;
            self.eat_op("=>");
            let body = if self.peek() == &Tok::Punct('{') { self.parse_block_vec()? } else { vec![Stmt::Return(Some(self.parse_assign()?))] };
            let source = self.slice_span(fn_start, self.pos);
            return Ok(Expr::Fn { name: None, params, body, is_async: false, is_arrow: true, is_gen: false, source });
        }

        let tok_start = self.pos;
        match self.next() {
            Tok::Num(n) => Ok(Expr::Num(n)),
            Tok::BigInt(n) => Ok(Expr::BigInt(n)),
            Tok::Str(s) => Ok(Expr::Str(s)),
            Tok::Regex(p, f) => Ok(Expr::Regex(p, f)),
            Tok::Template(tmpl) => {
                let mut expr_asts = Vec::with_capacity(tmpl.exprs.len());
                for toks in tmpl.exprs {
                    expr_asts.push(Parser::with_source(toks, self.src).parse_expr()?);
                }
                Ok(Expr::Template(tmpl.cooked, expr_asts))
            }
            Tok::Ident(w) => match w.as_str() {
                "undefined" => Ok(Expr::Undef),
                "null" => Ok(Expr::Null),
                "true" => Ok(Expr::Bool(true)),
                "false" => Ok(Expr::Bool(false)),
                "this" => Ok(Expr::This),
                "super" => Ok(Expr::Super),
                "import" => {
                    if self.eat_punct('.') {
                        let _ = self.expect_ident()?;
                        return Ok(Expr::ImportMeta);
                    }
                    self.eat_punct('('); let spec = self.parse_expr()?; self.eat_punct(')');
                    Ok(Expr::DynImport(Box::new(spec)))
                }
                "function" => {
                    let is_gen = self.eat_op("*");
                    let fn_name = if let Tok::Ident(n) = self.peek().clone() { self.pos += 1; Some(n) } else { None };
                    let params = self.parse_params()?;
                    let body = self.parse_block_vec()?;
                    let source = self.slice_span(tok_start, self.pos);
                    Ok(Expr::Fn { name: fn_name, params, body, is_async: false, is_arrow: false, is_gen, source })
                }
                "class" => {
                    let cls_name = if let Tok::Ident(n) = self.peek().clone() {
                        if n != "extends" { self.pos += 1; Some(n) } else { None }
                    } else { None };
                    let super_expr = if self.eat_ident("extends") { Some(Box::new(self.parse_unary()?)) } else { None };
                    Ok(Expr::Class { name: cls_name, super_expr, members: self.parse_class_body()? })
                }
                _ => Ok(Expr::Ident(w)),
            },
            Tok::Punct('(') => { let e = self.parse_expr()?; self.eat_punct(')'); Ok(e) }
            Tok::Punct('[') => {
                let mut elems = Vec::new();
                while !self.eat_punct(']') && !matches!(self.peek(), Tok::Eof) {
                    if self.eat_punct(',') { elems.push(ArrElem::Hole); continue; }
                    if self.eat_op("...") { elems.push(ArrElem::Spread(self.parse_assign()?)); }
                    else { elems.push(ArrElem::Val(self.parse_assign()?)); }
                    let _ = self.eat_punct(',');
                }
                Ok(Expr::Arr(elems))
            }
            Tok::Punct('{') => {
                let mut props = Vec::new();
                while !self.eat_punct('}') && !matches!(self.peek(), Tok::Eof) {
                    if self.eat_op("...") { props.push(ObjProp::Spread(self.parse_assign()?)); let _ = self.eat_punct(','); continue; }
                    let is_gen = self.eat_op("*");
                    if self.eat_punct('[') {
                        let ke = self.parse_expr()?; self.eat_punct(']');
                        if self.peek() == &Tok::Punct('(') {
                            let params_start = self.pos;
                            let params = self.parse_params()?;
                            let body = self.parse_block_vec()?;
                            let sig_body = self.slice_span(params_start, self.pos);
                            let source = if sig_body.is_empty() { String::new() } else { format!("{}function{}{sig_body}", "", if is_gen { "*" } else { "" }) };
                            props.push(ObjProp::Computed(ke, Expr::Fn { name: None, params, body, is_async: false, is_arrow: false, is_gen, source }));
                        } else {
                            self.eat_punct(':');
                            props.push(ObjProp::Computed(ke, self.parse_assign()?));
                        }
                        let _ = self.eat_punct(','); continue;
                    }
                    let is_obj_mod = !is_gen && !matches!(self.tokens.get(self.pos + 1), Some(Tok::Punct(':') | Tok::Punct('(') | Tok::Punct(',') | Tok::Punct('}')));
                    if is_obj_mod && matches!(self.peek(), Tok::Ident(w) if matches!(w.as_str(), "get" | "set" | "async")) {
                        let modifier = match self.next() { Tok::Ident(s) => s, _ => unreachable!() };
                        let m_gen = modifier == "async" && self.eat_op("*");
                        if self.eat_punct('[') {
                            let ke = self.parse_expr()?; self.eat_punct(']');
                            let params_start = self.pos;
                            let params = self.parse_params()?;
                            let body = self.parse_block_vec()?;
                            let sig_body = self.slice_span(params_start, self.pos);
                            match modifier.as_str() {
                                "get" => {
                                    let source = if sig_body.is_empty() { String::new() } else { format!("function{sig_body}") };
                                    props.push(ObjProp::ComputedGetter(ke, params, body, source));
                                }
                                "set" => {
                                    let source = if sig_body.is_empty() { String::new() } else { format!("function{sig_body}") };
                                    props.push(ObjProp::ComputedSetter(ke, params, body, source));
                                }
                                _ => {
                                    let source = if sig_body.is_empty() { String::new() } else { format!("async function{}{sig_body}", if m_gen { "*" } else { "" }) };
                                    props.push(ObjProp::Computed(ke, Expr::Fn { name: None, params, body, is_async: true, is_arrow: false, is_gen: m_gen, source }));
                                }
                            }
                            let _ = self.eat_punct(',');
                            continue;
                        }
                        let key = match self.next() { Tok::Ident(s) | Tok::Str(s) => s, Tok::Num(n) => n.to_string(), o => return Err(format!("invalid object key {o:?}")) };
                        let params_start = self.pos;
                        let params = self.parse_params()?;
                        let body = self.parse_block_vec()?;
                        let sig_body = self.slice_span(params_start, self.pos);
                        match modifier.as_str() {
                            "get" => {
                                let source = if sig_body.is_empty() { String::new() } else { format!("function{sig_body}") };
                                props.push(ObjProp::Getter(key, params, body, source));
                            }
                            "set" => {
                                let source = if sig_body.is_empty() { String::new() } else { format!("function{sig_body}") };
                                props.push(ObjProp::Setter(key, params, body, source));
                            }
                            _ => {
                                let source = if sig_body.is_empty() { String::new() } else { format!("async function{}{sig_body}", if m_gen { "*" } else { "" }) };
                                props.push(ObjProp::Prop(key, Expr::Fn { name: None, params, body, is_async: true, is_arrow: false, is_gen: m_gen, source }));
                            }
                        }
                        let _ = self.eat_punct(',');
                        continue;
                    }
                    let key = match self.next() { Tok::Ident(s) | Tok::Str(s) => s, Tok::Num(n) => n.to_string(), o => return Err(format!("invalid object key {o:?}")) };
                    if self.eat_punct(':') {
                        props.push(ObjProp::Prop(key, self.parse_assign()?));
                    } else if self.peek() == &Tok::Punct('(') {
                        let params_start = self.pos;
                        let params = self.parse_params()?;
                        let body = self.parse_block_vec()?;
                        let sig_body = self.slice_span(params_start, self.pos);
                        let source = if sig_body.is_empty() { String::new() } else { format!("function{}{sig_body}", if is_gen { "*" } else { "" }) };
                        props.push(ObjProp::Prop(key, Expr::Fn { name: None, params, body, is_async: false, is_arrow: false, is_gen, source }));
                    } else if self.eat_op("=") {
                        let def = self.parse_assign()?;
                        props.push(ObjProp::Prop(key.clone(), Expr::Assign("=".into(), Box::new(Expr::Ident(key)), Box::new(def))));
                    } else {
                        props.push(ObjProp::Prop(key.clone(), Expr::Ident(key)));
                    }
                    let _ = self.eat_punct(',');
                }
                Ok(Expr::Obj(props))
            }
            o => Err(format!("unexpected token {o:?}")),
        }
    }

    fn parse_arrow_params(&mut self) -> Result<Vec<Param>, String> {
        if self.peek() == &Tok::Punct('(') { self.parse_params() }
        else { Ok(vec![Param { pat: Pattern::Ident(self.expect_ident()?), default: None, rest: false }]) }
    }

    fn is_arrow_ahead_at(&self, start: usize) -> bool {
        match self.tokens.get(start) {
            Some(Tok::Ident(_)) => {
                self.tokens.get(start + 1) == Some(&Tok::Op("=>".into()))
                    && !self.newlines.get(start + 1).copied().unwrap_or(false)
            }
            Some(Tok::Punct('(')) => {
                let mut i = start; let mut depth = 0i32;
                while i < self.tokens.len() {
                    match &self.tokens[i] {
                        Tok::Punct('(') => depth += 1,
                        Tok::Punct(')') => {
                            depth -= 1;
                            if depth == 0 {
                                return self.tokens.get(i + 1) == Some(&Tok::Op("=>".into()))
                                    && !self.newlines.get(i + 1).copied().unwrap_or(false);
                            }
                        }
                        Tok::Eof => return false,
                        _ => {}
                    }
                    i += 1;
                }
                false
            }
            _ => false,
        }
    }
}

// ---------- ASYNC / GENERATOR LOWERING & STEPPER ----------

fn expr_has_suspend(e: &Expr, for_gen: bool) -> bool {
    match e {
        Expr::Await(_) => true,
        Expr::Yield(_, _) => for_gen,
        Expr::Fn { .. } | Expr::Class { .. } => false,
        Expr::Template(_, es) => es.iter().any(|x| expr_has_suspend(x, for_gen)),
        Expr::TaggedTemplate(tag, _, _, es) => expr_has_suspend(tag, for_gen) || es.iter().any(|x| expr_has_suspend(x, for_gen)),
        Expr::Arr(es) => es.iter().any(|x| match x { ArrElem::Val(e) | ArrElem::Spread(e) => expr_has_suspend(e, for_gen), ArrElem::Hole => false }),
        Expr::Obj(ps) => ps.iter().any(|p| match p {
            ObjProp::Prop(_, e) | ObjProp::Spread(e) => expr_has_suspend(e, for_gen),
            ObjProp::Computed(k, v) => expr_has_suspend(k, for_gen) || expr_has_suspend(v, for_gen),
            ObjProp::Getter(_, _, _, _) | ObjProp::Setter(_, _, _, _) => false,
            ObjProp::ComputedGetter(k, _, _, _) | ObjProp::ComputedSetter(k, _, _, _) => expr_has_suspend(k, for_gen),
        }),
        Expr::Member(b, _, _) | Expr::PrivateMember(b, _, _) | Expr::PrivateIn(_, b) | Expr::Unary(_, b) | Expr::PostInc(b, _) | Expr::DynImport(b) => expr_has_suspend(b, for_gen),
        Expr::Index(b, i, _) => expr_has_suspend(b, for_gen) || expr_has_suspend(i, for_gen),
        Expr::Call(f, args, _) | Expr::New(f, args) => expr_has_suspend(f, for_gen) || args.iter().any(|a| match a { CallArg::Val(x) | CallArg::Spread(x) => expr_has_suspend(x, for_gen) }),
        Expr::Assign(_, l, r) | Expr::Binary(_, l, r) => expr_has_suspend(l, for_gen) || expr_has_suspend(r, for_gen),
        Expr::Cond(c, t, f) => expr_has_suspend(c, for_gen) || expr_has_suspend(t, for_gen) || expr_has_suspend(f, for_gen),
        Expr::Seq(es) => es.iter().any(|x| expr_has_suspend(x, for_gen)),
        _ => false,
    }
}

fn lower_expr(e: Expr, pre: &mut Vec<Stmt>, seq: &mut usize, for_gen: bool) -> Expr {
    if !expr_has_suspend(&e, for_gen) { return e; }
    match e {
        Expr::Await(inner) => {
            let li = lower_expr(*inner, pre, seq, for_gen);
            let tmp = format!("__await_{}", *seq); *seq += 1;
            pre.push(Stmt::AwaitAssign { target: tmp.clone(), expr: li });
            Expr::Ident(tmp)
        }
        Expr::Yield(inner, delegate) if for_gen => {
            let li = match inner { Some(x) => lower_expr(*x, pre, seq, for_gen), None => Expr::Undef };
            let tmp = format!("__yield_{}", *seq); *seq += 1;
            pre.push(Stmt::YieldAssign { target: tmp.clone(), expr: li, delegate });
            Expr::Ident(tmp)
        }
        Expr::Binary(op, l, r) if matches!(op.as_str(), "&&" | "||" | "??") => {
            let ll = lower_expr(*l, pre, seq, for_gen);
            let tmp = format!("__await_{}", *seq); *seq += 1;
            pre.push(Stmt::Decl { pat: Pattern::Ident(tmp.clone()), init: Some(ll), is_const: false, is_var: false });
            let mut r_pre = Vec::new();
            let rl = lower_expr(*r, &mut r_pre, seq, for_gen);
            r_pre.push(Stmt::Expr(Expr::Assign("=".into(), Box::new(Expr::Ident(tmp.clone())), Box::new(rl))));
            let cond = match op.as_str() {
                "&&" => Expr::Ident(tmp.clone()),
                "||" => Expr::Unary("!".into(), Box::new(Expr::Ident(tmp.clone()))),
                _ => Expr::Binary("==".into(), Box::new(Expr::Ident(tmp.clone())), Box::new(Expr::Null)),
            };
            pre.push(Stmt::If(cond, Box::new(Stmt::Block(r_pre)), None));
            Expr::Ident(tmp)
        }
        Expr::Binary(op, l, r) => {
            let ll = lower_expr(*l, pre, seq, for_gen);
            let rl = lower_expr(*r, pre, seq, for_gen);
            Expr::Binary(op, Box::new(ll), Box::new(rl))
        }
        Expr::Cond(c, t, f) => {
            let lc = lower_expr(*c, pre, seq, for_gen);
            let tmp = format!("__await_{}", *seq); *seq += 1;
            pre.push(Stmt::Decl { pat: Pattern::Ident(tmp.clone()), init: Some(Expr::Undef), is_const: false, is_var: false });
            let mut tp = Vec::new(); let lt = lower_expr(*t, &mut tp, seq, for_gen);
            tp.push(Stmt::Expr(Expr::Assign("=".into(), Box::new(Expr::Ident(tmp.clone())), Box::new(lt))));
            let mut fp = Vec::new(); let lf = lower_expr(*f, &mut fp, seq, for_gen);
            fp.push(Stmt::Expr(Expr::Assign("=".into(), Box::new(Expr::Ident(tmp.clone())), Box::new(lf))));
            pre.push(Stmt::If(lc, Box::new(Stmt::Block(tp)), Some(Box::new(Stmt::Block(fp)))));
            Expr::Ident(tmp)
        }
        Expr::Call(f, args, opt) => {
            let lf = lower_expr(*f, pre, seq, for_gen);
            let la = args.into_iter().map(|a| match a {
                CallArg::Val(x) => CallArg::Val(lower_expr(x, pre, seq, for_gen)),
                CallArg::Spread(x) => CallArg::Spread(lower_expr(x, pre, seq, for_gen)),
            }).collect();
            Expr::Call(Box::new(lf), la, opt)
        }
        Expr::New(f, args) => {
            let lf = lower_expr(*f, pre, seq, for_gen);
            let la = args.into_iter().map(|a| match a {
                CallArg::Val(x) => CallArg::Val(lower_expr(x, pre, seq, for_gen)),
                CallArg::Spread(x) => CallArg::Spread(lower_expr(x, pre, seq, for_gen)),
            }).collect();
            Expr::New(Box::new(lf), la)
        }
        Expr::Member(b, p, opt) => Expr::Member(Box::new(lower_expr(*b, pre, seq, for_gen)), p, opt),
        Expr::PrivateMember(b, p, opt) => Expr::PrivateMember(Box::new(lower_expr(*b, pre, seq, for_gen)), p, opt),
        Expr::PrivateIn(p, o) => Expr::PrivateIn(p, Box::new(lower_expr(*o, pre, seq, for_gen))),
        Expr::Index(b, i, opt) => {
            let lb = lower_expr(*b, pre, seq, for_gen);
            let li = lower_expr(*i, pre, seq, for_gen);
            Expr::Index(Box::new(lb), Box::new(li), opt)
        }
        Expr::Assign(op, l, r) => {
            let ll = match *l {
                Expr::Member(b, p, opt) => Expr::Member(Box::new(lower_expr(*b, pre, seq, for_gen)), p, opt),
                Expr::PrivateMember(b, p, opt) => Expr::PrivateMember(Box::new(lower_expr(*b, pre, seq, for_gen)), p, opt),
                Expr::Index(b, i, opt) => {
                    let lb = lower_expr(*b, pre, seq, for_gen);
                    let li = lower_expr(*i, pre, seq, for_gen);
                    Expr::Index(Box::new(lb), Box::new(li), opt)
                }
                other => other,
            };
            let lr = lower_expr(*r, pre, seq, for_gen);
            Expr::Assign(op, Box::new(ll), Box::new(lr))
        }
        Expr::Unary(op, b) => Expr::Unary(op, Box::new(lower_expr(*b, pre, seq, for_gen))),
        Expr::Arr(es) => Expr::Arr(es.into_iter().map(|x| match x {
            ArrElem::Val(v) => ArrElem::Val(lower_expr(v, pre, seq, for_gen)),
            ArrElem::Spread(v) => ArrElem::Spread(lower_expr(v, pre, seq, for_gen)),
            ArrElem::Hole => ArrElem::Hole,
        }).collect()),
        Expr::Obj(ps) => Expr::Obj(ps.into_iter().map(|p| match p {
            ObjProp::Prop(k, v) => ObjProp::Prop(k, lower_expr(v, pre, seq, for_gen)),
            ObjProp::Computed(k, v) => { let lk = lower_expr(k, pre, seq, for_gen); ObjProp::Computed(lk, lower_expr(v, pre, seq, for_gen)) }
            ObjProp::Spread(v) => ObjProp::Spread(lower_expr(v, pre, seq, for_gen)),
            ObjProp::ComputedGetter(k, p, b, s) => ObjProp::ComputedGetter(lower_expr(k, pre, seq, for_gen), p, b, s),
            ObjProp::ComputedSetter(k, p, b, s) => ObjProp::ComputedSetter(lower_expr(k, pre, seq, for_gen), p, b, s),
            other => other,
        }).collect()),
        Expr::Template(cooked, es) => {
            let les = es.into_iter().map(|x| lower_expr(x, pre, seq, for_gen)).collect();
            Expr::Template(cooked, les)
        }
        Expr::TaggedTemplate(tag, cooked, raw, es) => {
            let lt = lower_expr(*tag, pre, seq, for_gen);
            let les = es.into_iter().map(|x| lower_expr(x, pre, seq, for_gen)).collect();
            Expr::TaggedTemplate(Box::new(lt), cooked, raw, les)
        }
        Expr::Seq(es) => Expr::Seq(es.into_iter().map(|x| lower_expr(x, pre, seq, for_gen)).collect()),
        Expr::DynImport(s) => Expr::DynImport(Box::new(lower_expr(*s, pre, seq, for_gen))),
        other => other,
    }
}

fn lower_stmt(s: Stmt, out: &mut Vec<Stmt>, seq: &mut usize, for_gen: bool) {
    match s {
        Stmt::Block(bs) => out.push(Stmt::Block(lower_stmts(bs, seq, for_gen))),
        Stmt::Decls(ds) => {
            for d in ds { lower_stmt(d, out, seq, for_gen); }
        }
        Stmt::Decl { pat, init: Some(e), is_const, is_var } => {
            let le = lower_expr(e, out, seq, for_gen);
            out.push(Stmt::Decl { pat, init: Some(le), is_const, is_var });
        }
        Stmt::Expr(e) => {
            let le = lower_expr(e, out, seq, for_gen);
            out.push(Stmt::Expr(le));
        }
        Stmt::Return(Some(e)) => {
            let le = lower_expr(e, out, seq, for_gen);
            out.push(Stmt::Return(Some(le)));
        }
        Stmt::Throw(e) => {
            let le = lower_expr(e, out, seq, for_gen);
            out.push(Stmt::Throw(le));
        }
        Stmt::If(c, t, f) => {
            let lc = lower_expr(c, out, seq, for_gen);
            let mut lt = Vec::new(); lower_stmt(*t, &mut lt, seq, for_gen);
            let lf = f.map(|x| { let mut v = Vec::new(); lower_stmt(*x, &mut v, seq, for_gen); Box::new(Stmt::Block(v)) });
            out.push(Stmt::If(lc, Box::new(Stmt::Block(lt)), lf));
        }
        Stmt::While(c, b) => {
            let mut lb = Vec::new(); lower_stmt(*b, &mut lb, seq, for_gen);
            if expr_has_suspend(&c, for_gen) {
                let mut head = Vec::new();
                let lc = lower_expr(c, &mut head, seq, for_gen);
                head.push(Stmt::If(Expr::Unary("!".into(), Box::new(lc)), Box::new(Stmt::Break(None)), None));
                head.extend(lb);
                out.push(Stmt::While(Expr::Bool(true), Box::new(Stmt::Block(head))));
            } else {
                out.push(Stmt::While(c, Box::new(Stmt::Block(lb))));
            }
        }
        Stmt::DoWhile(b, c) => {
            let mut lb = Vec::new(); lower_stmt(*b, &mut lb, seq, for_gen);
            let mut cond_pre = Vec::new();
            let lc = lower_expr(c, &mut cond_pre, seq, for_gen);
            if !cond_pre.is_empty() {
                lb.extend(cond_pre);
            }
            out.push(Stmt::DoWhile(Box::new(Stmt::Block(lb)), lc));
        }
        Stmt::For { init, cond, update, body } => {
            if let Some(i) = init { lower_stmt(*i, out, seq, for_gen); }
            let mut lb = Vec::new(); lower_stmt(*body, &mut lb, seq, for_gen);
            let mut u_stmts = Vec::new();
            if let Some(u) = update {
                let lu = lower_expr(u, &mut u_stmts, seq, for_gen);
                u_stmts.push(Stmt::Expr(lu));
            }
            if let Some(c) = cond {
                if expr_has_suspend(&c, for_gen) {
                    let mut head = Vec::new();
                    let lc = lower_expr(c, &mut head, seq, for_gen);
                    head.push(Stmt::If(Expr::Unary("!".into(), Box::new(lc)), Box::new(Stmt::Break(None)), None));
                    head.extend(lb);
                    out.push(Stmt::AsyncWhile { cond: Expr::Bool(true), update: u_stmts, body: head, label: None });
                } else {
                    out.push(Stmt::AsyncWhile { cond: c, update: u_stmts, body: lb, label: None });
                }
            } else {
                out.push(Stmt::AsyncWhile { cond: Expr::Bool(true), update: u_stmts, body: lb, label: None });
            }
        }
        Stmt::ForOf { pat, assign_lhs, expr, body, is_in, is_var } => {
            let le = lower_expr(expr, out, seq, for_gen);
            let mut lb = Vec::new(); lower_stmt(*body, &mut lb, seq, for_gen);
            out.push(Stmt::ForOf { pat, assign_lhs, expr: le, body: Box::new(Stmt::Block(lb)), is_in, is_var });
        }
        Stmt::Switch(disc, cases) => {
            let ld = lower_expr(disc, out, seq, for_gen);
            let mut lcases = Vec::with_capacity(cases.len());
            for (lbl, body) in cases {
                let llbl = lbl.map(|e| lower_expr(e, out, seq, for_gen));
                lcases.push((llbl, lower_stmts(body, seq, for_gen)));
            }
            out.push(Stmt::Switch(ld, lcases));
        }
        Stmt::Labeled(lbl, inner) => {
            let mut li = Vec::new();
            lower_stmt(*inner, &mut li, seq, for_gen);
            let wrapped = if li.len() == 1 { li.pop().unwrap() } else { Stmt::Block(li) };
            out.push(Stmt::Labeled(lbl, Box::new(wrapped)));
        }
        Stmt::Try { body, catch_pat, catch_body, finally_body } => {
            out.push(Stmt::Try {
                body: lower_stmts(body, seq, for_gen),
                catch_pat,
                catch_body: catch_body.map(|cb| lower_stmts(cb, seq, for_gen)),
                finally_body: finally_body.map(|fb| lower_stmts(fb, seq, for_gen)),
            });
        }
        other => out.push(other),
    }
}

fn lower_stmts(stmts: Vec<Stmt>, seq: &mut usize, for_gen: bool) -> Vec<Stmt> {
    let mut out = Vec::new();
    for s in stmts { lower_stmt(s, &mut out, seq, for_gen); }
    out
}

enum TryState { InTry, InCatch, InFinally(PendingUnwind) }
#[derive(Clone)]
enum PendingUnwind { None, Return(JsVal), Throw(JsVal), Break(Option<String>), Continue(Option<String>) }

enum AsyncFrame {
    Block { stmts: Vec<Stmt>, idx: usize, env: EnvRef },
    While { cond: Expr, update: Vec<Stmt>, body: Vec<Stmt>, env: EnvRef, ran_body: bool, label: Option<String> },
    DoWhile { cond: Expr, body: Vec<Stmt>, env: EnvRef, ran_body: bool, label: Option<String> },
    ForOf { pat: Pattern, assign_lhs: Option<Expr>, items: Vec<JsVal>, idx: usize, body: Vec<Stmt>, env: EnvRef, is_var: bool, label: Option<String> },
    Switch { disc: JsVal, cases: Vec<(Option<Expr>, Vec<Stmt>)>, idx: usize, matched: bool, def_idx: Option<usize>, env: EnvRef, label: Option<String> },
    Labeled { label: String },
    YieldStar { iter_obj: JsVal, next_fn: JsVal, target: String, env: EnvRef },
    Try { catch_pat: Option<Pattern>, catch_body: Option<Vec<Stmt>>, finally_body: Option<Vec<Stmt>>, env: EnvRef, state: TryState },
}

struct AsyncTask {
    frames: Vec<AsyncFrame>,
    promise: PromiseHandle,
    this_val: JsVal,
    bound_super: Option<Rc<JsClass>>,
}

struct GenState {
    task: Option<AsyncTask>,
    started: bool,
    done: bool,
}

fn make_arguments_obj(ctx: &JsCtx, args: &[JsVal]) -> JsVal {
    let o = make_obj_ctx(ctx);
    {
        let mut g = o.borrow_mut();
        for (i, v) in args.iter().enumerate() {
            g.props.insert(i.to_string(), v.clone());
        }
        g.props.insert("length".into(), JsVal::Num(args.len() as f64));
        g.non_enum.insert("length".into());
        let data = args.to_vec();
        g.sym_props.insert(SYM_ITERATOR, nf(move |c, _, _| Ok(make_array_iterator(c, data.clone()))));
    }
    JsVal::Obj(o)
}

fn start_async_fn(
    ctx: &mut JsCtx,
    params: &[Param],
    body: &[Stmt],
    env: &EnvRef,
    this_val: JsVal,
    bound_super: Option<Rc<JsClass>>,
    args: Vec<JsVal>,
    is_arrow: bool,
) -> JsVal {
    let fn_env = Scope::new_fn(env.clone());
    if !is_arrow {
        fn_env.borrow_mut().define("this".into(), this_val.clone(), false);
        let arg_obj = make_arguments_obj(ctx, &args);
        fn_env.borrow_mut().define("arguments".into(), arg_obj, false);
    }
    if let Err(e) = bind_params(ctx, &fn_env, params, &args, bound_super.clone()) {
        let p = ctx.new_promise();
        let err = e.to_js_with_proto(&ctx.protos.error_proto);
        ctx.reject_promise(&p, err);
        return JsVal::Promise(p);
    }
    let mut seq = 0usize;
    let lowered = lower_stmts(body.to_vec(), &mut seq, false);
    hoist_decls(&fn_env, &lowered, bound_super.clone());
    let p = ctx.new_promise();
    let task = AsyncTask {
        frames: vec![AsyncFrame::Block { stmts: lowered, idx: 0, env: fn_env }],
        promise: p.clone(),
        this_val,
        bound_super,
    };
    step_async(ctx, task, None);
    JsVal::Promise(p)
}

fn make_gen_result(ctx: &JsCtx, value: JsVal, done: bool) -> JsVal {
    let o = make_obj_ctx(ctx);
    o.borrow_mut().props.insert("value".into(), value);
    o.borrow_mut().props.insert("done".into(), JsVal::Bool(done));
    JsVal::Obj(o)
}

fn start_gen_fn(
    ctx: &mut JsCtx,
    params: &[Param],
    body: &[Stmt],
    env: &EnvRef,
    this_val: JsVal,
    bound_super: Option<Rc<JsClass>>,
    args: Vec<JsVal>,
) -> Result<JsVal, JsErr> {
    let fn_env = Scope::new_fn(env.clone());
    fn_env.borrow_mut().define("this".into(), this_val.clone(), false);
    let arg_obj = make_arguments_obj(ctx, &args);
    fn_env.borrow_mut().define("arguments".into(), arg_obj, false);
    bind_params(ctx, &fn_env, params, &args, bound_super.clone())?;
    let mut seq = 0usize;
    let lowered = lower_stmts(body.to_vec(), &mut seq, true);
    hoist_decls(&fn_env, &lowered, bound_super.clone());
    let dummy_p = ctx.new_promise();
    let task = AsyncTask {
        frames: vec![AsyncFrame::Block { stmts: lowered, idx: 0, env: fn_env }],
        promise: dummy_p,
        this_val,
        bound_super,
    };
    let state = Rc::new(RefCell::new(GenState { task: Some(task), started: false, done: false }));
    let gen_obj = make_obj_ctx(ctx);

    let s1 = state.clone();
    set_non_enum(&gen_obj, "next", nf(move |c, _, a| {
        let send_val = a.into_iter().next().unwrap_or(JsVal::Undef);
        let (task_opt, first) = {
            let mut st = s1.borrow_mut();
            if st.done { return Ok(make_gen_result(c, JsVal::Undef, true)); }
            let first = !st.started;
            st.started = true;
            (st.task.take(), first)
        };
        let Some(task) = task_opt else { return Ok(make_gen_result(c, JsVal::Undef, true)) };
        let resume = if first { None } else { Some((send_val, false)) };
        let (task, res) = step_gen(c, task, resume);
        match res {
            Ok((v, done)) => {
                let mut st = s1.borrow_mut();
                if done { st.done = true; } else { st.task = Some(task); }
                Ok(make_gen_result(c, v, done))
            }
            Err(e) => {
                s1.borrow_mut().done = true;
                Err(JsErr::Throw(e))
            }
        }
    }));

    let s2 = state.clone();
    set_non_enum(&gen_obj, "return", nf(move |c, _, a| {
        let rv = a.into_iter().next().unwrap_or(JsVal::Undef);
        let task_opt = s2.borrow_mut().task.take();
        s2.borrow_mut().done = true;
        if let Some(mut task) = task_opt {
            if matches!(unwind_async(c, &mut task, PendingUnwind::Return(rv.clone())), Ok(true)) {
                let (_, res) = step_gen(c, task, None);
                if let Ok((v, _)) = res { return Ok(make_gen_result(c, v, true)); }
            }
        }
        Ok(make_gen_result(c, rv, true))
    }));

    let s3 = state;
    set_non_enum(&gen_obj, "throw", nf(move |c, _, a| {
        let ev = a.into_iter().next().unwrap_or(JsVal::Undef);
        let task_opt = {
            let mut st = s3.borrow_mut();
            if st.done || !st.started {
                st.done = true;
                return Err(JsErr::Throw(ev));
            }
            st.task.take()
        };
        let Some(task) = task_opt else {
            s3.borrow_mut().done = true;
            return Err(JsErr::Throw(ev));
        };
        let (task, res) = step_gen(c, task, Some((ev, true)));
        match res {
            Ok((v, done)) => {
                let mut st = s3.borrow_mut();
                if done { st.done = true; } else { st.task = Some(task); }
                Ok(make_gen_result(c, v, done))
            }
            Err(e) => {
                s3.borrow_mut().done = true;
                Err(JsErr::Throw(e))
            }
        }
    }));

    set_non_enum_sym(&gen_obj, SYM_ITERATOR, nf(|_, this, _| Ok(this)));
    Ok(JsVal::Obj(gen_obj))
}

fn step_gen(ctx: &mut JsCtx, mut task: AsyncTask, resume: Option<(JsVal, bool)>) -> (AsyncTask, Result<(JsVal, bool), JsVal>) {
    let out = step_async_inner(ctx, &mut task, resume);
    match out {
        StepOutcome::Yielded(v) => (task, Ok((v, false))),
        StepOutcome::Returned(v) => (task, Ok((v, true))),
        StepOutcome::Threw(e) => (task, Err(e)),
        StepOutcome::SuspendedAsync => (task, Ok((JsVal::Undef, false))),
    }
}

enum StepOutcome {
    Yielded(JsVal),
    Returned(JsVal),
    Threw(JsVal),
    SuspendedAsync,
}

fn step_async(ctx: &mut JsCtx, mut task: AsyncTask, resume: Option<(JsVal, bool)>) {
    match step_async_inner(ctx, &mut task, resume) {
        StepOutcome::Returned(v) => ctx.resolve_promise(&task.promise, v),
        StepOutcome::Threw(e) => ctx.reject_promise(&task.promise, e),
        StepOutcome::Yielded(_) | StepOutcome::SuspendedAsync => {}
    }
}

fn step_async_inner(ctx: &mut JsCtx, task: &mut AsyncTask, resume: Option<(JsVal, bool)>) -> StepOutcome {
    let mut pending_throw: Option<JsVal> = None;
    if let Some((val, rejected)) = resume {
        if rejected {
            pending_throw = Some(val);
        } else if let Some(AsyncFrame::Block { stmts, idx, env }) = task.frames.last_mut() {
            if *idx > 0 {
                match stmts.get(*idx - 1) {
                    Some(Stmt::AwaitAssign { target, .. }) | Some(Stmt::YieldAssign { target, .. }) => {
                        env.borrow_mut().define(target.clone(), val, false);
                    }
                    _ => {}
                }
            }
        } else if let Some(AsyncFrame::YieldStar { iter_obj, next_fn, target, env }) = task.frames.last() {
            let (it, nf_v, tgt, e_ref) = (iter_obj.clone(), next_fn.clone(), target.clone(), env.clone());
            match call_val(ctx, &nf_v, it, vec![val]) {
                Ok(step_obj) => {
                    let is_done = get_prop(ctx, &step_obj, "done").map(|v| v.is_truthy()).unwrap_or(true);
                    let sv = get_prop(ctx, &step_obj, "value").unwrap_or(JsVal::Undef);
                    if is_done {
                        task.frames.pop();
                        e_ref.borrow_mut().define(tgt, sv, false);
                    } else {
                        return StepOutcome::Yielded(sv);
                    }
                }
                Err(e) => pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)),
            }
        }
    }

    loop {
        if let Err(e) = check_budget(ctx) {
            return StepOutcome::Threw(e.to_js_with_proto(&ctx.protos.error_proto));
        }
        if let Some(err) = pending_throw.take() {
            match unwind_async(ctx, task, PendingUnwind::Throw(err)) {
                Ok(true) => continue,
                Ok(false) => return StepOutcome::Threw(JsVal::Undef),
                Err(unhandled) => return StepOutcome::Threw(unhandled),
            }
        }
        let Some(frame) = task.frames.last_mut() else {
            return StepOutcome::Returned(JsVal::Undef);
        };
        match frame {
            AsyncFrame::Labeled { .. } => { task.frames.pop(); }
            AsyncFrame::YieldStar { iter_obj, next_fn, target, env } => {
                let (it, nf_v, tgt, e_ref) = (iter_obj.clone(), next_fn.clone(), target.clone(), env.clone());
                match call_val(ctx, &nf_v, it, Vec::new()) {
                    Ok(step_obj) => {
                        let is_done = get_prop(ctx, &step_obj, "done").map(|v| v.is_truthy()).unwrap_or(true);
                        let sv = get_prop(ctx, &step_obj, "value").unwrap_or(JsVal::Undef);
                        if is_done {
                            task.frames.pop();
                            e_ref.borrow_mut().define(tgt, sv, false);
                        } else {
                            return StepOutcome::Yielded(sv);
                        }
                    }
                    Err(e) => pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)),
                }
            }
            AsyncFrame::Block { stmts, idx, env } => {
                if *idx >= stmts.len() {
                    task.frames.pop();
                    continue;
                }
                let stmt = stmts[*idx].clone();
                let cur_env = env.clone();
                *idx += 1;
                match stmt {
                    Stmt::Empty => {}
                    Stmt::Decls(ds) => {
                        stmts.splice(*idx..*idx, ds);
                    }
                    Stmt::Block(bs) => task.frames.push(AsyncFrame::Block { stmts: bs, idx: 0, env: Scope::new(Some(cur_env)) }),
                    Stmt::Labeled(lbl, inner) => {
                        match *inner {
                            Stmt::While(c, b) => {
                                let bs = match *b { Stmt::Block(v) => v, o => vec![o] };
                                task.frames.push(AsyncFrame::While { cond: c, update: Vec::new(), body: bs, env: cur_env, ran_body: false, label: Some(lbl) });
                            }
                            Stmt::AsyncWhile { cond, update, body, .. } => {
                                task.frames.push(AsyncFrame::While { cond, update, body, env: cur_env, ran_body: false, label: Some(lbl) });
                            }
                            Stmt::DoWhile(b, c) => {
                                let bs = match *b { Stmt::Block(v) => v, o => vec![o] };
                                task.frames.push(AsyncFrame::DoWhile { cond: c, body: bs, env: cur_env, ran_body: false, label: Some(lbl) });
                            }
                            Stmt::ForOf { pat, assign_lhs, expr, body, is_in, is_var } => {
                                match eval_expr(ctx, &cur_env, &expr, task.this_val.clone(), task.bound_super.clone()) {
                                    Ok(v) => {
                                        let items = if is_in { for_in_keys_ctx(ctx, &v) } else { match iter_to_vec_ctx(ctx, &v) { Ok(xs) => xs, Err(e) => { pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)); continue; } } };
                                        let bs = match *body { Stmt::Block(v) => v, o => vec![o] };
                                        task.frames.push(AsyncFrame::ForOf { pat, assign_lhs, items, idx: 0, body: bs, env: cur_env, is_var, label: Some(lbl) });
                                    }
                                    Err(e) => pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)),
                                }
                            }
                            other => {
                                task.frames.push(AsyncFrame::Labeled { label: lbl });
                                let bs = match other { Stmt::Block(v) => v, o => vec![o] };
                                task.frames.push(AsyncFrame::Block { stmts: bs, idx: 0, env: Scope::new(Some(cur_env)) });
                            }
                        }
                    }
                    Stmt::YieldAssign { target, expr, delegate } => {
                        match eval_expr(ctx, &cur_env, &expr, task.this_val.clone(), task.bound_super.clone()) {
                            Ok(v) => {
                                if delegate {
                                    let iter_obj = match &v {
                                        JsVal::Obj(o) => {
                                            match get_obj_prop_sym(ctx, o, SYM_ITERATOR, v.clone()) {
                                                Ok(it_fn) if matches!(it_fn, JsVal::Func(_) | JsVal::Class(_)) => call_val(ctx, &it_fn, v.clone(), Vec::new()),
                                                _ => Ok(make_array_iterator(ctx, iter_to_vec(&v))),
                                            }
                                        }
                                        _ => match iter_to_vec_ctx(ctx, &v) {
                                            Ok(xs) => Ok(make_array_iterator(ctx, xs)),
                                            Err(e) => Err(e),
                                        },
                                    };
                                    match iter_obj {
                                        Ok(io) => {
                                            let next_fn = get_prop(ctx, &io, "next").unwrap_or(JsVal::Undef);
                                            if matches!(next_fn, JsVal::Func(_) | JsVal::Class(_)) {
                                                task.frames.push(AsyncFrame::YieldStar { iter_obj: io, next_fn, target, env: cur_env });
                                            } else {
                                                cur_env.borrow_mut().define(target, JsVal::Undef, false);
                                            }
                                        }
                                        Err(e) => pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)),
                                    }
                                } else {
                                    return StepOutcome::Yielded(v);
                                }
                            }
                            Err(e) => pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)),
                        }
                    }
                    Stmt::AwaitAssign { expr, .. } => {
                        match eval_expr(ctx, &cur_env, &expr, task.this_val.clone(), task.bound_super.clone()) {
                            Ok(v) => {
                                let pr = match v {
                                    JsVal::Promise(p) => p,
                                    other => { let p = ctx.new_promise(); ctx.resolve_promise(&p, other); p }
                                };
                                let next = ctx.new_promise();
                                let moved = std::mem::replace(task, AsyncTask {
                                    frames: Vec::new(),
                                    promise: next.clone(),
                                    this_val: JsVal::Undef,
                                    bound_super: None,
                                });
                                let slot = Rc::new(RefCell::new(Some(moved)));
                                ctx.promise_then_raw(
                                    &pr,
                                    Some(ReactionTarget::ResumeAsync(slot.clone())),
                                    Some(ReactionTarget::ResumeAsync(slot)),
                                    next,
                                );
                                return StepOutcome::SuspendedAsync;
                            }
                            Err(e) => pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)),
                        }
                    }
                    Stmt::Return(oe) => {
                        let rv = match oe {
                            Some(e) => match eval_expr(ctx, &cur_env, &e, task.this_val.clone(), task.bound_super.clone()) {
                                Ok(v) => v,
                                Err(err) => { pending_throw = Some(err.to_js_with_proto(&ctx.protos.error_proto)); continue; }
                            },
                            None => JsVal::Undef,
                        };
                        match unwind_async(ctx, task, PendingUnwind::Return(rv.clone())) {
                            Ok(true) => continue,
                            Ok(false) | Err(_) => return StepOutcome::Returned(rv),
                        }
                    }
                    Stmt::Break(lbl) => {
                        let _ = unwind_async(ctx, task, PendingUnwind::Break(lbl));
                    }
                    Stmt::Continue(lbl) => {
                        let _ = unwind_async(ctx, task, PendingUnwind::Continue(lbl));
                    }
                    Stmt::Throw(e) => {
                        match eval_expr(ctx, &cur_env, &e, task.this_val.clone(), task.bound_super.clone()) {
                            Ok(v) => pending_throw = Some(v),
                            Err(err) => pending_throw = Some(err.to_js_with_proto(&ctx.protos.error_proto)),
                        }
                    }
                    Stmt::If(c, t, f) => {
                        match eval_expr(ctx, &cur_env, &c, task.this_val.clone(), task.bound_super.clone()) {
                            Ok(v) => {
                                let chosen = if v.is_truthy() { Some(*t) } else { f.map(|x| *x) };
                                if let Some(cs) = chosen {
                                    let bs = match cs { Stmt::Block(v) => v, o => vec![o] };
                                    task.frames.push(AsyncFrame::Block { stmts: bs, idx: 0, env: Scope::new(Some(cur_env)) });
                                }
                            }
                            Err(e) => pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)),
                        }
                    }
                    Stmt::While(c, b) => {
                        let bs = match *b { Stmt::Block(v) => v, o => vec![o] };
                        task.frames.push(AsyncFrame::While { cond: c, update: Vec::new(), body: bs, env: cur_env, ran_body: false, label: None });
                    }
                    Stmt::AsyncWhile { cond, update, body, label } => {
                        task.frames.push(AsyncFrame::While { cond, update, body, env: cur_env, ran_body: false, label });
                    }
                    Stmt::DoWhile(b, c) => {
                        let bs = match *b { Stmt::Block(v) => v, o => vec![o] };
                        task.frames.push(AsyncFrame::DoWhile { cond: c, body: bs, env: cur_env, ran_body: false, label: None });
                    }
                    Stmt::Switch(disc, cases) => {
                        match eval_expr(ctx, &cur_env, &disc, task.this_val.clone(), task.bound_super.clone()) {
                            Ok(dv) => {
                                task.frames.push(AsyncFrame::Switch { disc: dv, cases, idx: 0, matched: false, def_idx: None, env: cur_env, label: None });
                            }
                            Err(e) => pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)),
                        }
                    }
                    Stmt::ForOf { pat, assign_lhs, expr, body, is_in, is_var } => {
                        match eval_expr(ctx, &cur_env, &expr, task.this_val.clone(), task.bound_super.clone()) {
                            Ok(v) => {
                                let items = if is_in { for_in_keys_ctx(ctx, &v) } else { match iter_to_vec_ctx(ctx, &v) { Ok(xs) => xs, Err(e) => { pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)); continue; } } };
                                let bs = match *body { Stmt::Block(v) => v, o => vec![o] };
                                task.frames.push(AsyncFrame::ForOf { pat, assign_lhs, items, idx: 0, body: bs, env: cur_env, is_var, label: None });
                            }
                            Err(e) => pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)),
                        }
                    }
                    Stmt::Try { body, catch_pat, catch_body, finally_body } => {
                        task.frames.push(AsyncFrame::Try { catch_pat, catch_body, finally_body, env: cur_env.clone(), state: TryState::InTry });
                        task.frames.push(AsyncFrame::Block { stmts: body, idx: 0, env: Scope::new(Some(cur_env)) });
                    }
                    other => {
                        if let Err(e) = exec_stmt(ctx, &cur_env, &other, task.this_val.clone(), task.bound_super.clone()) {
                            pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto));
                        }
                    }
                }
            }
            AsyncFrame::While { cond, update, body, env, ran_body, .. } => {
                if *ran_body {
                    *ran_body = false;
                    if !update.is_empty() {
                        let u = update.clone();
                        let cur_env = env.clone();
                        task.frames.push(AsyncFrame::Block { stmts: u, idx: 0, env: cur_env });
                        continue;
                    }
                }
                let c = cond.clone(); let b = body.clone(); let cur_env = env.clone();
                match eval_expr(ctx, &cur_env, &c, task.this_val.clone(), task.bound_super.clone()) {
                    Ok(v) if v.is_truthy() => {
                        *ran_body = true;
                        task.frames.push(AsyncFrame::Block { stmts: b, idx: 0, env: Scope::new(Some(cur_env)) });
                    }
                    Ok(_) => { task.frames.pop(); }
                    Err(e) => pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)),
                }
            }
            AsyncFrame::DoWhile { cond, body, env, ran_body, .. } => {
                if !*ran_body {
                    *ran_body = true;
                    let b = body.clone(); let cur_env = env.clone();
                    task.frames.push(AsyncFrame::Block { stmts: b, idx: 0, env: Scope::new(Some(cur_env)) });
                } else {
                    let c = cond.clone(); let b = body.clone(); let cur_env = env.clone();
                    match eval_expr(ctx, &cur_env, &c, task.this_val.clone(), task.bound_super.clone()) {
                        Ok(v) if v.is_truthy() => {
                            task.frames.push(AsyncFrame::Block { stmts: b, idx: 0, env: Scope::new(Some(cur_env)) });
                        }
                        Ok(_) => { task.frames.pop(); }
                        Err(e) => pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)),
                    }
                }
            }
            AsyncFrame::Switch { disc, cases, idx, matched, def_idx, env, .. } => {
                if *idx >= cases.len() {
                    if !*matched {
                        if let Some(di) = def_idx.take() {
                            *matched = true;
                            *idx = di;
                            continue;
                        }
                    }
                    task.frames.pop();
                    continue;
                }
                let cur_i = *idx;
                *idx += 1;
                if !*matched {
                    if let Some(lbl_expr) = cases[cur_i].0.clone() {
                        let cur_env = env.clone();
                        let dv = disc.clone();
                        match eval_expr(ctx, &cur_env, &lbl_expr, task.this_val.clone(), task.bound_super.clone()) {
                            Ok(lv) if strict_eq(&dv, &lv) => {
                                if let Some(AsyncFrame::Switch { matched: m, .. }) = task.frames.last_mut() { *m = true; }
                            }
                            Ok(_) => continue,
                            Err(e) => { pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto)); continue; }
                        }
                    } else {
                        *def_idx = Some(cur_i);
                        continue;
                    }
                }
                if let Some(AsyncFrame::Switch { cases: cs, env: e_ref, .. }) = task.frames.last() {
                    let bs = cs[cur_i].1.clone();
                    let cur_env = e_ref.clone();
                    task.frames.push(AsyncFrame::Block { stmts: bs, idx: 0, env: cur_env });
                }
            }
            AsyncFrame::ForOf { pat, assign_lhs, items, idx, body, env, is_var, .. } => {
                if *idx >= items.len() { task.frames.pop(); continue; }
                let item = items[*idx].clone(); *idx += 1;
                let p = pat.clone(); let lhs_opt = assign_lhs.clone(); let b = body.clone(); let cur_env = env.clone(); let iv = *is_var;
                let scope = Scope::new(Some(cur_env.clone()));
                let bind_res = if let Some(lhs) = lhs_opt {
                    assign_target(ctx, &cur_env, &lhs, item, task.this_val.clone(), task.bound_super.clone())
                } else {
                    let bind_env = if iv { find_var_scope(&cur_env) } else { scope.clone() };
                    bind_pattern(ctx, &bind_env, &p, item, false, task.bound_super.clone())
                };
                if let Err(e) = bind_res {
                    pending_throw = Some(e.to_js_with_proto(&ctx.protos.error_proto));
                } else {
                    task.frames.push(AsyncFrame::Block { stmts: b, idx: 0, env: scope });
                }
            }
            AsyncFrame::Try { finally_body, env, state, .. } => {
                match state {
                    TryState::InTry | TryState::InCatch => {
                        if let Some(fb) = finally_body.take() {
                            *state = TryState::InFinally(PendingUnwind::None);
                            let cur_env = env.clone();
                            task.frames.push(AsyncFrame::Block { stmts: fb, idx: 0, env: Scope::new(Some(cur_env)) });
                        } else {
                            task.frames.pop();
                        }
                    }
                    TryState::InFinally(pending) => {
                        let pw = pending.clone();
                        task.frames.pop();
                        match pw {
                            PendingUnwind::None => {}
                            PendingUnwind::Return(rv) => match unwind_async(ctx, task, PendingUnwind::Return(rv.clone())) {
                                Ok(true) => continue,
                                _ => return StepOutcome::Returned(rv),
                            },
                            PendingUnwind::Throw(ev) => pending_throw = Some(ev),
                            PendingUnwind::Break(l) => { let _ = unwind_async(ctx, task, PendingUnwind::Break(l)); }
                            PendingUnwind::Continue(l) => { let _ = unwind_async(ctx, task, PendingUnwind::Continue(l)); }
                        }
                    }
                }
            }
        }
    }
}

fn unwind_async(ctx: &mut JsCtx, task: &mut AsyncTask, why: PendingUnwind) -> Result<bool, JsVal> {
    while let Some(frame) = task.frames.pop() {
        match &frame {
            AsyncFrame::While { label, .. } | AsyncFrame::DoWhile { label, .. } | AsyncFrame::ForOf { label, .. } => match &why {
                PendingUnwind::Break(target) if target.is_none() || target.as_ref() == label.as_ref() => return Ok(true),
                PendingUnwind::Continue(target) if target.is_none() || target.as_ref() == label.as_ref() => { task.frames.push(frame); return Ok(true); }
                _ => {}
            },
            AsyncFrame::Switch { label, .. } => {
                if let PendingUnwind::Break(target) = &why {
                    if target.is_none() || target.as_ref() == label.as_ref() { return Ok(true); }
                }
            }
            AsyncFrame::Labeled { label } => {
                if let PendingUnwind::Break(Some(target)) = &why {
                    if target == label { return Ok(true); }
                }
            }
            AsyncFrame::Try { .. } => {
                if let AsyncFrame::Try { catch_pat, mut catch_body, mut finally_body, env, state } = frame {
                    match state {
                        TryState::InTry => {
                            if let PendingUnwind::Throw(ref err) = why {
                                if let Some(cb) = catch_body.take() {
                                    let cenv = Scope::new(Some(env.clone()));
                                    if let Some(pat) = &catch_pat {
                                        let _ = bind_pattern(ctx, &cenv, pat, err.clone(), false, task.bound_super.clone());
                                    }
                                    task.frames.push(AsyncFrame::Try { catch_pat, catch_body: None, finally_body, env, state: TryState::InCatch });
                                    task.frames.push(AsyncFrame::Block { stmts: cb, idx: 0, env: cenv });
                                    return Ok(true);
                                }
                            }
                            if let Some(fb) = finally_body.take() {
                                let cur_env = env.clone();
                                task.frames.push(AsyncFrame::Try { catch_pat: None, catch_body: None, finally_body: None, env, state: TryState::InFinally(why) });
                                task.frames.push(AsyncFrame::Block { stmts: fb, idx: 0, env: Scope::new(Some(cur_env)) });
                                return Ok(true);
                            }
                        }
                        TryState::InCatch => {
                            if let Some(fb) = finally_body.take() {
                                let cur_env = env.clone();
                                task.frames.push(AsyncFrame::Try { catch_pat: None, catch_body: None, finally_body: None, env, state: TryState::InFinally(why) });
                                task.frames.push(AsyncFrame::Block { stmts: fb, idx: 0, env: Scope::new(Some(cur_env)) });
                                return Ok(true);
                            }
                        }
                        TryState::InFinally(_) => {}
                    }
                }
            }
            AsyncFrame::Block { .. } | AsyncFrame::YieldStar { .. } => {}
        }
    }
    match why {
        PendingUnwind::Throw(e) => Err(e),
        _ => Ok(false),
    }
}

// ---------- EXECUTOR ----------

enum Flow { None(JsVal), Return(JsVal), Break(Option<String>), Continue(Option<String>) }

fn exec_block(ctx: &mut JsCtx, env: &EnvRef, stmts: &[Stmt], bound_super: Option<Rc<JsClass>>) -> Result<Flow, JsErr> {
    let mut last = JsVal::Undef;
    for s in stmts {
        match exec_stmt(ctx, env, s, JsVal::Undef, bound_super.clone())? {
            Flow::None(v) => last = v,
            other => return Ok(other),
        }
    }
    Ok(Flow::None(last))
}

fn exec_loop(
    ctx: &mut JsCtx,
    env: &EnvRef,
    stmt: &Stmt,
    this_val: JsVal,
    bound_super: Option<Rc<JsClass>>,
    label: Option<&str>,
) -> Result<Flow, JsErr> {
    let matches_lbl = |t: &Option<String>| t.is_none() || t.as_deref() == label;
    match stmt {
        Stmt::While(c, b) => {
            while eval_expr(ctx, env, c, this_val.clone(), bound_super.clone())?.is_truthy() {
                match exec_stmt(ctx, env, b, this_val.clone(), bound_super.clone())? {
                    Flow::Break(t) if matches_lbl(&t) => break,
                    Flow::Continue(t) if matches_lbl(&t) => continue,
                    Flow::Break(t) => return Ok(Flow::Break(t)),
                    Flow::Continue(t) => return Ok(Flow::Continue(t)),
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    Flow::None(_) => {}
                }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::AsyncWhile { cond, update, body, .. } => {
            while eval_expr(ctx, env, cond, this_val.clone(), bound_super.clone())?.is_truthy() {
                match exec_block_with_this(ctx, &Scope::new(Some(env.clone())), body, this_val.clone(), bound_super.clone())? {
                    Flow::Break(t) if matches_lbl(&t) => break,
                    Flow::Continue(t) if matches_lbl(&t) => {}
                    Flow::Break(t) => return Ok(Flow::Break(t)),
                    Flow::Continue(t) => return Ok(Flow::Continue(t)),
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    Flow::None(_) => {}
                }
                let _ = exec_block_with_this(ctx, env, update, this_val.clone(), bound_super.clone())?;
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::DoWhile(b, c) => {
            loop {
                match exec_stmt(ctx, env, b, this_val.clone(), bound_super.clone())? {
                    Flow::Break(t) if matches_lbl(&t) => break,
                    Flow::Continue(t) if matches_lbl(&t) => {}
                    Flow::Break(t) => return Ok(Flow::Break(t)),
                    Flow::Continue(t) => return Ok(Flow::Continue(t)),
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    Flow::None(_) => {}
                }
                if !eval_expr(ctx, env, c, this_val.clone(), bound_super.clone())?.is_truthy() { break; }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::For { init, cond, update, body } => {
            let mut let_names = Vec::new();
            let mut let_consts = HashSet::new();
            if let Some(init_s) = init {
                let collect_init = |s: &Stmt, names: &mut Vec<String>, consts: &mut HashSet<String>| {
                    if let Stmt::Decl { pat, is_const, is_var: false, .. } = s {
                        let mut ns = Vec::new();
                        collect_pat_names(pat, &mut ns);
                        for n in ns {
                            if !names.contains(&n) { names.push(n.clone()); }
                            if *is_const { consts.insert(n); }
                        }
                    }
                };
                match init_s.as_ref() {
                    Stmt::Decls(ds) => for d in ds { collect_init(d, &mut let_names, &mut let_consts); },
                    other => collect_init(other, &mut let_names, &mut let_consts),
                }
            }
            let mut fenv = Scope::new(Some(env.clone()));
            if let Some(i) = init { let _ = exec_stmt(ctx, &fenv, i, this_val.clone(), bound_super.clone())?; }
            let clone_iter_env = |cur: &EnvRef, names: &[String], consts: &HashSet<String>| -> EnvRef {
                let ne = Scope::new(Some(env.clone()));
                let cg = cur.borrow();
                let mut ng = ne.borrow_mut();
                for n in names {
                    if let Some(v) = cg.vars.get(n) {
                        ng.vars.insert(n.clone(), v.clone());
                        if consts.contains(n) { ng.consts.insert(n.clone(), ()); }
                    }
                }
                drop(ng);
                drop(cg);
                ne
            };
            loop {
                if let Some(c) = cond {
                    if !eval_expr(ctx, &fenv, c, this_val.clone(), bound_super.clone())?.is_truthy() { break; }
                }
                let body_env = if let_names.is_empty() { fenv.clone() } else { clone_iter_env(&fenv, &let_names, &let_consts) };
                match exec_stmt(ctx, &body_env, body, this_val.clone(), bound_super.clone())? {
                    Flow::Break(t) if matches_lbl(&t) => break,
                    Flow::Continue(t) if matches_lbl(&t) => {}
                    Flow::Break(t) => return Ok(Flow::Break(t)),
                    Flow::Continue(t) => return Ok(Flow::Continue(t)),
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    Flow::None(_) => {}
                }
                fenv = if let_names.is_empty() { fenv } else { clone_iter_env(&body_env, &let_names, &let_consts) };
                if let Some(u) = update { let _ = eval_expr(ctx, &fenv, u, this_val.clone(), bound_super.clone())?; }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::ForOf { pat, assign_lhs, expr, body, is_in, is_var } => {
            let target = eval_expr(ctx, env, expr, this_val.clone(), bound_super.clone())?;
            let items = if *is_in { for_in_keys_ctx(ctx, &target) } else { iter_to_vec_ctx(ctx, &target)? };
            let var_env = if *is_var { Some(find_var_scope(env)) } else { None };
            for it in items {
                let senv = Scope::new(Some(env.clone()));
                if let Some(lhs) = assign_lhs {
                    assign_target(ctx, env, lhs, it, this_val.clone(), bound_super.clone())?;
                } else {
                    let bind_env = var_env.as_ref().unwrap_or(&senv);
                    bind_pattern(ctx, bind_env, pat, it, false, bound_super.clone())?;
                }
                match exec_stmt(ctx, &senv, body, this_val.clone(), bound_super.clone())? {
                    Flow::Break(t) if matches_lbl(&t) => break,
                    Flow::Continue(t) if matches_lbl(&t) => continue,
                    Flow::Break(t) => return Ok(Flow::Break(t)),
                    Flow::Continue(t) => return Ok(Flow::Continue(t)),
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    Flow::None(_) => {}
                }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        other => exec_stmt(ctx, env, other, this_val, bound_super),
    }
}

fn exec_stmt(ctx: &mut JsCtx, env: &EnvRef, stmt: &Stmt, this_val: JsVal, bound_super: Option<Rc<JsClass>>) -> Result<Flow, JsErr> {
    check_budget(ctx)?;
    match stmt {
        Stmt::Empty | Stmt::Import { .. } | Stmt::ExportNamed(_) | Stmt::ExportReexport { .. } => Ok(Flow::None(JsVal::Undef)),
        Stmt::Block(bs) => exec_block_with_this(ctx, &Scope::new(Some(env.clone())), bs, this_val, bound_super),
        Stmt::Decls(ds) => {
            let mut last = JsVal::Undef;
            for d in ds {
                match exec_stmt(ctx, env, d, this_val.clone(), bound_super.clone())? {
                    Flow::None(v) => last = v,
                    other => return Ok(other),
                }
            }
            Ok(Flow::None(last))
        }
        Stmt::Decl { pat, init, is_const, is_var } => {
            let target_env = if *is_var { find_var_scope(env) } else { env.clone() };
            if *is_var && init.is_none() {
                let mut names = Vec::new();
                collect_pat_names(pat, &mut names);
                let mut g = target_env.borrow_mut();
                for n in names { g.vars.entry(n).or_insert(JsVal::Undef); }
                return Ok(Flow::None(JsVal::Undef));
            }
            let v = match init { Some(e) => eval_expr(ctx, env, e, this_val, bound_super.clone())?, None => JsVal::Undef };
            bind_pattern(ctx, &target_env, pat, v, *is_const, bound_super)?;
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::AwaitAssign { target, expr } => {
            let v = eval_expr(ctx, env, expr, this_val, bound_super)?;
            let out = match v {
                JsVal::Promise(p) => match &p.0.borrow().state {
                    PromiseState::Fulfilled(x) => x.clone(),
                    PromiseState::Rejected(e) => return Err(JsErr::Throw(e.clone())),
                    PromiseState::Pending(_) => JsVal::Undef,
                },
                other => other,
            };
            env.borrow_mut().define(target.clone(), out, false);
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::YieldAssign { target, expr, .. } => {
            let v = eval_expr(ctx, env, expr, this_val, bound_super)?;
            env.borrow_mut().define(target.clone(), v, false);
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::Expr(e) => Ok(Flow::None(eval_expr(ctx, env, e, this_val, bound_super)?)),
        Stmt::Return(oe) => Ok(Flow::Return(match oe { Some(e) => eval_expr(ctx, env, e, this_val, bound_super)?, None => JsVal::Undef })),
        Stmt::Break(lbl) => Ok(Flow::Break(lbl.clone())),
        Stmt::Continue(lbl) => Ok(Flow::Continue(lbl.clone())),
        Stmt::Throw(e) => Err(JsErr::Throw(eval_expr(ctx, env, e, this_val, bound_super)?)),
        Stmt::Labeled(lbl, inner) => {
            let is_loop = matches!(inner.as_ref(), Stmt::While(..) | Stmt::AsyncWhile { .. } | Stmt::DoWhile(..) | Stmt::For { .. } | Stmt::ForOf { .. });
            let flow = if is_loop {
                exec_loop(ctx, env, inner, this_val, bound_super, Some(lbl.as_str()))?
            } else {
                exec_stmt(ctx, env, inner, this_val, bound_super)?
            };
            match flow {
                Flow::Break(Some(ref t)) if t == lbl => Ok(Flow::None(JsVal::Undef)),
                other => Ok(other),
            }
        }
        Stmt::If(c, t, f) => {
            if eval_expr(ctx, env, c, this_val.clone(), bound_super.clone())?.is_truthy() {
                exec_stmt(ctx, env, t, this_val, bound_super)
            } else if let Some(fb) = f {
                exec_stmt(ctx, env, fb, this_val, bound_super)
            } else { Ok(Flow::None(JsVal::Undef)) }
        }
        Stmt::While(..) | Stmt::AsyncWhile { .. } | Stmt::DoWhile(..) | Stmt::For { .. } | Stmt::ForOf { .. } => {
            exec_loop(ctx, env, stmt, this_val, bound_super, None)
        }
        Stmt::Switch(disc, cases) => {
            let val = eval_expr(ctx, env, disc, this_val.clone(), bound_super.clone())?;
            let mut matched = false;
            let mut def_idx = None;
            for (i, (lbl, _)) in cases.iter().enumerate() {
                if lbl.is_none() {
                    def_idx = Some(i);
                    if !matched { continue; }
                }
                if !matched {
                    let lv = eval_expr(ctx, env, lbl.as_ref().unwrap(), this_val.clone(), bound_super.clone())?;
                    if strict_eq(&val, &lv) { matched = true; }
                }
                if matched {
                    match exec_block_with_this(ctx, env, &cases[i].1, this_val.clone(), bound_super.clone())? {
                        Flow::Break(None) => return Ok(Flow::None(JsVal::Undef)),
                        Flow::Break(t) => return Ok(Flow::Break(t)),
                        Flow::Continue(t) => return Ok(Flow::Continue(t)),
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        Flow::None(_) => {}
                    }
                }
            }
            if !matched {
                if let Some(di) = def_idx {
                    for (_, body) in &cases[di..] {
                        match exec_block_with_this(ctx, env, body, this_val.clone(), bound_super.clone())? {
                            Flow::Break(None) => return Ok(Flow::None(JsVal::Undef)),
                            Flow::Break(t) => return Ok(Flow::Break(t)),
                            Flow::Continue(t) => return Ok(Flow::Continue(t)),
                            Flow::Return(v) => return Ok(Flow::Return(v)),
                            Flow::None(_) => {}
                        }
                    }
                }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::FnDecl { name, params, body, is_async, is_gen, source } => {
            let f = JsVal::Func(Rc::new(JsFunc::User {
                name: name.clone(), is_named_expr: false, params: params.clone(), body: body.clone(), env: env.clone(),
                is_async: *is_async, is_arrow: false, is_gen: *is_gen, bound_super, source: source.clone(),
                own: RefCell::new(None), prototype: RefCell::new(None),
            }));
            env.borrow_mut().define(name.clone(), f, false);
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::ClassDecl { name, super_expr, members } => {
            let cls = build_class(ctx, env, name, super_expr.as_ref(), members)?;
            env.borrow_mut().define(name.clone(), JsVal::Class(cls), false);
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::Try { body, catch_pat, catch_body, finally_body } => {
            let res = exec_block_with_this(ctx, &Scope::new(Some(env.clone())), body, this_val.clone(), bound_super.clone());
            let final_res = match res {
                Err(e) => {
                    if let Some(cb) = catch_body {
                        let cenv = Scope::new(Some(env.clone()));
                        if let Some(pat) = catch_pat {
                            let ev = e.to_js_with_proto(&ctx.protos.error_proto);
                            bind_pattern(ctx, &cenv, pat, ev, false, bound_super.clone())?;
                        }
                        exec_block_with_this(ctx, &cenv, cb, this_val.clone(), bound_super.clone())
                    } else { Err(e) }
                }
                ok => ok,
            };
            if let Some(fb) = finally_body {
                match exec_block_with_this(ctx, &Scope::new(Some(env.clone())), fb, this_val, bound_super)? {
                    Flow::None(_) => {}
                    override_flow => return Ok(override_flow),
                }
            }
            final_res
        }
        Stmt::ExportDefault(e) => Ok(Flow::None(eval_expr(ctx, env, e, this_val, bound_super)?)),
        Stmt::ExportDecl(inner) => exec_stmt(ctx, env, inner, this_val, bound_super),
    }
}

fn find_var_scope(env: &EnvRef) -> EnvRef {
    let mut cur = env.clone();
    loop {
        if cur.borrow().is_fn_scope { return cur; }
        let p = cur.borrow().parent.clone();
        match p { Some(np) => cur = np, None => return cur }
    }
}

fn collect_export_decl_names(stmt: &Stmt, exports: &mut Vec<(String, String)>) {
    match stmt {
        Stmt::Decls(ds) => for d in ds { collect_export_decl_names(d, exports); },
        Stmt::Decl { pat: Pattern::Ident(n), .. } | Stmt::FnDecl { name: n, .. } | Stmt::ClassDecl { name: n, .. } => {
            exports.push((n.clone(), n.clone()));
        }
        Stmt::Decl { pat, .. } => {
            let mut names = Vec::new();
            collect_pat_names(pat, &mut names);
            for n in names { exports.push((n.clone(), n)); }
        }
        _ => {}
    }
}

fn hoist_vars_in_stmt(env: &EnvRef, stmt: &Stmt) {
    match stmt {
        Stmt::Decl { pat, is_var: true, .. } => {
            let mut names = Vec::new();
            collect_pat_names(pat, &mut names);
            let mut g = env.borrow_mut();
            for n in names { g.vars.entry(n).or_insert(JsVal::Undef); }
        }
        Stmt::Decls(ds) | Stmt::Block(ds) => for d in ds { hoist_vars_in_stmt(env, d); },
        Stmt::Labeled(_, inner) => hoist_vars_in_stmt(env, inner),
        Stmt::If(_, t, f) => {
            hoist_vars_in_stmt(env, t);
            if let Some(fb) = f { hoist_vars_in_stmt(env, fb); }
        }
        Stmt::While(_, b) | Stmt::DoWhile(b, _) => hoist_vars_in_stmt(env, b),
        Stmt::AsyncWhile { update, body, .. } => {
            for u in update { hoist_vars_in_stmt(env, u); }
            for b in body { hoist_vars_in_stmt(env, b); }
        }
        Stmt::For { init, body, .. } => {
            if let Some(i) = init { hoist_vars_in_stmt(env, i); }
            hoist_vars_in_stmt(env, body);
        }
        Stmt::ForOf { pat, assign_lhs, body, is_var, .. } => {
            if *is_var && assign_lhs.is_none() {
                let mut names = Vec::new();
                collect_pat_names(pat, &mut names);
                let mut g = env.borrow_mut();
                for n in names { g.vars.entry(n).or_insert(JsVal::Undef); }
            }
            hoist_vars_in_stmt(env, body);
        }
        Stmt::Switch(_, cases) => for (_, body) in cases {
            for s in body { hoist_vars_in_stmt(env, s); }
        },
        Stmt::Try { body, catch_body, finally_body, .. } => {
            for s in body { hoist_vars_in_stmt(env, s); }
            if let Some(cb) = catch_body { for s in cb { hoist_vars_in_stmt(env, s); } }
            if let Some(fb) = finally_body { for s in fb { hoist_vars_in_stmt(env, s); } }
        }
        Stmt::ExportDecl(inner) => hoist_vars_in_stmt(env, inner),
        _ => {}
    }
}

fn hoist_decls(env: &EnvRef, stmts: &[Stmt], bound_super: Option<Rc<JsClass>>) {
    for s in stmts {
        let fn_stmt = match s {
            Stmt::FnDecl { .. } => Some(s),
            Stmt::ExportDecl(inner) if matches!(inner.as_ref(), Stmt::FnDecl { .. }) => Some(inner.as_ref()),
            _ => None,
        };
        if let Some(Stmt::FnDecl { name, params, body, is_async, is_gen, source }) = fn_stmt {
            let f = JsVal::Func(Rc::new(JsFunc::User {
                name: name.clone(), is_named_expr: false, params: params.clone(), body: body.clone(), env: env.clone(),
                is_async: *is_async, is_arrow: false, is_gen: *is_gen, bound_super: bound_super.clone(), source: source.clone(),
                own: RefCell::new(None), prototype: RefCell::new(None),
            }));
            env.borrow_mut().define(name.clone(), f, false);
        }
    }
    for s in stmts {
        hoist_vars_in_stmt(env, s);
    }
}

fn for_in_keys_ctx(ctx: &mut JsCtx, v: &JsVal) -> Vec<JsVal> {
    match v {
        JsVal::Proxy(p) => proxy_own_keys(ctx, p).unwrap_or_default().into_iter().filter(|k| matches!(k, JsVal::Str(_))).collect(),
        JsVal::Obj(o) => {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            let mut cur = Some(o.clone());
            while let Some(c) = cur {
                let g = c.borrow();
                for k in g.props.keys() {
                    if !k.starts_with("__madify_") && !g.non_enum.contains(k) && seen.insert(k.clone()) {
                        out.push(JsVal::Str(k.clone()));
                    }
                }
                cur = g.proto.clone();
            }
            out
        }
        JsVal::Arr(a) => {
            let g = a.borrow();
            let mut out: Vec<JsVal> = (0..g.elems.len()).map(|i| JsVal::Str(i.to_string())).collect();
            if let Some(props) = &g.props {
                for k in props.keys() { out.push(JsVal::Str(k.clone())); }
            }
            out
        }
        _ => Vec::new(),
    }
}

fn collect_pat_names(pat: &Pattern, out: &mut Vec<String>) {
    match pat {
        Pattern::Ident(n) => out.push(n.clone()),
        Pattern::Arr(es) => for e in es {
            match e { PatElem::Item(p, _) => collect_pat_names(p, out), PatElem::Rest(n) => out.push(n.clone()), PatElem::Hole => {} }
        },
        Pattern::Obj(ps, rest) => {
            for (_, p, _) in ps { collect_pat_names(p, out); }
            if let Some(r) = rest { out.push(r.clone()); }
        }
    }
}

fn bind_pattern(ctx: &mut JsCtx, env: &EnvRef, pat: &Pattern, val: JsVal, is_const: bool, bs: Option<Rc<JsClass>>) -> Result<(), JsErr> {
    match pat {
        Pattern::Ident(name) => { env.borrow_mut().define(name.clone(), val, is_const); Ok(()) }
        Pattern::Arr(elems) => {
            let items = iter_to_vec_ctx(ctx, &val)?;
            for (i, el) in elems.iter().enumerate() {
                match el {
                    PatElem::Hole => {}
                    PatElem::Rest(name) => {
                        let rest = if i < items.len() { items[i..].to_vec() } else { Vec::new() };
                        env.borrow_mut().define(name.clone(), js_arr(rest), is_const);
                    }
                    PatElem::Item(sub, def) => {
                        let mut v = items.get(i).cloned().unwrap_or(JsVal::Undef);
                        if matches!(v, JsVal::Undef) {
                            if let Some(d) = def { v = eval_expr(ctx, env, d, JsVal::Undef, bs.clone())?; }
                        }
                        bind_pattern(ctx, env, sub, v, is_const, bs.clone())?;
                    }
                }
            }
            Ok(())
        }
        Pattern::Obj(props, rest) => {
            let mut used = Vec::new();
            for (ok, sub, def) in props {
                let kv = match ok {
                    ObjPatKey::Static(s) => JsVal::Str(s.clone()),
                    ObjPatKey::Computed(ke) => eval_expr(ctx, env, ke, JsVal::Undef, bs.clone())?,
                };
                if !matches!(kv, JsVal::Symbol(_, _)) { used.push(kv.to_str_val()); }
                let mut v = get_prop_val(ctx, &val, &kv)?;
                if matches!(v, JsVal::Undef) {
                    if let Some(d) = def { v = eval_expr(ctx, env, d, JsVal::Undef, bs.clone())?; }
                }
                bind_pattern(ctx, env, sub, v, is_const, bs.clone())?;
            }
            if let Some(rname) = rest {
                let ro = make_obj_ctx(ctx);
                if let JsVal::Obj(o) = val {
                    let g = o.borrow();
                    for (k, v) in &g.props {
                        if !used.contains(k) && !k.starts_with("__madify_") && !g.non_enum.contains(k) {
                            ro.borrow_mut().props.insert(k.clone(), v.clone());
                        }
                    }
                }
                env.borrow_mut().define(rname.clone(), JsVal::Obj(ro), is_const);
            }
            Ok(())
        }
    }
}

fn bind_params(ctx: &mut JsCtx, env: &EnvRef, params: &[Param], args: &[JsVal], bs: Option<Rc<JsClass>>) -> Result<(), JsErr> {
    for (i, p) in params.iter().enumerate() {
        if p.rest {
            let rest = if i < args.len() { args[i..].to_vec() } else { Vec::new() };
            bind_pattern(ctx, env, &p.pat, js_arr(rest), false, bs.clone())?;
        } else {
            let mut v = args.get(i).cloned().unwrap_or(JsVal::Undef);
            if matches!(v, JsVal::Undef) {
                if let Some(d) = &p.default { v = eval_expr(ctx, env, d, JsVal::Undef, bs.clone())?; }
            }
            bind_pattern(ctx, env, &p.pat, v, false, bs.clone())?;
        }
    }
    Ok(())
}

fn build_class(ctx: &mut JsCtx, env: &EnvRef, name: &str, super_expr: Option<&Expr>, members: &[ClassMember]) -> Result<Rc<JsClass>, JsErr> {
    let super_cls = match super_expr {
        Some(e) => match eval_expr(ctx, env, e, JsVal::Undef, None)? {
            JsVal::Class(c) => Some(c),
            JsVal::Func(f) => {
                let proto = match f.as_ref() {
                    JsFunc::User { is_arrow: false, prototype, .. } => {
                        let mut pg = prototype.borrow_mut();
                        pg.get_or_insert_with(|| {
                            let o = JsObject::with_proto(ctx.protos.object_proto.clone());
                            o.borrow_mut().ctor_fn_weak = Some(Rc::downgrade(&f));
                            o
                        }).clone()
                    }
                    _ => ctx.protos.object_proto.clone(),
                };
                let statics = match f.as_ref() {
                    JsFunc::User { own, .. } => own.borrow().clone().unwrap_or_else(|| JsObject::with_proto(ctx.protos.function_proto.clone())),
                    _ => JsObject::with_proto(ctx.protos.function_proto.clone()),
                };
                let fn_name = match f.as_ref() {
                    JsFunc::User { name, .. } => name.clone(),
                    _ => String::new(),
                };
                Some(Rc::new(JsClass {
                    id: CLASS_SEQ.fetch_add(1, Ordering::Relaxed),
                    name: fn_name,
                    ctor: Some(f),
                    super_cls: None,
                    prototype: proto,
                    statics,
                    fields: Vec::new(),
                    field_env: None,
                    private_methods: HashMap::new(),
                    private_getters: HashMap::new(),
                    private_setters: HashMap::new(),
                    private_static_methods: HashMap::new(),
                }))
            }
            JsVal::Null => None,
            _ => return Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "TypeError", "Class extends value is not a constructor or null"))),
        },
        None => None,
    };
    enum StaticInit {
        Field(String, Option<Expr>, bool),
        Block(Vec<Stmt>),
    }
    let cls_id = CLASS_SEQ.fetch_add(1, Ordering::Relaxed);
    let cls_env = Scope::new(Some(env.clone()));
    cls_env.borrow_mut().class_id = Some(cls_id);
    let prototype = match &super_cls {
        Some(sc) => JsObject::with_proto(sc.prototype.clone()),
        None => JsObject::with_proto(ctx.protos.object_proto.clone()),
    };
    let statics = match &super_cls {
        Some(sc) => JsObject::with_proto(sc.statics.clone()),
        None => JsObject::with_proto(ctx.protos.function_proto.clone()),
    };
    let mut ctor = None;
    let mut fields = Vec::new();
    let mut static_inits = Vec::new();
    let mut private_methods = HashMap::new();
    let mut private_getters = HashMap::new();
    let mut private_setters = HashMap::new();
    let mut private_static_methods = HashMap::new();
    for m in members {
        if m.kind == MemberKind::StaticBlock {
            static_inits.push(StaticInit::Block(m.func.1.clone()));
            continue;
        }
        if m.kind == MemberKind::Field {
            if m.is_static {
                static_inits.push(StaticInit::Field(m.name.clone(), m.init.clone(), m.is_private));
            } else {
                fields.push((m.name.clone(), m.init.clone(), m.is_private));
            }
            continue;
        }
        let f = Rc::new(JsFunc::User {
            name: m.name.clone(), is_named_expr: false, params: m.func.0.clone(), body: m.func.1.clone(), env: cls_env.clone(),
            is_async: m.func.2, is_arrow: false, is_gen: m.is_gen, bound_super: super_cls.clone(), source: m.source.clone(),
            own: RefCell::new(None), prototype: RefCell::new(None),
        });
        if m.is_private {
            if m.is_static {
                private_static_methods.insert(m.name.clone(), f);
            } else {
                match m.kind {
                    MemberKind::Method => { private_methods.insert(m.name.clone(), f); }
                    MemberKind::Get => { private_getters.insert(m.name.clone(), f); }
                    MemberKind::Set => { private_setters.insert(m.name.clone(), f); }
                    MemberKind::Field | MemberKind::StaticBlock => {}
                }
            }
            continue;
        }
        if m.computed_key.is_none() && m.name == "constructor" && !m.is_static {
            ctor = Some(f);
            continue;
        }
        let target = if m.is_static { &statics } else { &prototype };
        if let Some(ke) = &m.computed_key {
            let kv = eval_expr(ctx, &cls_env, ke, JsVal::Undef, super_cls.clone())?;
            if let JsVal::Symbol(sid, _) = kv {
                target.borrow_mut().sym_props.insert(sid, JsVal::Func(f));
            } else {
                let ks = kv.to_str_val();
                match m.kind {
                    MemberKind::Get => { target.borrow_mut().getters.insert(ks, f); }
                    MemberKind::Set => { target.borrow_mut().setters.insert(ks, f); }
                    _ => { set_non_enum(target, &ks, JsVal::Func(f)); }
                }
            }
            continue;
        }
        match m.kind {
            MemberKind::Method => { set_non_enum(target, &m.name, JsVal::Func(f)); }
            MemberKind::Get => { target.borrow_mut().getters.insert(m.name.clone(), f); }
            MemberKind::Set => { target.borrow_mut().setters.insert(m.name.clone(), f); }
            MemberKind::Field | MemberKind::StaticBlock => {}
        }
    }
    let cls = Rc::new(JsClass {
        id: cls_id,
        name: name.to_string(),
        ctor,
        super_cls: super_cls.clone(),
        prototype,
        statics,
        fields,
        field_env: Some(cls_env.clone()),
        private_methods,
        private_getters,
        private_setters,
        private_static_methods,
    });
    cls.prototype.borrow_mut().ctor_weak = Some(Rc::downgrade(&cls));
    if !name.is_empty() {
        cls_env.borrow_mut().define(name.to_string(), JsVal::Class(cls.clone()), true);
    }
    if !static_inits.is_empty() {
        let cls_val = JsVal::Class(cls.clone());
        let senv = Scope::new_fn(cls_env.clone());
        senv.borrow_mut().define("this".into(), cls_val.clone(), false);
        for item in static_inits {
            match item {
                StaticInit::Field(fname, init, is_priv) => {
                    let val = match init {
                        Some(e) => eval_expr(ctx, &senv, &e, cls_val.clone(), super_cls.clone())?,
                        None => JsVal::Undef,
                    };
                    if is_priv {
                        cls.statics.borrow_mut().private_slots.get_or_insert_with(HashMap::new).insert((cls.id, fname), val);
                    } else {
                        cls.statics.borrow_mut().props.insert(fname, val);
                    }
                }
                StaticInit::Block(stmts) => {
                    let benv = Scope::new_fn(cls_env.clone());
                    benv.borrow_mut().define("this".into(), cls_val.clone(), false);
                    hoist_decls(&benv, &stmts, super_cls.clone());
                    let _ = exec_block_with_this(ctx, &benv, &stmts, cls_val.clone(), super_cls.clone())?;
                }
            }
        }
    }
    ctx.active_classes.insert(cls.id, cls.clone());
    Ok(cls)
}

fn init_class_fields(ctx: &mut JsCtx, cls: &JsClass, this_val: &JsVal) -> Result<(), JsErr> {
    if cls.fields.is_empty() { return Ok(()); }
    let Some(base_env) = &cls.field_env else { return Ok(()) };
    let fenv = Scope::new_fn(base_env.clone());
    fenv.borrow_mut().define("this".into(), this_val.clone(), false);
    for (name, init, is_private) in &cls.fields {
        let v = match init {
            Some(e) => eval_expr(ctx, &fenv, e, this_val.clone(), None)?,
            None => JsVal::Undef,
        };
        if *is_private {
            if let JsVal::Obj(o) = this_val {
                o.borrow_mut().private_slots.get_or_insert_with(HashMap::new).insert((cls.id, name.clone()), v);
            }
        } else {
            set_prop(ctx, this_val, name, v)?;
        }
    }
    Ok(())
}

fn call_val_with_target(ctx: &mut JsCtx, callee: &JsVal, this_val: JsVal, args: Vec<JsVal>, new_target: JsVal) -> Result<JsVal, JsErr> {
    ctx.depth += 1;
    if ctx.depth > MAX_DEPTH { ctx.depth -= 1; return Err("call stack exceeded".into()); }
    let res = match callee {
        JsVal::Proxy(p) => {
            let (target, trap) = match proxy_check_trap(ctx, p, "apply") {
                Ok(v) => v,
                Err(e) => { ctx.depth -= 1; return Err(e); }
            };
            if let Some(tf) = trap {
                let handler = JsVal::Obj(p.borrow().handler.clone());
                call_val(ctx, &tf, handler, vec![target, this_val, js_arr(args)])
            } else {
                call_val_with_target(ctx, &target, this_val, args, new_target)
            }
        }
        JsVal::Func(f) => match f.as_ref() {
            JsFunc::Native(n) => n(ctx, this_val, args),
            JsFunc::User { name, is_named_expr, params, body, env, is_async, is_arrow, is_gen, bound_super, .. } => {
                if *is_gen {
                    start_gen_fn(ctx, params, body, env, this_val, bound_super.clone(), args)
                } else if *is_async {
                    Ok(start_async_fn(ctx, params, body, env, this_val, bound_super.clone(), args, *is_arrow))
                } else {
                    let fenv = Scope::new_fn(env.clone());
                    if *is_named_expr && !name.is_empty() {
                        fenv.borrow_mut().define(name.clone(), callee.clone(), true);
                    }
                    if !*is_arrow {
                        fenv.borrow_mut().define("this".into(), this_val.clone(), false);
                        fenv.borrow_mut().define("__madify_new_target".into(), new_target, true);
                        let arg_obj = make_arguments_obj(ctx, &args);
                        fenv.borrow_mut().define("arguments".into(), arg_obj, false);
                    }
                    bind_params(ctx, &fenv, params, &args, bound_super.clone())?;
                    hoist_decls(&fenv, body, bound_super.clone());
                    match exec_block_with_this(ctx, &fenv, body, this_val, bound_super.clone())? {
                        Flow::Return(v) => Ok(v),
                        _ => Ok(JsVal::Undef),
                    }
                }
            }
        },
        JsVal::Class(cls) => {
            if let Some(ctor) = &cls.ctor {
                match ctor.as_ref() {
                    JsFunc::Native(n) => n(ctx, this_val, args),
                    JsFunc::User { params, body, env, bound_super, .. } => {
                        let is_derived = cls.super_cls.is_some();
                        if !is_derived {
                            init_class_fields(ctx, cls, &this_val)?;
                        }
                        let fenv = Scope::new_fn(env.clone());
                        fenv.borrow_mut().define("this".into(), this_val.clone(), false);
                        fenv.borrow_mut().define("__madify_new_target".into(), new_target, true);
                        if is_derived {
                            fenv.borrow_mut().define("__madify_pending_fields".into(), JsVal::Class(cls.clone()), false);
                        }
                        let arg_obj = make_arguments_obj(ctx, &args);
                        fenv.borrow_mut().define("arguments".into(), arg_obj, false);
                        bind_params(ctx, &fenv, params, &args, bound_super.clone())?;
                        hoist_decls(&fenv, body, bound_super.clone());
                        match exec_block_with_this(ctx, &fenv, body, this_val.clone(), bound_super.clone())? {
                            Flow::Return(v) if matches!(v, JsVal::Obj(_)) => Ok(v),
                            _ => Ok(fenv.borrow().get("this").unwrap_or(this_val)),
                        }
                    }
                }
            } else {
                let mut cur_this = this_val;
                if let Some(sc) = &cls.super_cls {
                    let r = call_val_with_target(ctx, &JsVal::Class(sc.clone()), cur_this.clone(), args, new_target)?;
                    if matches!(r, JsVal::Obj(_)) { cur_this = r; }
                }
                init_class_fields(ctx, cls, &cur_this)?;
                Ok(cur_this)
            }
        }
        _ => Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "TypeError", "Value is not a function"))),
    };
    ctx.depth -= 1;
    res
}

fn call_val(ctx: &mut JsCtx, callee: &JsVal, this_val: JsVal, args: Vec<JsVal>) -> Result<JsVal, JsErr> {
    call_val_with_target(ctx, callee, this_val, args, JsVal::Undef)
}

fn construct_val(ctx: &mut JsCtx, cval: &JsVal, args: Vec<JsVal>) -> Result<JsVal, JsErr> {
    match cval {
        JsVal::Proxy(p) => {
            let (target, trap) = proxy_check_trap(ctx, p, "construct")?;
            if let Some(tf) = trap {
                let handler = JsVal::Obj(p.borrow().handler.clone());
                call_val(ctx, &tf, handler, vec![target, js_arr(args), cval.clone()])
            } else {
                construct_val(ctx, &target, args)
            }
        }
        JsVal::Class(cls) => {
            if cls.statics.borrow().props.contains_key("__madify_non_ctor") {
                return Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "TypeError", "Value is not a constructor")));
            }
            if let Some(JsFunc::Native(_)) = cls.ctor.as_deref() {
                return call_val_with_target(ctx, cval, JsVal::Undef, args, cval.clone());
            }
            let inst = JsVal::Obj(JsObject::with_proto(cls.prototype.clone()));
            call_val_with_target(ctx, cval, inst, args, cval.clone())
        }
        JsVal::Func(f) => {
            let proto = match f.as_ref() {
                JsFunc::User { is_arrow: false, prototype, .. } => {
                    let mut pg = prototype.borrow_mut();
                    let p = pg.get_or_insert_with(|| {
                        let o = JsObject::with_proto(ctx.protos.object_proto.clone());
                        o.borrow_mut().ctor_fn_weak = Some(Rc::downgrade(f));
                        o
                    });
                    p.clone()
                }
                _ => ctx.protos.object_proto.clone(),
            };
            let inst = JsVal::Obj(JsObject::with_proto(proto));
            let r = call_val_with_target(ctx, cval, inst.clone(), args, cval.clone())?;
            Ok(if matches!(r, JsVal::Obj(_) | JsVal::Arr(_) | JsVal::Func(_) | JsVal::Class(_) | JsVal::Promise(_) | JsVal::RegExp(_) | JsVal::Map(_) | JsVal::Set(_) | JsVal::Proxy(_)) { r } else { inst })
        }
        _ => Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "TypeError", "Value is not a constructor"))),
    }
}

fn exec_block_with_this(ctx: &mut JsCtx, env: &EnvRef, stmts: &[Stmt], this_val: JsVal, bs: Option<Rc<JsClass>>) -> Result<Flow, JsErr> {
    let mut last = JsVal::Undef;
    for s in stmts {
        match exec_stmt(ctx, env, s, this_val.clone(), bs.clone())? {
            Flow::None(v) => last = v,
            other => return Ok(other),
        }
    }
    Ok(Flow::None(last))
}

fn eval_call_args(ctx: &mut JsCtx, env: &EnvRef, raw: &[CallArg], this_val: JsVal, bs: Option<Rc<JsClass>>) -> Result<Vec<JsVal>, JsErr> {
    let mut out = Vec::new();
    for a in raw {
        match a {
            CallArg::Val(e) => out.push(eval_expr(ctx, env, e, this_val.clone(), bs.clone())?),
            CallArg::Spread(e) => {
                let v = eval_expr(ctx, env, e, this_val.clone(), bs.clone())?;
                out.extend(iter_to_vec_ctx(ctx, &v)?);
            }
        }
    }
    Ok(out)
}

fn eval_expr(ctx: &mut JsCtx, env: &EnvRef, expr: &Expr, this_val: JsVal, bs: Option<Rc<JsClass>>) -> Result<JsVal, JsErr> {
    check_budget(ctx)?;
    match expr {
        Expr::Undef => Ok(JsVal::Undef),
        Expr::Null => Ok(JsVal::Null),
        Expr::Bool(b) => Ok(JsVal::Bool(*b)),
        Expr::Num(n) => Ok(JsVal::Num(*n)),
        Expr::BigInt(n) => Ok(JsVal::BigInt(*n)),
        Expr::Str(s) => Ok(JsVal::Str(s.clone())),
        Expr::Regex(p, f) => {
            let flags = RegexFlags::parse(f).map_err(|e| JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", &e)))?;
            let re = JsRegex::compile(p, flags).map_err(|e| JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", &e)))?;
            Ok(JsVal::RegExp(Rc::new(RefCell::new(JsRegExp { inner: re, last_index: 0 }))))
        }
        Expr::Template(cooked, exprs) => {
            let mut s = String::new();
            for (i, lit) in cooked.iter().enumerate() {
                s.push_str(lit);
                if let Some(e) = exprs.get(i) {
                    s.push_str(&eval_expr(ctx, env, e, this_val.clone(), bs.clone())?.to_str_val());
                }
            }
            Ok(JsVal::Str(s))
        }
        Expr::TaggedTemplate(tag, cooked, raw, exprs) => {
            let (cv, recv) = match tag.as_ref() {
                Expr::Member(base, prop, mopt) => {
                    let b = eval_expr(ctx, env, base, this_val.clone(), bs.clone())?;
                    if *mopt && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
                    let f = get_prop(ctx, &b, prop)?;
                    (f, b)
                }
                other => (eval_expr(ctx, env, other, this_val.clone(), bs.clone())?, JsVal::Undef),
            };
            let raw_arr = JsArray::from_vec(raw.iter().map(|s| JsVal::Str(s.clone())).collect());
            raw_arr.borrow_mut().frozen = true;
            let strs_arr = JsArray::from_vec(cooked.iter().map(|s| JsVal::Str(s.clone())).collect());
            strs_arr.borrow_mut().set_prop("raw".into(), JsVal::Arr(raw_arr));
            strs_arr.borrow_mut().frozen = true;
            let mut args = Vec::with_capacity(1 + exprs.len());
            args.push(JsVal::Arr(strs_arr));
            for e in exprs {
                args.push(eval_expr(ctx, env, e, this_val.clone(), bs.clone())?);
            }
            call_val(ctx, &cv, recv, args)
        }
        Expr::This => Ok(env.borrow().get("this").unwrap_or(this_val)),
        Expr::Super => Ok(bs.map(JsVal::Class).unwrap_or(JsVal::Undef)),
        Expr::ImportMeta => {
            let o = make_obj_ctx(ctx);
            o.borrow_mut().props.insert("url".into(), JsVal::Str(ctx.page_url.clone()));
            Ok(JsVal::Obj(o))
        }
        Expr::DynImport(spec) => {
            let s = eval_expr(ctx, env, spec, this_val, bs)?.to_str_val();
            let p = ctx.new_promise();
            ctx.pending_mod_imports.push((s, p.clone()));
            Ok(JsVal::Promise(p))
        }
        Expr::Ident(name) => Ok(env.borrow().get(name).unwrap_or(JsVal::Undef)),
        Expr::Arr(elems) => {
            let mut out = Vec::new();
            for el in elems {
                match el {
                    ArrElem::Hole => out.push(JsVal::Undef),
                    ArrElem::Val(e) => out.push(eval_expr(ctx, env, e, this_val.clone(), bs.clone())?),
                    ArrElem::Spread(e) => {
                        let v = eval_expr(ctx, env, e, this_val.clone(), bs.clone())?;
                        out.extend(iter_to_vec_ctx(ctx, &v)?);
                    }
                }
            }
            Ok(js_arr(out))
        }
        Expr::Obj(props) => {
            let o = make_obj_ctx(ctx);
            for prop in props {
                match prop {
                    ObjProp::Prop(k, v) => { let val = eval_expr(ctx, env, v, this_val.clone(), bs.clone())?; o.borrow_mut().props.insert(k.clone(), val); }
                    ObjProp::Computed(ke, ve) => {
                        let k = eval_expr(ctx, env, ke, this_val.clone(), bs.clone())?;
                        let v = eval_expr(ctx, env, ve, this_val.clone(), bs.clone())?;
                        if let JsVal::Symbol(sid, _) = k {
                            o.borrow_mut().sym_props.insert(sid, v);
                        } else {
                            o.borrow_mut().props.insert(k.to_str_val(), v);
                        }
                    }
                    ObjProp::Spread(e) => {
                        if let JsVal::Obj(src) = eval_expr(ctx, env, e, this_val.clone(), bs.clone())? {
                            let sg = src.borrow();
                            let mut og = o.borrow_mut();
                            for (k, v) in &sg.props {
                                if !k.starts_with("__madify_") && !sg.non_enum.contains(k) { og.props.insert(k.clone(), v.clone()); }
                            }
                            for (&sid, v) in &sg.sym_props { og.sym_props.insert(sid, v.clone()); }
                        }
                    }
                    ObjProp::Getter(k, params, body, source) => {
                        o.borrow_mut().getters.insert(k.clone(), Rc::new(JsFunc::User {
                            name: format!("get {k}"), is_named_expr: false, params: params.clone(), body: body.clone(),
                            env: env.clone(), is_async: false, is_arrow: false, is_gen: false, bound_super: bs.clone(), source: source.clone(),
                            own: RefCell::new(None), prototype: RefCell::new(None),
                        }));
                    }
                    ObjProp::Setter(k, params, body, source) => {
                        o.borrow_mut().setters.insert(k.clone(), Rc::new(JsFunc::User {
                            name: format!("set {k}"), is_named_expr: false, params: params.clone(), body: body.clone(),
                            env: env.clone(), is_async: false, is_arrow: false, is_gen: false, bound_super: bs.clone(), source: source.clone(),
                            own: RefCell::new(None), prototype: RefCell::new(None),
                        }));
                    }
                    ObjProp::ComputedGetter(ke, params, body, source) => {
                        let k = eval_expr(ctx, env, ke, this_val.clone(), bs.clone())?.to_str_val();
                        o.borrow_mut().getters.insert(k.clone(), Rc::new(JsFunc::User {
                            name: format!("get {k}"), is_named_expr: false, params: params.clone(), body: body.clone(),
                            env: env.clone(), is_async: false, is_arrow: false, is_gen: false, bound_super: bs.clone(), source: source.clone(),
                            own: RefCell::new(None), prototype: RefCell::new(None),
                        }));
                    }
                    ObjProp::ComputedSetter(ke, params, body, source) => {
                        let k = eval_expr(ctx, env, ke, this_val.clone(), bs.clone())?.to_str_val();
                        o.borrow_mut().setters.insert(k.clone(), Rc::new(JsFunc::User {
                            name: format!("set {k}"), is_named_expr: false, params: params.clone(), body: body.clone(),
                            env: env.clone(), is_async: false, is_arrow: false, is_gen: false, bound_super: bs.clone(), source: source.clone(),
                            own: RefCell::new(None), prototype: RefCell::new(None),
                        }));
                    }
                }
            }
            Ok(JsVal::Obj(o))
        }
        Expr::NewTarget => Ok(env.borrow().get("__madify_new_target").unwrap_or(JsVal::Undef)),
        Expr::Fn { name, params, body, is_async, is_arrow, is_gen, source } => Ok(JsVal::Func(Rc::new(JsFunc::User {
            name: name.clone().unwrap_or_default(), is_named_expr: name.is_some(), params: params.clone(), body: body.clone(), env: env.clone(),
            is_async: *is_async, is_arrow: *is_arrow, is_gen: *is_gen, bound_super: bs, source: source.clone(),
            own: RefCell::new(None), prototype: RefCell::new(None),
        }))),
        Expr::Class { name, super_expr, members } => {
            Ok(JsVal::Class(build_class(ctx, env, name.as_deref().unwrap_or(""), super_expr.as_deref(), members)?))
        }
        Expr::Await(e) => {
            let v = eval_expr(ctx, env, e, this_val, bs)?;
            match v {
                JsVal::Promise(p) => match &p.0.borrow().state {
                    PromiseState::Fulfilled(x) => Ok(x.clone()),
                    PromiseState::Rejected(err) => Err(JsErr::Throw(err.clone())),
                    PromiseState::Pending(_) => Ok(JsVal::Undef),
                },
                other => Ok(other),
            }
        }
        Expr::Yield(oe, _) => match oe { Some(e) => eval_expr(ctx, env, e, this_val, bs), None => Ok(JsVal::Undef) },
        Expr::Member(..) | Expr::PrivateMember(..) | Expr::Index(..) | Expr::Call(..) if has_opt_chain(expr) => {
            Ok(eval_opt_chain(ctx, env, expr, this_val, bs)?.map(|(v, _)| v).unwrap_or(JsVal::Undef))
        }
        Expr::Member(base, prop, opt) => {
            let b = eval_expr(ctx, env, base, this_val.clone(), bs)?;
            if *opt && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
            if matches!(base.as_ref(), Expr::Super) {
                if let JsVal::Class(sc) = b {
                    let cur_this = env.borrow().get("this").unwrap_or(this_val);
                    let target = if matches!(cur_this, JsVal::Class(_)) { &sc.statics } else { &sc.prototype };
                    return get_obj_prop(ctx, target, prop, cur_this);
                }
            }
            get_prop(ctx, &b, prop)
        }
        Expr::PrivateMember(base, prop, opt) => {
            let b = eval_expr(ctx, env, base, this_val, bs)?;
            if *opt && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
            let Some(cid) = env.borrow().enclosing_class_id() else {
                return Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", "Private field must be declared in an enclosing class")));
            };
            private_get(ctx, &b, cid, prop)
        }
        Expr::PrivateIn(prop, obj_expr) => {
            let ov = eval_expr(ctx, env, obj_expr, this_val, bs)?;
            let Some(cid) = env.borrow().enclosing_class_id() else {
                return Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", "Private field must be declared in an enclosing class")));
            };
            Ok(JsVal::Bool(private_in(ctx, &ov, cid, prop)))
        }
        Expr::Index(base, idx, opt) => {
            let b = eval_expr(ctx, env, base, this_val.clone(), bs.clone())?;
            if *opt && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
            let k = eval_expr(ctx, env, idx, this_val.clone(), bs)?;
            if matches!(base.as_ref(), Expr::Super) {
                if let JsVal::Class(sc) = b {
                    let cur_this = env.borrow().get("this").unwrap_or(this_val);
                    let target = if matches!(cur_this, JsVal::Class(_)) { &sc.statics } else { &sc.prototype };
                    return if let JsVal::Symbol(sid, _) = &k {
                        get_obj_prop_sym(ctx, target, *sid, cur_this)
                    } else {
                        get_obj_prop(ctx, target, &k.to_str_val(), cur_this)
                    };
                }
            }
            get_prop_val(ctx, &b, &k)
        }
        Expr::New(callee, args_ast) => {
            let cval = eval_expr(ctx, env, callee, this_val.clone(), bs.clone())?;
            let args = eval_call_args(ctx, env, args_ast, this_val, bs)?;
            construct_val(ctx, &cval, args)
        }
        Expr::Call(callee, args_ast, opt) => {
            if matches!(callee.as_ref(), Expr::Super) {
                let args = eval_call_args(ctx, env, args_ast, this_val.clone(), bs.clone())?;
                if let Some(sc) = bs {
                    let cur_this = env.borrow().get("this").unwrap_or(this_val);
                    let new_target = env.borrow().get("__madify_new_target").unwrap_or(JsVal::Undef);
                    let res = call_val_with_target(ctx, &JsVal::Class(sc), cur_this.clone(), args, new_target)?;
                    let effective_this = if matches!(res, JsVal::Obj(_)) {
                        env.borrow_mut().define("this".into(), res.clone(), false);
                        res.clone()
                    } else {
                        cur_this
                    };
                    let pending = env.borrow().get("__madify_pending_fields");
                    if let Some(JsVal::Class(derived)) = pending {
                        env.borrow_mut().vars.remove("__madify_pending_fields");
                        init_class_fields(ctx, &derived, &effective_this)?;
                    }
                    return Ok(effective_this);
                }
                return Ok(JsVal::Undef);
            }
            if let Expr::Ident(name) = callee.as_ref() {
                if name == "eval" {
                    let ev_val = env.borrow().get("eval").unwrap_or(JsVal::Undef);
                    let is_direct = matches!(&ev_val, JsVal::Func(f) if ctx.eval_fn.as_ref().is_some_and(|ef| Rc::ptr_eq(f, ef)));
                    if is_direct {
                        let args = eval_call_args(ctx, env, args_ast, this_val.clone(), bs.clone())?;
                        let code = args.into_iter().next().unwrap_or(JsVal::Undef);
                        return eval_code_in(ctx, code, env, this_val, bs);
                    }
                }
            }
            let (cv, recv) = match callee.as_ref() {
                Expr::Member(base, prop, mopt) => {
                    let b = eval_expr(ctx, env, base, this_val.clone(), bs.clone())?;
                    if (*mopt || *opt) && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
                    if matches!(base.as_ref(), Expr::Super) {
                        let cur_this = env.borrow().get("this").unwrap_or(this_val.clone());
                        let f = if let JsVal::Class(sc) = &b {
                            let target = if matches!(cur_this, JsVal::Class(_)) { &sc.statics } else { &sc.prototype };
                            get_obj_prop(ctx, target, prop, cur_this.clone())?
                        } else { JsVal::Undef };
                        (f, cur_this)
                    } else {
                        let f = get_prop(ctx, &b, prop)?;
                        (f, b)
                    }
                }
                Expr::PrivateMember(base, prop, mopt) => {
                    let b = eval_expr(ctx, env, base, this_val.clone(), bs.clone())?;
                    if (*mopt || *opt) && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
                    let Some(cid) = env.borrow().enclosing_class_id() else {
                        return Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", "Private field must be declared in an enclosing class")));
                    };
                    let f = private_get(ctx, &b, cid, prop)?;
                    (f, b)
                }
                Expr::Index(base, idx, mopt) => {
                    let b = eval_expr(ctx, env, base, this_val.clone(), bs.clone())?;
                    if (*mopt || *opt) && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
                    let k = eval_expr(ctx, env, idx, this_val.clone(), bs.clone())?;
                    if matches!(base.as_ref(), Expr::Super) {
                        let cur_this = env.borrow().get("this").unwrap_or(this_val.clone());
                        let f = if let JsVal::Class(sc) = &b {
                            let target = if matches!(cur_this, JsVal::Class(_)) { &sc.statics } else { &sc.prototype };
                            if let JsVal::Symbol(sid, _) = &k {
                                get_obj_prop_sym(ctx, target, *sid, cur_this.clone())?
                            } else {
                                get_obj_prop(ctx, target, &k.to_str_val(), cur_this.clone())?
                            }
                        } else { JsVal::Undef };
                        (f, cur_this)
                    } else {
                        let f = get_prop_val(ctx, &b, &k)?;
                        (f, b)
                    }
                }
                other => {
                    let f = eval_expr(ctx, env, other, this_val.clone(), bs.clone())?;
                    (f, JsVal::Undef)
                }
            };
            if *opt && matches!(cv, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
            let args = eval_call_args(ctx, env, args_ast, this_val, bs)?;
            call_val(ctx, &cv, recv, args)
        }
        Expr::PostInc(lhs, inc) => {
            let old = eval_expr(ctx, env, lhs, this_val.clone(), bs.clone())?;
            let new_v = match &old {
                JsVal::BigInt(n) => JsVal::BigInt(if *inc { n.wrapping_add(1) } else { n.wrapping_sub(1) }),
                _ => JsVal::Num(if *inc { old.to_num() + 1.0 } else { old.to_num() - 1.0 }),
            };
            let ret = match &old { JsVal::BigInt(_) => old, _ => JsVal::Num(old.to_num()) };
            assign_target(ctx, env, lhs, new_v, this_val, bs)?;
            Ok(ret)
        }
        Expr::Assign(op, lhs, rhs) => {
            if op == "=" {
                let val = eval_expr(ctx, env, rhs, this_val.clone(), bs.clone())?;
                assign_target(ctx, env, lhs, val.clone(), this_val, bs)?;
                return Ok(val);
            }
            let cur = eval_expr(ctx, env, lhs, this_val.clone(), bs.clone())?;
            if op == "&&=" {
                if !cur.is_truthy() { return Ok(cur); }
                let rv = eval_expr(ctx, env, rhs, this_val.clone(), bs.clone())?;
                assign_target(ctx, env, lhs, rv.clone(), this_val, bs)?;
                return Ok(rv);
            }
            if op == "||=" {
                if cur.is_truthy() { return Ok(cur); }
                let rv = eval_expr(ctx, env, rhs, this_val.clone(), bs.clone())?;
                assign_target(ctx, env, lhs, rv.clone(), this_val, bs)?;
                return Ok(rv);
            }
            if op == "??=" {
                if !matches!(cur, JsVal::Null | JsVal::Undef) { return Ok(cur); }
                let rv = eval_expr(ctx, env, rhs, this_val.clone(), bs.clone())?;
                assign_target(ctx, env, lhs, rv.clone(), this_val, bs)?;
                return Ok(rv);
            }
            let rv = eval_expr(ctx, env, rhs, this_val.clone(), bs.clone())?;
            let next = match op.as_str() {
                "+=" => add_vals(ctx, &cur, &rv)?,
                "-=" => numeric_bin(ctx, "-", &cur, &rv)?,
                "*=" => numeric_bin(ctx, "*", &cur, &rv)?,
                "/=" => numeric_bin(ctx, "/", &cur, &rv)?,
                "%=" => numeric_bin(ctx, "%", &cur, &rv)?,
                "**=" => numeric_bin(ctx, "**", &cur, &rv)?,
                "&=" => numeric_bin(ctx, "&", &cur, &rv)?,
                "|=" => numeric_bin(ctx, "|", &cur, &rv)?,
                "^=" => numeric_bin(ctx, "^", &cur, &rv)?,
                "<<=" => numeric_bin(ctx, "<<", &cur, &rv)?,
                ">>=" => numeric_bin(ctx, ">>", &cur, &rv)?,
                ">>>=" => JsVal::Num(((cur.to_num() as u32) >> (rv.to_num() as u32 & 31)) as f64),
                _ => rv,
            };
            assign_target(ctx, env, lhs, next.clone(), this_val, bs)?;
            Ok(next)
        }
        Expr::Unary(op, inner) => {
            if op == "typeof" {
                let v = match inner.as_ref() { Expr::Ident(n) => env.borrow().get(n).unwrap_or(JsVal::Undef), o => eval_expr(ctx, env, o, this_val, bs)? };
                return Ok(JsVal::Str(v.type_of().into()));
            }
            if op == "delete" {
                match inner.as_ref() {
                    Expr::Member(b, p, _) => {
                        let bv = eval_expr(ctx, env, b, this_val, bs)?;
                        return Ok(JsVal::Bool(delete_prop_val(ctx, &bv, &JsVal::Str(p.clone()))?));
                    }
                    Expr::Index(b, i, _) => {
                        let bv = eval_expr(ctx, env, b, this_val.clone(), bs.clone())?;
                        let k = eval_expr(ctx, env, i, this_val, bs)?;
                        return Ok(JsVal::Bool(delete_prop_val(ctx, &bv, &k)?));
                    }
                    _ => {}
                }
                return Ok(JsVal::Bool(true));
            }
            if matches!(op.as_str(), "++" | "--") {
                let cur = eval_expr(ctx, env, inner, this_val.clone(), bs.clone())?;
                let next = match cur {
                    JsVal::BigInt(n) => JsVal::BigInt(if op == "++" { n.wrapping_add(1) } else { n.wrapping_sub(1) }),
                    _ => JsVal::Num(if op == "++" { cur.to_num() + 1.0 } else { cur.to_num() - 1.0 }),
                };
                assign_target(ctx, env, inner, next.clone(), this_val, bs)?;
                return Ok(next);
            }
            let v = eval_expr(ctx, env, inner, this_val, bs)?;
            Ok(match op.as_str() {
                "!" => JsVal::Bool(!v.is_truthy()),
                "-" => match v { JsVal::BigInt(n) => JsVal::BigInt(n.wrapping_neg()), _ => JsVal::Num(-v.to_num()) },
                "+" => match v {
                    JsVal::BigInt(_) => return Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "TypeError", "Cannot convert a BigInt value to a number"))),
                    _ => JsVal::Num(v.to_num()),
                },
                "~" => match v { JsVal::BigInt(n) => JsVal::BigInt(!n), _ => JsVal::Num(!(v.to_num() as i32) as f64) },
                "void" => JsVal::Undef,
                _ => v,
            })
        }
        Expr::Binary(op, l, r) => {
            if op == "&&" { let lv = eval_expr(ctx, env, l, this_val.clone(), bs.clone())?; return if lv.is_truthy() { eval_expr(ctx, env, r, this_val, bs) } else { Ok(lv) }; }
            if op == "||" { let lv = eval_expr(ctx, env, l, this_val.clone(), bs.clone())?; return if lv.is_truthy() { Ok(lv) } else { eval_expr(ctx, env, r, this_val, bs) }; }
            if op == "??" { let lv = eval_expr(ctx, env, l, this_val.clone(), bs.clone())?; return if matches!(lv, JsVal::Null | JsVal::Undef) { eval_expr(ctx, env, r, this_val, bs) } else { Ok(lv) }; }
            let lv = eval_expr(ctx, env, l, this_val.clone(), bs.clone())?;
            let rv = eval_expr(ctx, env, r, this_val, bs)?;
            Ok(match op.as_str() {
                "+" => add_vals(ctx, &lv, &rv)?,
                "-" | "*" | "/" | "%" | "**" | "&" | "|" | "^" | "<<" | ">>" => numeric_bin(ctx, op, &lv, &rv)?,
                ">>>" => JsVal::Num(((lv.to_num() as u32) >> (rv.to_num() as u32 & 31)) as f64),
                "===" => JsVal::Bool(strict_eq(&lv, &rv)),
                "!==" => JsVal::Bool(!strict_eq(&lv, &rv)),
                "==" => JsVal::Bool(loose_eq(&lv, &rv)),
                "!=" => JsVal::Bool(!loose_eq(&lv, &rv)),
                "<" | "<=" | ">" | ">=" => JsVal::Bool(rel_cmp(&lv, &rv, op)),
                "in" => JsVal::Bool(has_prop_val(ctx, &rv, &lv)?),
                "instanceof" => JsVal::Bool(check_instanceof(ctx, &lv, &rv)?),
                _ => JsVal::Undef,
            })
        }
        Expr::Cond(c, t, f) => {
            if eval_expr(ctx, env, c, this_val.clone(), bs.clone())?.is_truthy() { eval_expr(ctx, env, t, this_val, bs) }
            else { eval_expr(ctx, env, f, this_val, bs) }
        }
        Expr::Seq(es) => {
            let mut last = JsVal::Undef;
            for e in es {
                last = eval_expr(ctx, env, e, this_val.clone(), bs.clone())?;
            }
            Ok(last)
        }
    }
}

fn rel_cmp(a: &JsVal, b: &JsVal, op: &str) -> bool {
    if let (JsVal::BigInt(x), JsVal::BigInt(y)) = (a, b) {
        return match op { "<" => x < y, "<=" => x <= y, ">" => x > y, ">=" => x >= y, _ => false };
    }
    if let (JsVal::BigInt(x), JsVal::Num(y)) = (a, b) {
        if y.is_nan() { return false; }
        let xf = *x as f64;
        return match op { "<" => xf < *y, "<=" => xf <= *y, ">" => xf > *y, ">=" => xf >= *y, _ => false };
    }
    if let (JsVal::Num(x), JsVal::BigInt(y)) = (a, b) {
        if x.is_nan() { return false; }
        let yf = *y as f64;
        return match op { "<" => *x < yf, "<=" => *x <= yf, ">" => *x > yf, ">=" => *x >= yf, _ => false };
    }
    if let (JsVal::Str(x), JsVal::Str(y)) = (a, b) {
        return match op {
            "<" => x < y,
            "<=" => x <= y,
            ">" => x > y,
            ">=" => x >= y,
            _ => false,
        };
    }
    let (x, y) = (a.to_num(), b.to_num());
    match op {
        "<" => x < y,
        "<=" => x <= y,
        ">" => x > y,
        ">=" => x >= y,
        _ => false,
    }
}

fn has_opt_chain(e: &Expr) -> bool {
    match e {
        Expr::Member(b, _, opt) | Expr::PrivateMember(b, _, opt) => *opt || has_opt_chain(b),
        Expr::Index(b, _, opt) | Expr::Call(b, _, opt) => *opt || has_opt_chain(b),
        _ => false,
    }
}

fn eval_opt_chain(
    ctx: &mut JsCtx,
    env: &EnvRef,
    e: &Expr,
    this_val: JsVal,
    bs: Option<Rc<JsClass>>,
) -> Result<Option<(JsVal, JsVal)>, JsErr> {
    match e {
        Expr::Member(base, prop, opt) => {
            let b = if has_opt_chain(base) {
                match eval_opt_chain(ctx, env, base, this_val.clone(), bs)? {
                    Some((v, _)) => v,
                    None => return Ok(None),
                }
            } else {
                eval_expr(ctx, env, base, this_val.clone(), bs)?
            };
            if *opt && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(None); }
            let val = if matches!(base.as_ref(), Expr::Super) {
                if let JsVal::Class(sc) = &b {
                    let cur_this = env.borrow().get("this").unwrap_or(this_val);
                    let target = if matches!(cur_this, JsVal::Class(_)) { &sc.statics } else { &sc.prototype };
                    get_obj_prop(ctx, target, prop, cur_this)?
                } else { JsVal::Undef }
            } else {
                get_prop(ctx, &b, prop)?
            };
            Ok(Some((val, b)))
        }
        Expr::PrivateMember(base, prop, opt) => {
            let b = if has_opt_chain(base) {
                match eval_opt_chain(ctx, env, base, this_val, bs)? {
                    Some((v, _)) => v,
                    None => return Ok(None),
                }
            } else {
                eval_expr(ctx, env, base, this_val, bs)?
            };
            if *opt && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(None); }
            let Some(cid) = env.borrow().enclosing_class_id() else {
                return Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", "Private field must be declared in an enclosing class")));
            };
            let val = private_get(ctx, &b, cid, prop)?;
            Ok(Some((val, b)))
        }
        Expr::Index(base, idx, opt) => {
            let b = if has_opt_chain(base) {
                match eval_opt_chain(ctx, env, base, this_val.clone(), bs.clone())? {
                    Some((v, _)) => v,
                    None => return Ok(None),
                }
            } else {
                eval_expr(ctx, env, base, this_val.clone(), bs.clone())?
            };
            if *opt && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(None); }
            let k = eval_expr(ctx, env, idx, this_val, bs)?;
            let val = get_prop_val(ctx, &b, &k)?;
            Ok(Some((val, b)))
        }
        Expr::Call(callee, args_ast, opt) => {
            let (cv, recv) = if has_opt_chain(callee) {
                match eval_opt_chain(ctx, env, callee, this_val.clone(), bs.clone())? {
                    Some(pair) => pair,
                    None => return Ok(None),
                }
            } else {
                match callee.as_ref() {
                    Expr::Member(base, prop, _) => {
                        let b = eval_expr(ctx, env, base, this_val.clone(), bs.clone())?;
                        (get_prop(ctx, &b, prop)?, b)
                    }
                    Expr::Index(base, idx, _) => {
                        let b = eval_expr(ctx, env, base, this_val.clone(), bs.clone())?;
                        let k = eval_expr(ctx, env, idx, this_val.clone(), bs.clone())?;
                        (get_prop_val(ctx, &b, &k)?, b)
                    }
                    other => (eval_expr(ctx, env, other, this_val.clone(), bs.clone())?, JsVal::Undef),
                }
            };
            if *opt && matches!(cv, JsVal::Null | JsVal::Undef) { return Ok(None); }
            let args = eval_call_args(ctx, env, args_ast, this_val, bs)?;
            let ret = call_val(ctx, &cv, recv, args)?;
            Ok(Some((ret, JsVal::Undef)))
        }
        other => Ok(Some((eval_expr(ctx, env, other, this_val, bs)?, JsVal::Undef))),
    }
}

fn delete_prop_val(ctx: &mut JsCtx, target: &JsVal, key: &JsVal) -> Result<bool, JsErr> {
    if let JsVal::Proxy(p) = target {
        return proxy_delete(ctx, p, key);
    }
    if let JsVal::Symbol(sid, _) = key {
        match target {
            JsVal::Obj(o) => {
                if o.borrow().frozen { return Ok(false); }
                o.borrow_mut().sym_props.remove(sid);
            }
            JsVal::Arr(a) => { a.borrow_mut().remove_sym(*sid); }
            _ => {}
        }
        return Ok(true);
    }
    let prop = key.to_str_val();
    match target {
        JsVal::Obj(o) => {
            if o.borrow().frozen { return Ok(false); }
            let ds_node = o.borrow().props.get("__madify_dataset_node").map(|v| v.to_num() as usize);
            {
                let mut g = o.borrow_mut();
                g.props.remove(&prop);
                g.getters.remove(&prop);
                g.setters.remove(&prop);
            }
            if let (Some(nid), Some(d)) = (ds_node, &ctx.doc) {
                d.borrow_mut().remove_attr(NodeId(nid), &format!("data-{}", camel_to_kebab(&prop)));
            }
        }
        JsVal::Arr(a) => {
            let mut g = a.borrow_mut();
            if g.frozen { return Ok(false); }
            if let Ok(idx) = prop.parse::<usize>() {
                if idx < g.elems.len() { g.elems[idx] = JsVal::Undef; }
            } else {
                g.remove_prop(&prop);
            }
        }
        JsVal::Node(id) => {
            if let Some(m) = ctx.node_expandos.get_mut(id) { m.remove(&prop); }
        }
        _ => {}
    }
    Ok(true)
}

fn has_prop_val(ctx: &mut JsCtx, target: &JsVal, key: &JsVal) -> Result<bool, JsErr> {
    if let JsVal::Proxy(p) = target {
        return proxy_has(ctx, p, key);
    }
    if let JsVal::Symbol(sid, _) = key {
        return Ok(match target {
            JsVal::Obj(o) => {
                let mut cur = Some(o.clone());
                let mut found = false;
                while let Some(c) = cur {
                    if c.borrow().sym_props.contains_key(sid) { found = true; break; }
                    cur = c.borrow().proto.clone();
                }
                found
            }
            JsVal::Arr(a) => a.borrow().get_sym(*sid).is_some() || ctx.protos.array_proto.borrow().sym_props.contains_key(sid),
            _ => proto_of_val(ctx, target)?.is_some_and(|p| p.borrow().sym_props.contains_key(sid)),
        });
    }
    let prop = key.to_str_val();
    Ok(match target {
        JsVal::Obj(o) => {
            let (is_global, is_doc) = {
                let g = o.borrow();
                (g.props.contains_key("__madify_global"), g.props.contains_key("__madify_doc"))
            };
            if is_global && ctx.global.borrow().has(&prop) { return Ok(true); }
            if is_doc && matches!(prop.as_str(), "title" | "documentElement" | "head" | "body" | "cookie") {
                return Ok(true);
            }
            let mut cur = Some(o.clone());
            let mut found = false;
            while let Some(c) = cur {
                let g = c.borrow();
                if g.props.contains_key(&prop) || g.getters.contains_key(&prop) || g.setters.contains_key(&prop) {
                    found = true; break;
                }
                cur = g.proto.clone();
            }
            found
        }
        JsVal::Node(id) => {
            if !matches!(node_get_prop(ctx, *id, &prop)?, JsVal::Undef) {
                return Ok(true);
            }
            let proto = if ctx.doc.as_ref().is_some_and(|d| d.borrow().elem(*id).is_some()) {
                ctx.protos.html_element_proto.clone()
            } else {
                ctx.protos.node_proto.clone()
            };
            let mut cur = Some(proto);
            let mut found = false;
            while let Some(c) = cur {
                let g = c.borrow();
                if g.props.contains_key(&prop) || g.getters.contains_key(&prop) || g.setters.contains_key(&prop) {
                    found = true; break;
                }
                cur = g.proto.clone();
            }
            found
        }
        JsVal::Arr(a) => {
            prop == "length" || prop.parse::<usize>().is_ok_and(|i| i < a.borrow().elems.len())
                || a.borrow().get_prop(&prop).is_some()
                || ctx.protos.array_proto.borrow().props.contains_key(&prop)
        }
        _ => false,
    })
}

fn private_get(ctx: &mut JsCtx, target: &JsVal, cls_id: u64, name: &str) -> Result<JsVal, JsErr> {
    if let JsVal::Class(cls) = target {
        if cls.id == cls_id {
            if let Some(m) = cls.private_static_methods.get(name) {
                return Ok(JsVal::Func(m.clone()));
            }
            if let Some(v) = cls.statics.borrow().private_slots.as_ref().and_then(|s| s.get(&(cls_id, name.to_string())).cloned()) {
                return Ok(v);
            }
        }
    }
    if let JsVal::Obj(o) = target {
        if let Some(v) = o.borrow().private_slots.as_ref().and_then(|s| s.get(&(cls_id, name.to_string())).cloned()) {
            return Ok(v);
        }
    }
    if let Some(cls) = ctx.active_classes.get(&cls_id).cloned() {
        if let Some(g) = cls.private_getters.get(name).cloned() {
            return call_val(ctx, &JsVal::Func(g), target.clone(), Vec::new());
        }
        if let Some(m) = cls.private_methods.get(name).cloned() {
            return Ok(JsVal::Func(m));
        }
    }
    Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "TypeError", &format!("Cannot read private member {name}"))))
}

fn private_set(ctx: &mut JsCtx, target: &JsVal, cls_id: u64, name: &str, val: JsVal) -> Result<(), JsErr> {
    if let JsVal::Class(cls) = target {
        if cls.id == cls_id {
            cls.statics.borrow_mut().private_slots.get_or_insert_with(HashMap::new).insert((cls_id, name.to_string()), val);
            return Ok(());
        }
    }
    if let Some(cls) = ctx.active_classes.get(&cls_id).cloned() {
        if let Some(s) = cls.private_setters.get(name).cloned() {
            let _ = call_val(ctx, &JsVal::Func(s), target.clone(), vec![val])?;
            return Ok(());
        }
    }
    if let JsVal::Obj(o) = target {
        if o.borrow().private_slots.as_ref().is_some_and(|s| s.contains_key(&(cls_id, name.to_string()))) {
            o.borrow_mut().private_slots.as_mut().unwrap().insert((cls_id, name.to_string()), val);
            return Ok(());
        }
    }
    Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "TypeError", &format!("Cannot write private member {name}"))))
}

fn private_in(ctx: &JsCtx, target: &JsVal, cls_id: u64, name: &str) -> bool {
    if let JsVal::Class(cls) = target {
        if cls.id == cls_id {
            if cls.private_static_methods.contains_key(name) { return true; }
            return cls.statics.borrow().private_slots.as_ref().is_some_and(|s| s.contains_key(&(cls_id, name.to_string())));
        }
    }
    if let JsVal::Obj(o) = target {
        if o.borrow().private_slots.as_ref().is_some_and(|s| s.contains_key(&(cls_id, name.to_string()))) {
            return true;
        }
        if let Some(cls) = ctx.active_classes.get(&cls_id) {
            if cls.private_methods.contains_key(name) || cls.private_getters.contains_key(name) || cls.private_setters.contains_key(name) {
                let mut cur = o.borrow().proto.clone();
                while let Some(p) = cur {
                    if Rc::ptr_eq(&p, &cls.prototype) { return true; }
                    cur = p.borrow().proto.clone();
                }
            }
        }
    }
    false
}

fn check_instanceof(ctx: &mut JsCtx, inst: &JsVal, cls: &JsVal) -> Result<bool, JsErr> {
    if let JsVal::Obj(o) = cls {
        let hi = get_obj_prop_sym(ctx, o, SYM_HAS_INSTANCE, cls.clone())?;
        if matches!(hi, JsVal::Func(_) | JsVal::Class(_)) {
            return Ok(call_val(ctx, &hi, cls.clone(), vec![inst.clone()])?.is_truthy());
        }
    }
    let target_proto = match cls {
        JsVal::Class(target) => {
            if let Some(JsVal::Str(tag)) = target.statics.borrow().props.get("__madify_builtin").cloned() {
                let matched = match (inst, tag.as_str()) {
                    (JsVal::Arr(_), "Array")
                    | (JsVal::Map(_), "Map")
                    | (JsVal::Set(_), "Set")
                    | (JsVal::RegExp(_), "RegExp")
                    | (JsVal::Promise(_), "Promise")
                    | (JsVal::Func(_) | JsVal::Class(_), "Function") => true,
                    (JsVal::Obj(o), t) => {
                        let g = o.borrow();
                        (t == "WeakMap" && g.weak_map.is_some())
                            || (t == "WeakSet" && g.weak_set.is_some())
                            || (t == "DataView" && g.data_view)
                            || g.typed_kind.is_some_and(|k| k.tag() == t)
                    }
                    _ => false,
                };
                if matched { return Ok(true); }
            }
            if let (JsVal::Node(id), Some(JsVal::Str(dom_tag))) = (inst, target.statics.borrow().props.get("__madify_dom_class").cloned()) {
                let matched = match dom_tag.as_str() {
                    "EventTarget" | "Node" => true,
                    "Element" | "HTMLElement" => ctx.doc.as_ref().is_some_and(|d| d.borrow().elem(*id).is_some()),
                    _ => false,
                };
                if matched { return Ok(true); }
            }
            target.prototype.clone()
        }
        JsVal::Func(f) => match f.as_ref() {
            JsFunc::User { is_arrow: false, prototype, .. } => {
                let Some(p) = prototype.borrow().clone() else { return Ok(false) };
                p
            }
            _ => return Ok(false),
        },
        _ => return Ok(false),
    };
    let mut cur = proto_of_val(ctx, inst)?;
    while let Some(p) = cur {
        if Rc::ptr_eq(&p, &target_proto) { return Ok(true); }
        cur = p.borrow().proto.clone();
    }
    if let (JsVal::Obj(o), JsVal::Class(target)) = (inst, cls) {
        if let (Some(JsVal::Str(err_kind)), Some(JsVal::Str(target_kind))) = (
            o.borrow().props.get("__madify_err_kind"),
            target.statics.borrow().props.get("__madify_err_class"),
        ) {
            return Ok(target_kind == "Error" || target_kind == err_kind);
        }
    }
    Ok(false)
}

fn add_vals(ctx: &JsCtx, a: &JsVal, b: &JsVal) -> Result<JsVal, JsErr> {
    if matches!(a, JsVal::Str(_)) || matches!(b, JsVal::Str(_)) {
        return Ok(JsVal::Str(format!("{}{}", a.to_str_val(), b.to_str_val())));
    }
    match (a, b) {
        (JsVal::BigInt(x), JsVal::BigInt(y)) => Ok(JsVal::BigInt(x.wrapping_add(*y))),
        (JsVal::BigInt(_), _) | (_, JsVal::BigInt(_)) => {
            Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "TypeError", "Cannot mix BigInt and other types")))
        }
        _ => Ok(JsVal::Num(a.to_num() + b.to_num())),
    }
}

fn numeric_bin(ctx: &JsCtx, op: &str, a: &JsVal, b: &JsVal) -> Result<JsVal, JsErr> {
    match (a, b) {
        (JsVal::BigInt(x), JsVal::BigInt(y)) => {
            let v = match op {
                "-" => x.wrapping_sub(*y),
                "*" => x.wrapping_mul(*y),
                "/" => {
                    if *y == 0 { return Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "RangeError", "Division by zero"))); }
                    x.wrapping_div(*y)
                }
                "%" => {
                    if *y == 0 { return Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "RangeError", "Division by zero"))); }
                    x.wrapping_rem(*y)
                }
                "**" => {
                    if *y < 0 { return Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "RangeError", "Exponent must be positive"))); }
                    x.wrapping_pow(*y as u32)
                }
                "&" => x & y,
                "|" => x | y,
                "^" => x ^ y,
                "<<" => x.wrapping_shl(*y as u32),
                ">>" => x.wrapping_shr(*y as u32),
                _ => 0,
            };
            Ok(JsVal::BigInt(v))
        }
        (JsVal::BigInt(_), _) | (_, JsVal::BigInt(_)) => {
            Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "TypeError", "Cannot mix BigInt and other types")))
        }
        _ => {
            let (x, y) = (a.to_num(), b.to_num());
            Ok(JsVal::Num(match op {
                "-" => x - y,
                "*" => x * y,
                "/" => x / y,
                "%" => x % y,
                "**" => x.powf(y),
                "&" => (to_i32_wrap(x) & to_i32_wrap(y)) as f64,
                "|" => (to_i32_wrap(x) | to_i32_wrap(y)) as f64,
                "^" => (to_i32_wrap(x) ^ to_i32_wrap(y)) as f64,
                "<<" => (to_i32_wrap(x) << (to_i32_wrap(y) as u32 & 31)) as f64,
                ">>" => (to_i32_wrap(x) >> (to_i32_wrap(y) as u32 & 31)) as f64,
                _ => f64::NAN,
            }))
        }
    }
}

fn assign_target(ctx: &mut JsCtx, env: &EnvRef, lhs: &Expr, val: JsVal, this_val: JsVal, bs: Option<Rc<JsClass>>) -> Result<(), JsErr> {
    match lhs {
        Expr::Ident(n) => env.borrow_mut().set(n, val),
        Expr::Member(b, p, _) => { let bv = eval_expr(ctx, env, b, this_val, bs)?; set_prop(ctx, &bv, p, val) }
        Expr::PrivateMember(b, p, _) => {
            let bv = eval_expr(ctx, env, b, this_val, bs)?;
            let Some(cid) = env.borrow().enclosing_class_id() else {
                return Err(JsErr::Throw(make_error_obj_with_proto(ctx.protos.error_proto.clone(), "SyntaxError", "Private field must be declared in an enclosing class")));
            };
            private_set(ctx, &bv, cid, p, val)
        }
        Expr::Index(b, i, _) => {
            let bv = eval_expr(ctx, env, b, this_val.clone(), bs.clone())?;
            let k = eval_expr(ctx, env, i, this_val, bs)?;
            set_prop_val(ctx, &bv, &k, val)
        }
        Expr::Arr(elems) => {
            let items = iter_to_vec_ctx(ctx, &val)?;
            for (i, el) in elems.iter().enumerate() {
                match el {
                    ArrElem::Hole => {}
                    ArrElem::Spread(target) => {
                        let rest = if i < items.len() { items[i..].to_vec() } else { Vec::new() };
                        assign_target(ctx, env, target, js_arr(rest), this_val.clone(), bs.clone())?;
                    }
                    ArrElem::Val(inner) => {
                        let item = items.get(i).cloned().unwrap_or(JsVal::Undef);
                        if let Expr::Assign(op, tgt, def) = inner {
                            if op == "=" {
                                let v = if matches!(item, JsVal::Undef) { eval_expr(ctx, env, def, this_val.clone(), bs.clone())? } else { item };
                                assign_target(ctx, env, tgt, v, this_val.clone(), bs.clone())?;
                                continue;
                            }
                        }
                        assign_target(ctx, env, inner, item, this_val.clone(), bs.clone())?;
                    }
                }
            }
            Ok(())
        }
        Expr::Obj(props) => {
            let mut used = Vec::new();
            for prop in props {
                match prop {
                    ObjProp::Prop(k, inner) => {
                        used.push(k.clone());
                        let pv = get_prop(ctx, &val, k)?;
                        if let Expr::Assign(op, tgt, def) = inner {
                            if op == "=" {
                                let v = if matches!(pv, JsVal::Undef) { eval_expr(ctx, env, def, this_val.clone(), bs.clone())? } else { pv };
                                assign_target(ctx, env, tgt, v, this_val.clone(), bs.clone())?;
                                continue;
                            }
                        }
                        assign_target(ctx, env, inner, pv, this_val.clone(), bs.clone())?;
                    }
                    ObjProp::Computed(ke, inner) => {
                        let k = eval_expr(ctx, env, ke, this_val.clone(), bs.clone())?;
                        if !matches!(k, JsVal::Symbol(_, _)) { used.push(k.to_str_val()); }
                        let pv = get_prop_val(ctx, &val, &k)?;
                        if let Expr::Assign(op, tgt, def) = inner {
                            if op == "=" {
                                let v = if matches!(pv, JsVal::Undef) { eval_expr(ctx, env, def, this_val.clone(), bs.clone())? } else { pv };
                                assign_target(ctx, env, tgt, v, this_val.clone(), bs.clone())?;
                                continue;
                            }
                        }
                        assign_target(ctx, env, inner, pv, this_val.clone(), bs.clone())?;
                    }
                    ObjProp::Spread(target) => {
                        let ro = make_obj_ctx(ctx);
                        if let JsVal::Obj(o) = &val {
                            let g = o.borrow();
                            for (k, v) in &g.props {
                                if !used.contains(k) && !k.starts_with("__madify_") && !g.non_enum.contains(k) {
                                    ro.borrow_mut().props.insert(k.clone(), v.clone());
                                }
                            }
                        }
                        assign_target(ctx, env, target, JsVal::Obj(ro), this_val.clone(), bs.clone())?;
                    }
                    ObjProp::Getter(..) | ObjProp::Setter(..) | ObjProp::ComputedGetter(..) | ObjProp::ComputedSetter(..) => {}
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn get_obj_prop_sym(ctx: &mut JsCtx, obj: &Rc<RefCell<JsObject>>, sym: u64, _this_val: JsVal) -> Result<JsVal, JsErr> {
    let mut cur = Some(obj.clone());
    while let Some(c) = cur {
        let (val, next) = {
            let g = c.borrow();
            (g.sym_props.get(&sym).cloned(), g.proto.clone())
        };
        if let Some(v) = val { return Ok(v); }
        let _ = ctx;
        cur = next;
    }
    Ok(JsVal::Undef)
}

fn get_obj_prop(ctx: &mut JsCtx, obj: &Rc<RefCell<JsObject>>, prop: &str, this_val: JsVal) -> Result<JsVal, JsErr> {
    let mut cur = Some(obj.clone());
    while let Some(c) = cur {
        let (getter, val, ctor_w, ctor_fn_w, next) = {
            let g = c.borrow();
            (
                g.getters.get(prop).cloned(),
                g.props.get(prop).cloned(),
                if prop == "constructor" { g.ctor_weak.clone() } else { None },
                if prop == "constructor" { g.ctor_fn_weak.clone() } else { None },
                g.proto.clone(),
            )
        };
        if let Some(gt) = getter { return call_val(ctx, &JsVal::Func(gt), this_val, Vec::new()); }
        if let Some(v) = val { return Ok(v); }
        if let Some(cw) = ctor_w.and_then(|w| w.upgrade()) { return Ok(JsVal::Class(cw)); }
        if let Some(fw) = ctor_fn_w.and_then(|w| w.upgrade()) { return Ok(JsVal::Func(fw)); }
        cur = next;
    }
    Ok(JsVal::Undef)
}

fn get_prop_val(ctx: &mut JsCtx, target: &JsVal, key: &JsVal) -> Result<JsVal, JsErr> {
    if let JsVal::Proxy(p) = target {
        return proxy_get(ctx, p, key, target.clone());
    }
    if let JsVal::Symbol(sid, _) = key {
        return match target {
            JsVal::Obj(o) => get_obj_prop_sym(ctx, o, *sid, target.clone()),
            JsVal::Arr(a) => {
                if let Some(v) = a.borrow().get_sym(*sid).cloned() { return Ok(v); }
                let ap = ctx.protos.array_proto.clone();
                get_obj_prop_sym(ctx, &ap, *sid, target.clone())
            }
            _ => {
                if let Some(p) = proto_of_val(ctx, target)? {
                    get_obj_prop_sym(ctx, &p, *sid, target.clone())
                } else { Ok(JsVal::Undef) }
            }
        };
    }
    get_prop(ctx, target, &key.to_str_val())
}

fn set_prop_val(ctx: &mut JsCtx, target: &JsVal, key: &JsVal, val: JsVal) -> Result<(), JsErr> {
    if let JsVal::Proxy(p) = target {
        let _ = proxy_set(ctx, p, key, val, target.clone())?;
        return Ok(());
    }
    if let JsVal::Symbol(sid, _) = key {
        match target {
            JsVal::Obj(o) => {
                if !o.borrow().frozen { o.borrow_mut().sym_props.insert(*sid, val); }
            }
            JsVal::Arr(a) => a.borrow_mut().set_sym(*sid, val),
            _ => {}
        }
        return Ok(());
    }
    set_prop(ctx, target, &key.to_str_val(), val)
}

fn get_prop(ctx: &mut JsCtx, target: &JsVal, prop: &str) -> Result<JsVal, JsErr> {
    match target {
        JsVal::Proxy(p) => proxy_get(ctx, p, &JsVal::Str(prop.to_string()), target.clone()),
        JsVal::Obj(o) => {
            let extra_doc = o.borrow().extra_doc.clone();
            if let Some((doc_rc, nid)) = extra_doc {
                let v = extra_doc_get_prop(ctx, &doc_rc, nid, prop);
                if !matches!(v, JsVal::Undef) { return Ok(v); }
            }
            let is_doc = o.borrow().props.contains_key("__madify_doc");
            let is_global = o.borrow().props.contains_key("__madify_global");
            if is_global {
                let gv = ctx.global.borrow().get(prop);
                if let Some(v) = gv { return Ok(v); }
            }
            if is_doc {
                match prop {
                    "title" => return Ok(JsVal::Str(ctx.doc.as_ref().map(|d| d.borrow().title()).unwrap_or_default())),
                    "documentElement" => return Ok(ctx.doc.as_ref().and_then(|d| d.borrow().document_element()).map(JsVal::Node).unwrap_or(JsVal::Null)),
                    "head" => return Ok(ctx.doc.as_ref().and_then(|d| d.borrow().head()).map(JsVal::Node).unwrap_or(JsVal::Null)),
                    "body" => return Ok(ctx.doc.as_ref().and_then(|d| d.borrow().body()).map(JsVal::Node).unwrap_or(JsVal::Null)),
                    "cookie" => return Ok(JsVal::Str(ctx.jar.as_ref().map(|j| j.header_for_js(&ctx.page_url)).unwrap_or_default())),
                    _ => {}
                }
            }
            let view = {
                let g = o.borrow();
                g.typed_kind.zip(g.buffer.clone()).zip(g.byte_view)
            };
            if let Some(((kind, buf), (off, byte_len))) = view {
                if let Ok(idx) = prop.parse::<usize>() {
                    let elem_len = byte_len / kind.elem_size();
                    return Ok(if idx < elem_len {
                        kind.read(&buf.borrow(), off + idx * kind.elem_size()).map(JsVal::Num).unwrap_or(JsVal::Undef)
                    } else {
                        JsVal::Undef
                    });
                }
            }
            get_obj_prop(ctx, o, prop, target.clone())
        }
        JsVal::Func(f) => {
            if prop == "prototype" {
                if let JsFunc::User { is_arrow: false, prototype, .. } = f.as_ref() {
                    let mut pg = prototype.borrow_mut();
                    let p = pg.get_or_insert_with(|| {
                        let o = JsObject::with_proto(ctx.protos.object_proto.clone());
                        o.borrow_mut().ctor_fn_weak = Some(Rc::downgrade(f));
                        o
                    });
                    return Ok(JsVal::Obj(p.clone()));
                }
                return Ok(JsVal::Undef);
            }
            if let JsFunc::User { own, .. } = f.as_ref() {
                let own_opt = own.borrow().clone();
                if let Some(own_obj) = own_opt {
                    let v = get_obj_prop(ctx, &own_obj, prop, target.clone())?;
                    if !matches!(v, JsVal::Undef) { return Ok(v); }
                }
            }
            match prop {
                "length" => {
                    let n = match f.as_ref() {
                        JsFunc::User { params, .. } => params.iter().take_while(|p| !p.rest && p.default.is_none()).count(),
                        JsFunc::Native(_) => 0,
                    };
                    Ok(JsVal::Num(n as f64))
                }
                "name" => {
                    let n = match f.as_ref() {
                        JsFunc::User { name, .. } => name.clone(),
                        JsFunc::Native(_) => String::new(),
                    };
                    Ok(JsVal::Str(n))
                }
                _ => {
                    let fp = ctx.protos.function_proto.clone();
                    get_obj_prop(ctx, &fp, prop, target.clone())
                }
            }
        }
        JsVal::Class(cls) => {
            if prop == "prototype" { return Ok(JsVal::Obj(cls.prototype.clone())); }
            if prop == "name" { return Ok(JsVal::Str(cls.name.clone())); }
            get_obj_prop(ctx, &cls.statics, prop, target.clone())
        }
        JsVal::Node(id) => {
            let v = node_get_prop(ctx, *id, prop)?;
            if !matches!(v, JsVal::Undef) { return Ok(v); }
            let proto = if ctx.doc.as_ref().is_some_and(|d| d.borrow().elem(*id).is_some()) {
                ctx.protos.html_element_proto.clone()
            } else {
                ctx.protos.node_proto.clone()
            };
            get_obj_prop(ctx, &proto, prop, target.clone())
        }
        JsVal::Promise(_) => {
            let pp = ctx.protos.promise_proto.clone();
            get_obj_prop(ctx, &pp, prop, target.clone())
        }
        JsVal::RegExp(r) => match prop {
            "source" => Ok(JsVal::Str(r.borrow().inner.pattern.clone())),
            "flags" => Ok(JsVal::Str(r.borrow().inner.flags.as_string())),
            "global" => Ok(JsVal::Bool(r.borrow().inner.flags.global)),
            "ignoreCase" => Ok(JsVal::Bool(r.borrow().inner.flags.ignore_case)),
            "multiline" => Ok(JsVal::Bool(r.borrow().inner.flags.multiline)),
            "dotAll" => Ok(JsVal::Bool(r.borrow().inner.flags.dot_all)),
            "sticky" => Ok(JsVal::Bool(r.borrow().inner.flags.sticky)),
            "lastIndex" => Ok(JsVal::Num(r.borrow().last_index as f64)),
            _ => {
                let rp = ctx.protos.regexp_proto.clone();
                get_obj_prop(ctx, &rp, prop, target.clone())
            }
        },
        JsVal::Map(_) => {
            let mp = ctx.protos.map_proto.clone();
            get_obj_prop(ctx, &mp, prop, target.clone())
        }
        JsVal::Set(_) => {
            let sp = ctx.protos.set_proto.clone();
            get_obj_prop(ctx, &sp, prop, target.clone())
        }
        JsVal::Arr(arr) => {
            if prop == "length" { return Ok(JsVal::Num(arr.borrow().elems.len() as f64)); }
            if let Ok(idx) = prop.parse::<usize>() {
                if let Some(v) = arr.borrow().elems.get(idx).cloned() { return Ok(v); }
            }
            if let Some(v) = arr.borrow().get_prop(prop).cloned() { return Ok(v); }
            let ap = ctx.protos.array_proto.clone();
            get_obj_prop(ctx, &ap, prop, target.clone())
        }
        JsVal::Str(s) => {
            if prop == "length" { return Ok(JsVal::Num(s.chars().count() as f64)); }
            if let Ok(idx) = prop.parse::<usize>() {
                if let Some(c) = s.chars().nth(idx) { return Ok(JsVal::Str(c.to_string())); }
            }
            let sp = ctx.protos.string_proto.clone();
            get_obj_prop(ctx, &sp, prop, target.clone())
        }
        JsVal::Num(_) => {
            let np = ctx.protos.number_proto.clone();
            get_obj_prop(ctx, &np, prop, target.clone())
        }
        JsVal::Bool(_) => {
            let bp = ctx.protos.boolean_proto.clone();
            get_obj_prop(ctx, &bp, prop, target.clone())
        }
        JsVal::BigInt(_) => {
            let bip = ctx.protos.bigint_proto.clone();
            get_obj_prop(ctx, &bip, prop, target.clone())
        }
        JsVal::Symbol(_, desc) => {
            if prop == "description" { return Ok(desc.clone().map(JsVal::Str).unwrap_or(JsVal::Undef)); }
            let syp = ctx.protos.symbol_proto.clone();
            get_obj_prop(ctx, &syp, prop, target.clone())
        }
        _ => Ok(JsVal::Undef),
    }
}

fn norm_idx(i: i64, len: i64) -> usize {
    if i < 0 { (len + i).max(0) as usize } else { i.min(len) as usize }
}

fn media_effective_src(db: &Document, id: NodeId) -> String {
    if let Some(s) = db.get_attr(id, "src").filter(|s| !s.is_empty()) {
        return s.to_string();
    }
    for cid in db.iter_elements(id) {
        if db.elem(cid).is_some_and(|e| e.tag == "source") {
            if let Some(s) = db.get_attr(cid, "src").filter(|s| !s.is_empty()) {
                return s.to_string();
            }
        }
    }
    String::new()
}

fn select_options(db: &Document, id: NodeId) -> Vec<NodeId> {
    db.iter_elements(id)
        .into_iter()
        .filter(|&oid| db.elem(oid).is_some_and(|e| e.tag == "option"))
        .collect()
}

fn option_effective_value(db: &Document, oid: NodeId) -> String {
    db.get_attr(oid, "value")
        .map(String::from)
        .unwrap_or_else(|| db.text_content(oid).trim().to_string())
}

fn media_can_play_type(mime: &str) -> &'static str {
    let m = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match m.as_str() {
        "video/mp4" | "video/webm" | "audio/mpeg" | "audio/mp4" | "audio/ogg" | "audio/wav" | "audio/webm" => "probably",
        s if s.starts_with("video/") || s.starts_with("audio/") => "maybe",
        _ => "",
    }
}

fn node_get_prop(ctx: &JsCtx, id: NodeId, prop: &str) -> Result<JsVal, JsErr> {
    let doc = ctx.doc.as_ref().ok_or("no document")?;
    let tag_lower = doc.borrow().elem(id).map(|e| e.tag.clone());
    if tag_lower.as_deref() == Some("canvas") {
        match prop {
            "width" => {
                let w = doc.borrow().canvases.get(&id).map(|b| b.width)
                    .or_else(|| doc.borrow().get_attr(id, "width").and_then(|s| s.parse::<u32>().ok()))
                    .unwrap_or(300);
                return Ok(JsVal::Num(w as f64));
            }
            "height" => {
                let h = doc.borrow().canvases.get(&id).map(|b| b.height)
                    .or_else(|| doc.borrow().get_attr(id, "height").and_then(|s| s.parse::<u32>().ok()))
                    .unwrap_or(150);
                return Ok(JsVal::Num(h as f64));
            }
            "getContext" => return Ok(nf(move |c, _, a| {
                let kind = a.first().map(JsVal::to_str_val).unwrap_or_default();
                if kind == "2d" {
                    Ok(make_canvas_2d_ctx(c, id))
                } else {
                    Ok(JsVal::Null)
                }
            })),
            "toDataURL" => return Ok(nf(move |c, _, _| {
                let Some(d) = &c.doc else { return Ok(JsVal::Str("data:,".into())) };
                let mut db = d.borrow_mut();
                let buf = ensure_canvas_buf(&mut db, id);
                Ok(JsVal::Str(encode_canvas_png_data_url(buf)))
            })),
            _ => {}
        }
    }
    if tag_lower.as_deref() == Some("form") {
        match prop {
            "submit" => return Ok(nf(move |c, _, _| {
                c.out_actions.push(OutAction::SubmitForm(id));
                Ok(JsVal::Undef)
            })),
            "requestSubmit" => return Ok(nf(move |c, _, a| {
                let ev = JsObject::with_proto(c.protos.event_proto.clone());
                {
                    let mut ep = ev.borrow_mut();
                    ep.props.insert("type".into(), JsVal::Str("submit".into()));
                    ep.props.insert("bubbles".into(), JsVal::Bool(true));
                    ep.props.insert("cancelable".into(), JsVal::Bool(true));
                    ep.props.insert("defaultPrevented".into(), JsVal::Bool(false));
                    ep.props.insert("eventPhase".into(), JsVal::Num(0.0));
                    if let Some(sub) = a.first().filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)) {
                        ep.props.insert("submitter".into(), sub.clone());
                    }
                }
                dispatch_node_event_obj(c, id, &ev);
                if !c.ev_prevent {
                    c.out_actions.push(OutAction::SubmitForm(id));
                }
                Ok(JsVal::Undef)
            })),
            "reset" => return Ok(nf(move |c, _, _| {
                if let Some(d) = &c.doc {
                    let mut db = d.borrow_mut();
                    let elems = db.iter_elements(id);
                    let mut resets: Vec<(NodeId, String, Option<bool>)> = Vec::new();
                    for eid in elems {
                        let Some(tag) = db.elem(eid).map(|e| e.tag.clone()) else { continue };
                        match tag.as_str() {
                            "input" => {
                                let val = db.get_attr(eid, "value").unwrap_or("").to_string();
                                let chk = db.get_attr(eid, "checked").is_some();
                                resets.push((eid, val, Some(chk)));
                            }
                            "textarea" => {
                                let val = db.text_content(eid);
                                resets.push((eid, val, None));
                            }
                            "select" => {
                                let opts = select_options(&db, eid);
                                let mut picked = None;
                                let mut first_enabled = None;
                                for oid in opts {
                                    let is_sel = db.get_attr(oid, "selected").is_some();
                                    let is_dis = db.get_attr(oid, "disabled").is_some();
                                    if is_sel { picked = Some(option_effective_value(&db, oid)); }
                                    if first_enabled.is_none() && !is_dis { first_enabled = Some(option_effective_value(&db, oid)); }
                                }
                                resets.push((eid, picked.or(first_enabled).unwrap_or_default(), None));
                            }
                            _ => {}
                        }
                    }
                    if !resets.is_empty() {
                        for (eid, val, chk) in resets {
                            if let Some(e) = db.elem_mut(eid) {
                                e.value = val;
                                if let Some(b) = chk { e.checked = b; }
                            }
                        }
                        db.mutation_ver = db.mutation_ver.wrapping_add(1);
                    }
                }
                Ok(JsVal::Undef)
            })),
            _ => {}
        }
    }
    if tag_lower.as_deref() == Some("img") {
        let img_sz = || -> Option<(i32, i32)> {
            let raw = doc.borrow().get_attr(id, "src").map(String::from)?;
            if raw.is_empty() { return None; }
            let b = ctx.layout_bridge.as_ref()?.borrow();
            b.image_sizes.get(&raw).copied().or_else(|| {
                let resolved = ParsedUrl::parse(&ctx.page_url).and_then(|u| u.resolve(&raw)).map(|u| u.raw)?;
                b.image_sizes.get(&resolved).copied()
            })
        };
        match prop {
            "naturalWidth" => return Ok(JsVal::Num(img_sz().map_or(0, |(w, _)| w) as f64)),
            "naturalHeight" => return Ok(JsVal::Num(img_sz().map_or(0, |(_, h)| h) as f64)),
            "complete" => {
                let has_src = doc.borrow().get_attr(id, "src").is_some_and(|s| !s.is_empty());
                return Ok(JsVal::Bool(!has_src || img_sz().is_some_and(|(w, h)| w > 0 && h > 0)));
            }
            _ => {}
        }
    }
    if matches!(tag_lower.as_deref(), Some("input" | "textarea")) {
        let cur_sel = || -> (usize, usize) {
            let len = doc.borrow().elem(id).map(|e| e.value.chars().count()).unwrap_or(0);
            let raw = ctx.layout_bridge.as_ref()
                .and_then(|b| b.borrow().input_selection.get(&id).copied())
                .or_else(|| ctx.input_selection_fallback.get(&id).copied())
                .unwrap_or((len, len));
            let s = raw.0.min(len);
            let e = raw.1.min(len).max(s);
            (s, e)
        };
        match prop {
            "selectionStart" => return Ok(JsVal::Num(cur_sel().0 as f64)),
            "selectionEnd" => return Ok(JsVal::Num(cur_sel().1 as f64)),
            "setSelectionRange" => return Ok(nf(move |c, _, a| {
                let len = c.doc.as_ref().and_then(|d| d.borrow().elem(id).map(|e| e.value.chars().count())).unwrap_or(0);
                let raw_s = a.first().map_or(0.0, JsVal::to_num);
                let raw_e = a.get(1).map_or(raw_s, JsVal::to_num);
                let s = if raw_s.is_finite() { (raw_s.max(0.0) as usize).min(len) } else { 0 };
                let e = if raw_e.is_finite() { (raw_e.max(0.0) as usize).min(len) } else { len };
                let (s, e) = if s > e { (e, e) } else { (s, e) };
                if let Some(b) = &c.layout_bridge {
                    b.borrow_mut().input_selection.insert(id, (s, e));
                } else {
                    c.input_selection_fallback.insert(id, (s, e));
                }
                Ok(JsVal::Undef)
            })),
            _ => {}
        }
    }
    if tag_lower.as_deref() == Some("label") {
        match prop {
            "htmlFor" => return Ok(JsVal::Str(doc.borrow().get_attr(id, "for").unwrap_or("").into())),
            "control" => {
                let db = doc.borrow();
                if let Some(for_id) = db.get_attr(id, "for").filter(|s| !s.is_empty()) {
                    return Ok(db.get_element_by_id(for_id).map(JsVal::Node).unwrap_or(JsVal::Null));
                }
                let ctrl = db.iter_elements(id).into_iter().find(|&cid| {
                    cid != id && db.elem(cid).is_some_and(|e| matches!(e.tag.as_str(), "input" | "textarea" | "select" | "button"))
                });
                return Ok(ctrl.map(JsVal::Node).unwrap_or(JsVal::Null));
            }
            _ => {}
        }
    }
    if tag_lower.as_deref() == Some("select") {
        match prop {
            "options" => {
                let opts = select_options(&doc.borrow(), id).into_iter().map(JsVal::Node).collect();
                return Ok(js_arr(opts));
            }
            "selectedIndex" => {
                let db = doc.borrow();
                let opts = select_options(&db, id);
                let cur_val = db.elem(id).map(|e| e.value.as_str()).unwrap_or("");
                let idx = if !cur_val.is_empty() {
                    opts.iter().position(|&oid| option_effective_value(&db, oid) == cur_val).map(|i| i as i32).unwrap_or(-1)
                } else if let Some(i) = opts.iter().rposition(|&oid| db.get_attr(oid, "selected").is_some()) {
                    i as i32
                } else if !opts.is_empty() {
                    0
                } else {
                    -1
                };
                return Ok(JsVal::Num(idx as f64));
            }
            _ => {}
        }
    }
    if matches!(tag_lower.as_deref(), Some("video" | "audio")) {
        let snap = ctx.media_states.borrow().get(&id).cloned().unwrap_or(MediaStateSnapshot {
            paused: true,
            volume: 1.0,
            playback_rate: 1.0,
            ..MediaStateSnapshot::default()
        });
        match prop {
            "currentTime" => return Ok(JsVal::Num(snap.current_time)),
            "duration" => return Ok(JsVal::Num(snap.duration)),
            "paused" => return Ok(JsVal::Bool(snap.paused)),
            "ended" => return Ok(JsVal::Bool(snap.ended)),
            "muted" => return Ok(JsVal::Bool(snap.muted)),
            "volume" => return Ok(JsVal::Num(snap.volume as f64)),
            "playbackRate" => return Ok(JsVal::Num(snap.playback_rate as f64)),
            "videoWidth" => return Ok(JsVal::Num(snap.video_width as f64)),
            "videoHeight" => return Ok(JsVal::Num(snap.video_height as f64)),
            "currentSrc" => return Ok(JsVal::Str(media_effective_src(&doc.borrow(), id))),
            "readyState" => {
                let src_present = !media_effective_src(&doc.borrow(), id).is_empty();
                let rs = if snap.duration > 0.0 { 4.0 } else if src_present { 1.0 } else { 0.0 };
                return Ok(JsVal::Num(rs));
            }
            "networkState" => {
                let src_present = !media_effective_src(&doc.borrow(), id).is_empty();
                return Ok(JsVal::Num(if src_present { 1.0 } else { 0.0 }));
            }
            "loop" | "autoplay" | "controls" => {
                return Ok(JsVal::Bool(doc.borrow().get_attr(id, prop).is_some()));
            }
            "canPlayType" => return Ok(nf(|_, _, a| {
                let mime = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(JsVal::Str(media_can_play_type(&mime).into()))
            })),
            "play" => return Ok(nf(move |c, _, _| {
                let src = c.doc.as_ref().map(|d| media_effective_src(&d.borrow(), id)).unwrap_or_default();
                {
                    let mut ms = c.media_states.borrow_mut();
                    let entry = ms.entry(id).or_insert_with(|| MediaStateSnapshot { volume: 1.0, playback_rate: 1.0, ..Default::default() });
                    entry.paused = false;
                }
                c.out_media_cmds.push(OutMediaCmd::Play(id, src));
                let p = c.new_promise();
                c.resolve_promise(&p, JsVal::Undef);
                Ok(JsVal::Promise(p))
            })),
            "pause" => return Ok(nf(move |c, _, _| {
                c.media_states.borrow_mut().entry(id).or_insert_with(|| MediaStateSnapshot { volume: 1.0, playback_rate: 1.0, ..Default::default() }).paused = true;
                c.out_media_cmds.push(OutMediaCmd::Pause(id));
                Ok(JsVal::Undef)
            })),
            "load" => return Ok(nf(move |c, _, _| {
                let src = c.doc.as_ref().map(|d| media_effective_src(&d.borrow(), id)).unwrap_or_default();
                {
                    let mut ms = c.media_states.borrow_mut();
                    let entry = ms.entry(id).or_insert_with(|| MediaStateSnapshot { paused: true, volume: 1.0, playback_rate: 1.0, ..Default::default() });
                    entry.current_time = 0.0;
                    entry.ended = false;
                }
                c.out_media_cmds.push(OutMediaCmd::Reload(id, src));
                Ok(JsVal::Undef)
            })),
            "requestPictureInPicture" => return Ok(nf(move |c, _, _| {
                c.pip_el = Some(id);
                c.out_media_cmds.push(OutMediaCmd::RequestPip(id));
                let p = c.new_promise();
                c.resolve_promise(&p, JsVal::Obj(JsObject::with_proto(c.protos.object_proto.clone())));
                Ok(JsVal::Promise(p))
            })),
            _ => {}
        }
    }
    Ok(match prop {
        "textContent" | "innerText" => JsVal::Str(doc.borrow().text_content(id)),
        "nodeValue" => {
            doc.borrow().nodes.get(id.0).and_then(|n| match &n.kind {
                NodeKind::Text(t) | NodeKind::Comment(t) => Some(JsVal::Str(t.clone())),
                _ => None,
            }).unwrap_or(JsVal::Null)
        }
        "namespaceURI" => {
            doc.borrow().elem(id)
                .and_then(|e| e.ns.clone())
                .map(JsVal::Str)
                .unwrap_or_else(|| if doc.borrow().elem(id).is_some() { JsVal::Str("http://www.w3.org/1999/xhtml".into()) } else { JsVal::Null })
        }
        "shadowRoot" => {
            match doc.borrow().shadow_root_of(id) {
                Some((sr_id, true)) => JsVal::Node(sr_id),
                _ => JsVal::Null,
            }
        }
        "host" => {
            match doc.borrow().nodes.get(id.0).map(|n| &n.kind) {
                Some(NodeKind::ShadowRoot { host, .. }) => JsVal::Node(*host),
                _ => JsVal::Undef,
            }
        }
        "attachShadow" => nf(move |c, _, a| {
            let mode = match a.first() {
                Some(JsVal::Obj(o)) => o.borrow().props.get("mode").map(JsVal::to_str_val).unwrap_or_else(|| "open".into()),
                _ => return Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "TypeError", "attachShadow requires an init dictionary"))),
            };
            let open = mode == "open";
            let Some(d) = &c.doc else { return Ok(JsVal::Null) };
            match d.borrow_mut().attach_shadow(id, open) {
                Some(sr_id) => Ok(JsVal::Node(sr_id)),
                None => Err(JsErr::Throw(make_error_obj_with_proto(c.protos.error_proto.clone(), "NotSupportedError", "Shadow root cannot be attached"))),
            }
        }),
        "requestFullscreen" => nf(move |c, _, _| {
            c.fullscreen_el = Some(id);
            c.out_media_cmds.push(OutMediaCmd::RequestFullscreen(id));
            let p = c.new_promise();
            c.resolve_promise(&p, JsVal::Undef);
            Ok(JsVal::Promise(p))
        }),
        "getBoundingClientRect" => nf(move |c, _, _| {
            let (x, y, w, h) = c.layout_bridge.as_ref().map(|b_rc| {
                let b = b_rc.borrow();
                b.node_rects.get(&id).map_or((0.0, 0.0, 0.0, 0.0), |r| ((r.x - b.scroll_x) as f64, (r.y - b.scroll_y) as f64, r.w as f64, r.h as f64))
            }).unwrap_or((0.0, 0.0, 0.0, 0.0));
            Ok(make_dom_rect(&c.protos.object_proto, x, y, w, h))
        }),
        "offsetWidth" | "clientWidth" => {
            let w = ctx.layout_bridge.as_ref().and_then(|b| b.borrow().node_rects.get(&id).map(|r| r.w.round() as f64)).unwrap_or(0.0);
            JsVal::Num(w)
        }
        "offsetHeight" | "clientHeight" => {
            let h = ctx.layout_bridge.as_ref().and_then(|b| b.borrow().node_rects.get(&id).map(|r| r.h.round() as f64)).unwrap_or(0.0);
            JsVal::Num(h)
        }
        "offsetLeft" => {
            let x = ctx.layout_bridge.as_ref().and_then(|b| b.borrow().node_rects.get(&id).map(|r| r.x.round() as f64)).unwrap_or(0.0);
            JsVal::Num(x)
        }
        "offsetTop" => {
            let y = ctx.layout_bridge.as_ref().and_then(|b| b.borrow().node_rects.get(&id).map(|r| r.y.round() as f64)).unwrap_or(0.0);
            JsVal::Num(y)
        }
        "scrollWidth" => {
            let w = ctx.layout_bridge.as_ref().map(|b| {
                let br = b.borrow();
                br.node_rects.get(&id).map_or(br.total_w as f64, |r| r.w.round() as f64)
            }).unwrap_or(0.0);
            JsVal::Num(w)
        }
        "scrollHeight" => {
            let h = ctx.layout_bridge.as_ref().map(|b| {
                let br = b.borrow();
                br.node_rects.get(&id).map_or(br.total_h as f64, |r| r.h.round() as f64)
            }).unwrap_or(0.0);
            JsVal::Num(h)
        }
        "scrollTop" => JsVal::Num(ctx.layout_bridge.as_ref().map_or(0.0, |b| b.borrow().scroll_y as f64)),
        "scrollLeft" => JsVal::Num(ctx.layout_bridge.as_ref().map_or(0.0, |b| b.borrow().scroll_x as f64)),
        "innerHTML" => JsVal::Str(doc.borrow().inner_html(id)),
        "outerHTML" => JsVal::Str(doc.borrow().outer_html(id)),
        "value" => JsVal::Str(doc.borrow().elem(id).map(|e| e.value.clone()).unwrap_or_default()),
        "checked" => JsVal::Bool(doc.borrow().elem(id).is_some_and(|e| e.checked)),
        "disabled" => JsVal::Bool(doc.borrow().get_attr(id, "disabled").is_some()),
        "href" => JsVal::Str(doc.borrow().get_attr(id, "href").unwrap_or("").into()),
        "src" => JsVal::Str(doc.borrow().get_attr(id, "src").unwrap_or("").into()),
        "name" => JsVal::Str(doc.borrow().get_attr(id, "name").unwrap_or("").into()),
        "type" => JsVal::Str(doc.borrow().get_attr(id, "type").unwrap_or("").into()),
        "id" => JsVal::Str(doc.borrow().get_attr(id, "id").unwrap_or("").into()),
        "className" => JsVal::Str(doc.borrow().get_attr(id, "class").unwrap_or("").into()),
        "tagName" => JsVal::Str(doc.borrow().elem(id).map(|e| e.tag.to_ascii_uppercase()).unwrap_or_default()),
        "nodeType" => {
            let nt = doc.borrow().nodes.get(id.0).map(|n| match &n.kind {
                NodeKind::Document => 9,
                NodeKind::Fragment | NodeKind::ShadowRoot { .. } => 11,
                NodeKind::Element(_) => 1,
                NodeKind::Text(_) => 3,
                NodeKind::Comment(_) => 8,
            }).unwrap_or(0);
            JsVal::Num(nt as f64)
        }
        "nodeName" => {
            let nn = doc.borrow().nodes.get(id.0).map(|n| match &n.kind {
                NodeKind::Document => "#document".to_string(),
                NodeKind::Fragment | NodeKind::ShadowRoot { .. } => "#document-fragment".to_string(),
                NodeKind::Element(e) => e.tag.to_ascii_uppercase(),
                NodeKind::Text(_) => "#text".to_string(),
                NodeKind::Comment(_) => "#comment".to_string(),
            }).unwrap_or_default();
            JsVal::Str(nn)
        }
        "parentNode" => doc.borrow().parent_of(id).map(JsVal::Node).unwrap_or(JsVal::Null),
        "parentElement" => {
            let db = doc.borrow();
            match db.parent_of(id) {
                Some(pid) if matches!(db.nodes.get(pid.0).map(|n| &n.kind), Some(NodeKind::Element(_))) => JsVal::Node(pid),
                _ => JsVal::Null,
            }
        },
        "localName" => JsVal::Str(doc.borrow().elem(id).map(|e| e.tag.clone()).unwrap_or_default()),
        "childElementCount" => JsVal::Num(doc.borrow().element_children_of(id).len() as f64),
        "isConnected" => JsVal::Bool(is_node_connected(&doc.borrow(), id)),
        "ownerDocument" => ctx.global.borrow().get("document").unwrap_or(JsVal::Null),
        "getRootNode" => nf(move |c, _, _| {
            let Some(d) = &c.doc else { return Ok(JsVal::Node(id)) };
            let db = d.borrow();
            let mut cur = id;
            let mut guard = 0usize;
            while guard < 512 {
                guard += 1;
                match db.parent_of(cur) {
                    Some(p) => cur = p,
                    None => break,
                }
            }
            if cur == db.root {
                Ok(c.global.borrow().get("document").unwrap_or(JsVal::Node(cur)))
            } else {
                Ok(JsVal::Node(cur))
            }
        }),
        "contains" => nf(move |c, _, a| {
            let Some(JsVal::Node(other)) = a.first() else { return Ok(JsVal::Bool(false)) };
            Ok(JsVal::Bool(c.doc.as_ref().is_some_and(|d| is_node_descendant_or_self(&d.borrow(), id, *other))))
        }),
        "isEqualNode" => nf(move |c, _, a| {
            let Some(JsVal::Node(other)) = a.first() else { return Ok(JsVal::Bool(false)) };
            if *other == id { return Ok(JsVal::Bool(true)); }
            Ok(JsVal::Bool(c.doc.as_ref().is_some_and(|d| {
                let db = d.borrow();
                db.outer_html(id) == db.outer_html(*other)
            })))
        }),
        "getAttributeNames" => nf(move |c, _, _| {
            let names = c.doc.as_ref()
                .and_then(|d| d.borrow().elem(id).map(|e| e.attrs.iter().map(|(k, _)| JsVal::Str(k.clone())).collect()))
                .unwrap_or_default();
            Ok(js_arr(names))
        }),
        "toggleAttribute" => nf(move |c, _, a| {
            let Some(name) = a.first().map(JsVal::to_str_val) else { return Ok(JsVal::Bool(false)) };
            let Some(d) = &c.doc else { return Ok(JsVal::Bool(false)) };
            let has = d.borrow().get_attr(id, &name).is_some();
            let target = match a.get(1).filter(|v| !matches!(v, JsVal::Undef)) {
                Some(f) => f.is_truthy(),
                None => !has,
            };
            if target {
                if !has { d.borrow_mut().set_attr(id, &name, ""); }
            } else if has {
                d.borrow_mut().remove_attr(id, &name);
            }
            Ok(JsVal::Bool(target))
        }),
        "getElementsByTagName" => nf(move |c, _, a| {
            let tag = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let list = c.doc.as_ref().map(|d| d.borrow().get_elements_by_tag_name(id, &tag).into_iter().map(JsVal::Node).collect()).unwrap_or_default();
            Ok(js_arr(list))
        }),
        "getElementsByClassName" => nf(move |c, _, a| {
            let cls = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let list = c.doc.as_ref().map(|d| d.borrow().get_elements_by_class_name(id, &cls).into_iter().map(JsVal::Node).collect()).unwrap_or_default();
            Ok(js_arr(list))
        }),
        "append" => nf(move |c, _, a| {
            let Some(d) = c.doc.clone() else { return Ok(JsVal::Undef) };
            for arg in a {
                let child = match arg {
                    JsVal::Node(nid) => nid,
                    other => d.borrow_mut().create_text(&other.to_str_val()),
                };
                d.borrow_mut().append_child(id, child);
                notify_custom_elem_connected(c, child);
            }
            Ok(JsVal::Undef)
        }),
        "prepend" => nf(move |c, _, a| {
            let Some(d) = c.doc.clone() else { return Ok(JsVal::Undef) };
            let first = d.borrow().children_of(id).first().copied();
            for arg in a {
                let child = match arg {
                    JsVal::Node(nid) => nid,
                    other => d.borrow_mut().create_text(&other.to_str_val()),
                };
                d.borrow_mut().insert_before(id, child, first);
                notify_custom_elem_connected(c, child);
            }
            Ok(JsVal::Undef)
        }),
        "replaceChildren" => nf(move |c, _, a| {
            let Some(d) = c.doc.clone() else { return Ok(JsVal::Undef) };
            let old = d.borrow().children_of(id);
            for ch in old { notify_custom_elem_disconnected(c, ch); }
            d.borrow_mut().clear_children(id);
            for arg in a {
                let child = match arg {
                    JsVal::Node(nid) => nid,
                    other => d.borrow_mut().create_text(&other.to_str_val()),
                };
                d.borrow_mut().append_child(id, child);
                notify_custom_elem_connected(c, child);
            }
            Ok(JsVal::Undef)
        }),
        "before" => nf(move |c, _, a| {
            let Some(d) = c.doc.clone() else { return Ok(JsVal::Undef) };
            let Some(parent) = d.borrow().parent_of(id) else { return Ok(JsVal::Undef) };
            for arg in a {
                let child = match arg {
                    JsVal::Node(nid) => nid,
                    other => d.borrow_mut().create_text(&other.to_str_val()),
                };
                d.borrow_mut().insert_before(parent, child, Some(id));
                notify_custom_elem_connected(c, child);
            }
            Ok(JsVal::Undef)
        }),
        "after" => nf(move |c, _, a| {
            let Some(d) = c.doc.clone() else { return Ok(JsVal::Undef) };
            let (Some(parent), next) = (d.borrow().parent_of(id), d.borrow().next_sibling(id)) else { return Ok(JsVal::Undef) };
            for arg in a {
                let child = match arg {
                    JsVal::Node(nid) => nid,
                    other => d.borrow_mut().create_text(&other.to_str_val()),
                };
                d.borrow_mut().insert_before(parent, child, next);
                notify_custom_elem_connected(c, child);
            }
            Ok(JsVal::Undef)
        }),
        "replaceWith" => nf(move |c, _, a| {
            let Some(d) = c.doc.clone() else { return Ok(JsVal::Undef) };
            let Some(parent) = d.borrow().parent_of(id) else { return Ok(JsVal::Undef) };
            for arg in a {
                let child = match arg {
                    JsVal::Node(nid) => nid,
                    other => d.borrow_mut().create_text(&other.to_str_val()),
                };
                d.borrow_mut().insert_before(parent, child, Some(id));
                notify_custom_elem_connected(c, child);
            }
            notify_custom_elem_disconnected(c, id);
            d.borrow_mut().remove_node(id);
            Ok(JsVal::Undef)
        }),
        "insertAdjacentHTML" => nf(move |c, _, a| {
            let pos = a.first().map(JsVal::to_str_val).unwrap_or_default().to_ascii_lowercase();
            let markup = a.get(1).map(JsVal::to_str_val).unwrap_or_default();
            let Some(d) = c.doc.clone() else { return Ok(JsVal::Undef) };
            let temp = {
                let mut db = d.borrow_mut();
                let t = db.create_element("div", Vec::new());
                db.set_inner_html(t, &markup);
                t
            };
            let nodes = d.borrow().children_of(temp);
            match pos.as_str() {
                "beforebegin" => {
                    if let Some(parent) = d.borrow().parent_of(id) {
                        for n in nodes { d.borrow_mut().insert_before(parent, n, Some(id)); notify_custom_elem_connected(c, n); }
                    }
                }
                "afterbegin" => {
                    let first = d.borrow().children_of(id).first().copied();
                    for n in nodes { d.borrow_mut().insert_before(id, n, first); notify_custom_elem_connected(c, n); }
                }
                "beforeend" => {
                    for n in nodes { d.borrow_mut().append_child(id, n); notify_custom_elem_connected(c, n); }
                }
                "afterend" => {
                    if let Some(parent) = d.borrow().parent_of(id) {
                        let next = d.borrow().next_sibling(id);
                        for n in nodes { d.borrow_mut().insert_before(parent, n, next); notify_custom_elem_connected(c, n); }
                    }
                }
                _ => {}
            }
            d.borrow_mut().remove_node(temp);
            Ok(JsVal::Undef)
        }),
        "focus" => nf(move |c, _, _| {
            if let Some(b) = &c.layout_bridge { b.borrow_mut().focused_node = Some(id); }
            c.out_actions.push(OutAction::Focus(Some(id)));
            Ok(JsVal::Undef)
        }),
        "blur" => nf(move |c, _, _| {
            if let Some(b) = &c.layout_bridge {
                let mut br = b.borrow_mut();
                if br.focused_node == Some(id) { br.focused_node = None; }
            }
            c.out_actions.push(OutAction::Focus(None));
            Ok(JsVal::Undef)
        }),
        "scrollIntoView" => nf(move |c, _, _| {
            c.out_actions.push(OutAction::ScrollIntoView(id));
            Ok(JsVal::Undef)
        }),
        "children" => js_arr(doc.borrow().element_children_of(id).into_iter().map(JsVal::Node).collect()),
        "childNodes" => js_arr(doc.borrow().children_of(id).into_iter().map(JsVal::Node).collect()),
        "firstChild" => doc.borrow().children_of(id).first().copied().map(JsVal::Node).unwrap_or(JsVal::Null),
        "lastChild" => doc.borrow().children_of(id).last().copied().map(JsVal::Node).unwrap_or(JsVal::Null),
        "nextSibling" => doc.borrow().next_sibling(id).map(JsVal::Node).unwrap_or(JsVal::Null),
        "previousSibling" => doc.borrow().prev_sibling(id).map(JsVal::Node).unwrap_or(JsVal::Null),
        "firstElementChild" => doc.borrow().element_children_of(id).first().copied().map(JsVal::Node).unwrap_or(JsVal::Null),
        "lastElementChild" => doc.borrow().element_children_of(id).last().copied().map(JsVal::Node).unwrap_or(JsVal::Null),
        "nextElementSibling" => doc.borrow().next_element_sibling(id).map(JsVal::Node).unwrap_or(JsVal::Null),
        "previousElementSibling" => doc.borrow().prev_element_sibling(id).map(JsVal::Node).unwrap_or(JsVal::Null),
        "getAttribute" => nf(move |c, _, a| {
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            Ok(c.doc.as_ref().and_then(|d| d.borrow().get_attr(id, &k).map(|s| JsVal::Str(s.into()))).unwrap_or(JsVal::Null))
        }),
        "hasAttribute" => nf(move |c, _, a| {
            let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
            Ok(JsVal::Bool(c.doc.as_ref().is_some_and(|d| d.borrow().get_attr(id, &k).is_some())))
        }),
        "setAttribute" => nf(move |c, _, a| {
            if let (Some(k), Some(v)) = (a.first(), a.get(1)) {
                let ks = k.to_str_val();
                let vs = v.to_str_val();
                let old = c.doc.as_ref().and_then(|d| d.borrow().get_attr(id, &ks).map(String::from));
                if let Some(d) = &c.doc { d.borrow_mut().set_attr(id, &ks, &vs); }
                notify_custom_elem_attr_changed(c, id, &ks, old, Some(vs));
            }
            Ok(JsVal::Undef)
        }),
        "removeAttribute" => nf(move |c, _, a| {
            if let Some(k) = a.first() {
                let ks = k.to_str_val();
                let old = c.doc.as_ref().and_then(|d| d.borrow().get_attr(id, &ks).map(String::from));
                if let Some(d) = &c.doc { d.borrow_mut().remove_attr(id, &ks); }
                if old.is_some() {
                    notify_custom_elem_attr_changed(c, id, &ks, old, None);
                }
            }
            Ok(JsVal::Undef)
        }),
        "appendChild" => nf(move |c, _, a| {
            if let Some(JsVal::Node(ch)) = a.first() {
                if let Some(d) = &c.doc { d.borrow_mut().append_child(id, *ch); }
                notify_custom_elem_connected(c, *ch);
                return Ok(JsVal::Node(*ch));
            }
            Ok(JsVal::Undef)
        }),
        "insertBefore" => nf(move |c, _, a| {
            if let Some(JsVal::Node(nc)) = a.first() {
                let ref_n = match a.get(1) { Some(JsVal::Node(r)) => Some(*r), _ => None };
                if let Some(d) = &c.doc { d.borrow_mut().insert_before(id, *nc, ref_n); }
                notify_custom_elem_connected(c, *nc);
                return Ok(JsVal::Node(*nc));
            }
            Ok(JsVal::Undef)
        }),
        "replaceChild" => nf(move |c, _, a| {
            if let (Some(JsVal::Node(nc)), Some(JsVal::Node(oc))) = (a.first(), a.get(1)) {
                if let Some(d) = &c.doc { d.borrow_mut().replace_child(id, *nc, *oc); }
                notify_custom_elem_disconnected(c, *oc);
                notify_custom_elem_connected(c, *nc);
                return Ok(JsVal::Node(*oc));
            }
            Ok(JsVal::Undef)
        }),
        "removeChild" => nf(move |c, _, a| {
            if let Some(JsVal::Node(ch)) = a.first() {
                notify_custom_elem_disconnected(c, *ch);
                if let Some(d) = &c.doc { d.borrow_mut().remove_node(*ch); }
                return Ok(JsVal::Node(*ch));
            }
            Ok(JsVal::Undef)
        }),
        "remove" => nf(move |c, _, _| {
            notify_custom_elem_disconnected(c, id);
            if let Some(d) = &c.doc { d.borrow_mut().remove_node(id); }
            Ok(JsVal::Undef)
        }),
        "cloneNode" => nf(move |c, _, a| {
            let deep = a.first().is_some_and(JsVal::is_truthy);
            Ok(c.doc.as_ref().map(|d| JsVal::Node(d.borrow_mut().clone_node(id, deep))).unwrap_or(JsVal::Null))
        }),
        "matches" => nf(move |c, _, a| {
            let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
            Ok(JsVal::Bool(c.doc.as_ref().is_some_and(|d| d.borrow().matches_selector(id, &sel))))
        }),
        "closest" => nf(move |c, _, a| {
            let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let hit = c.doc.as_ref().and_then(|d| {
                let db = d.borrow();
                let mut cur = Some(id);
                while let Some(n) = cur {
                    if db.matches_selector(n, &sel) { return Some(n); }
                    cur = db.parent_of(n);
                }
                None
            });
            Ok(hit.map(JsVal::Node).unwrap_or(JsVal::Null))
        }),
        "querySelector" => nf(move |c, _, a| {
            let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
            Ok(c.doc.as_ref().and_then(|d| d.borrow().query_selector(id, &sel)).map(JsVal::Node).unwrap_or(JsVal::Null))
        }),
        "querySelectorAll" => nf(move |c, _, a| {
            let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let list = c.doc.as_ref().map(|d| d.borrow().query_selector_all(id, &sel).into_iter().map(JsVal::Node).collect()).unwrap_or_default();
            Ok(js_arr(list))
        }),
        "click" => nf(move |c, _, _| {
            let ts = c.start_instant.elapsed().as_secs_f64() * 1000.0;
            let ev = JsObject::with_proto(c.protos.mouse_event_proto.clone());
            {
                let mut ep = ev.borrow_mut();
                ep.props.insert("type".into(), JsVal::Str("click".into()));
                ep.props.insert("bubbles".into(), JsVal::Bool(true));
                ep.props.insert("cancelable".into(), JsVal::Bool(true));
                ep.props.insert("isTrusted".into(), JsVal::Bool(false));
                ep.props.insert("timeStamp".into(), JsVal::Num(ts));
            }
            dispatch_node_event_obj(c, id, &ev);
            Ok(JsVal::Undef)
        }),
        "style" => {
            let st_o = make_obj_ctx(ctx);
            {
                let mut sp = st_o.borrow_mut();
                sp.props.insert("__madify_style_node".into(), JsVal::Num(id.0 as f64));
                if let Some(raw) = doc.borrow().get_attr(id, "style") {
                    for decl in crate::web::css::parse_decls(raw) {
                        sp.props.insert(css_prop_key(&decl.prop), JsVal::Str(decl.val));
                    }
                }
            }
            let w1 = Rc::downgrade(&st_o);
            let w2 = Rc::downgrade(&st_o);
            let w3 = Rc::downgrade(&st_o);
            let w4 = Rc::downgrade(&st_o);
            let mut sp = st_o.borrow_mut();
            sp.props.insert("setProperty".into(), nf(move |c, _, a| {
                let Some(o) = w1.upgrade() else { return Ok(JsVal::Undef) };
                let key = css_prop_key(&a.first().map(JsVal::to_str_val).unwrap_or_default());
                let val = a.get(1).map(JsVal::to_str_val).unwrap_or_default();
                {
                    let mut g = o.borrow_mut();
                    if val.is_empty() { g.props.remove(&key); } else { g.props.insert(key, JsVal::Str(val)); }
                }
                sync_style_attr(c, id, &o);
                Ok(JsVal::Undef)
            }));
            sp.props.insert("getPropertyValue".into(), nf(move |_, _, a| {
                let Some(o) = w2.upgrade() else { return Ok(JsVal::Str(String::new())) };
                let key = css_prop_key(&a.first().map(JsVal::to_str_val).unwrap_or_default());
                let v = o.borrow().props.get(&key).filter(|v| !matches!(v, JsVal::Func(_))).map(JsVal::to_str_val).unwrap_or_default();
                Ok(JsVal::Str(v))
            }));
            sp.props.insert("removeProperty".into(), nf(move |c, _, a| {
                let Some(o) = w3.upgrade() else { return Ok(JsVal::Str(String::new())) };
                let key = css_prop_key(&a.first().map(JsVal::to_str_val).unwrap_or_default());
                let old = o.borrow_mut().props.remove(&key).filter(|v| !matches!(v, JsVal::Func(_))).map(|v| v.to_str_val()).unwrap_or_default();
                sync_style_attr(c, id, &o);
                Ok(JsVal::Str(old))
            }));
            sp.getters.insert("cssText".into(), Rc::new(JsFunc::Native(Rc::new(move |c, _, _| {
                Ok(JsVal::Str(c.doc.as_ref().and_then(|d| d.borrow().get_attr(id, "style").map(String::from)).unwrap_or_default()))
            }))));
            sp.setters.insert("cssText".into(), Rc::new(JsFunc::Native(Rc::new(move |c, _, a| {
                let Some(o) = w4.upgrade() else { return Ok(JsVal::Undef) };
                let raw = a.first().map(JsVal::to_str_val).unwrap_or_default();
                {
                    let mut g = o.borrow_mut();
                    g.props.retain(|k, v| k.starts_with("__madify_") || matches!(v, JsVal::Func(_)));
                    for decl in crate::web::css::parse_decls(&raw) {
                        g.props.insert(css_prop_key(&decl.prop), JsVal::Str(decl.val));
                    }
                }
                sync_style_attr(c, id, &o);
                Ok(JsVal::Undef)
            }))));
            drop(sp);
            JsVal::Obj(st_o)
        }
        "dataset" => {
            let ds = make_obj_ctx(ctx);
            ds.borrow_mut().props.insert("__madify_dataset_node".into(), JsVal::Num(id.0 as f64));
            if let Some(e) = doc.borrow().elem(id) {
                for (k, v) in &e.attrs {
                    if let Some(rest) = k.strip_prefix("data-") {
                        ds.borrow_mut().props.insert(kebab_to_camel(rest), JsVal::Str(v.clone()));
                    }
                }
            }
            JsVal::Obj(ds)
        }
        "classList" => make_class_list_obj(ctx, doc.clone(), id),
        _ => ctx.node_expandos.get(&id).and_then(|m| m.get(prop)).cloned().unwrap_or(JsVal::Undef),
    })
}

fn css_prop_key(s: &str) -> String {
    if s.starts_with("--") { s.to_string() } else { kebab_to_camel(s) }
}

fn css_prop_name(k: &str) -> String {
    if k.starts_with("--") { k.to_string() } else { camel_to_kebab(k) }
}

fn sync_style_attr(ctx: &JsCtx, id: NodeId, st_o: &Rc<RefCell<JsObject>>) {
    let Some(d) = &ctx.doc else { return };
    let css_str: String = st_o
        .borrow()
        .props
        .iter()
        .filter(|(k, v)| !k.starts_with("__madify_") && !matches!(v, JsVal::Func(_)))
        .map(|(k, v)| format!("{}:{};", css_prop_name(k), v.to_str_val()))
        .collect();
    if css_str.is_empty() {
        d.borrow_mut().remove_attr(id, "style");
    } else {
        d.borrow_mut().set_attr(id, "style", &css_str);
    }
}

fn set_prop(ctx: &mut JsCtx, target: &JsVal, prop: &str, val: JsVal) -> Result<(), JsErr> {
    match target {
        JsVal::Proxy(p) => {
            let _ = proxy_set(ctx, p, &JsVal::Str(prop.to_string()), val, target.clone())?;
            Ok(())
        }
        JsVal::Obj(o) => {
            if prop == "__proto__" {
                match &val {
                    JsVal::Obj(np) => set_proto_checked(o, Some(np.clone()))?,
                    JsVal::Null => o.borrow_mut().proto = None,
                    _ => {}
                }
                return Ok(());
            }
            let extra_doc = o.borrow().extra_doc.clone();
            if let Some((doc_rc, nid)) = extra_doc {
                match prop {
                    "textContent" | "innerText" => {
                        let s = val.to_str_val();
                        let is_leaf = doc_rc.borrow().nodes.get(nid.0).is_some_and(|n| matches!(n.kind, NodeKind::Text(_) | NodeKind::Comment(_)));
                        if is_leaf { doc_rc.borrow_mut().set_text_data(nid, &s); } else { doc_rc.borrow_mut().set_text_content(nid, &s); }
                        return Ok(());
                    }
                    "innerHTML" => { doc_rc.borrow_mut().set_inner_html(nid, &val.to_str_val()); return Ok(()); }
                    "id" => { doc_rc.borrow_mut().set_attr(nid, "id", &val.to_str_val()); return Ok(()); }
                    "className" => { doc_rc.borrow_mut().set_attr(nid, "class", &val.to_str_val()); return Ok(()); }
                    _ => {}
                }
            }
            let (is_doc, is_global, style_node, dataset_node, frozen, setter) = {
                let g = o.borrow();
                let mut cur_setter = g.setters.get(prop).cloned();
                if cur_setter.is_none() {
                    let mut cur = g.proto.clone();
                    while let Some(c) = cur {
                        let cg = c.borrow();
                        if let Some(st) = cg.setters.get(prop).cloned() { cur_setter = Some(st); break; }
                        cur = cg.proto.clone();
                    }
                }
                (
                    g.props.contains_key("__madify_doc"),
                    g.props.contains_key("__madify_global"),
                    g.props.get("__madify_style_node").map(|v| v.to_num() as usize),
                    g.props.get("__madify_dataset_node").map(|v| v.to_num() as usize),
                    g.frozen,
                    cur_setter,
                )
            };
            if let Some(st) = setter {
                let _ = call_val(ctx, &JsVal::Func(st), target.clone(), vec![val])?;
                return Ok(());
            }
            if frozen { return Ok(()); }
            if is_global {
                let glob = ctx.global.clone();
                glob.borrow_mut().set(prop, val)?;
                return Ok(());
            }
            if is_doc {
                match prop {
                    "title" => { if let Some(d) = &ctx.doc { d.borrow_mut().set_title(&val.to_str_val()); } return Ok(()); }
                    "cookie" => { if let Some(j) = &ctx.jar { j.set_from_document(&ctx.page_url, &val.to_str_val()); } return Ok(()); }
                    _ => {}
                }
            }
            if let Some(nid) = style_node {
                let vs = val.to_str_val();
                {
                    let mut g = o.borrow_mut();
                    if vs.is_empty() { g.props.remove(prop); } else { g.props.insert(prop.to_string(), JsVal::Str(vs)); }
                }
                sync_style_attr(ctx, NodeId(nid), o);
                return Ok(());
            }
            if let Some(nid) = dataset_node {
                let vs = val.to_str_val();
                o.borrow_mut().props.insert(prop.to_string(), JsVal::Str(vs.clone()));
                if let Some(d) = &ctx.doc {
                    d.borrow_mut().set_attr(NodeId(nid), &format!("data-{}", camel_to_kebab(prop)), &vs);
                }
                return Ok(());
            }
            let view = {
                let g = o.borrow();
                g.typed_kind.zip(g.buffer.clone()).zip(g.byte_view)
            };
            if let Some(((kind, buf), (off, byte_len))) = view {
                if let Ok(idx) = prop.parse::<usize>() {
                    let elem_len = byte_len / kind.elem_size();
                    if idx < elem_len {
                        kind.write(&mut buf.borrow_mut(), off + idx * kind.elem_size(), val.to_num());
                    }
                    return Ok(());
                }
            }
            o.borrow_mut().props.insert(prop.to_string(), val);
            Ok(())
        }
        JsVal::Func(f) => {
            if let JsFunc::User { own, prototype, is_arrow, .. } = f.as_ref() {
                if prop == "prototype" && !*is_arrow {
                    if let JsVal::Obj(o) = val { *prototype.borrow_mut() = Some(o); }
                    return Ok(());
                }
                let mut og = own.borrow_mut();
                let own_obj = og.get_or_insert_with(|| JsObject::with_proto(ctx.protos.function_proto.clone()));
                own_obj.borrow_mut().props.insert(prop.to_string(), val);
            }
            Ok(())
        }
        JsVal::Class(cls) => {
            cls.statics.borrow_mut().props.insert(prop.to_string(), val);
            Ok(())
        }
        JsVal::Node(id) => {
            let tag_lower = ctx.doc.as_ref().and_then(|d| d.borrow().elem(*id).map(|e| e.tag.clone()));
            if tag_lower.as_deref() == Some("canvas") && (prop == "width" || prop == "height") {
                if let Some(d) = &ctx.doc {
                    let dim = val.to_num().max(1.0).min(4096.0) as u32;
                    let mut db = d.borrow_mut();
                    let (cur_w, cur_h) = db.canvases.get(id).map(|b| (b.width, b.height)).unwrap_or((300, 150));
                    let (nw, nh) = if prop == "width" { (dim, cur_h) } else { (cur_w, dim) };
                    db.canvases.insert(*id, CanvasBuffer::new(nw, nh));
                    db.set_attr(*id, prop, &dim.to_string());
                    db.mutation_ver = db.mutation_ver.wrapping_add(1);
                }
                return Ok(());
            }
            if matches!(tag_lower.as_deref(), Some("video" | "audio")) {
                match prop {
                    "currentTime" => {
                        let t = val.to_num().max(0.0);
                        ctx.media_states.borrow_mut().entry(*id).or_insert_with(|| MediaStateSnapshot { paused: true, volume: 1.0, playback_rate: 1.0, ..Default::default() }).current_time = t;
                        ctx.out_media_cmds.push(OutMediaCmd::Seek(*id, t));
                        return Ok(());
                    }
                    "muted" => {
                        let m = val.is_truthy();
                        ctx.media_states.borrow_mut().entry(*id).or_insert_with(|| MediaStateSnapshot { paused: true, volume: 1.0, playback_rate: 1.0, ..Default::default() }).muted = m;
                        ctx.out_media_cmds.push(OutMediaCmd::SetMute(*id, m));
                        return Ok(());
                    }
                    "volume" => {
                        let v = (val.to_num() as f32).clamp(0.0, 1.0);
                        ctx.media_states.borrow_mut().entry(*id).or_insert_with(|| MediaStateSnapshot { paused: true, volume: 1.0, playback_rate: 1.0, ..Default::default() }).volume = v;
                        ctx.out_media_cmds.push(OutMediaCmd::SetVolume(*id, v));
                        return Ok(());
                    }
                    "playbackRate" => {
                        let r = (val.to_num() as f32).clamp(0.25, 4.0);
                        ctx.media_states.borrow_mut().entry(*id).or_insert_with(|| MediaStateSnapshot { paused: true, volume: 1.0, playback_rate: 1.0, ..Default::default() }).playback_rate = r;
                        ctx.out_media_cmds.push(OutMediaCmd::SetRate(*id, r));
                        return Ok(());
                    }
                    "loop" | "autoplay" | "controls" => {
                        if let Some(d) = &ctx.doc {
                            if val.is_truthy() { d.borrow_mut().set_attr(*id, prop, ""); } else { d.borrow_mut().remove_attr(*id, prop); }
                        }
                        return Ok(());
                    }
                    "src" => {
                        let vs = val.to_str_val();
                        let old = ctx.doc.as_ref().and_then(|d| d.borrow().get_attr(*id, "src").map(String::from));
                        if let Some(d) = &ctx.doc { d.borrow_mut().set_attr(*id, "src", &vs); }
                        ctx.out_media_cmds.push(OutMediaCmd::Reload(*id, vs.clone()));
                        notify_custom_elem_attr_changed(ctx, *id, "src", old, Some(vs));
                        return Ok(());
                    }
                    _ => {}
                }
            }
            if matches!(tag_lower.as_deref(), Some("input" | "textarea")) {
                match prop {
                    "selectionStart" => {
                        let len = ctx.doc.as_ref().and_then(|d| d.borrow().elem(*id).map(|e| e.value.chars().count())).unwrap_or(0);
                        let raw = val.to_num();
                        let s = if raw.is_finite() { (raw.max(0.0) as usize).min(len) } else { 0 };
                        if let Some(b) = &ctx.layout_bridge {
                            let mut br = b.borrow_mut();
                            let cur_e = br.input_selection.get(id).map(|&(_, e)| e.min(len)).unwrap_or(len);
                            br.input_selection.insert(*id, (s, cur_e.max(s)));
                        } else {
                            let cur_e = ctx.input_selection_fallback.get(id).map(|&(_, e)| e.min(len)).unwrap_or(len);
                            ctx.input_selection_fallback.insert(*id, (s, cur_e.max(s)));
                        }
                        return Ok(());
                    }
                    "selectionEnd" => {
                        let len = ctx.doc.as_ref().and_then(|d| d.borrow().elem(*id).map(|e| e.value.chars().count())).unwrap_or(0);
                        let raw = val.to_num();
                        let e = if raw.is_finite() { (raw.max(0.0) as usize).min(len) } else { 0 };
                        if let Some(b) = &ctx.layout_bridge {
                            let mut br = b.borrow_mut();
                            let cur_s = br.input_selection.get(id).map(|&(s, _)| s.min(len)).unwrap_or(0);
                            br.input_selection.insert(*id, (cur_s.min(e), e));
                        } else {
                            let cur_s = ctx.input_selection_fallback.get(id).map(|&(s, _)| s.min(len)).unwrap_or(0);
                            ctx.input_selection_fallback.insert(*id, (cur_s.min(e), e));
                        }
                        return Ok(());
                    }
                    _ => {}
                }
            }
            if tag_lower.as_deref() == Some("label") && prop == "htmlFor" {
                if let Some(d) = &ctx.doc {
                    d.borrow_mut().set_attr(*id, "for", &val.to_str_val());
                }
                return Ok(());
            }
            if tag_lower.as_deref() == Some("select") && prop == "selectedIndex" {
                if let Some(d) = &ctx.doc {
                    let idx = val.to_num() as isize;
                    let mut db = d.borrow_mut();
                    let opts = select_options(&db, *id);
                    let next_val = if idx >= 0 && (idx as usize) < opts.len() {
                        option_effective_value(&db, opts[idx as usize])
                    } else {
                        String::new()
                    };
                    if let Some(e) = db.elem_mut(*id) {
                        e.value = next_val;
                        db.mutation_ver = db.mutation_ver.wrapping_add(1);
                    }
                }
                return Ok(());
            }
            match prop {
                "textContent" | "innerText" => {
                    if let Some(d) = &ctx.doc {
                        let s = val.to_str_val();
                        let is_leaf = d.borrow().nodes.get(id.0).is_some_and(|n| matches!(n.kind, NodeKind::Text(_) | NodeKind::Comment(_)));
                        if is_leaf { d.borrow_mut().set_text_data(*id, &s); } else { d.borrow_mut().set_text_content(*id, &s); }
                    }
                }
                "nodeValue" => {
                    if let Some(d) = &ctx.doc {
                        d.borrow_mut().set_text_data(*id, &val.to_str_val());
                    }
                }
                "scrollTop" => {
                    if let Some(b_rc) = &ctx.layout_bridge {
                        let mut b = b_rc.borrow_mut();
                        b.scroll_y = (val.to_num() as f32).max(0.0);
                        b.pending_scroll = Some((b.scroll_x, b.scroll_y));
                    }
                }
                "scrollLeft" => {
                    if let Some(b_rc) = &ctx.layout_bridge {
                        let mut b = b_rc.borrow_mut();
                        b.scroll_x = (val.to_num() as f32).max(0.0);
                        b.pending_scroll = Some((b.scroll_x, b.scroll_y));
                    }
                }
                "innerHTML" => { if let Some(d) = &ctx.doc { d.borrow_mut().set_inner_html(*id, &val.to_str_val()); } }
                "value" => {
                    let new_val = val.to_str_val();
                    let char_len = new_val.chars().count();
                    if let Some(d) = &ctx.doc {
                        let mut db = d.borrow_mut();
                        if let Some(e) = db.elem_mut(*id) {
                            e.value = new_val;
                            db.mutation_ver = db.mutation_ver.wrapping_add(1);
                        }
                    }
                    if matches!(tag_lower.as_deref(), Some("input" | "textarea")) {
                        if let Some(b) = &ctx.layout_bridge {
                            let mut br = b.borrow_mut();
                            if br.input_selection.contains_key(id) {
                                br.input_selection.insert(*id, (char_len, char_len));
                            }
                        } else if ctx.input_selection_fallback.contains_key(id) {
                            ctx.input_selection_fallback.insert(*id, (char_len, char_len));
                        }
                    }
                }
                "checked" => {
                    if let Some(d) = &ctx.doc {
                        let b = val.is_truthy();
                        let mut doc = d.borrow_mut();
                        if let Some(e) = doc.elem_mut(*id) { e.checked = b; }
                        if b { doc.set_attr(*id, "checked", ""); } else { doc.remove_attr(*id, "checked"); }
                    }
                }
                "disabled" => {
                    if let Some(d) = &ctx.doc {
                        if val.is_truthy() { d.borrow_mut().set_attr(*id, "disabled", ""); } else { d.borrow_mut().remove_attr(*id, "disabled"); }
                    }
                }
                "href" | "src" | "name" | "type" | "id" => {
                    let vs = val.to_str_val();
                    let old = ctx.doc.as_ref().and_then(|d| d.borrow().get_attr(*id, prop).map(String::from));
                    if let Some(d) = &ctx.doc { d.borrow_mut().set_attr(*id, prop, &vs); }
                    notify_custom_elem_attr_changed(ctx, *id, prop, old, Some(vs));
                }
                "className" => {
                    let vs = val.to_str_val();
                    let old = ctx.doc.as_ref().and_then(|d| d.borrow().get_attr(*id, "class").map(String::from));
                    if let Some(d) = &ctx.doc { d.borrow_mut().set_attr(*id, "class", &vs); }
                    notify_custom_elem_attr_changed(ctx, *id, "class", old, Some(vs));
                }
                _ => { ctx.node_expandos.entry(*id).or_default().insert(prop.to_string(), val); }
            }
            Ok(())
        }
        JsVal::Arr(a) => {
            let mut g = a.borrow_mut();
            if g.frozen { return Ok(()); }
            if prop == "length" {
                let n = val.to_num();
                if n.is_finite() && n >= 0.0 && n.fract() == 0.0 {
                    let new_len = n as usize;
                    if new_len < g.elems.len() { g.elems.truncate(new_len); }
                    else if new_len > g.elems.len() { g.elems.resize(new_len, JsVal::Undef); }
                }
                return Ok(());
            }
            if let Ok(idx) = prop.parse::<usize>() {
                if idx >= g.elems.len() { g.elems.resize(idx + 1, JsVal::Undef); }
                g.elems[idx] = val;
            } else {
                g.set_prop(prop.to_string(), val);
            }
            Ok(())
        }
        JsVal::RegExp(r) if prop == "lastIndex" => { r.borrow_mut().last_index = val.to_num().max(0.0) as usize; Ok(()) }
        _ => Ok(()),
    }
}

fn kebab_to_camel(s: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for ch in s.chars() {
        if ch == '-' { up = true; }
        else if up { out.extend(ch.to_uppercase()); up = false; }
        else { out.push(ch); }
    }
    out
}

fn camel_to_kebab(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if ch.is_ascii_uppercase() { out.push('-'); out.push(ch.to_ascii_lowercase()); }
        else { out.push(ch); }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::html;

    #[test]
    fn executes_closures_dom_mutation_and_mv3_extension() {
        let tmp = std::env::temp_dir().join(format!("madify-js-mv3-{}", std::process::id()));
        let ext_dir = tmp.join("ext1");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(ext_dir.join("manifest.json"), r#"{"manifest_version":3,"name":"Demo","version":"1.0","permissions":["storage"]}"#).unwrap();

        let jar = CookieJar::new(None);
        let rt = ExtRuntime::new(tmp.clone(), "en", jar);
        rt.sync(&[("ext1".into(), ext_dir, true, false)]);

        let doc = Rc::new(RefCell::new(html::parse_html(r#"<html><head><title>Before</title></head><body><div id="box">Old</div></body></html>"#)));
        let mut js = JsEngine::new(Some(doc.clone()), "https://example.com/", Some(rt), Some("ext1"));
        let res = js.eval(
            r#"
            const makeAdder = x => y => x + y;
            const add5 = makeAdder(5);
            const el = document.getElementById("box");
            el.textContent = "Sum=" + add5(7);
            el.classList.add("hi");
            document.title = "After";
            chrome.storage.local.set({ saved: 42 });
            let out = 0;
            chrome.storage.local.get(["saved"], d => { out = d.saved; });
            out;
            "#,
        ).unwrap();
        assert_eq!(res.to_num(), 42.0);
        assert_eq!(doc.borrow().title(), "After");
        let box_id = doc.borrow().get_element_by_id("box").unwrap();
        assert_eq!(doc.borrow().text_content(box_id), "Sum=12");
        assert!(doc.borrow().has_class(box_id, "hi"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn stage2_classes_destructuring_regex_map_set_promises_and_async_await() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        let val = js.eval(
            r#"
            class Base {
                constructor(x) { this.x = x; }
                val() { return this.x * 2; }
            }
            class Child extends Base {
                constructor(x, y) { super(x); this.y = y; }
                sum() { return super.val() + this.y; }
            }
            const c = new Child(10, 5);
            const { a, b = 3 } = { a: 4 };
            const [head, ...rest] = [1, 2, 3];
            const re = /(\w+)-(\d+)/i;
            const replaced = "id-42".replace(re, "$2:$1");
            const s = new Set([1, 2, 2, 3]);
            const m = new Map([["k", 9]]);
            const obj = { nested: null };
            const opt = obj?.nested?.missing ?? "safe";
            const tmpl = `${c.sum()}-${a + b}-${head + rest.length}-${replaced}-${s.size}-${m.get("k")}-${opt}-${c instanceof Base}`;
            tmpl;
            "#,
        ).unwrap();
        assert_eq!(val.to_str_val(), "25-7-3-42:id-3-9-safe-true");

        let mut async_js = JsEngine::new(None, "https://example.com/", None, None);
        async_js.eval(
            r#"
            let asyncOut = 0;
            async function run() {
                const a = await Promise.resolve(10);
                let b = 0;
                try {
                    await Promise.reject("boom");
                } catch (e) {
                    if (e === "boom") b = 5;
                }
                for (let i = 0; i < 3; i++) {
                    b += await Promise.resolve(i);
                }
                asyncOut = a + b;
            }
            run();
            "#,
        ).unwrap();
        assert_eq!(async_js.eval("asyncOut").unwrap().to_num(), 18.0);
    }

    #[test]
    fn stage2_es_modules_and_timers() {
        let mut js = JsEngine::new(None, "https://example.com/app/", None, None);
        let imports = extract_module_imports(r#"import def, { add as plus } from "./math.js";"#).unwrap();
        assert_eq!(imports, vec!["./math.js"]);
        let math_ns = js.eval_module("https://example.com/app/math.js", "export const add = (a, b) => a + b; export default 7;", &HashMap::new()).unwrap();
        let mut deps = HashMap::new();
        deps.insert("https://example.com/app/math.js".into(), math_ns);
        let app_ns = js.eval_module("https://example.com/app/main.js", r#"import def, { add as plus } from "./math.js"; export const total = plus(def, 3);"#, &deps).unwrap();
        let total = get_prop(&mut js.ctx, &app_ns, "total").unwrap();
        assert_eq!(total.to_num(), 10.0);

        js.eval("let fired = 0; setTimeout(() => { fired = 1; }, 0);").unwrap();
        assert_eq!(js.eval("fired").unwrap().to_num(), 0.0);
        js.tick_timers(Instant::now() + Duration::from_millis(5));
        assert_eq!(js.eval("fired").unwrap().to_num(), 1.0);
    }

    #[test]
    fn stage2_async_fetch_and_runtime_messaging() {
        let mut js = JsEngine::new(None, "https://example.com/page", None, None);
        js.eval(
            r#"
            let fetchOut = "";
            async function load() {
                const r = await fetch("/api");
                const data = await r.json();
                fetchOut = r.headers.get("x-k") + ":" + data.ok;
            }
            load();
            "#,
        ).unwrap();
        assert_eq!(js.ctx.pending_fetches.len(), 1);
        let req = js.ctx.pending_fetches.pop().unwrap();
        assert_eq!(req.url, "https://example.com/api");
        js.resolve_fetch(
            req.fetch_id,
            Ok(HttpResponse {
                final_url: req.url,
                status: 200,
                status_text: "OK".into(),
                headers: vec![("X-K".into(), "v1".into())],
                content_type: "application/json".into(),
                content_disposition: String::new(),
                content_length: None,
                content_range: String::new(),
                redirected: false,
                body: br#"{"ok":true}"#.to_vec(),
            }),
        );
        assert_eq!(js.eval("fetchOut").unwrap().to_str_val(), "v1:true");

        let tmp = std::env::temp_dir().join(format!("madify-js-msg-{}", std::process::id()));
        let ext_dir = tmp.join("ext_msg");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(ext_dir.join("manifest.json"), r#"{"manifest_version":3,"name":"Msg","version":"1.0"}"#).unwrap();

        let jar = CookieJar::new(None);
        let rt = ExtRuntime::new(tmp.clone(), "en", jar);
        rt.sync(&[("ext_msg".into(), ext_dir, true, false)]);

        let mut ext_js = JsEngine::new(None, "chrome-extension://ext_msg/", Some(rt), Some("ext_msg"));
        ext_js.eval(
            r#"
            chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
                sendResponse({ echo: msg.ping, from: sender.tab?.id });
            });
            "#,
        ).unwrap();
        let reply = match ext_js
            .dispatch_runtime_message(&json!({ "ping": "hi" }), &json!({ "id": "ext_msg", "tab": { "id": 7 } }), 1)
        {
            RuntimeMsgResult::Immediate(v) => v,
            other => panic!("expected immediate reply, got {other:?}"),
        };
        assert_eq!(reply["echo"], "hi");
        assert_eq!(reply["from"].as_f64(), Some(7.0));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn phase2_parses_ekstensi_js() {
        let src = include_str!("../../assets/ekstensi.js");
        let tokens = lex(src).expect("ekstensi.js should lex cleanly");
        let stmts = Parser::new(tokens).parse_program().expect("ekstensi.js should parse cleanly");
        assert!(!stmts.is_empty());
    }

    #[test]
    fn phase2_var_scoping_hoisting_multi_decl_and_comma() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        let out = js.eval(
            r#"
            const hoistedCall = greet("hi");
            function greet(s) { return s + "!"; }
            function scopeTest() {
                const before = typeof x;
                if (true) { var x = 10; let y = 20; }
                var x;
                return before + ":" + x + ":" + typeof y;
            }
            var a = 1, b = 2;
            let c, d = 4;
            let sum = 0;
            for (let i = 0, j = 5; i < j; i++, j--) { sum += i + j; }
            const seq = (a = 10, b = 20, a + b);
            `${hoistedCall}|${scopeTest()}|${a},${b},${c},${d}|${sum}|${seq}`;
            "#,
        ).unwrap();
        assert_eq!(out.to_str_val(), "hi!|undefined:10:undefined|10,20,undefined,4|15|30");
    }

    #[test]
    fn phase2_core_builtins_and_operators() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        let out = js.eval(
            r#"
            class MyErr extends Error {
                constructor(msg, code) { super(msg); this.code = code; }
            }
            const me = new MyErr("bad", 400);
            const te = new TypeError("oops");
            class Box {
                x = 1;
                static y = 2;
                constructor() { this.x += 5; }
            }
            const acc = {
                _v: 3,
                get v() { return this._v * 2; },
                set v(n) { this._v = n; },
                async ping() { return await Promise.resolve(9); }
            };
            acc.v = 7;
            function add(a, b = 1) { return this.base + a + b; }
            const bound = add.bind({ base: 10 }, 2);
            const arr = new Array(3);
            arr[0] = "a"; arr[1] = null; arr[2] = undefined; arr[3] = "z";
            const joined = arr.join("-");
            arr.length = 2;
            let bits = 0b1100;
            bits &= 0b1010;
            bits |= 0b0001;
            bits ^= 0b0100;
            bits <<= 1;
            bits >>= 1;
            bits >>>= 0;
            const d = new Date("2024-03-15T08:09:10.025Z");
            const desc = Object.getOwnPropertyDescriptor(acc, "v");
            [
                String(123), String.fromCharCode(65, 66), String.fromCodePoint(67),
                Boolean(0), Boolean("x"), Number("42"), Number.isInteger(4.0),
                Number.MAX_SAFE_INTEGER > 0, Number.MIN_SAFE_INTEGER < 0,
                Array.isArray(arr), arr.length, joined,
                [1, 2, 3].slice(1, undefined).join(","),
                Object.is(NaN, NaN), Object.is(-0, +0),
                d.toISOString(), d.getFullYear(), d.getMonth(), d.getDate(),
                d.getHours(), d.getMinutes(), d.getSeconds(),
                Date.parse("2024-03-15T08:09:10.025Z") === d.getTime(),
                me instanceof Error, me instanceof MyErr, me.message, me.code,
                te instanceof Error, te instanceof TypeError,
                [] instanceof Array, new Map() instanceof Map, new Set() instanceof Set,
                /a/ instanceof RegExp, Promise.resolve(1) instanceof Promise,
                add.call({ base: 1 }, 2, 3), add.apply({ base: 1 }, [4, 5]),
                bound(3), add.length, add.name,
                "apple" < "banana", "zebra" > "ant", "abc"[1],
                "hello".substring(4, 1), "hello".substring(-2, 2), "hello".slice(2, undefined),
                parseInt("12px", 10), parseFloat("12.5px"), Number.isNaN(parseInt("10", 37)),
                Number.isNaN(Math.max(1, NaN)), Number.isNaN(Math.min(1, NaN)),
                Math.random() >= 0 && Math.random() < 1,
                bits, acc.v, typeof desc.get === "function",
                new Box().x, Box.y,
                encodeURI("a b?c=1#d"), decodeURI("a%20b%23d"),
            ].join("|");
            "#,
        ).unwrap();
        let expected = [
            "123", "AB", "C",
            "false", "true", "42", "true",
            "true", "true",
            "true", "2", "a---z",
            "2,3",
            "true", "false",
            "2024-03-15T08:09:10.025Z", "2024", "2", "15",
            "8", "9", "10",
            "true",
            "true", "true", "bad", "400",
            "true", "true",
            "true", "true", "true",
            "true", "true",
            "6", "10",
            "15", "1", "add",
            "true", "true", "b",
            "ell", "he", "llo",
            "12", "12.5", "true",
            "true", "true",
            "true",
            "13", "14", "true",
            "6", "2",
            "a%20b?c=1#d", "a b%23d",
        ].join("|");
        assert_eq!(out.to_str_val(), expected);
    }

    #[test]
    fn phase2_fetch_headers_and_cyclic_to_json() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        js.eval(
            r#"
            const h = new Headers({ "X-Foo": "bar" });
            h.append("X-Multi", "1");
            fetch("/data", { method: "POST", headers: h, body: "ok" });
            const cyc = { name: "loop" };
            cyc.self = cyc;
            const serialized = JSON.stringify(cyc);
            "#,
        ).unwrap();
        assert_eq!(js.ctx.pending_fetches.len(), 1);
        let req = js.ctx.pending_fetches.pop().unwrap();
        assert!(req.headers.iter().any(|(k, v)| k == "x-foo" && v == "bar"));
        assert!(req.headers.iter().any(|(k, v)| k == "x-multi" && v == "1"));
        assert!(js.eval("serialized").unwrap().to_str_val().contains("\"name\":\"loop\""));
    }

    #[test]
    fn phase2_dom_style_dataset_expandos_and_web_apis() {
        let mut sw = JsEngine::new(None, "chrome-extension://ext1/sw.js", None, None);
        assert_eq!(sw.eval("self.document === undefined").unwrap().to_str_val(), "true");
        let apis = sw.eval(
            r#"
            localStorage.setItem("k", "v");
            sessionStorage.setItem("s", "1");
            let wCount = 0;
            const onHit = () => { wCount++; };
            window.addEventListener("ping", onHit);
            window.removeEventListener("ping", onHit);
            const u = new URL("https://example.com:8443/path?a=1&b=2#top");
            const ce = new CustomEvent("custom", { detail: 99, cancelable: true });
            ce.preventDefault();
            [
                localStorage.getItem("k"), localStorage.length, sessionStorage.getItem("s"),
                location.protocol, location.hostname, location.host, location.port, location.pathname,
                typeof navigator.userAgent === "string" && navigator.userAgent.length > 0,
                performance.now() >= 0,
                /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(crypto.randomUUID()),
                u.host, u.port, u.searchParams.get("b"),
                ce instanceof Event, ce.detail, ce.defaultPrevented,
            ].join("|");
            "#,
        ).unwrap();
        assert_eq!(
            apis.to_str_val(),
            "v|1|1|chrome-extension:|ext1|ext1||/sw.js|true|true|true|example.com:8443|8443|2|true|99|true"
        );

        let doc = Rc::new(RefCell::new(html::parse_html(r#"<html><body><div id="el" data-old="1">Hi</div><span>S</span></body></html>"#)));
        let mut js = JsEngine::new(Some(doc.clone()), "https://example.com/a?q=1#h", None, None);
        let out = js.eval(
            r#"
            const el = document.getElementById("el");
            el.style.setProperty("background-color", "red");
            const bg = el.style.getPropertyValue("background-color");
            el.style.color = "";
            el.dataset.fooBar = "baz";
            el.customProp = 777;
            el.disabled = true;
            location.href = "/next";
            [
                bg, el.dataset.fooBar, el.customProp,
                el.nodeType, el.nodeName, el.disabled,
                el.nextSibling !== null, el.firstChild !== null,
                location.search, location.hash,
            ].join("|");
            "#,
        ).unwrap();
        assert_eq!(out.to_str_val(), "red|baz|777|1|DIV|true|true|true|?q=1|#h");
        assert_eq!(js.ctx.nav_request.as_deref(), Some("https://example.com/next"));
        let el_id = doc.borrow().get_element_by_id("el").unwrap();
        assert_eq!(doc.borrow().get_attr(el_id, "data-foo-bar"), Some("baz"));
        assert!(doc.borrow().get_attr(el_id, "style").unwrap_or("").contains("background-color:red;"));
    }

    #[test]
    fn phase2_async_for_continue_and_this() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        js.eval(
            r#"
            let asyncRes = "";
            const obj = {
                base: 100,
                async run() {
                    let sum = 0;
                    for (let i = 0; i < 5; i++) {
                        if (i === 2) continue;
                        sum += await Promise.resolve(i);
                    }
                    asyncRes = `${this.base + sum}`;
                }
            };
            obj.run();
            "#,
        ).unwrap();
        assert_eq!(js.eval("asyncRes").unwrap().to_str_val(), "108");
    }

    #[test]
    fn p2_mutation_observer_abort_text_codec_blob_and_ports() {
        let doc = Rc::new(RefCell::new(html::parse_html(r#"<html><body><div id="root"></div></body></html>"#)));
        let mut js = JsEngine::new(Some(doc), "https://example.com/", None, None);
        let mo_res = js.eval(
            r#"
            const root = document.getElementById("root");
            let seen = 0;
            let lastType = "";
            let sameTarget = false;
            const obs = new MutationObserver((records, o) => {
                seen += records.length;
                if (records.length > 0) {
                    lastType = records[0].type;
                    sameTarget = records[0].target === root && o === obs;
                }
            });
            obs.observe(root, { childList: true });
            const child = document.createElement("span");
            root.appendChild(child);
            const taken = obs.takeRecords();
            const child2 = document.createElement("p");
            root.appendChild(child2);
            taken.length + ":" + taken[0].type;
            "#,
        ).unwrap();
        assert_eq!(mo_res.to_str_val(), "1:childList");
        assert_eq!(js.eval("seen + ':' + lastType + ':' + sameTarget").unwrap().to_str_val(), "1:childList:true");

        let abort_codec = js.eval(
            r#"
            const pre = AbortSignal.abort("stopped");
            let preErr = "";
            fetch("/pre", { signal: pre }).catch(e => { preErr = e.name + ":" + e.message; });
            let threw = false;
            try { pre.throwIfAborted(); } catch (e) { threw = e === "stopped"; }

            const ctrl = new AbortController();
            let abortEv = 0;
            const onAbort = () => { abortEv++; };
            ctrl.signal.addEventListener("abort", onAbort);
            let liveErr = "";
            fetch("/live", { signal: ctrl.signal }).catch(e => { liveErr = e.name; });
            ctrl.abort();
            ctrl.signal.removeEventListener("abort", onAbort);

            const enc = new TextEncoder();
            const bytes = enc.encode("hi!");
            const sub = bytes.subarray(0, 2);
            sub[0] = 72;
            const slc = bytes.slice(0, 2);
            slc[0] = 65;
            const copy = new Uint8Array(bytes.buffer, 0, bytes.byteLength);
            const extra = Uint8Array.from([1, 2]);
            const target = new Uint8Array(4);
            target.set(extra, 2);
            const dec = new TextDecoder();
            const decoded = dec.decode(bytes);
            const abSliced = new Uint8Array(bytes.buffer.slice(1, 3));

            const blob = new Blob(["ab", new Uint8Array([99])], { type: "text/plain" });
            let blobText = "";
            let blobLen = 0;
            blob.text().then(t => { blobText = t; });
            blob.slice(1, 3).arrayBuffer().then(b => { blobLen = b.byteLength; });
            [threw, ctrl.signal.aborted, abortEv, bytes[0], slc[0], copy[0], target[2], target[3], decoded, dec.decode(abSliced), blob.size, blob.type].join("|");
            "#,
        ).unwrap();
        assert_eq!(abort_codec.to_str_val(), "true|true|1|72|65|72|1|2|Hi!|i!|3|text/plain");
        assert_eq!(js.eval("preErr + '|' + liveErr + '|' + blobText + '|' + blobLen").unwrap().to_str_val(), "AbortError:stopped|AbortError|abc|2");
        assert!(js.ctx.pending_fetches.is_empty());

        let tmp = std::env::temp_dir().join(format!("madify-p2-js-{}", std::process::id()));
        let ext_dir = tmp.join("ext_p2");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(ext_dir.join("manifest.json"), r#"{"manifest_version":3,"name":"P2","version":"1.0","permissions":["storage","scripting"]}"#).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[("ext_p2".into(), ext_dir, true, false)]);

        let mut ext_js = JsEngine::new(None, "chrome-extension://ext_p2/", Some(rt.clone()), Some("ext_p2"));
        ext_js.eval(
            r##"
            let errOnCb = "none";
            chrome.storage.local.set("bad-items", () => {
                errOnCb = chrome.runtime.lastError ? chrome.runtime.lastError.message : "cleared";
            });
            let okCleared = "";
            chrome.storage.local.set({ ok: 1 }, () => {
                okCleared = chrome.runtime.lastError === null ? "yes" : "no";
            });
            let bytesInUse = -1;
            chrome.storage.local.getBytesInUse(["ok"], n => { bytesInUse = n; });
            chrome.action.setBadgeTextColor({ color: "#112233" });

            const fnExec = x => x + 10;
            chrome.scripting.executeScript({ target: { tabId: 3 }, func: fnExec, args: [5] });

            chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
                setTimeout(() => {
                    sendResponse({ delayed: msg.v * 2 });
                    sendResponse({ delayed: 999 });
                }, 0);
                return true;
            });

            const p = chrome.runtime.connect({ name: "chan" });
            let portMsgs = [];
            let portClosed = false;
            p.onMessage.addListener(m => { portMsgs.push(m.k); });
            p.onDisconnect.addListener(() => { portClosed = true; });
            p.postMessage({ hello: 1 });
            "##,
        ).unwrap();
        assert_eq!(ext_js.eval("errOnCb + '|' + okCleared + '|' + bytesInUse").unwrap().to_str_val(), "items must be object|yes|5");
        let injected = ext_js.ctx.host_cmds.iter().find_map(|c| match c { HostCmd::InjectScript { js, .. } => Some(js.clone()), _ => None }).unwrap();
        assert_eq!(injected, "(x => x + 10)(5.0);");

        let d = ext_js.dispatch_runtime_message(&json!({ "v": 21 }), &json!({}), 77);
        assert!(matches!(d, RuntimeMsgResult::Deferred));
        ext_js.tick_timers(Instant::now() + Duration::from_millis(5));
        let async_replies: Vec<(u64, Value)> = ext_js.ctx.out_ext_msgs.iter().filter_map(|m| match m {
            OutExtMsg::AsyncReply { reply_id, value } => Some((*reply_id, value.clone())),
            _ => None,
        }).collect();
        assert_eq!(async_replies.len(), 1);
        assert_eq!(async_replies[0].0, 77);
        assert_eq!(async_replies[0].1["delayed"].as_f64(), Some(42.0));

        let port_id = ext_js.ctx.out_ext_msgs.iter().find_map(|m| match m {
            OutExtMsg::PortConnect { port_id, name, .. } if name == "chan" => Some(*port_id),
            _ => None,
        }).expect("expected PortConnect");
        assert!(ext_js.ctx.out_ext_msgs.iter().any(|m| matches!(m, OutExtMsg::PortMessage { port_id: pid, from_bg: false, .. } if *pid == port_id)));
        ext_js.dispatch_port_message(port_id, &json!({ "k": "pong" }));
        ext_js.dispatch_port_disconnect(port_id);
        assert_eq!(ext_js.eval("portMsgs.join(',') + '|' + portClosed").unwrap().to_str_val(), "pong|true");

        let mut bg2 = JsEngine::new(None, "chrome-extension://ext_p2/bg.js", Some(rt), Some("ext_p2"));
        bg2.eval("let gotPort = ''; chrome.runtime.onConnect.addListener(p => { gotPort = p.name; p.onMessage.addListener(m => { gotPort += ':' + m.x; }); });").unwrap();
        bg2.dispatch_port_connect("ext_p2", 9001, "from-tab", &json!({ "tab": { "id": 1 } }), true);
        bg2.dispatch_port_message(9001, &json!({ "x": 7 }));
        assert_eq!(bg2.eval("gotPort").unwrap().to_str_val(), "from-tab:7");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pass1_prototype_chain_eval_and_function() {
        let doc = Rc::new(RefCell::new(html::parse_html(r#"<html><body><div id="d"></div></body></html>"#)));
        let mut js = JsEngine::new(Some(doc), "https://example.com/", None, None);
        let out = js.eval(
            r#"
            function Person(name) { this.name = name; }
            Person.prototype.greet = function() { return "hi " + this.name; };
            const p = new Person("Ada");
            const sliced = Array.prototype.slice.call({ 0: "a", 1: "b", 2: "c", length: 3 }, 1);
            const proto = { kind: "proto" };
            const child = Object.create(proto);
            const dyn = new Function("a", "b", "return a * b + 1");
            const [directEval, indirectEval] = (function() {
                let x = 7;
                return [eval("x + 3"), (0, eval)("typeof x")];
            })();
            const base = { v: 1 };
            const sub = {};
            Object.setPrototypeOf(sub, base);
            const dproto = {};
            dproto.__proto__ = { inherited: 42 };
            let cycThrew = false;
            try { const a = {}; a.__proto__ = a; } catch (e) { cycThrew = e instanceof TypeError; }
            const el = document.getElementById("d");
            [
                Object.prototype.toString.call([]),
                Object.prototype.toString.call({}),
                Object.prototype.toString.call(/a/),
                Object.prototype.toString.call(new Date(0)),
                Object.prototype.toString.call(new Map()),
                Object.prototype.toString.call(new Set()),
                Object.prototype.toString.call(new Error("e")),
                Object.prototype.toString.call(null),
                Object.prototype.toString.call(undefined),
                Object.prototype.toString.call(() => {}),
                Object.prototype.toString.call("s"),
                Object.prototype.toString.call(1),
                Object.prototype.toString.call(true),
                Object.prototype.toString.call(Symbol("k")),
                Object.prototype.toString.call(1n),
                sliced.join(","),
                p.greet(),
                p instanceof Person,
                p.constructor === Person,
                child.kind,
                Object.getPrototypeOf(child) === proto,
                Object.getPrototypeOf(Object.create(null)) === null,
                sub.v,
                dproto.inherited,
                cycThrew,
                directEval,
                indirectEval,
                dyn(6, 7),
                el instanceof HTMLElement,
                el instanceof Element,
                el instanceof Node,
                el instanceof EventTarget,
            ].join("|");
            "#,
        ).unwrap();
        assert_eq!(
            out.to_str_val(),
            "[object Array]|[object Object]|[object RegExp]|[object Date]|[object Map]|[object Set]|[object Error]|[object Null]|[object Undefined]|[object Function]|[object String]|[object Number]|[object Boolean]|[object Symbol]|[object BigInt]|b,c|hi Ada|true|true|proto|true|true|1|42|true|10|undefined|43|true|true|true|true"
        );
    }

    #[test]
    fn pass1_regex_metadata_lookbehind_and_han() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        let out = js.eval(
            r#"
            const m = /(?<word>\w+)-(\d+)/.exec("xx ab-42 yy");
            const han = /\p{Script=Han}+/u.exec("hi 漢字 ok");
            const lb = /(?<=\$)\d+/.exec("price $99");
            const m2 = "zz id-7".match(/(?<k>\w+)-(\d+)/);
            [
                Array.isArray(m), m[0], m.index, m.input, m.groups.word, m[2],
                Object.getPrototypeOf(m.groups) === null,
                /plain/.exec("plain").groups === undefined,
                han[0], han.index,
                lb[0],
                m2.index, m2.groups.k,
            ].join("|");
            "#,
        ).unwrap();
        assert_eq!(out.to_str_val(), "true|ab-42|3|xx ab-42 yy|ab|42|true|true|漢字|3|99|3|id");
    }

    #[test]
    fn pass1_es_features_templates_private_gen_args_destructure_labels_asi() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        let out = js.eval(
            r##"
            function tag(strs, ...vals) {
                return strs.raw.join("#") + "/" + strs.join("#") + "/" + vals.join(",");
            }
            const t = tag`a\n${1}${2}b`;
            class Secret {
                #val = 10;
                getVal() { return this.#val; }
                setVal(v) { this.#val = v; }
                has(o) { return #val in o; }
                #dbl() { return this.#val * 2; }
                dbl() { return this.#dbl(); }
            }
            const s = new Secret();
            s.setVal(21);
            function* inner() { yield 2; yield 3; }
            function* gen() { yield 1; yield* inner(); yield 4; }
            const gvals = [...gen()];
            function sumArgs() {
                return Array.prototype.slice.call(arguments).reduce((a, b) => a + b, 0);
            }
            let a, b, c, d, rest;
            [a, , b = 99, ...rest] = [10, 20];
            ({ x: c, y: d = 5 } = { x: 7 });
            let stopped = "";
            outer: for (let i = 0; i < 4; i++) {
                for (let j = 0; j < 4; j++) {
                    if (i === 1 && j === 2) { stopped = i + ":" + j; break outer; }
                }
            }
            function asi() {
                return
                123;
            }
            [t, s.getVal(), s.dbl(), s.has(s), s.has({}), gvals.join(","), sumArgs(1, 2, 3, 4), a, b, rest.length, c, d, stopped, asi() === undefined].join("|");
            "##,
        ).unwrap();
        assert_eq!(out.to_str_val(), "a\\n##b/a\n##b/1,2|21|42|true|false|1,2,3,4|10|10|99|0|7|5|1:2|true");
    }

    #[test]
    fn pass1_bigint_symbol_proxy_reflect_weak_typed_dataview_intl() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        let out = js.eval(
            r#"
            const bi = 9007199254740993n + 2n;
            const sym = Symbol("id");
            const gf = Symbol.for("shared");
            const iterObj = {
                [Symbol.iterator]() {
                    let i = 0;
                    return { next() { return i < 3 ? { value: i++ * 10, done: false } : { value: undefined, done: true }; } };
                }
            };
            const holder = { [sym]: 55, vis: 1 };
            const backing = { a: 1 };
            const px = new Proxy(backing, {
                get(t, k) { return k in t ? t[k] * 10 : -1; },
                set(t, k, v) { t[k] = v + 1; return true; },
                has(t, k) { return k === "ghost" || k in t; }
            });
            px.b = 4;
            const rev = Proxy.revocable({ k: 9 }, {});
            rev.revoke();
            let revThrew = false;
            try { rev.proxy.k; } catch (e) { revThrew = e instanceof TypeError; }
            const wm = new WeakMap();
            const ws = new WeakSet();
            const key = {};
            wm.set(key, "secret");
            ws.add(key);
            const f32 = new Float32Array(2);
            f32[0] = 1.5;
            const dv = new DataView(new ArrayBuffer(8));
            dv.setInt32(0, 0x01020304, false);
            dv.setFloat32(4, 2.5, true);
            const nf = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD" }).format(1234.5);
            const pr = new Intl.PluralRules("en-US", { type: "ordinal" }).select(2);
            const lf = new Intl.ListFormat("en-US", { type: "conjunction" }).format(["a", "b", "c"]);
            const rtf = new Intl.RelativeTimeFormat("en-US", { numeric: "auto" }).format(-1, "day");
            [
                typeof bi, bi.toString(), (1n == 1), (1n === 1),
                typeof sym, Symbol.keyFor(gf), holder[sym], Object.keys(holder).join(","),
                [...iterObj].join(","),
                px.a, px.b, backing.b, ("ghost" in px), Reflect.get(backing, "a"), Reflect.ownKeys(backing).length,
                revThrew,
                wm.get(key), ws.has(key),
                f32[0], f32.byteLength, dv.getInt32(0, false), dv.getInt32(0, true), dv.getFloat32(4, true),
                nf, pr, lf, rtf,
            ].join("|");
            "#,
        ).unwrap();
        assert_eq!(
            out.to_str_val(),
            "bigint|9007199254740995|true|false|symbol|shared|55|vis|0,10,20|10|50|5|true|1|2|true|secret|true|1.5|8|16909060|67305985|2.5|$1,234.50|two|a, b, and c|yesterday"
        );
    }

    #[test]
    fn pass1_async_switch_dowhile_new_and_high_step_budget() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        js.eval(
            r#"
            class Box { constructor(v) { this.v = v; } }
            let asyncOut = "";
            async function work(k) {
                let s = "";
                switch (k) {
                    case 1: s += await Promise.resolve("one"); break;
                    default: s += "def";
                }
                let i = 0;
                do {
                    i += await Promise.resolve(1);
                } while (i < 2);
                const b = new Box(await Promise.resolve(42));
                asyncOut = s + ":" + i + ":" + b.v;
            }
            work(1);
            "#,
        ).unwrap();
        assert_eq!(js.eval("asyncOut").unwrap().to_str_val(), "one:2:42");

        js.ctx.deadline = Some(Instant::now() + Duration::from_secs(15));
        let count = js.eval("let n = 0; for (let i = 0; i < 320000; i++) { n += 1; } n;").unwrap();
        js.ctx.deadline = None;
        assert_eq!(count.to_num(), 320000.0);
    }

    #[test]
    fn pass2_xhr_formdata_domparser_storage_history_events() {
        let tmp_file = std::env::temp_dir().join(format!("madify_ls_test_{}.json", std::process::id()));
        let _ = std::fs::remove_file(&tmp_file);
        let store = OriginStorage::new(Some(tmp_file.clone()));

        let doc = Rc::new(RefCell::new(html::parse_html(
            r#"<html><body>
                <form id="f"><input name="user" value="alice"><input name="role" value="admin"></form>
                <div id="outer"><button id="inner">Go</button></div>
            </body></html>"#,
        )));
        let mut js = JsEngine::new(Some(doc), "https://a.example/start", None, None);
        js.set_local_storage(store.clone());
        js.set_user_gesture(true);
        js.set_opened_by_script(true);

        let setup = js.eval(
            r#"
            localStorage.setItem("tok", "abc");

            // History + window open/close
            const popStates = [];
            window.addEventListener("popstate", (e) => popStates.push(e.state && e.state.p));
            history.pushState({ p: 2 }, "", "/page2");
            history.replaceState({ p: 20 }, "", "/page2b");
            history.back();
            history.forward();
            const popup = window.open("/popup");
            popup.close();
            window.close();

            // FormData + fetch multipart serialization
            const fd = new FormData(document.getElementById("f"));
            fd.append("extra", "1");
            fd.append("extra", "2");
            fd.set("role", "owner");
            const fdPairs = [...fd].map(([k, v]) => k + "=" + v).join(",");
            fetch("/upload", { method: "POST", body: fd });

            // DOMParser
            const parsed = new DOMParser().parseFromString("<html><head><title>Sub</title></head><body><p id='p' data-k='v'>Hello</p></body></html>", "text/html");
            const dpOut = parsed.title + ":" + parsed.getElementById("p").textContent + ":" + parsed.querySelector("p").getAttribute("data-k");

            // 3-phase events + once + passive + stopPropagation
            const log = [];
            const outer = document.getElementById("outer");
            const inner = document.getElementById("inner");
            window.addEventListener("click", (e) => log.push("wCap:" + e.eventPhase), true);
            document.addEventListener("click", (e) => log.push("dCap:" + e.eventPhase), true);
            outer.addEventListener("click", (e) => log.push("oCap:" + e.eventPhase), { capture: true, once: true });
            inner.addEventListener("click", (e) => {
                log.push("t:" + e.eventPhase);
                e.preventDefault();
            }, { passive: true });
            inner.addEventListener("click", (e) => {
                log.push("t2:" + e.defaultPrevented);
                e.preventDefault();
            });
            outer.addEventListener("click", (e) => log.push("oBub:" + e.eventPhase + ":" + e.defaultPrevented));
            inner.click();
            inner.click();

            // Async XMLHttpRequest
            const xhr = new XMLHttpRequest();
            const xhrEvents = [];
            xhr.responseType = "json";
            xhr.addEventListener("readystatechange", () => xhrEvents.push("rs" + xhr.readyState));
            xhr.onload = () => xhrEvents.push("load:" + xhr.status + ":" + xhr.response.ok + ":" + xhr.getResponseHeader("X-Test"));
            xhr.onloadend = () => xhrEvents.push("end");
            xhr.open("GET", "/api/data", true);
            xhr.send();

            [
                localStorage.getItem("tok"),
                history.length,
                history.state.p,
                location.pathname,
                popStates.join(","),
                fdPairs,
                dpOut,
                log.join(","),
            ].join("|");
            "#,
        ).unwrap();
        assert_eq!(
            setup.to_str_val(),
            "abc|2|20|/page2b||user=alice,role=owner,extra=1,extra=2|Sub:Hello:v|wCap:1,dCap:1,oCap:1,t:2,t2:false,oBub:3:true,wCap:1,dCap:1,t:2,t2:false,oBub:3:true"
        );
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::HistoryGo(-1))));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::HistoryGo(1))));
        js.sync_history_state(0, "https://a.example/start", true);
        js.sync_history_state(1, "https://a.example/page2b", true);
        assert_eq!(js.eval("popStates.join(',')").unwrap().to_str_val(), ",20");

        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::HistoryPush(u) if u == "https://a.example/page2")));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::HistoryReplace(u) if u == "https://a.example/page2b")));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::OpenTab(u) if u == "https://a.example/popup")));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::CloseTab)));

        // Origin isolation via persisted OriginStorage
        let reloaded = OriginStorage::new(Some(tmp_file.clone()));
        let mut js_b = JsEngine::new(None, "https://b.example/", None, None);
        js_b.set_local_storage(reloaded.clone());
        assert_eq!(js_b.eval("localStorage.getItem('tok') === null").unwrap().to_str_val(), "true");
        let mut js_a2 = JsEngine::new(None, "https://a.example/", None, None);
        js_a2.set_local_storage(reloaded);
        assert_eq!(js_a2.eval("localStorage.getItem('tok')").unwrap().to_str_val(), "abc");
        let _ = std::fs::remove_file(&tmp_file);

        // Verify multipart fetch body and resolve XHR
        assert_eq!(js.ctx.pending_fetches.len(), 2);
        let fd_req = js.ctx.pending_fetches.remove(0);
        let ct = fd_req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.as_str()).unwrap_or("");
        assert!(ct.starts_with("multipart/form-data; boundary="));
        let body_s = String::from_utf8_lossy(fd_req.body.as_deref().unwrap_or(&[]));
        assert!(body_s.contains("name=\"user\"") && body_s.contains("alice") && body_s.contains("owner"));

        let xhr_req = js.ctx.pending_fetches.remove(0);
        js.resolve_fetch(xhr_req.fetch_id, Ok(HttpResponse {
            final_url: "https://a.example/api/data".into(),
            status: 200,
            status_text: "OK".into(),
            headers: vec![("X-Test".into(), "yes".into()), ("Content-Type".into(), "application/json".into())],
            content_type: "application/json".into(),
            content_disposition: String::new(),
            content_length: None,
            content_range: String::new(),
            redirected: false,
            body: br#"{"ok":true}"#.to_vec(),
        }));
        assert_eq!(js.eval("xhrEvents.join(',')").unwrap().to_str_val(), "rs1,rs2,rs3,rs4,load:200:true:yes,end");
    }

    #[test]
    fn pass2_layout_bridge_matchmedia_observers_custom_elements_shadow() {
        let doc = Rc::new(RefCell::new(html::parse_html(r#"<html><body><div id="box">Box</div><div id="host"></div></body></html>"#)));
        let box_id = doc.borrow().get_element_by_id("box").unwrap();
        let mut st = ComputedStyle::default();
        st.display = css::Display::Flex;
        st.color = css::Color { r: 255, g: 0, b: 0, a: 255 };
        st.background = css::Color { r: 0, g: 128, b: 255, a: 255 };
        st.font_size = 18.0;
        st.font_bold = true;
        let mut styles = vec![ComputedStyle::default(); doc.borrow().nodes.len()];
        styles[box_id.0] = st;
        let mut node_rects = HashMap::new();
        node_rects.insert(box_id, crate::web::layout::RectF { x: 20.0, y: 50.0, w: 200.0, h: 100.0 });
        let bridge = Rc::new(RefCell::new(LayoutBridge {
            styles,
            node_rects,
            vw: 1024.0,
            vh: 768.0,
            scroll_x: 0.0,
            scroll_y: 10.0,
            total_w: 1024.0,
            total_h: 2000.0,
            dpr: 2.0,
            dark: true,
            pending_scroll: None,
            focused_node: None,
            ..Default::default()
        }));

        let mut js = JsEngine::new(Some(doc), "https://example.com/", None, None);
        js.set_layout_bridge(bridge.clone());

        let out = js.eval(
            r#"
            const box = document.getElementById("box");
            const cs = window.getComputedStyle(box);
            const r = box.getBoundingClientRect();
            window.scrollTo({ left: 5, top: 25 });
            window.scrollBy(3, 5);
            const mm1 = window.matchMedia("(min-width: 800px)").matches;
            const mm2 = window.matchMedia("(prefers-color-scheme: dark)").matches;
            const mm3 = window.matchMedia("(max-width: 400px)").matches;

            const ioLog = [];
            const roLog = [];
            const io = new IntersectionObserver((ents) => {
                for (const e of ents) ioLog.push(e.isIntersecting + ":" + Math.round(e.intersectionRatio * 100));
            });
            const ro = new ResizeObserver((ents) => {
                for (const e of ents) roLog.push(e.contentRect.width + "x" + e.contentRect.height);
            });
            io.observe(box);
            ro.observe(box);

            // Custom elements + lifecycle
            const ceLog = [];
            let definedName = "";
            customElements.whenDefined("x-card").then((ctor) => { definedName = typeof ctor; });
            class XCard extends HTMLElement {
                static get observedAttributes() { return ["data-mode"]; }
                connectedCallback() { ceLog.push("conn"); }
                disconnectedCallback() { ceLog.push("disc"); }
                attributeChangedCallback(n, o, v) { ceLog.push("attr:" + n + ":" + o + ":" + v); }
            }
            customElements.define("x-card", XCard);
            const card = document.createElement("x-card");
            document.body.appendChild(card);
            card.setAttribute("data-mode", "dark");
            card.remove();

            // createElementNS + Shadow DOM
            const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
            const host = document.getElementById("host");
            const sr = host.attachShadow({ mode: "open" });
            const p = document.createElement("p");
            p.textContent = "shadow";
            sr.appendChild(p);
            const host2 = document.createElement("div");
            host2.attachShadow({ mode: "closed" });

            [
                cs.display, cs.color, cs.getPropertyValue("background-color"), cs.fontSize, cs.fontWeight,
                r.x, r.y, r.width, r.height, box.offsetWidth, box.offsetHeight,
                window.innerWidth, window.devicePixelRatio, window.scrollX, window.scrollY,
                mm1, mm2, mm3,
                ceLog.join(","),
                svg.namespaceURI, host.shadowRoot === sr, sr.host === host, sr.querySelector("p").textContent, host2.shadowRoot === null,
            ].join("|");
            "#,
        ).unwrap();
        assert_eq!(
            out.to_str_val(),
            "flex|rgb(255, 0, 0)|rgb(0, 128, 255)|18px|700|20|40|200|100|200|100|1024|2|8|30|true|true|false|conn,attr:data-mode:null:dark,disc|http://www.w3.org/2000/svg|true|true|shadow|true"
        );
        assert_eq!(js.eval("definedName").unwrap().to_str_val(), "function");
        assert_eq!(bridge.borrow().pending_scroll, Some((8.0, 30.0)));

        js.flush_observers();
        js.flush_observers();
        assert_eq!(js.eval("ioLog.join(',') + '|' + roLog.join(',')").unwrap().to_str_val(), "true:100|200x100");
        bridge.borrow_mut().node_rects.insert(box_id, crate::web::layout::RectF { x: 20.0, y: 740.0, w: 300.0, h: 120.0 });
        js.flush_observers();
        assert_eq!(js.eval("ioLog.join(',') + '|' + roLog.join(',')").unwrap().to_str_val(), "true:100,true:48|200x100,300x120");
    }

    #[test]
    fn pass2_mutation_records_response_arraybuffer_crypto_canvas_media() {
        let doc = Rc::new(RefCell::new(html::parse_html(r#"<html><body><div id="r"><span>hi</span></div><canvas id="c"></canvas><video id="v" src="https://example.com/a.mp4"></video></body></html>"#)));
        let mut js = JsEngine::new(Some(doc.clone()), "https://example.com/", None, None);

        let setup = js.eval(
            r#"
            // Real MutationObserver records
            const r = document.getElementById("r");
            const txt = r.firstChild.firstChild;
            const recs = [];
            const mo = new MutationObserver((list) => {
                for (const m of list) recs.push(m.type + ":" + (m.attributeName || "") + ":" + (m.oldValue || "") + ":" + m.addedNodes.length + ":" + m.removedNodes.length);
            });
            mo.observe(r, { childList: true, attributes: true, characterData: true, subtree: true, attributeOldValue: true, characterDataOldValue: true, attributeFilter: ["data-a"] });
            r.setAttribute("data-a", "v1");
            r.setAttribute("data-a", "v2");
            r.setAttribute("data-skip", "x");
            txt.nodeValue = "bye";
            const added = document.createElement("em");
            r.appendChild(added);
            r.removeChild(added);

            // Crypto via BCryptGenRandom
            const bytes = new Uint8Array(16);
            const retSame = crypto.getRandomValues(bytes) === bytes;
            let quotaErr = false;
            try { crypto.getRandomValues(new Uint8Array(65537)); } catch (e) { quotaErr = e.name === "QuotaExceededError"; }
            let floatErr = false;
            try { crypto.getRandomValues(new Float32Array(4)); } catch (e) { floatErr = e.name === "TypeError"; }
            const uuidOk = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(crypto.randomUUID());

            // Canvas 2D + PNG data URL
            const c = document.getElementById("c");
            c.width = 4;
            c.height = 4;
            const ctx = c.getContext("2d");
            ctx.fillStyle = "rgb(255, 0, 0)";
            ctx.fillRect(0, 0, 2, 2);
            const px = ctx.getImageData(0, 0, 1, 1).data;
            const pngUrl = c.toDataURL();
            const mw = ctx.measureText("abcd").width;

            // HTMLMediaElement
            const v = document.getElementById("v");
            v.volume = 0.5;
            v.muted = true;
            v.playbackRate = 1.5;
            v.currentTime = 12.5;
            let played = false;
            v.play().then(() => { played = true; });
            v.requestFullscreen();
            v.requestPictureInPicture();
            const fsSame = document.fullscreenElement === v;
            const pipSame = document.pictureInPictureElement === v;
            document.exitFullscreen();
            v.pause();

            // Response.arrayBuffer & blob
            fetch("/bin");

            [
                retSame, quotaErr, floatErr, uuidOk,
                px[0] + "," + px[1] + "," + px[2] + "," + px[3],
                pngUrl.startsWith("data:image/png;base64,"),
                mw > 0,
                v.volume, v.muted, v.playbackRate, v.currentTime, v.paused, fsSame, pipSame, document.fullscreenElement === null,
            ].join("|");
            "#,
        ).unwrap();
        assert_eq!(
            setup.to_str_val(),
            "true|true|true|true|255,0,0,255|true|true|0.5|true|1.5|12.5|true|true|true|true"
        );
        assert_eq!(js.eval("played").unwrap().to_str_val(), "true");
        assert!(js.eval("recs.join('|')").unwrap().to_str_val().contains("attributes:data-a:v1:0:0"));
        assert!(js.eval("recs.join('|')").unwrap().to_str_val().contains("characterData::hi:0:0"));
        assert!(!js.eval("recs.join('|')").unwrap().to_str_val().contains("data-skip"));
        assert!(js.eval("recs.join('|')").unwrap().to_str_val().contains("childList::"));

        // Disconnect clears mutation_logging
        js.eval("mo.disconnect();").unwrap();
        assert!(!doc.borrow().mutation_logging);

        // Verify valid PNG bytes in canvas data URL
        let png_b64 = js.eval("pngUrl.split(',')[1]").unwrap().to_str_val();
        let png_bytes = b64_decode(&png_b64).unwrap();
        assert_eq!(&png_bytes[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);

        // Verify OutMediaCmd sequence
        assert!(js.ctx.out_media_cmds.iter().any(|c| matches!(c, OutMediaCmd::SetVolume(_, v) if (*v - 0.5).abs() < 0.01)));
        assert!(js.ctx.out_media_cmds.iter().any(|c| matches!(c, OutMediaCmd::SetMute(_, true))));
        assert!(js.ctx.out_media_cmds.iter().any(|c| matches!(c, OutMediaCmd::SetRate(_, r) if (*r - 1.5).abs() < 0.01)));
        assert!(js.ctx.out_media_cmds.iter().any(|c| matches!(c, OutMediaCmd::Seek(_, t) if (*t - 12.5).abs() < 0.01)));
        assert!(js.ctx.out_media_cmds.iter().any(|c| matches!(c, OutMediaCmd::Play(_, u) if u == "https://example.com/a.mp4")));
        assert!(js.ctx.out_media_cmds.iter().any(|c| matches!(c, OutMediaCmd::RequestFullscreen(_))));
        assert!(js.ctx.out_media_cmds.iter().any(|c| matches!(c, OutMediaCmd::RequestPip(_))));
        assert!(js.ctx.out_media_cmds.iter().any(|c| matches!(c, OutMediaCmd::ExitFullscreen)));
        assert!(js.ctx.out_media_cmds.iter().any(|c| matches!(c, OutMediaCmd::Pause(_))));

        // Resolve fetch and check Response.arrayBuffer() returns real ArrayBuffer & Response.blob() returns real Blob
        js.ctx.pending_fetches.clear();
        js.eval(
            r#"
            let abInfo = "";
            let blobInfo = "";
            fetch("/bin2").then(async (res) => {
                const ab = await res.arrayBuffer();
                const bl = await res.blob();
                abInfo = (ab instanceof ArrayBuffer) + ":" + ab.byteLength + ":" + new Uint8Array(ab)[0];
                blobInfo = (bl instanceof Blob) + ":" + bl.size + ":" + bl.type;
            });
            "#,
        ).unwrap();
        let f_req2 = js.ctx.pending_fetches.pop().unwrap();
        js.resolve_fetch(f_req2.fetch_id, Ok(HttpResponse {
            final_url: "https://example.com/bin2".into(),
            status: 200,
            status_text: "OK".into(),
            headers: vec![("Content-Type".into(), "application/octet-stream".into())],
            content_type: "application/octet-stream".into(),
            content_disposition: String::new(),
            content_length: None,
            content_range: String::new(),
            redirected: false,
            body: vec![42, 7, 9],
        }));
        assert_eq!(js.eval("abInfo + '|' + blobInfo").unwrap().to_str_val(), "true:3:42|true:3:application/octet-stream");
    }

    #[test]
    fn pass2_websocket_cmd_and_event_lifecycle() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        js.eval(
            r#"
            const events = [];
            const ws = new WebSocket("wss://example.com/ws", ["chat"]);
            ws.binaryType = "arraybuffer";
            ws.onopen = () => events.push("open:" + ws.readyState + ":" + ws.protocol);
            ws.addEventListener("message", (e) => {
                if (typeof e.data === "string") events.push("txt:" + e.data);
                else events.push("bin:" + (e.data instanceof ArrayBuffer) + ":" + new Uint8Array(e.data)[0]);
            });
            ws.onclose = (e) => events.push("close:" + ws.readyState + ":" + e.code + ":" + e.wasClean);
            ws.onerror = () => events.push("err");
            let sendWhileConnectingThrew = false;
            try { ws.send("early"); } catch (e) { sendWhileConnectingThrew = true; }
            "#,
        ).unwrap();
        assert_eq!(js.eval("sendWhileConnectingThrew").unwrap().to_str_val(), "true");

        assert_eq!(js.ctx.out_ws_cmds.len(), 1);
        let ws_id = match &js.ctx.out_ws_cmds[0] {
            OutWsCmd::Connect { ws_id, url, protocols, origin } => {
                assert_eq!(url, "wss://example.com/ws");
                assert_eq!(protocols, &vec!["chat".to_string()]);
                assert_eq!(origin.as_deref(), Some("https://example.com"));
                *ws_id
            }
            _ => panic!("expected Connect"),
        };

        js.on_ws_event(ws_id, WsEvent::Open("chat".into()));
        js.eval(
            r#"
            ws.send("hi");
            ws.send(new Uint8Array([9, 8]));
            ws.close(1000, "bye");
            "#,
        ).unwrap();
        assert_eq!(js.ctx.out_ws_cmds.len(), 4);
        assert!(matches!(&js.ctx.out_ws_cmds[1], OutWsCmd::SendText { text, .. } if text == "hi"));
        assert!(matches!(&js.ctx.out_ws_cmds[2], OutWsCmd::SendBinary { data, .. } if data == &vec![9, 8]));
        assert!(matches!(&js.ctx.out_ws_cmds[3], OutWsCmd::Close { code: 1000, reason, .. } if reason == "bye"));

        js.on_ws_event(ws_id, WsEvent::Text("hello".into()));
        js.on_ws_event(ws_id, WsEvent::Binary(vec![77, 88]));
        js.on_ws_event(ws_id, WsEvent::Error("warn".into()));
        js.on_ws_event(ws_id, WsEvent::Close(1000, "bye".into(), true));
        assert_eq!(
            js.eval("events.join('|')").unwrap().to_str_val(),
            "open:1:chat|txt:hello|bin:true:77|err|close:3:1000:true"
        );
    }

    #[test]
    fn wave2b_p0_safety_weakmap_and_drop() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        let out = js.eval(
            r#"
            const x = { a: 1, b: 2 };
            Object.assign(x, x);
            const d = { value: 7, enumerable: true };
            Object.defineProperty(d, "a", d);
            const cyc = [1];
            cyc.push(cyc);
            const flatLen = cyc.flat(Infinity).length;
            const selfStr = String(cyc);
            let rangeThrew = false;
            try { new Array(1e9); } catch (e) { rangeThrew = e.name === "RangeError"; }
            const wm = new WeakMap();
            const k = { id: 1 };
            wm.set(k, "ok");
            const got = wm.get(k);
            [x.a, d.a, flatLen >= 1, typeof selfStr === "string", rangeThrew, got, wm.has(k)].join("|");
            "#,
        ).unwrap();
        assert_eq!(out.to_str_val(), "1|7|true|true|true|ok|true");

        let obj_val = JsVal::Obj(make_obj());
        let weak_ref = match &obj_val {
            JsVal::Obj(o) => Rc::downgrade(o),
            _ => unreachable!(),
        };
        let wm_obj = make_obj();
        let store = Rc::new(RefCell::new(vec![(weak_key_of(&obj_val).unwrap(), JsVal::Num(1.0))]));
        wm_obj.borrow_mut().weak_map = Some(store.clone());
        drop(obj_val);
        assert_eq!(weak_ref.strong_count(), 0);
        store.borrow_mut().retain(|(ek, _)| ek.is_alive());
        assert!(store.borrow().is_empty());

        let doc = Rc::new(RefCell::new(html::parse_html(r#"<html><body><canvas id="c" width="20" height="20"></canvas></body></html>"#)));
        let mut cjs = JsEngine::new(Some(doc), "https://example.com/", None, None);
        let dims = cjs.eval(
            r#"
            const ctx = document.getElementById("c").getContext("2d");
            const img = ctx.createImageData(10000, 10000);
            img.width + "x" + img.height;
            "#,
        ).unwrap();
        assert_eq!(dims.to_str_val(), "4096x4096");
        drop(cjs);
        drop(js);
    }

    #[test]
    fn wave2b_lexer_and_parser_minified() {
        let mut js = JsEngine::new(None, "https://example.com/", None, None);
        let out = js.eval(
            r#"
            // HTML comment test
            <!-- single line comment
            const x = true;
            let r1 = false, r2 = false, r3 = false;
            if (x) r1 = /foo/.test("foo");
            let c = 1;
            while (c-- > 0) r2 = /a/.test("ba");
            if (x) {} /ab/.test("ab") && (r3 = true);
            const half = .5;
            const hex1 = 10..toString(16);
            const exp = 1e1_0 === 10000000000;
            const bigHex = 0x10000000000000000 > 0;
            const emoji = "\uD83D\uDE00";
            let ntOk = false;
            function Ctor() { ntOk = new.target === Ctor; }
            new Ctor();
            function Ctor2() { return new.target === Ctor2; }
            class S {
                static val = 0;
                static { this.val = 42; }
            }
            const o = { p: 1, q: 2 };
            let k;
            const keys = [];
            for (k in o) keys.push(k);
            let item;
            const items = [];
            for (item of [7, 8]) items.push(item);
            let caught = "";
            try { throw { message: "boom" }; } catch ({ message }) { caught = message; }
            const { "a-b": ab, [(() => "ck")()]: cv } = { "a-b": 9, ck: 11 };
            const tmpl = `${/* } */ "ok" // }
            }`;
            [r1, r2, r3, half, hex1, exp, bigHex, emoji, ntOk, Ctor2(), S.val, keys.sort().join(","), items.join(","), caught, ab, cv, tmpl.trim()].join("|");
            "#,
        ).unwrap();
        assert_eq!(out.to_str_val(), "true|true|true|0.5|a|true|true|😀|true|false|42|p,q|7,8|boom|9|11|ok");

        let mod_ns = js.eval_module("https://example.com/r.js", "export default /abc/i;", &HashMap::new()).unwrap();
        let def = get_prop(&mut js.ctx, &mod_ns, "default").unwrap();
        assert_eq!(def.to_str_val(), "/abc/i");
    }

    #[test]
    fn wave2b_core_js_semantics() {
        let doc = Rc::new(RefCell::new(html::parse_html(r#"<html><body><div id="d"></div></body></html>"#)));
        let mut js = JsEngine::new(Some(doc), "https://example.com/", None, None);
        let out = js.eval(
            r#"
            const hasFetch = "fetch" in window;
            const hasCookie = "cookie" in document;
            let side = 0;
            const boom = () => { side++; return 1; };
            const optRes = null?.b.c(boom());
            let lv = false; lv &&= (side++, true);
            let rv = true; rv ||= (side++, false);
            let nv = 5; nv ??= (side++, 9);
            class Base {
                constructor(x) { this.x = x; }
                static who() { return "base"; }
                hi() { return "hi:" + this.x; }
            }
            class Child extends Base {
                y = this.x + 1;
                static who() { return super.who() + "+child"; }
                get ["dyn"]() { return this.y * 2; }
                hiDyn() { return super["hi"](); }
            }
            function Es5(v) { this.v = v; }
            class FromEs5 extends Es5 {}
            const ch = new Child(4);
            const f5 = new FromEs5(9);
            const namedFn = function inner(n) { return n <= 0 ? 0 : n + inner(n - 1); };
            function finOverride() { try { return 1; } finally { return 2; } }
            let sw = "";
            switch (1) {
                case 1: sw += "a";
                default: sw += "b";
            }
            const fns = [];
            for (let i = 0; i < 3; i++) { fns.push(() => i); }
            const arrLike = { 0: "x", 1: "y", length: 2 };
            const fromLen = Array.from({ length: 4 }, (_, i) => i).join(",");
            const applied = (function (a, b) { return a + b; }).apply(null, arrLike);
            const arrToStr = [1, 2].toString();
            const map = new Map([["k1", 10], ["k2", 20]]);
            const firstKey = map.keys().next().value;
            const enc = btoa("ÿ");
            const dec = atob(enc).charCodeAt(0);
            const frac36 = (0.5).toString(36);
            const startsPos = "abcdef".startsWith("cd", 2);
            const endsPos = "abcdef".endsWith("cd", 4);
            const jsonUndef = JSON.stringify(undefined) === undefined;
            const jsonDate = JSON.stringify(new Date("2024-01-02T03:04:05.000Z"));
            const delArr = [10, 20, 30];
            delete delArr[1];
            const re2 = new RegExp(/a/gi);
            [
                hasFetch, hasCookie, optRes === undefined, side,
                ch.y, Child.who(), ch.dyn, ch.hiDyn(), f5.v, namedFn(3), namedFn.name,
                finOverride(), sw, fns.map(f => f()).join(","),
                fromLen, applied, arrToStr, firstKey,
                dec, frac36, startsPos, endsPos,
                jsonUndef, jsonDate,
                delArr.length + ":" + (delArr[1] === undefined),
                re2.flags,
            ].join("|");
            "#,
        ).unwrap();
        assert_eq!(
            out.to_str_val(),
            "true|true|true|0|5|base+child|10|hi:4|9|6|inner|2|ab|0,1,2|0,1,2,3|xy|1,2|k1|255|0.i|true|true|true|\"2024-01-02T03:04:05.000Z\"|3:true|gi"
        );

        js.eval(
            r#"
            let pOut = "";
            async function runP() {
                const anyVal = await Promise.any([Promise.reject("e1"), Promise.resolve("win")]);
                const wr = Promise.withResolvers();
                wr.resolve("ok");
                const wrVal = await wr.promise;
                const thVal = await { then(res) { res(77); } };
                let finRan = false;
                await Promise.resolve(1).finally(() => new Promise(r => { finRan = true; r(); }));
                pOut = [anyVal, wrVal, thVal, finRan].join(":");
            }
            runP();
            "#,
        ).unwrap();
        assert_eq!(js.eval("pOut").unwrap().to_str_val(), "win:ok:77:true");
    }

    #[test]
    fn wave2b_web_dom_apis() {
        let doc = Rc::new(RefCell::new(html::parse_html(r#"<html><body><div id="host"></div><div id="box"></div></body></html>"#)));
        let mut js = JsEngine::new(Some(doc.clone()), "https://example.com/", None, None);
        let out = js.eval(
            r#"
            const box = document.getElementById("box");
            let mtRan = false;
            box.addEventListener("ping", () => { queueMicrotask(() => { mtRan = true; }); });
            box.dispatchEvent(new Event("ping"));
            let heCount = 0;
            const listenerObj = { handleEvent() { heCount++; } };
            box.addEventListener("ev", listenerObj);
            box.dispatchEvent(new Event("ev"));
            const rmLog = [];
            const l2 = () => rmLog.push("l2");
            box.addEventListener("rm", () => { rmLog.push("l1"); box.removeEventListener("rm", l2); });
            box.addEventListener("rm", l2);
            box.dispatchEvent(new Event("rm"));
            let bub = "";
            document.body.onclick = () => { bub = "body"; };
            box.dispatchEvent(new Event("click", { bubbles: true }));
            const host = document.getElementById("host");
            const sr = host.attachShadow({ mode: "open" });
            const inner = document.createElement("span");
            sr.appendChild(inner);
            let srBub = false;
            host.addEventListener("custom", () => { srBub = true; });
            inner.dispatchEvent(new Event("custom", { bubbles: true }));
            let moCount = 0;
            const mo = new MutationObserver(recs => { moCount += recs.length; });
            mo.observe(document, { childList: true, subtree: true });
            const n = document.createElement("p");
            document.body.appendChild(n);
            box.style.setProperty("--foo", "1px");
            const cssVar = box.style.getPropertyValue("--foo");
            box.classList.add("a");
            const replaced = box.classList.replace("a", "b");
            const forced = box.classList.toggle("c", true);
            box.insertAdjacentHTML("beforeend", "<em>hi</em>");
            const docElParentIsNull = document.documentElement.parentElement === null;
            const xhr = new XMLHttpRequest();
            const hasUpload = typeof xhr.upload.addEventListener === "function";
            const dp = new DOMParser().parseFromString("<div id='p' class='x'>old</div>", "text/html");
            const pel = dp.getElementById("p");
            pel.textContent = "new";
            pel.classList.add("y");
            const dpOk = pel.textContent + ":" + pel.matches(".x.y") + ":" + (pel.closest("div") === pel);
            const origParse = JSON.parse;
            let jsonHooked = false;
            JSON.parse = (s) => { jsonHooked = true; return origParse(s); };
            let rJson = 0;
            new Response('{"v":9}').json().then(d => { rJson = d.v; });
            const ctx2d = document.createElement("canvas").getContext("2d");
            ctx2d.font = "14px sans-serif";
            ctx2d.save();
            ctx2d.font = "20px serif";
            ctx2d.restore();
            const fontRestored = ctx2d.font;
            [
                mtRan, heCount, rmLog.join(","), bub, srBub,
                cssVar, replaced, forced, box.innerHTML.includes("<em>hi</em>"),
                docElParentIsNull, hasUpload, dpOk, document.visibilityState,
                fontRestored,
            ].join("|");
            "#,
        ).unwrap();
        assert_eq!(js.eval("jsonHooked + ':' + rJson").unwrap().to_str_val(), "true:9");
        assert_eq!(
            out.to_str_val(),
            "false|1|l1|body|true|1px|true|true|true|true|true|new:true:true|visible|14px sans-serif"
        );
        js.flush_mutations();
        assert!(js.eval("moCount").unwrap().to_num() >= 1.0);

        let box_id = doc.borrow().get_element_by_id("box").unwrap();
        js.eval("let evMt = false; box.addEventListener('ev2', () => { queueMicrotask(() => { evMt = true; }); });").unwrap();
        js.dispatch_event(box_id, "ev2");
        assert_eq!(js.eval("evMt").unwrap().to_str_val(), "true");

        js.set_ready_state("loading");
        assert_eq!(js.eval("document.readyState").unwrap().to_str_val(), "loading");
        js.eval("let winEv = ''; window.addEventListener('DOMContentLoaded', () => { winEv = 'dcl'; });").unwrap();
        js.dispatch_window_event("DOMContentLoaded");
        assert_eq!(js.eval("winEv").unwrap().to_str_val(), "dcl");
        js.eval("let keyOut = ''; box.addEventListener('keydown', e => { keyOut = e.key + ':' + e.ctrlKey; });").unwrap();
        js.dispatch_keyboard_event(box_id, "keydown", "Enter", "Enter", true, false, false);
        assert_eq!(js.eval("keyOut").unwrap().to_str_val(), "Enter:true");
        js.eval("let mediaOut = ''; box.addEventListener('play', () => { mediaOut = 'play'; });").unwrap();
        js.dispatch_media_event(box_id, "play");
        assert_eq!(js.eval("mediaOut").unwrap().to_str_val(), "play");
    }

    #[test]
    fn wave2_blob_nav_forms_ext_canvas_raf_and_user_script_world() {
        let doc = Rc::new(RefCell::new(html::parse_html(
            r#"<html><body>
                <form id="f_block" onsubmit="return false"><input id="inp" value="orig"><textarea id="ta">init</textarea></form>
                <form id="f_ok"><label id="lbl" for="sel">Pick</label><select id="sel"><option value="a">A</option><option value="b" selected>B</option></select></form>
                <video id="vid"><source src="https://cdn.example/v.mp4"></video>
                <canvas id="c_src" width="4" height="4"></canvas>
                <canvas id="c_dst" width="8" height="8"></canvas>
            </body></html>"#,
        )));
        let mut js = JsEngine::new(Some(doc.clone()), "https://app.example/dir?q=1#old", None, None);
        let bridge = Rc::new(RefCell::new(LayoutBridge::default()));
        js.set_layout_bridge(bridge.clone());

        // Blob fetch + XHR roundtrip and revoked rejection
        let blob_setup = js.eval(
            r#"
            const b = new Blob(["hello-blob"], { type: "text/plain" });
            const bUrl = URL.createObjectURL(b);
            let fTxt = "";
            let fMime = "";
            fetch(bUrl).then(async r => {
                fTxt = await r.text();
                fMime = r.headers.get("content-type");
            });
            const xhr = new XMLHttpRequest();
            const xStates = [];
            xhr.addEventListener("readystatechange", () => xStates.push(xhr.readyState));
            xhr.open("GET", bUrl, true);
            xhr.send();
            const xOut = xhr.status + ":" + xhr.responseText + ":" + xStates.join(",");
            URL.revokeObjectURL(bUrl);
            let revErr = "";
            fetch(bUrl).catch(e => { revErr = e.name; });
            const xhr2 = new XMLHttpRequest();
            xhr2.open("GET", bUrl, true);
            xhr2.send();
            const revXhrStatus = xhr2.status;
            const revXhrRs = xhr2.readyState;
            [bUrl.startsWith("blob:"), xOut, revXhrStatus, revXhrRs].join("|");
            "#,
        ).unwrap();
        assert_eq!(blob_setup.to_str_val(), "true|200:hello-blob:1,2,3,4|0|4");
        assert_eq!(js.eval("fTxt + '|' + fMime + '|' + revErr").unwrap().to_str_val(), "hello-blob|text/plain|TypeError");
        assert!(js.ctx.pending_fetches.is_empty());

        // Navigation, location hash/pathname/search/replace/reload, window.open().close() must NOT CloseTab
        js.ctx.out_actions.clear();
        js.set_user_gesture(true);
        let popup_closed = js.eval(
            r##"
            location.hash = "#sec2";
            const hNow = location.hash;
            location.pathname = "/next";
            location.search = "?k=2";
            location.replace("/repl");
            location.reload();
            const w = window.open("/pop");
            const cBefore = w.closed;
            w.close();
            hNow + "|" + cBefore + "|" + w.closed;
            "##,
        ).unwrap();
        assert_eq!(popup_closed.to_str_val(), "#sec2|false|true");
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::HashChange(u) if u == "https://app.example/dir?q=1#sec2")));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::Navigate { url, replace: false } if url == "https://app.example/next?q=1#sec2")));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::Navigate { url, replace: false } if url == "https://app.example/dir?k=2#sec2")));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::Navigate { url, replace: true } if url == "https://app.example/repl")));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::Reload)));
        assert!(!js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::CloseTab)));

        // Forms (onsubmit return false blocks requestSubmit; reset, label, select, focus/blur/scrollIntoView)
        js.ctx.out_actions.clear();
        let form_out = js.eval(
            r#"
            const fb = document.getElementById("f_block");
            const fo = document.getElementById("f_ok");
            const inp = document.getElementById("inp");
            const ta = document.getElementById("ta");
            const lbl = document.getElementById("lbl");
            const sel = document.getElementById("sel");
            inp.value = "changed";
            ta.value = "edited";
            fb.requestSubmit();
            fb.reset();
            const afterReset = inp.value + ":" + ta.value;
            const lblOk = lbl.htmlFor === "sel" && lbl.control === sel;
            const si0 = sel.selectedIndex;
            const optLen = sel.options.length;
            sel.selectedIndex = 0;
            const si1 = sel.selectedIndex;
            inp.focus();
            const ae1 = document.activeElement === inp;
            inp.scrollIntoView();
            inp.blur();
            const ae2 = document.activeElement === document.body;
            fo.requestSubmit();
            [afterReset, lblOk, si0, optLen, si1, ae1, ae2].join("|");
            "#,
        ).unwrap();
        assert_eq!(form_out.to_str_val(), "orig:init|true|1|2|0|true|true");
        let f_block_id = doc.borrow().get_element_by_id("f_block").unwrap();
        let f_ok_id = doc.borrow().get_element_by_id("f_ok").unwrap();
        assert!(!js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::SubmitForm(id) if *id == f_block_id)));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::SubmitForm(id) if *id == f_ok_id)));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::Focus(Some(_)))));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::Focus(None))));
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::ScrollIntoView(_))));

        // Media currentSrc, canPlayType, Reload on load() and src=
        let media_out = js.eval(
            r#"
            const v = document.getElementById("vid");
            const c1 = v.currentSrc;
            const p1 = v.canPlayType("video/mp4");
            v.load();
            v.src = "https://cdn.example/v2.mp4";
            c1 + "|" + p1 + "|" + v.readyState + "|" + v.networkState;
            "#,
        ).unwrap();
        assert_eq!(media_out.to_str_val(), "https://cdn.example/v.mp4|probably|1|1");
        let reload_count = js.ctx.out_media_cmds.iter().filter(|c| matches!(c, OutMediaCmd::Reload(_, _))).count();
        assert_eq!(reload_count, 2);

        // UA & client hints
        let ua_out = js.eval("navigator.userAgent.includes('Chrome/134') + '|' + navigator.userAgentData.brands.map(b => b.brand + ':' + b.version).join(',')").unwrap();
        assert!(ua_out.to_str_val().starts_with("true|Chromium:134,Google Chrome:134,Madify:"));

        // Canvas drawImage copies pixels and sets canvas_dirty without bumping mutation_ver
        let ver_before = doc.borrow().mutation_ver;
        let _ = js.take_canvas_dirty();
        let px_out = js.eval(
            r##"
            const sCtx = document.getElementById("c_src").getContext("2d");
            sCtx.fillStyle = "#00ff00";
            sCtx.fillRect(0, 0, 4, 4);
            const dCtx = document.getElementById("c_dst").getContext("2d");
            dCtx.drawImage(document.getElementById("c_src"), 2, 2);
            const p = dCtx.getImageData(3, 3, 1, 1).data;
            p[0] + "," + p[1] + "," + p[2] + "," + p[3];
            "##,
        ).unwrap();
        assert_eq!(px_out.to_str_val(), "0,255,0,255");
        assert!(js.take_canvas_dirty());
        assert!(!js.take_canvas_dirty());
        assert_eq!(doc.borrow().mutation_ver, ver_before);

        // requestAnimationFrame monotonic timestamp near performance.now()
        js.eval("let rafTs = -1; const pNow = performance.now(); requestAnimationFrame(t => { rafTs = t; });").unwrap();
        js.tick_timers(Instant::now() + Duration::from_millis(32));
        let raf_ts = js.eval("rafTs").unwrap().to_num();
        let p_now = js.eval("pNow").unwrap().to_num();
        assert!(raf_ts >= p_now && raf_ts < 1_000_000.0, "unexpected rafTs={raf_ts} pNow={p_now}");

        // Extension APIs: sendMessage arg parsing, Object.prototype on manifest/storage, userScript world
        let tmp = std::env::temp_dir().join(format!("madify-w2-js-{}", std::process::id()));
        let ext_dir = tmp.join("ext_w2");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(ext_dir.join("manifest.json"), r#"{"manifest_version":3,"name":"W2","version":"1.0","permissions":["storage","tabs","cookies"]}"#).unwrap();
        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[("ext_w2".into(), ext_dir, true, false)]);

        let mut ext_js = JsEngine::new(None, "chrome-extension://ext_w2/bg.js", Some(rt), Some("ext_w2"));
        ext_js.set_caller_tab_id(Some(7));
        let proto_out = ext_js.eval(
            r#"
            const m = chrome.runtime.getManifest();
            let sHas = false;
            chrome.storage.local.set({ k: 1 });
            chrome.storage.local.get(["k"], res => { sHas = res.hasOwnProperty("k") && res.k === 1; });
            chrome.runtime.sendMessage({ kind: "opts" }, { includeTlsChannelId: true }, () => {});
            chrome.runtime.sendMessage({ kind: "cb" }, () => {});
            chrome.runtime.sendMessage("abcdefghijklmnopabcdefghijklmnop", { kind: "ext" }, () => {});
            const hasApis = Boolean(chrome.browserAction && chrome.tabs.connect && chrome.tabs.captureVisibleTab && chrome.storage.local.onChanged && chrome.cookies.onChanged && chrome.runtime.onUserScriptMessage && chrome.runtime.onUserScriptConnect);
            let areaChanged = "";
            chrome.storage.local.onChanged.addListener(ch => { areaChanged = String(ch.k.newValue); });
            m.hasOwnProperty("name") + "|" + sHas + "|" + hasApis;
            "#,
        ).unwrap();
        assert_eq!(proto_out.to_str_val(), "true|true|true");
        let sent_msgs: Vec<String> = ext_js.ctx.out_ext_msgs.iter().filter_map(|m| match m {
            OutExtMsg::RuntimeSend { message, from_user_script: false, .. } => message["kind"].as_str().map(String::from),
            _ => None,
        }).collect();
        assert_eq!(sent_msgs, vec!["opts", "cb", "ext"]);
        ext_js.dispatch_ext_event("storage.onChanged", vec![json!({ "k": { "newValue": 9 } }), json!("local")]);
        assert_eq!(ext_js.eval("areaChanged").unwrap().to_str_val(), "9");

        let mut us_no = JsEngine::new_user_script_world(None, "https://example.com/", "ext_w2", false);
        assert_eq!(us_no.eval("typeof chrome").unwrap().to_str_val(), "undefined");

        let mut us_yes = JsEngine::new_user_script_world(None, "https://example.com/", "ext_w2", true);
        let us_check = us_yes.eval(
            r#"
            chrome.runtime.sendMessage({ from: "us" });
            chrome.runtime.connect({ name: "us-port" });
            [typeof chrome.tabs, typeof chrome.cookies, typeof chrome.storage].join(",");
            "#,
        ).unwrap();
        assert_eq!(us_check.to_str_val(), "undefined,undefined,undefined");
        assert!(us_yes.ctx.out_ext_msgs.iter().any(|m| matches!(m, OutExtMsg::RuntimeSend { from_user_script: true, .. })));
        assert!(us_yes.ctx.out_ext_msgs.iter().any(|m| matches!(m, OutExtMsg::PortConnect { from_user_script: true, .. })));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pass2_wave2_mouse_events_postmessage_gesture_async_exec_and_webrequest() {
        let doc = Rc::new(RefCell::new(html::parse_html(
            r##"<html><body>
                <div id="wrap"><button id="btn">Click</button></div>
                <img id="pic" src="/logo.png">
                <input id="inp" value="hello world">
            </body></html>"##,
        )));
        let btn_id = doc.borrow().get_element_by_id("btn").unwrap();
        let inp_id = doc.borrow().get_element_by_id("inp").unwrap();
        let mut bridge = LayoutBridge::default();
        bridge.image_sizes.insert("https://a.example/logo.png".into(), (320, 180));
        let bridge = Rc::new(RefCell::new(bridge));

        let mut js = JsEngine::new(Some(doc), "https://a.example/page", None, None);
        js.set_layout_bridge(bridge.clone());

        js.eval(
            r##"
            let lastEv = null;
            let mouseLog = [];
            let wheelInfo = '';
            let focusLog = [];
            let keyInfo = '';
            let msgInfo = '';
            let hashInfo = '';
            const wrap = document.getElementById('wrap');
            const btn = document.getElementById('btn');
            const inp = document.getElementById('inp');
            btn.addEventListener('mousedown', e => {
                lastEv = e;
                mouseLog.push((e instanceof MouseEvent) + ':' + e.clientX + ':' + e.clientY + ':' + e.button + ':' + e.buttons + ':' + e.ctrlKey + ':' + e.isTrusted + ':' + (e.currentTarget === btn));
            });
            wrap.addEventListener('mouseenter', () => mouseLog.push('wrap-enter'));
            btn.addEventListener('mouseenter', () => mouseLog.push('btn-enter'));
            btn.addEventListener('wheel', e => {
                wheelInfo = (e instanceof WheelEvent) + ':' + (e instanceof MouseEvent) + ':' + e.deltaX + ':' + e.deltaY + ':' + e.deltaMode;
            });
            wrap.addEventListener('focus', () => focusLog.push('wrap-focus'));
            btn.addEventListener('focus', () => focusLog.push('btn-focus'));
            wrap.addEventListener('focusin', () => focusLog.push('wrap-focusin'));
            btn.addEventListener('focusin', () => focusLog.push('btn-focusin'));
            btn.addEventListener('keydown', e => {
                keyInfo = (e instanceof KeyboardEvent) + ':' + e.key + ':' + e.isTrusted + ':' + (e.timeStamp >= 0);
            });
            window.addEventListener('message', e => {
                msgInfo = (e instanceof MessageEvent) + ':' + e.data + ':' + e.origin + ':' + (e.source === window) + ':' + e.lastEventId;
            });
            window.addEventListener('hashchange', e => {
                hashInfo = e.oldURL + '->' + e.newURL;
            });
            "##,
        ).unwrap();

        let init = MouseEvInit {
            client_x: 42.0,
            client_y: 84.0,
            page_x: 42.0,
            page_y: 184.0,
            offset_x: 12.0,
            offset_y: 14.0,
            button: 2,
            buttons: 2,
            detail: 1,
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
            related_target: None,
        };
        js.dispatch_mouse_event(btn_id, "mousedown", &init);
        js.dispatch_mouse_event(btn_id, "mouseenter", &init);
        js.dispatch_wheel_event(btn_id, &init, 5.0, -120.0);
        js.dispatch_focus_event(btn_id, "focus", None);
        js.dispatch_focus_event(btn_id, "focusin", Some(inp_id));
        js.dispatch_keyboard_event(btn_id, "keydown", "Enter", "Enter", false, false, false);
        js.dispatch_hashchange("https://a.example/page#a", "https://a.example/page#b");

        let dom_check = js.eval(
            r##"
            window.postMessage('hi', '*');
            const winRefs = [window.top === window, window.parent === window, window.frames === window, window.frameElement === null, window.opener === null].join(',');
            const pic = document.getElementById('pic');
            const picInfo = pic.naturalWidth + 'x' + pic.naturalHeight + ':' + pic.complete;
            inp.setSelectionRange(2, 7);
            const sel1 = inp.selectionStart + ':' + inp.selectionEnd;
            inp.selectionStart = 3;
            inp.selectionEnd = 9;
            const sel2 = inp.selectionStart + ':' + inp.selectionEnd;
            [
                mouseLog.join('|'),
                lastEv.currentTarget === null,
                wheelInfo,
                focusLog.join(','),
                keyInfo,
                winRefs,
                picInfo,
                sel1,
                sel2,
                hashInfo,
            ].join(' || ');
            "##,
        ).unwrap();
        assert_eq!(
            dom_check.to_str_val(),
            "true:42:84:2:2:true:true:true|btn-enter || true || true:true:5:-120:0 || btn-focus,btn-focusin,wrap-focusin || true:Enter:true:true || true,true,true,true,true || 320x180:true || 2:7 || 3:9 || https://a.example/page#a->https://a.example/page#b"
        );
        assert_eq!(bridge.borrow().input_selection.get(&inp_id).copied(), Some((3, 9)));
        assert_eq!(js.eval("msgInfo").unwrap().to_str_val(), "true:hi:https://a.example:true:");

        js.ctx.out_actions.clear();
        assert_eq!(js.eval("window.open('/blocked') === null").unwrap().to_str_val(), "true");
        js.eval("window.close()").unwrap();
        assert!(js.ctx.out_actions.is_empty());

        js.set_user_gesture(true);
        assert_eq!(js.eval("window.open('/ok') !== null").unwrap().to_str_val(), "true");
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::OpenTab(u) if u == "https://a.example/ok")));
        js.set_opened_by_script(true);
        js.eval("window.close()").unwrap();
        assert!(js.ctx.out_actions.iter().any(|a| matches!(a, OutAction::CloseTab)));

        let imm = js.eval_ext_script_async("(async () => 42)()", 101).unwrap().unwrap();
        assert_eq!(imm.as_f64(), Some(42.0));
        assert!(js.eval_ext_script_async("new Promise(r => setTimeout(() => r(99), 5))", 102).is_none());
        js.tick_timers(Instant::now() + Duration::from_millis(10));
        let done = js.ctx.out_ext_msgs.iter().find_map(|m| match m {
            OutExtMsg::ScriptEvalDone { reply_id: 102, res: Ok(v) } => v.as_f64(),
            _ => None,
        });
        assert_eq!(done, Some(99.0));

        let tmp = std::env::temp_dir().join(format!("madify-w2-p2-{}", std::process::id()));
        let ext_dir = tmp.join("ext_w2p2");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"W2P2","version":"1.0","permissions":["webRequest","declarativeNetRequest","tabs","windows","webNavigation"]}"#,
        ).unwrap();
        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[("ext_w2p2".into(), ext_dir, true, false)]);
        rt.update_tabs(vec![crate::web::ext_runtime::TabSnap {
            id: 3, index: 0, window_id: 1, active: true, url: "https://example.com/".into(),
            ..crate::web::ext_runtime::TabSnap::default()
        }]);

        let mut bg = JsEngine::new(None, "chrome-extension://ext_w2p2/bg.js", Some(rt.clone()), Some("ext_w2p2"));
        let ext_check = bg.eval(
            r##"
            const wrCb = () => {};
            chrome.webRequest.onBeforeRequest.addListener(wrCb, { urls: ['*://example.com/*'], types: ['xmlhttprequest'] });
            const a = new Audio('https://cdn.example/beep.mp3');
            const pPlay = a.play();
            a.pause();
            a.load();
            let winTabs = -1;
            chrome.windows.get(1, { populate: true }, w => { winTabs = w.tabs.length; });
            let platOs = '';
            chrome.runtime.getPlatformInfo(p => { platOs = p.os; });
            let reOk = false;
            chrome.declarativeNetRequest.isRegexSupported({ regex: '^https://a\\.b$' }, r => { reOk = r.isSupported; });
            let actEn = true;
            let actGlob = false;
            chrome.action.disable(3);
            chrome.action.isEnabled(3, v => { actEn = v; });
            chrome.action.isEnabled(v => { actGlob = v; });
            const pTab = chrome.tabs.connect(3, { name: 'bg2tab' });
            pTab.postMessage({ ping: 1 });
            const hasAll = [
                chrome.declarativeNetRequest.RuleActionType.BLOCK === 'block',
                chrome.declarativeNetRequest.ResourceType.XMLHTTPREQUEST === 'xmlhttprequest',
                chrome.declarativeNetRequest.HeaderOperation.SET === 'set',
                chrome.declarativeNetRequest.DomainType.FIRST_PARTY === 'firstParty',
                chrome.pageAction === chrome.action,
                Boolean(chrome.webNavigation.onHistoryStateUpdated && chrome.webNavigation.onReferenceFragmentUpdated && chrome.webNavigation.onErrorOccurred),
                Boolean(chrome.tabs.onMoved && chrome.tabs.onZoomChange && chrome.tabs.duplicate && chrome.tabs.move && chrome.tabs.discard && chrome.tabs.getZoom && chrome.tabs.setZoom && chrome.tabs.detectLanguage),
                Boolean(chrome.permissions.onAdded && chrome.permissions.onRemoved),
                Boolean(chrome.runtime.reload && chrome.action.openPopup),
                pPlay instanceof Promise,
            ].every(Boolean);
            [hasAll, winTabs, platOs, reOk, actEn, actGlob].join('|');
            "##,
        ).unwrap();
        assert_eq!(ext_check.to_str_val(), "true|1|win|true|false|true");
        assert!(rt.has_web_request_listeners("onBeforeRequest"));
        assert!(bg.ctx.out_ext_msgs.iter().any(|m| matches!(m, OutExtMsg::PortMessage { from_bg: true, .. })));
        bg.eval("chrome.webRequest.onBeforeRequest.removeListener(wrCb);").unwrap();
        assert!(!rt.has_web_request_listeners("onBeforeRequest"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
