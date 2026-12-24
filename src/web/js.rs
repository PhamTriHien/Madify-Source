use crate::web::dom::{Document, NodeId, NodeKind};
use crate::web::ext_runtime::{ExtRuntime, HostCmd};
use crate::web::net::{CookieJar, CredentialsMode, HttpResponse, NetErr, RedirectMode};
use crate::web::regex::{JsRegex, RegexFlags};
use crate::web::url::{b64_decode, b64_encode, encode_uri_component, parse_query, percent_decode, ParsedUrl};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_STEPS: usize = 250_000;
const MAX_DEPTH: usize = 96;
const MAX_MICROTASKS: usize = 10_000;
const MAX_JSON_DEPTH: usize = 64;
const WINDOW_NODE_ID: NodeId = NodeId(usize::MAX);

static PRNG_SEQ: AtomicU64 = AtomicU64::new(1);
static PORT_SEQ: AtomicU64 = AtomicU64::new(1);

fn seed_prng() -> u64 {
    let ns = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
    let seq = PRNG_SEQ.fetch_add(1, Ordering::Relaxed);
    let s = ns ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    if s == 0 { 0x9E37_79B9_7F4A_7C15 } else { s }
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
    Str(String),
    Arr(Rc<RefCell<Vec<JsVal>>>),
    Obj(Rc<RefCell<JsObject>>),
    Func(Rc<JsFunc>),
    Class(Rc<JsClass>),
    Promise(PromiseHandle),
    RegExp(Rc<RefCell<JsRegExp>>),
    Map(Rc<RefCell<Vec<(JsVal, JsVal)>>>),
    Set(Rc<RefCell<Vec<JsVal>>>),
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
    pub proto: Option<Rc<RefCell<JsObject>>>,
    pub getters: HashMap<String, Rc<JsFunc>>,
    pub setters: HashMap<String, Rc<JsFunc>>,
    pub headers_store: Option<Rc<RefCell<Vec<(String, String)>>>>,
    pub buffer: Option<Rc<RefCell<Vec<u8>>>>,
    pub byte_view: Option<(usize, usize)>,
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
    pub ctor: Option<Rc<JsFunc>>,
    pub prototype: Rc<RefCell<JsObject>>,
    pub statics: Rc<RefCell<JsObject>>,
    pub fields: Vec<(String, Option<Expr>)>,
    pub field_env: Option<EnvRef>,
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
    fn to_js(&self) -> JsVal {
        match self {
            Self::Throw(v) => v.clone(),
            Self::Internal(s) => make_error_obj("Error", s),
        }
    }
}

pub enum JsFunc {
    User {
        name: String,
        params: Vec<Param>,
        body: Vec<Stmt>,
        env: EnvRef,
        is_async: bool,
        is_arrow: bool,
        bound_super: Option<Rc<JsClass>>,
        source: String,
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
            Self::Str(s) => s.clone(),
            Self::Arr(a) => a.borrow().iter().map(|v| match v { Self::Undef | Self::Null => String::new(), x => x.to_str_val() }).collect::<Vec<_>>().join(","),
            Self::Obj(_) => "[object Object]".into(),
            Self::Func(_) | Self::Class(_) => "[Function]".into(),
            Self::Promise(_) => "[object Promise]".into(),
            Self::RegExp(r) => { let g = r.borrow(); format!("/{}/{}", g.inner.pattern, g.inner.flags.as_string()) }
            Self::Map(_) => "[object Map]".into(),
            Self::Set(_) => "[object Set]".into(),
            Self::Node(_) => "[object HTMLElement]".into(),
        }
    }
    pub fn type_of(&self) -> &'static str {
        match self {
            Self::Undef => "undefined",
            Self::Bool(_) => "boolean",
            Self::Num(_) => "number",
            Self::Str(_) => "string",
            Self::Func(_) | Self::Class(_) => "function",
            _ => "object",
        }
    }
    pub fn to_json(&self) -> Value {
        self.to_json_depth(0)
    }
    fn to_json_depth(&self, depth: usize) -> Value {
        if depth > MAX_JSON_DEPTH { return Value::Null; }
        match self {
            Self::Undef | Self::Null => Value::Null,
            Self::Bool(b) => Value::Bool(*b),
            Self::Num(n) => serde_json::Number::from_f64(*n).map(Value::Number).unwrap_or(Value::Null),
            Self::Str(s) => Value::String(s.clone()),
            Self::Arr(a) => Value::Array(a.borrow().iter().map(|v| v.to_json_depth(depth + 1)).collect()),
            Self::Obj(o) => {
                let mut m = serde_json::Map::new();
                for (k, v) in &o.borrow().props {
                    if !matches!(v, Self::Func(_) | Self::Undef) && !k.starts_with("__madify_") {
                        m.insert(k.clone(), v.to_json_depth(depth + 1));
                    }
                }
                Value::Object(m)
            }
            _ => Value::Null,
        }
    }
    pub fn from_json(v: &Value) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::Number(n) => Self::Num(n.as_f64().unwrap_or(0.0)),
            Value::String(s) => Self::Str(s.clone()),
            Value::Array(a) => Self::Arr(Rc::new(RefCell::new(a.iter().map(Self::from_json).collect()))),
            Value::Object(o) => {
                let obj = JsObject::new();
                for (k, val) in o { obj.borrow_mut().props.insert(k.clone(), Self::from_json(val)); }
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
        (JsVal::Str(x), JsVal::Str(y)) => x == y,
        (JsVal::Node(x), JsVal::Node(y)) => x == y,
        (JsVal::Arr(x), JsVal::Arr(y)) => Rc::ptr_eq(x, y),
        (JsVal::Obj(x), JsVal::Obj(y)) => Rc::ptr_eq(x, y),
        (JsVal::Func(x), JsVal::Func(y)) => Rc::ptr_eq(x, y),
        (JsVal::Class(x), JsVal::Class(y)) => Rc::ptr_eq(x, y),
        (JsVal::Promise(x), JsVal::Promise(y)) => Rc::ptr_eq(&x.0, &y.0),
        (JsVal::RegExp(x), JsVal::RegExp(y)) => Rc::ptr_eq(x, y),
        (JsVal::Map(x), JsVal::Map(y)) => Rc::ptr_eq(x, y),
        (JsVal::Set(x), JsVal::Set(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

fn loose_eq(a: &JsVal, b: &JsVal) -> bool {
    if matches!((a, b), (JsVal::Null, JsVal::Undef) | (JsVal::Undef, JsVal::Null)) { return true; }
    if std::mem::discriminant(a) == std::mem::discriminant(b) { return strict_eq(a, b); }
    match (a, b) {
        (JsVal::Num(_), JsVal::Str(_)) | (JsVal::Str(_), JsVal::Num(_)) => a.to_num() == b.to_num(),
        (JsVal::Bool(_), _) => loose_eq(&JsVal::Num(a.to_num()), b),
        (_, JsVal::Bool(_)) => loose_eq(a, &JsVal::Num(b.to_num())),
        _ => false,
    }
}

fn make_obj() -> Rc<RefCell<JsObject>> { JsObject::new() }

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
    }
    JsVal::Obj(o)
}

#[derive(Clone)]
pub struct Scope {
    vars: HashMap<String, JsVal>,
    consts: HashMap<String, ()>,
    parent: Option<EnvRef>,
    is_fn_scope: bool,
}
pub type EnvRef = Rc<RefCell<Scope>>;

impl Scope {
    pub fn new(parent: Option<EnvRef>) -> EnvRef {
        let is_fn_scope = parent.is_none();
        Rc::new(RefCell::new(Self { vars: HashMap::new(), consts: HashMap::new(), parent, is_fn_scope }))
    }
    fn new_fn(parent: EnvRef) -> EnvRef {
        Rc::new(RefCell::new(Self { vars: HashMap::new(), consts: HashMap::new(), parent: Some(parent), is_fn_scope: true }))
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
    RuntimeSend { ext_id: String, message: Value, reply: PromiseHandle },
    TabSend { ext_id: String, tab_id: u64, message: Value, reply: PromiseHandle },
    PortConnect { ext_id: String, port_id: u64, name: String },
    PortMessage { ext_id: String, port_id: u64, message: Value, from_bg: bool },
    PortDisconnect { ext_id: String, port_id: u64, from_bg: bool },
    AsyncReply { reply_id: u64, value: Value },
}

struct MutationObserverEntry {
    cb: JsVal,
    observer: JsVal,
    target: Option<JsVal>,
    last_ver: u64,
    active: bool,
    pending: Vec<JsVal>,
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
    pub jar: Option<Arc<CookieJar>>,
    pub host_cmds: Vec<HostCmd>,
    pub logs: Vec<String>,
    pub nav_request: Option<String>,
    pub listeners: HashMap<(NodeId, String), Vec<JsVal>>,
    pub node_expandos: HashMap<NodeId, HashMap<String, JsVal>>,
    pub ext_listeners: HashMap<String, Vec<JsVal>>,
    pub ext_ports: HashMap<u64, JsVal>,
    mutation_observers: HashMap<u64, MutationObserverEntry>,
    next_observer_id: u64,
    abort_states: HashMap<u64, AbortState>,
    next_abort_id: u64,
    pub pending_fetches: Vec<PendingFetch>,
    pending_fetch_promises: HashMap<u64, PromiseHandle>,
    next_fetch_id: u64,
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
}

impl JsCtx {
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
        let mut ctx = JsCtx {
            doc,
            page_url: page_url.to_string(),
            global: global.clone(),
            ext: ext.clone(),
            ext_id: ext_id.map(String::from),
            jar: None,
            host_cmds: Vec::new(),
            logs: Vec::new(),
            nav_request: None,
            listeners: HashMap::new(),
            node_expandos: HashMap::new(),
            ext_listeners: HashMap::new(),
            ext_ports: HashMap::new(),
            mutation_observers: HashMap::new(),
            next_observer_id: 1,
            abort_states: HashMap::new(),
            next_abort_id: 1,
            pending_fetches: Vec::new(),
            pending_fetch_promises: HashMap::new(),
            next_fetch_id: 1,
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
        };
        install_builtins(&global, &mut ctx);
        if let (Some(rt), Some(eid)) = (ext, ext_id) {
            build_chrome_api(&global, rt, eid);
        }
        Self { global, ctx }
    }

    pub fn set_cookie_jar(&mut self, jar: Arc<CookieJar>) { self.ctx.jar = Some(jar); }

    pub fn eval(&mut self, source: &str) -> Result<JsVal, String> {
        self.ctx.steps = 0;
        self.ctx.depth = 0;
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
    }

    pub fn eval_module(&mut self, url: &str, source: &str, deps: &HashMap<String, JsVal>) -> Result<JsVal, String> {
        self.ctx.steps = 0;
        self.ctx.depth = 0;
        let tokens = lex_spanned_at(source, 0)?;
        let stmts = Parser::with_source(tokens, source).parse_program()?;
        let mod_env = Scope::new_fn(self.global.clone());
        hoist_decls(&mod_env, &stmts, None);
        let base = ParsedUrl::parse(url);
        let ns = make_obj();
        let mut exports: Vec<(String, String)> = Vec::new();
        let mut def_export: Option<String> = None;

        for stmt in &stmts {
            match stmt {
                Stmt::Import { spec, items } => {
                    let resolved = base.as_ref().and_then(|b| b.resolve(spec)).map(|u| u.raw).unwrap_or_else(|| spec.clone());
                    let dep_ns = deps.get(&resolved).or_else(|| deps.get(spec)).cloned().unwrap_or_else(|| JsVal::Obj(make_obj()));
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
                    let dep_ns = deps.get(&resolved).or_else(|| deps.get(spec)).cloned().unwrap_or_else(|| JsVal::Obj(make_obj()));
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
    }

    pub fn drain_microtasks(&mut self) {
        for _ in 0..MAX_MICROTASKS {
            let Some(task) = self.ctx.microtasks.pop_front() else { break };
            self.ctx.steps = 0;
            self.ctx.depth = 0;
            match task {
                Microtask::Call { func, this, args, next } => {
                    let res = call_val(&mut self.ctx, &func, this, args);
                    if let Some(np) = next {
                        match res {
                            Ok(v) => self.ctx.resolve_promise(&np, v),
                            Err(e) => self.ctx.reject_promise(&np, e.to_js()),
                        }
                    }
                }
                Microtask::ResumeAsync { task, val, rejected } => {
                    step_async(&mut self.ctx, task, Some((val, rejected)));
                }
            }
        }
    }

    pub fn tick_timers(&mut self, now: Instant) -> bool {
        let due_ids: Vec<u64> = self.ctx.timers.iter().filter(|(_, t)| t.due <= now).map(|(id, _)| *id).collect();
        if due_ids.is_empty() { return false; }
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
        true
    }

    pub fn next_timer_deadline(&self) -> Option<Instant> {
        self.ctx.timers.values().map(|t| t.due).min()
    }

    pub fn resolve_fetch(&mut self, fetch_id: u64, res: Result<HttpResponse, NetErr>) {
        let Some(p) = self.ctx.pending_fetch_promises.remove(&fetch_id) else { return };
        self.ctx.steps = 0;
        self.ctx.depth = 0;
        match res {
            Ok(resp) => {
                let obj = make_response_obj(resp);
                self.ctx.resolve_promise(&p, obj);
            }
            Err(err) => {
                let e = make_error_obj("TypeError", &format!("Failed to fetch (code {})", err.code));
                self.ctx.reject_promise(&p, e);
            }
        }
        self.drain_microtasks();
        self.flush_mutations();
    }

    pub fn resolve_module_import(&mut self, p: PromiseHandle, res: Result<JsVal, String>) {
        self.ctx.steps = 0;
        match res {
            Ok(ns) => self.ctx.resolve_promise(&p, ns),
            Err(e) => self.ctx.reject_promise(&p, make_error_obj("Error", &e)),
        }
        self.drain_microtasks();
    }

    pub fn resolve_ext_reply(&mut self, p: PromiseHandle, res: Result<Value, String>) {
        self.ctx.steps = 0;
        match res {
            Ok(v) => self.ctx.resolve_promise(&p, JsVal::from_json(&v)),
            Err(e) => {
                self.ctx.last_error = Some(e.clone());
                self.ctx.reject_promise(&p, make_error_obj("Error", &e));
            }
        }
        self.drain_microtasks();
    }

    pub fn dispatch_ext_event(&mut self, event: &str, args: Vec<Value>) {
        let list = self.ctx.ext_listeners.get(event).cloned().unwrap_or_default();
        if list.is_empty() { return; }
        let js_args: Vec<JsVal> = args.iter().map(JsVal::from_json).collect();
        for cb in list {
            self.ctx.steps = 0;
            let _ = call_val(&mut self.ctx, &cb, JsVal::Undef, js_args.clone());
            self.drain_microtasks();
        }
    }

    pub fn flush_mutations(&mut self) {
        let cur_ver = match &self.ctx.doc {
            Some(d) => d.borrow().mutation_ver,
            None => return,
        };
        let ids: Vec<u64> = self.ctx.mutation_observers.keys().copied().collect();
        for id in ids {
            let delivery = {
                let Some(entry) = self.ctx.mutation_observers.get_mut(&id) else { continue };
                if !entry.active {
                    continue;
                }
                if cur_ver != entry.last_ver {
                    entry.last_ver = cur_ver;
                    let rec = make_obj();
                    {
                        let mut rp = rec.borrow_mut();
                        rp.props.insert("type".into(), JsVal::Str("childList".into()));
                        rp.props.insert("target".into(), entry.target.clone().unwrap_or(JsVal::Null));
                    }
                    entry.pending.push(JsVal::Obj(rec));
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
                let _ = call_val(&mut self.ctx, &cb, obs.clone(), vec![JsVal::Arr(Rc::new(RefCell::new(recs))), obs]);
                self.drain_microtasks();
            }
        }
    }

    pub fn dispatch_runtime_message(&mut self, message: &Value, sender: &Value, reply_id: u64) -> RuntimeMsgResult {
        let list = self.ctx.ext_listeners.get("runtime.onMessage").cloned().unwrap_or_default();
        if list.is_empty() { return RuntimeMsgResult::NoReply; }
        let msg_v = JsVal::from_json(message);
        let snd_v = JsVal::from_json(sender);
        let reply_slot: Rc<RefCell<Option<Value>>> = Rc::new(RefCell::new(None));
        let sent = Rc::new(Cell::new(false));
        let mut deferred = false;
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
                    return RuntimeMsgResult::Immediate(val);
                }
            }
            if matches!(ret, Ok(JsVal::Bool(true))) {
                deferred = true;
            } else {
                allow_async.set(false);
            }
        }
        if deferred { RuntimeMsgResult::Deferred } else { RuntimeMsgResult::NoReply }
    }

    pub fn dispatch_port_connect(&mut self, ext_id: &str, port_id: u64, name: &str, sender: &Value) {
        let port = make_port_obj(&mut self.ctx, ext_id.to_string(), port_id, name.to_string(), Some(sender.clone()));
        let list = self.ctx.ext_listeners.get("runtime.onConnect").cloned().unwrap_or_default();
        for cb in list {
            self.ctx.steps = 0;
            let _ = call_val(&mut self.ctx, &cb, JsVal::Undef, vec![port.clone()]);
            self.drain_microtasks();
        }
    }

    pub fn dispatch_port_message(&mut self, port_id: u64, message: &Value) {
        let Some(port) = self.ctx.ext_ports.get(&port_id).cloned() else { return };
        let key = format!("port.{port_id}.onMessage");
        let list = self.ctx.ext_listeners.get(&key).cloned().unwrap_or_default();
        if list.is_empty() { return; }
        let msg_v = JsVal::from_json(message);
        for cb in list {
            self.ctx.steps = 0;
            let _ = call_val(&mut self.ctx, &cb, JsVal::Undef, vec![msg_v.clone(), port.clone()]);
            self.drain_microtasks();
        }
    }

    pub fn dispatch_port_disconnect(&mut self, port_id: u64) {
        let Some(port) = self.ctx.ext_ports.remove(&port_id) else { return };
        self.ctx.ext_listeners.remove(&format!("port.{port_id}.onMessage"));
        let list = self.ctx.ext_listeners.remove(&format!("port.{port_id}.onDisconnect")).unwrap_or_default();
        for cb in list {
            self.ctx.steps = 0;
            let _ = call_val(&mut self.ctx, &cb, JsVal::Undef, vec![port.clone()]);
            self.drain_microtasks();
        }
    }

    pub fn dispatch_event(&mut self, node: NodeId, event: &str) {
        self.ctx.ev_prevent = false;
        self.ctx.ev_stop = false;
        let ev = make_obj();
        ev.borrow_mut().props.insert("type".into(), JsVal::Str(event.into()));
        ev.borrow_mut().props.insert("target".into(), JsVal::Node(node));
        ev.borrow_mut().props.insert("preventDefault".into(), nf(|c, _, _| { c.ev_prevent = true; Ok(JsVal::Undef) }));
        ev.borrow_mut().props.insert("stopPropagation".into(), nf(|c, _, _| { c.ev_stop = true; Ok(JsVal::Undef) }));

        let mut chain = vec![node];
        if let Some(doc) = &self.ctx.doc {
            let d = doc.borrow();
            let mut cur = d.parent_of(node);
            while let Some(p) = cur {
                chain.push(p);
                cur = d.parent_of(p);
            }
        }
        for target in chain {
            ev.borrow_mut().props.insert("currentTarget".into(), JsVal::Node(target));
            let cbs = self.ctx.listeners.get(&(target, event.to_string())).cloned().unwrap_or_default();
            for cb in cbs {
                self.ctx.steps = 0;
                let _ = call_val(&mut self.ctx, &cb, JsVal::Node(target), vec![JsVal::Obj(ev.clone())]);
                self.drain_microtasks();
            }
            if self.ctx.ev_stop { break; }
        }
        self.flush_mutations();
    }

    pub fn was_prevented(&self) -> bool { self.ctx.ev_prevent }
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

fn make_response_obj(resp: HttpResponse) -> JsVal {
    let ok = (200..300).contains(&resp.status);
    let url_s = resp.final_url.clone();
    let status = resp.status as f64;
    let status_text = resp.status_text.clone();
    let redirected = resp.redirected;
    let headers_obj = make_headers_obj(resp.headers.clone());
    let r_clone = resp.clone();
    let body_rc = Rc::new(resp.body);

    let o = make_obj();
    {
        let mut p = o.borrow_mut();
        p.props.insert("ok".into(), JsVal::Bool(ok));
        p.props.insert("status".into(), JsVal::Num(status));
        p.props.insert("statusText".into(), JsVal::Str(status_text));
        p.props.insert("url".into(), JsVal::Str(url_s));
        p.props.insert("redirected".into(), JsVal::Bool(redirected));
        p.props.insert("headers".into(), headers_obj);
        let b1 = body_rc.clone();
        p.props.insert("text".into(), nf(move |c, _, _| {
            let pr = c.new_promise();
            c.resolve_promise(&pr, JsVal::Str(String::from_utf8_lossy(&b1).into_owned()));
            Ok(JsVal::Promise(pr))
        }));
        let b2 = body_rc.clone();
        p.props.insert("json".into(), nf(move |c, _, _| {
            let pr = c.new_promise();
            match serde_json::from_slice::<Value>(&b2) {
                Ok(v) => c.resolve_promise(&pr, JsVal::from_json(&v)),
                Err(e) => c.reject_promise(&pr, make_error_obj("SyntaxError", &e.to_string())),
            }
            Ok(JsVal::Promise(pr))
        }));
        let b3 = body_rc.clone();
        p.props.insert("arrayBuffer".into(), nf(move |c, _, _| {
            let pr = c.new_promise();
            let arr: Vec<JsVal> = b3.iter().map(|&b| JsVal::Num(b as f64)).collect();
            c.resolve_promise(&pr, JsVal::Arr(Rc::new(RefCell::new(arr))));
            Ok(JsVal::Promise(pr))
        }));
        p.props.insert("clone".into(), nf(move |_, _, _| Ok(make_response_obj(r_clone.clone()))));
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
        Ok(JsVal::Arr(Rc::new(RefCell::new(
            m5.borrow().iter().map(|(k, v)| JsVal::Arr(Rc::new(RefCell::new(vec![JsVal::Str(k.clone()), JsVal::Str(v.clone())])))).collect()
        ))))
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
    ctor: impl Fn(&mut JsCtx, JsVal, Vec<JsVal>) -> Result<JsVal, JsErr> + 'static,
) -> Rc<JsClass> {
    let statics = make_obj();
    if let Some(tag) = builtin_tag {
        statics.borrow_mut().props.insert("__madify_builtin".into(), JsVal::Str(tag.into()));
    }
    Rc::new(JsClass {
        ctor: Some(Rc::new(JsFunc::Native(Rc::new(ctor)))),
        prototype,
        statics,
        fields: Vec::new(),
        field_env: None,
    })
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

fn make_url_search_params(raw: &str) -> JsVal {
    let pairs = Rc::new(RefCell::new(parse_query(raw.trim_start_matches('?'))));
    let o = make_obj();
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
    let parts = |this: JsVal| -> Option<(i64, u32, u32, i64, i64, i64, i64)> {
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
    };
    let read_ms = |this: JsVal| -> f64 {
        match this {
            JsVal::Obj(obj) => obj.borrow().props.get("__madify_date_ms").map_or(f64::NAN, JsVal::to_num),
            _ => f64::NAN,
        }
    };
    let mut g = o.borrow_mut();
    g.props.insert("getTime".into(), nf(move |_, this, _| Ok(JsVal::Num(read_ms(this)))));
    g.props.insert("valueOf".into(), nf(move |_, this, _| Ok(JsVal::Num(read_ms(this)))));
    g.props.insert("toISOString".into(), nf(move |_, this, _| {
        let Some((y, m, d, h, min, sec, millis)) = parts(this) else {
            return Err(JsErr::Throw(make_error_obj("RangeError", "Invalid time value")));
        };
        let ys = if (0..=9999).contains(&y) { format!("{y:04}") } else if y < 0 { format!("-{:06}", -y) } else { format!("+{y:06}") };
        Ok(JsVal::Str(format!("{ys}-{m:02}-{d:02}T{h:02}:{min:02}:{sec:02}.{millis:03}Z")))
    }));
    g.props.insert("getFullYear".into(), nf(move |_, this, _| Ok(JsVal::Num(parts(this).map_or(f64::NAN, |p| p.0 as f64)))));
    g.props.insert("getMonth".into(), nf(move |_, this, _| Ok(JsVal::Num(parts(this).map_or(f64::NAN, |p| (p.1 - 1) as f64)))));
    g.props.insert("getDate".into(), nf(move |_, this, _| Ok(JsVal::Num(parts(this).map_or(f64::NAN, |p| p.2 as f64)))));
    g.props.insert("getHours".into(), nf(move |_, this, _| Ok(JsVal::Num(parts(this).map_or(f64::NAN, |p| p.3 as f64)))));
    g.props.insert("getMinutes".into(), nf(move |_, this, _| Ok(JsVal::Num(parts(this).map_or(f64::NAN, |p| p.4 as f64)))));
    g.props.insert("getSeconds".into(), nf(move |_, this, _| Ok(JsVal::Num(parts(this).map_or(f64::NAN, |p| p.5 as f64)))));
    drop(g);
    JsVal::Obj(o)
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
        JsVal::Arr(a) => Some(a.borrow().iter().map(to_u8_wrap).collect()),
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

fn make_uint8_array_obj(
    buf: Rc<RefCell<Vec<u8>>>,
    offset: usize,
    len: usize,
    ab_obj: JsVal,
    u8_proto: Rc<RefCell<JsObject>>,
) -> JsVal {
    let o = JsObject::with_proto(u8_proto);
    let mut g = o.borrow_mut();
    g.buffer = Some(buf);
    g.byte_view = Some((offset, len));
    g.props.insert("buffer".into(), ab_obj);
    g.getters.insert("length".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| Ok(JsVal::Num(len as f64))))));
    g.getters.insert("byteLength".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| Ok(JsVal::Num(len as f64))))));
    g.getters.insert("byteOffset".into(), Rc::new(JsFunc::Native(Rc::new(move |_, _, _| Ok(JsVal::Num(offset as f64))))));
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

fn make_port_obj(c: &mut JsCtx, ext_id: String, port_id: u64, name: String, sender: Option<Value>) -> JsVal {
    let port = make_obj();
    {
        let mut p = port.borrow_mut();
        p.props.insert("name".into(), JsVal::Str(name));
        if let Some(s) = sender {
            p.props.insert("sender".into(), JsVal::from_json(&s));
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
                from_bg: ctx.doc.is_none(),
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
                    from_bg: ctx.doc.is_none(),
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

fn install_builtins(global: &EnvRef, ctx: &mut JsCtx) {
    let win = make_obj();
    {
        let mut wp = win.borrow_mut();
        wp.props.insert("__madify_global".into(), JsVal::Bool(true));
        wp.props.insert("addEventListener".into(), nf(|c, _, a| {
            if let (Some(ev), Some(cb)) = (a.first(), a.get(1)) {
                c.listeners.entry((WINDOW_NODE_ID, ev.to_str_val())).or_default().push(cb.clone());
            }
            Ok(JsVal::Undef)
        }));
        wp.props.insert("removeEventListener".into(), nf(|c, _, a| {
            if let (Some(ev), Some(cb)) = (a.first(), a.get(1)) {
                if let Some(list) = c.listeners.get_mut(&(WINDOW_NODE_ID, ev.to_str_val())) {
                    list.retain(|x| !strict_eq(x, cb));
                }
            }
            Ok(JsVal::Undef)
        }));
    }
    global.borrow_mut().define("window".into(), JsVal::Obj(win.clone()), false);
    global.borrow_mut().define("globalThis".into(), JsVal::Obj(win.clone()), false);
    global.borrow_mut().define("self".into(), JsVal::Obj(win), false);

    global.borrow_mut().define("localStorage".into(), make_storage_obj(), false);
    global.borrow_mut().define("sessionStorage".into(), make_storage_obj(), false);

    let nav = make_obj();
    {
        let lang = ctx.ext.as_ref().map(|r| r.locale()).unwrap_or_else(|| "en-US".into());
        let mut langs = vec![JsVal::Str(lang.clone())];
        if let Some((base, _)) = lang.split_once('-') {
            if base != lang { langs.push(JsVal::Str(base.to_string())); }
        }
        let platform = if cfg!(target_os = "windows") { "Win32" } else if cfg!(target_os = "macos") { "MacIntel" } else { "Linux x86_64" };
        let mut np = nav.borrow_mut();
        np.props.insert("userAgent".into(), JsVal::Str(format!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Madify/{}", env!("CARGO_PKG_VERSION"))));
        np.props.insert("language".into(), JsVal::Str(lang));
        np.props.insert("languages".into(), JsVal::Arr(Rc::new(RefCell::new(langs))));
        np.props.insert("platform".into(), JsVal::Str(platform.into()));
        np.props.insert("onLine".into(), JsVal::Bool(true));
    }
    global.borrow_mut().define("navigator".into(), JsVal::Obj(nav), false);

    let perf = make_obj();
    perf.borrow_mut().props.insert("now".into(), nf(|c, _, _| Ok(JsVal::Num(c.start_instant.elapsed().as_secs_f64() * 1000.0))));
    global.borrow_mut().define("performance".into(), JsVal::Obj(perf), false);

    let crypto = make_obj();
    crypto.borrow_mut().props.insert("randomUUID".into(), nf(|c, _, _| {
        let mut b = [0u8; 16];
        for chunk in b.chunks_exact_mut(8) {
            chunk.copy_from_slice(&next_prng_u64(&mut c.rng_state).to_le_bytes());
        }
        b[6] = (b[6] & 0x0f) | 0x40;
        b[8] = (b[8] & 0x3f) | 0x80;
        Ok(JsVal::Str(format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
        )))
    }));
    global.borrow_mut().define("crypto".into(), JsVal::Obj(crypto), false);

    let ev_proto = make_obj();
    ev_proto.borrow_mut().props.insert("preventDefault".into(), nf(|_, this, _| {
        if let JsVal::Obj(o) = this {
            let mut g = o.borrow_mut();
            if g.props.get("cancelable").is_some_and(JsVal::is_truthy) {
                g.props.insert("defaultPrevented".into(), JsVal::Bool(true));
            }
        }
        Ok(JsVal::Undef)
    }));
    ev_proto.borrow_mut().props.insert("stopPropagation".into(), nf(|_, _, _| Ok(JsVal::Undef)));
    let ev_proto_c = ev_proto.clone();
    let event_cls = make_native_class(None, ev_proto.clone(), move |_, this, a| {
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
    let custom_event_cls = make_native_class(None, ce_proto, move |_, this, a| {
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

    let console = make_obj();
    for kind in ["log", "warn", "error", "info"] {
        let tag = kind.to_string();
        console.borrow_mut().props.insert(kind.into(), nf(move |c, _, args| {
            let line = args.iter().map(JsVal::to_str_val).collect::<Vec<_>>().join(" ");
            c.logs.push(format!("[{tag}] {line}"));
            Ok(JsVal::Undef)
        }));
    }
    global.borrow_mut().define("console".into(), JsVal::Obj(console), false);

    let math = make_obj();
    {
        let mut mp = math.borrow_mut();
        mp.props.insert("PI".into(), JsVal::Num(std::f64::consts::PI));
        mp.props.insert("E".into(), JsVal::Num(std::f64::consts::E));
        mp.props.insert("floor".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).floor()))));
        mp.props.insert("ceil".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).ceil()))));
        mp.props.insert("round".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).round()))));
        mp.props.insert("abs".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).abs()))));
        mp.props.insert("sqrt".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).sqrt()))));
        mp.props.insert("pow".into(), nf(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).powf(a.get(1).map_or(0.0, JsVal::to_num))))));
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
        mp.props.insert("random".into(), nf(|c, _, _| {
            let r = ((next_prng_u64(&mut c.rng_state) >> 11) as f64) / ((1u64 << 53) as f64);
            Ok(JsVal::Num(r))
        }));
    }
    global.borrow_mut().define("Math".into(), JsVal::Obj(math), false);

    let json_o = make_obj();
    json_o.borrow_mut().props.insert("parse".into(), nf(|_, _, a| {
        let s = a.first().map(JsVal::to_str_val).unwrap_or_default();
        serde_json::from_str::<Value>(&s).map(|v| JsVal::from_json(&v)).map_err(|e| JsErr::Throw(make_error_obj("SyntaxError", &e.to_string())))
    }));
    json_o.borrow_mut().props.insert("stringify".into(), nf(|_, _, a| {
        let v = a.first().map(JsVal::to_json).unwrap_or(Value::Null);
        let s = if a.get(2).is_some_and(JsVal::is_truthy) { serde_json::to_string_pretty(&v) } else { serde_json::to_string(&v) };
        Ok(JsVal::Str(s.unwrap_or_else(|_| "null".into())))
    }));
    global.borrow_mut().define("JSON".into(), JsVal::Obj(json_o), false);

    let object_cls = make_native_class(None, make_obj(), |_, _, a| match a.into_iter().next() {
        Some(JsVal::Undef) | Some(JsVal::Null) | None => Ok(JsVal::Obj(make_obj())),
        Some(v) => Ok(v),
    });
    {
        let mut op = object_cls.statics.borrow_mut();
        op.props.insert("keys".into(), nf(|_, _, a| match a.first() {
            Some(JsVal::Obj(o)) => Ok(JsVal::Arr(Rc::new(RefCell::new(o.borrow().props.keys().filter(|k| !k.starts_with("__madify_")).map(|k| JsVal::Str(k.clone())).collect())))),
            Some(JsVal::Arr(arr)) => Ok(JsVal::Arr(Rc::new(RefCell::new((0..arr.borrow().len()).map(|i| JsVal::Str(i.to_string())).collect())))),
            _ => Ok(JsVal::Arr(Rc::new(RefCell::new(Vec::new())))),
        }));
        op.props.insert("values".into(), nf(|_, _, a| match a.first() {
            Some(JsVal::Obj(o)) => Ok(JsVal::Arr(Rc::new(RefCell::new(o.borrow().props.iter().filter(|(k, _)| !k.starts_with("__madify_")).map(|(_, v)| v.clone()).collect())))),
            Some(JsVal::Arr(arr)) => Ok(JsVal::Arr(Rc::new(RefCell::new(arr.borrow().clone())))),
            _ => Ok(JsVal::Arr(Rc::new(RefCell::new(Vec::new())))),
        }));
        op.props.insert("entries".into(), nf(|_, _, a| match a.first() {
            Some(JsVal::Obj(o)) => Ok(JsVal::Arr(Rc::new(RefCell::new(
                o.borrow().props.iter().filter(|(k, _)| !k.starts_with("__madify_")).map(|(k, v)| JsVal::Arr(Rc::new(RefCell::new(vec![JsVal::Str(k.clone()), v.clone()])))).collect()
            )))),
            _ => Ok(JsVal::Arr(Rc::new(RefCell::new(Vec::new())))),
        }));
        op.props.insert("assign".into(), nf(|_, _, a| {
            let Some(JsVal::Obj(dst)) = a.first().cloned() else { return Ok(JsVal::Obj(make_obj())) };
            for src in a.iter().skip(1) {
                if let JsVal::Obj(s) = src {
                    for (k, v) in &s.borrow().props { dst.borrow_mut().props.insert(k.clone(), v.clone()); }
                }
            }
            Ok(JsVal::Obj(dst))
        }));
        op.props.insert("fromEntries".into(), nf(|_, _, a| {
            let o = make_obj();
            if let Some(JsVal::Arr(arr)) = a.first() {
                for entry in arr.borrow().iter() {
                    if let JsVal::Arr(pair) = entry {
                        let p = pair.borrow();
                        if let Some(k) = p.first() { o.borrow_mut().props.insert(k.to_str_val(), p.get(1).cloned().unwrap_or(JsVal::Undef)); }
                    }
                }
            }
            Ok(JsVal::Obj(o))
        }));
        op.props.insert("create".into(), nf(|_, _, a| match a.first() {
            Some(JsVal::Obj(proto)) => Ok(JsVal::Obj(JsObject::with_proto(proto.clone()))),
            _ => Ok(JsVal::Obj(make_obj())),
        }));
        op.props.insert("freeze".into(), nf(|_, _, a| Ok(a.into_iter().next().unwrap_or(JsVal::Undef))));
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
            (Some(JsVal::Obj(o)), Some(k)) => Ok(JsVal::Bool(o.borrow().props.contains_key(&k.to_str_val()))),
            _ => Ok(JsVal::Bool(false)),
        }));
        op.props.insert("getPrototypeOf".into(), nf(|_, _, a| match a.first() {
            Some(JsVal::Obj(o)) => Ok(o.borrow().proto.clone().map(JsVal::Obj).unwrap_or(JsVal::Null)),
            _ => Ok(JsVal::Null),
        }));
        op.props.insert("getOwnPropertyDescriptor".into(), nf(|_, _, a| {
            if let (Some(JsVal::Obj(o)), Some(k)) = (a.first(), a.get(1)) {
                let key = k.to_str_val();
                let g = o.borrow();
                let getter = g.getters.get(&key).cloned();
                let setter = g.setters.get(&key).cloned();
                if getter.is_some() || setter.is_some() {
                    let desc = make_obj();
                    let mut dp = desc.borrow_mut();
                    dp.props.insert("get".into(), getter.map(JsVal::Func).unwrap_or(JsVal::Undef));
                    dp.props.insert("set".into(), setter.map(JsVal::Func).unwrap_or(JsVal::Undef));
                    dp.props.insert("enumerable".into(), JsVal::Bool(true));
                    dp.props.insert("configurable".into(), JsVal::Bool(true));
                    drop(dp);
                    return Ok(JsVal::Obj(desc));
                }
                if let Some(v) = g.props.get(&key).cloned() {
                    let desc = make_obj();
                    let mut dp = desc.borrow_mut();
                    dp.props.insert("value".into(), v);
                    dp.props.insert("writable".into(), JsVal::Bool(true));
                    dp.props.insert("enumerable".into(), JsVal::Bool(true));
                    dp.props.insert("configurable".into(), JsVal::Bool(true));
                    drop(dp);
                    return Ok(JsVal::Obj(desc));
                }
            }
            Ok(JsVal::Undef)
        }));
        op.props.insert("defineProperty".into(), nf(|_, _, a| {
            if let (Some(JsVal::Obj(o)), Some(k), Some(JsVal::Obj(desc))) = (a.first(), a.get(1), a.get(2)) {
                let key = k.to_str_val();
                let d = desc.borrow();
                if let Some(v) = d.props.get("value") { o.borrow_mut().props.insert(key.clone(), v.clone()); }
                if let Some(JsVal::Func(g)) = d.props.get("get") { o.borrow_mut().getters.insert(key.clone(), g.clone()); }
                if let Some(JsVal::Func(s)) = d.props.get("set") { o.borrow_mut().setters.insert(key, s.clone()); }
                return Ok(JsVal::Obj(o.clone()));
            }
            Ok(JsVal::Undef)
        }));
    }
    global.borrow_mut().define("Object".into(), JsVal::Class(object_cls), false);

    let array_cls = make_native_class(Some("Array"), make_obj(), |_, _, a| {
        if a.len() == 1 {
            if let JsVal::Num(n) = a[0] {
                if n.is_finite() && n >= 0.0 && n.fract() == 0.0 {
                    return Ok(JsVal::Arr(Rc::new(RefCell::new(vec![JsVal::Undef; n as usize]))));
                }
                return Err(JsErr::Throw(make_error_obj("RangeError", "Invalid array length")));
            }
        }
        Ok(JsVal::Arr(Rc::new(RefCell::new(a))))
    });
    array_cls.statics.borrow_mut().props.insert("isArray".into(), nf(|_, _, a| Ok(JsVal::Bool(matches!(a.first(), Some(JsVal::Arr(_)))))));
    array_cls.statics.borrow_mut().props.insert("from".into(), nf(|c, _, a| {
        let mut items = iter_to_vec(a.first().unwrap_or(&JsVal::Undef));
        if let Some(map_fn) = a.get(1) {
            if matches!(map_fn, JsVal::Func(_)) {
                for (i, item) in items.iter_mut().enumerate() { *item = call_val(c, map_fn, JsVal::Undef, vec![item.clone(), JsVal::Num(i as f64)])?; }
            }
        }
        Ok(JsVal::Arr(Rc::new(RefCell::new(items))))
    }));
    array_cls.statics.borrow_mut().props.insert("of".into(), nf(|_, _, a| Ok(JsVal::Arr(Rc::new(RefCell::new(a))))));
    global.borrow_mut().define("Array".into(), JsVal::Class(array_cls), false);

    let string_cls = make_native_class(None, make_obj(), |_, _, a| {
        Ok(JsVal::Str(a.first().map(JsVal::to_str_val).unwrap_or_default()))
    });
    string_cls.statics.borrow_mut().props.insert("fromCharCode".into(), nf(|_, _, a| {
        let units: Vec<u16> = a.iter().map(|v| (v.to_num() as i64 & 0xFFFF) as u16).collect();
        Ok(JsVal::Str(String::from_utf16_lossy(&units)))
    }));
    string_cls.statics.borrow_mut().props.insert("fromCodePoint".into(), nf(|_, _, a| {
        let mut out = String::new();
        for v in &a {
            let n = v.to_num();
            if !n.is_finite() || n.fract() != 0.0 || n < 0.0 || n > 0x10_FFFF as f64 {
                return Err(JsErr::Throw(make_error_obj("RangeError", "Invalid code point")));
            }
            let ch = char::from_u32(n as u32).ok_or_else(|| JsErr::Throw(make_error_obj("RangeError", "Invalid code point")))?;
            out.push(ch);
        }
        Ok(JsVal::Str(out))
    }));
    global.borrow_mut().define("String".into(), JsVal::Class(string_cls), false);

    let bool_cls = make_native_class(None, make_obj(), |_, _, a| {
        Ok(JsVal::Bool(a.first().is_some_and(JsVal::is_truthy)))
    });
    global.borrow_mut().define("Boolean".into(), JsVal::Class(bool_cls), false);

    let num_cls = make_native_class(None, make_obj(), |_, _, a| {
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

    let date_proto = make_obj();
    let date_proto_c = date_proto.clone();
    let date_cls = make_native_class(None, date_proto, move |_, _, a| {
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
        Ok(make_date_obj(ms, date_proto_c.clone()))
    });
    date_cls.statics.borrow_mut().props.insert("now".into(), nf(|_, _, _| Ok(JsVal::Num(now_ms() as f64))));
    date_cls.statics.borrow_mut().props.insert("parse".into(), nf(|_, _, a| {
        Ok(JsVal::Num(parse_date_str(&a.first().map(JsVal::to_str_val).unwrap_or_default())))
    }));
    global.borrow_mut().define("Date".into(), JsVal::Class(date_cls), false);

    let err_proto = make_obj();
    err_proto.borrow_mut().props.insert("name".into(), JsVal::Str("Error".into()));
    err_proto.borrow_mut().props.insert("message".into(), JsVal::Str(String::new()));
    err_proto.borrow_mut().props.insert("toString".into(), nf(|_, this, _| error_to_string(this)));
    for err_name in ["Error", "TypeError", "RangeError", "SyntaxError", "ReferenceError"] {
        let proto = if err_name == "Error" { err_proto.clone() } else {
            let p = JsObject::with_proto(err_proto.clone());
            p.borrow_mut().props.insert("name".into(), JsVal::Str(err_name.into()));
            p
        };
        let proto_c = proto.clone();
        let en = err_name.to_string();
        let cls = make_native_class(None, proto, move |_, this, a| {
            let msg = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_default();
            let o = match this { JsVal::Obj(o) => o, _ => JsObject::with_proto(proto_c.clone()) };
            {
                let mut g = o.borrow_mut();
                g.props.insert("__madify_err_kind".into(), JsVal::Str(en.clone()));
                g.props.entry("name".into()).or_insert_with(|| JsVal::Str(en.clone()));
                g.props.insert("message".into(), JsVal::Str(msg));
            }
            Ok(JsVal::Obj(o))
        });
        cls.statics.borrow_mut().props.insert("__madify_err_class".into(), JsVal::Str(err_name.into()));
        global.borrow_mut().define(err_name.into(), JsVal::Class(cls), false);
    }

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
    global.borrow_mut().define("btoa".into(), nf(|_, _, a| Ok(JsVal::Str(b64_encode(a.first().map(JsVal::to_str_val).unwrap_or_default().as_bytes())))), false);
    global.borrow_mut().define("atob".into(), nf(|_, _, a| {
        let bytes = b64_decode(&a.first().map(JsVal::to_str_val).unwrap_or_default()).ok_or("Invalid base64")?;
        Ok(JsVal::Str(String::from_utf8_lossy(&bytes).into_owned()))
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
        c.timers.insert(id, JsTimer { due: Instant::now() + Duration::from_millis(16), interval_ms: None, cb, args: vec![JsVal::Num(now_ms() as f64)] });
        Ok(JsVal::Num(id as f64))
    }), false);
    for clr in ["clearTimeout", "clearInterval", "cancelAnimationFrame"] {
        global.borrow_mut().define(clr.into(), nf(|c, _, a| {
            if let Some(id) = a.first().map(JsVal::to_num).filter(|n| n.is_finite() && *n > 0.0) {
                c.timers.remove(&(id as u64));
            }
            Ok(JsVal::Undef)
        }), false);
    }

    // Real Promise constructor + statics
    let prom_cls = make_native_class(Some("Promise"), make_obj(), |c, _, a| {
        let p = c.new_promise();
        if let Some(exec) = a.first() {
            let p1 = p.clone();
            let p2 = p.clone();
            let res_fn = nf(move |c2, _, ra| { c2.resolve_promise(&p1, ra.into_iter().next().unwrap_or(JsVal::Undef)); Ok(JsVal::Undef) });
            let rej_fn = nf(move |c2, _, ra| { c2.reject_promise(&p2, ra.into_iter().next().unwrap_or(JsVal::Undef)); Ok(JsVal::Undef) });
            if let Err(e) = call_val(c, exec, JsVal::Undef, vec![res_fn, rej_fn]) {
                c.reject_promise(&p, e.to_js());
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
            let items = iter_to_vec(a.first().unwrap_or(&JsVal::Undef));
            let out_p = c.new_promise();
            if items.is_empty() { c.resolve_promise(&out_p, JsVal::Arr(Rc::new(RefCell::new(Vec::new())))); return Ok(JsVal::Promise(out_p)); }
            let results = Rc::new(RefCell::new(vec![JsVal::Undef; items.len()]));
            let rem = Rc::new(RefCell::new(items.len()));
            for (i, it) in items.into_iter().enumerate() {
                let pr = match it { JsVal::Promise(p) => p, other => { let p = c.new_promise(); c.resolve_promise(&p, other); p } };
                let r1 = results.clone(); let rm = rem.clone(); let op1 = out_p.clone(); let op2 = out_p.clone();
                let on_f = nf(move |c2, _, ra| {
                    r1.borrow_mut()[i] = ra.into_iter().next().unwrap_or(JsVal::Undef);
                    let mut left = rm.borrow_mut();
                    *left -= 1;
                    if *left == 0 { c2.resolve_promise(&op1, JsVal::Arr(Rc::new(RefCell::new(r1.borrow().clone())))); }
                    Ok(JsVal::Undef)
                });
                let on_r = nf(move |c2, _, ra| { c2.reject_promise(&op2, ra.into_iter().next().unwrap_or(JsVal::Undef)); Ok(JsVal::Undef) });
                c.promise_then(&pr, Some(on_f), Some(on_r));
            }
            Ok(JsVal::Promise(out_p))
        }));
        sp.props.insert("allSettled".into(), nf(|c, _, a| {
            let items = iter_to_vec(a.first().unwrap_or(&JsVal::Undef));
            let out_p = c.new_promise();
            if items.is_empty() { c.resolve_promise(&out_p, JsVal::Arr(Rc::new(RefCell::new(Vec::new())))); return Ok(JsVal::Promise(out_p)); }
            let results = Rc::new(RefCell::new(vec![JsVal::Undef; items.len()]));
            let rem = Rc::new(RefCell::new(items.len()));
            for (i, it) in items.into_iter().enumerate() {
                let pr = match it { JsVal::Promise(p) => p, other => { let p = c.new_promise(); c.resolve_promise(&p, other); p } };
                let r1 = results.clone(); let rm1 = rem.clone(); let op1 = out_p.clone();
                let r2 = results.clone(); let rm2 = rem.clone(); let op2 = out_p.clone();
                let on_f = nf(move |c2, _, ra| {
                    let o = make_obj();
                    o.borrow_mut().props.insert("status".into(), JsVal::Str("fulfilled".into()));
                    o.borrow_mut().props.insert("value".into(), ra.into_iter().next().unwrap_or(JsVal::Undef));
                    r1.borrow_mut()[i] = JsVal::Obj(o);
                    let mut left = rm1.borrow_mut(); *left -= 1;
                    if *left == 0 { c2.resolve_promise(&op1, JsVal::Arr(Rc::new(RefCell::new(r1.borrow().clone())))); }
                    Ok(JsVal::Undef)
                });
                let on_r = nf(move |c2, _, ra| {
                    let o = make_obj();
                    o.borrow_mut().props.insert("status".into(), JsVal::Str("rejected".into()));
                    o.borrow_mut().props.insert("reason".into(), ra.into_iter().next().unwrap_or(JsVal::Undef));
                    r2.borrow_mut()[i] = JsVal::Obj(o);
                    let mut left = rm2.borrow_mut(); *left -= 1;
                    if *left == 0 { c2.resolve_promise(&op2, JsVal::Arr(Rc::new(RefCell::new(r2.borrow().clone())))); }
                    Ok(JsVal::Undef)
                });
                c.promise_then(&pr, Some(on_f), Some(on_r));
            }
            Ok(JsVal::Promise(out_p))
        }));
        sp.props.insert("race".into(), nf(|c, _, a| {
            let items = iter_to_vec(a.first().unwrap_or(&JsVal::Undef));
            let out_p = c.new_promise();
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
    }
    global.borrow_mut().define("Promise".into(), JsVal::Class(prom_cls), false);

    // RegExp, Map, Set, Headers, URL, URLSearchParams
    let regex_cls = make_native_class(Some("RegExp"), make_obj(), |_, _, a| {
        let pat = match a.first() { Some(JsVal::RegExp(r)) => r.borrow().inner.pattern.clone(), Some(v) => v.to_str_val(), None => String::new() };
        let flags_s = a.get(1).map(JsVal::to_str_val).unwrap_or_default();
        let flags = RegexFlags::parse(&flags_s).map_err(|e| JsErr::Throw(make_error_obj("SyntaxError", &e)))?;
        let re = JsRegex::compile(&pat, flags).map_err(|e| JsErr::Throw(make_error_obj("SyntaxError", &e)))?;
        Ok(JsVal::RegExp(Rc::new(RefCell::new(JsRegExp { inner: re, last_index: 0 }))))
    });
    global.borrow_mut().define("RegExp".into(), JsVal::Class(regex_cls), false);

    let map_cls = make_native_class(Some("Map"), make_obj(), |_, _, a| {
        let mut entries = Vec::new();
        if let Some(JsVal::Arr(arr)) = a.first() {
            for it in arr.borrow().iter() {
                if let JsVal::Arr(pair) = it {
                    let p = pair.borrow();
                    entries.push((p.first().cloned().unwrap_or(JsVal::Undef), p.get(1).cloned().unwrap_or(JsVal::Undef)));
                }
            }
        }
        Ok(JsVal::Map(Rc::new(RefCell::new(entries))))
    });
    global.borrow_mut().define("Map".into(), JsVal::Class(map_cls), false);

    let set_cls = make_native_class(Some("Set"), make_obj(), |_, _, a| {
        let mut items = Vec::new();
        if let Some(init) = a.first() {
            for v in iter_to_vec(init) {
                if !items.iter().any(|x| same_value_zero(x, &v)) { items.push(v); }
            }
        }
        Ok(JsVal::Set(Rc::new(RefCell::new(items))))
    });
    global.borrow_mut().define("Set".into(), JsVal::Class(set_cls), false);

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
            Some(JsVal::Arr(arr)) => for row in arr.borrow().iter() {
                if let JsVal::Arr(p) = row {
                    let b = p.borrow();
                    if let (Some(k), Some(v)) = (b.first(), b.get(1)) { init.push((k.to_str_val(), v.to_str_val())); }
                }
            },
            _ => {}
        }
        Ok(make_headers_obj(init))
    }), false);

    global.borrow_mut().define("URLSearchParams".into(), nf(|_, _, a| {
        Ok(make_url_search_params(&a.first().map(JsVal::to_str_val).unwrap_or_default()))
    }), false);

    global.borrow_mut().define("URL".into(), nf(|_, _, a| {
        let raw = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let parsed = if let Some(b) = a.get(1).map(JsVal::to_str_val).and_then(|s| ParsedUrl::parse(&s)) {
            b.resolve(&raw)
        } else { ParsedUrl::parse(&raw) }.ok_or_else(|| JsErr::Throw(make_error_obj("TypeError", "Invalid URL")))?;
        let host = match parsed.port {
            Some(port) => format!("{}:{port}", parsed.host),
            None => parsed.host.clone(),
        };
        let port = parsed.port.map(|n| n.to_string()).unwrap_or_default();
        let sp = make_url_search_params(parsed.query.as_deref().unwrap_or(""));
        let o = make_obj();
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
    }), false);

    // MutationObserver
    let mo_proto = make_obj();
    {
        let mut mp = mo_proto.borrow_mut();
        mp.props.insert("observe".into(), nf(|c, this, a| {
            let Some(id) = observer_id_of(&this) else { return Ok(JsVal::Undef) };
            let cur_ver = c.doc.as_ref().map(|d| d.borrow().mutation_ver).unwrap_or(0);
            if let Some(entry) = c.mutation_observers.get_mut(&id) {
                entry.target = a.first().cloned();
                entry.active = true;
                entry.last_ver = cur_ver;
            }
            Ok(JsVal::Undef)
        }));
        mp.props.insert("disconnect".into(), nf(|c, this, _| {
            if let Some(id) = observer_id_of(&this) {
                if let Some(entry) = c.mutation_observers.get_mut(&id) {
                    entry.active = false;
                    entry.pending.clear();
                }
            }
            Ok(JsVal::Undef)
        }));
        mp.props.insert("takeRecords".into(), nf(|c, this, _| {
            let Some(id) = observer_id_of(&this) else { return Ok(JsVal::Arr(Rc::new(RefCell::new(Vec::new())))) };
            let cur_ver = c.doc.as_ref().map(|d| d.borrow().mutation_ver).unwrap_or(0);
            let recs = if let Some(entry) = c.mutation_observers.get_mut(&id) {
                if entry.active && cur_ver != entry.last_ver {
                    entry.last_ver = cur_ver;
                    let rec = make_obj();
                    {
                        let mut rp = rec.borrow_mut();
                        rp.props.insert("type".into(), JsVal::Str("childList".into()));
                        rp.props.insert("target".into(), entry.target.clone().unwrap_or(JsVal::Null));
                    }
                    entry.pending.push(JsVal::Obj(rec));
                }
                std::mem::take(&mut entry.pending)
            } else {
                Vec::new()
            };
            Ok(JsVal::Arr(Rc::new(RefCell::new(recs))))
        }));
    }
    let mo_proto_c = mo_proto.clone();
    let mo_cls = make_native_class(Some("MutationObserver"), mo_proto, move |c, _, a| {
        let Some(cb) = a.into_iter().next().filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_))) else {
            return Err(JsErr::Throw(make_error_obj("TypeError", "MutationObserver callback must be a function")));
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
            target: None,
            last_ver: cur_ver,
            active: false,
            pending: Vec::new(),
        });
        Ok(obs)
    });
    global.borrow_mut().define("MutationObserver".into(), JsVal::Class(mo_cls), false);

    // AbortSignal & AbortController
    let sig_proto = make_obj();
    let sig_cls = make_native_class(Some("AbortSignal"), sig_proto.clone(), |_, _, _| {
        Err(JsErr::Throw(make_error_obj("TypeError", "Illegal constructor")))
    });
    let sig_proto_s = sig_proto.clone();
    sig_cls.statics.borrow_mut().props.insert("abort".into(), nf(move |c, _, a| {
        let reason = a.into_iter().next()
            .filter(|v| !matches!(v, JsVal::Undef))
            .unwrap_or_else(|| make_error_obj("AbortError", "The operation was aborted."));
        let (_, sig) = make_abort_signal(c, sig_proto_s.clone(), true, reason);
        Ok(sig)
    }));
    global.borrow_mut().define("AbortSignal".into(), JsVal::Class(sig_cls), false);

    let ctrl_proto = make_obj();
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
    let ctrl_cls = make_native_class(Some("AbortController"), ctrl_proto, move |c, _, _| {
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

    // ArrayBuffer, Uint8Array, TextEncoder, TextDecoder, Blob
    let ab_proto = make_obj();
    let ab_weak = Rc::downgrade(&ab_proto);
    ab_proto.borrow_mut().props.insert("slice".into(), nf(move |_, this, a| {
        let Some(abp) = ab_weak.upgrade() else { return Ok(JsVal::Undef) };
        let Some(src_buf) = (match this { JsVal::Obj(o) => o.borrow().buffer.clone(), _ => None }) else {
            return Err(JsErr::Throw(make_error_obj("TypeError", "Not an ArrayBuffer")));
        };
        let b = src_buf.borrow();
        let len = b.len() as i64;
        let s = norm_idx(a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), len);
        let e = norm_idx(a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(len, |v| v.to_num() as i64), len);
        let sliced = if e > s { b[s..e].to_vec() } else { Vec::new() };
        Ok(make_array_buffer_obj(Rc::new(RefCell::new(sliced)), abp))
    }));
    let ab_proto_c = ab_proto.clone();
    let ab_cls = make_native_class(Some("ArrayBuffer"), ab_proto.clone(), move |_, _, a| {
        let n = a.first().map_or(0.0, JsVal::to_num);
        if !n.is_finite() || n < 0.0 || n > 67_108_864.0 {
            return Err(JsErr::Throw(make_error_obj("RangeError", "Invalid array buffer length")));
        }
        Ok(make_array_buffer_obj(Rc::new(RefCell::new(vec![0u8; n as usize])), ab_proto_c.clone()))
    });
    global.borrow_mut().define("ArrayBuffer".into(), JsVal::Class(ab_cls), false);

    let u8_proto = make_obj();
    let u8_weak_sub = Rc::downgrade(&u8_proto);
    let u8_weak_slc = Rc::downgrade(&u8_proto);
    let ab_proto_slc = ab_proto.clone();
    {
        let mut up = u8_proto.borrow_mut();
        up.props.insert("subarray".into(), nf(move |_, this, a| {
            let Some(u8p) = u8_weak_sub.upgrade() else { return Ok(JsVal::Undef) };
            let JsVal::Obj(o) = this else { return Err(JsErr::Throw(make_error_obj("TypeError", "Not a Uint8Array"))) };
            let (buf, (off, len), ab_obj) = {
                let g = o.borrow();
                let (Some(b), Some(v)) = (g.buffer.clone(), g.byte_view) else {
                    return Err(JsErr::Throw(make_error_obj("TypeError", "Not a Uint8Array")));
                };
                (b, v, g.props.get("buffer").cloned().unwrap_or(JsVal::Undef))
            };
            let s = norm_idx(a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), len as i64);
            let e = norm_idx(a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(len as i64, |v| v.to_num() as i64), len as i64);
            Ok(make_uint8_array_obj(buf, off + s, e.saturating_sub(s), ab_obj, u8p))
        }));
        up.props.insert("slice".into(), nf(move |_, this, a| {
            let Some(u8p) = u8_weak_slc.upgrade() else { return Ok(JsVal::Undef) };
            let JsVal::Obj(o) = this else { return Err(JsErr::Throw(make_error_obj("TypeError", "Not a Uint8Array"))) };
            let (buf, (off, len)) = {
                let g = o.borrow();
                let (Some(b), Some(v)) = (g.buffer.clone(), g.byte_view) else {
                    return Err(JsErr::Throw(make_error_obj("TypeError", "Not a Uint8Array")));
                };
                (b, v)
            };
            let s = norm_idx(a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), len as i64);
            let e = norm_idx(a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(len as i64, |v| v.to_num() as i64), len as i64);
            let copied = if e > s { buf.borrow()[off + s..off + e].to_vec() } else { Vec::new() };
            let n = copied.len();
            let new_buf = Rc::new(RefCell::new(copied));
            let new_ab = make_array_buffer_obj(new_buf.clone(), ab_proto_slc.clone());
            Ok(make_uint8_array_obj(new_buf, 0, n, new_ab, u8p))
        }));
        up.props.insert("set".into(), nf(|_, this, a| {
            let JsVal::Obj(o) = this else { return Err(JsErr::Throw(make_error_obj("TypeError", "Not a Uint8Array"))) };
            let (dst_buf, (dst_off, dst_len)) = {
                let g = o.borrow();
                let (Some(b), Some(v)) = (g.buffer.clone(), g.byte_view) else {
                    return Err(JsErr::Throw(make_error_obj("TypeError", "Not a Uint8Array")));
                };
                (b, v)
            };
            let src_bytes = a.first().and_then(extract_bytes).unwrap_or_default();
            let rel = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(0.0, JsVal::to_num);
            if !rel.is_finite() || rel < 0.0 {
                return Err(JsErr::Throw(make_error_obj("RangeError", "offset is out of bounds")));
            }
            let rel_u = rel as usize;
            if rel_u.checked_add(src_bytes.len()).is_none_or(|end| end > dst_len) {
                return Err(JsErr::Throw(make_error_obj("RangeError", "Source is too large")));
            }
            dst_buf.borrow_mut()[dst_off + rel_u..dst_off + rel_u + src_bytes.len()].copy_from_slice(&src_bytes);
            Ok(JsVal::Undef)
        }));
    }
    let u8_proto_c = u8_proto.clone();
    let ab_proto_u8 = ab_proto.clone();
    let u8_cls = make_native_class(Some("Uint8Array"), u8_proto.clone(), move |_, _, a| {
        match a.first() {
            None | Some(JsVal::Undef) => {
                let buf = Rc::new(RefCell::new(Vec::new()));
                let ab = make_array_buffer_obj(buf.clone(), ab_proto_u8.clone());
                Ok(make_uint8_array_obj(buf, 0, 0, ab, u8_proto_c.clone()))
            }
            Some(JsVal::Num(n)) => {
                if !n.is_finite() || *n < 0.0 || *n > 67_108_864.0 {
                    return Err(JsErr::Throw(make_error_obj("RangeError", "Invalid typed array length")));
                }
                let len = *n as usize;
                let buf = Rc::new(RefCell::new(vec![0u8; len]));
                let ab = make_array_buffer_obj(buf.clone(), ab_proto_u8.clone());
                Ok(make_uint8_array_obj(buf, 0, len, ab, u8_proto_c.clone()))
            }
            Some(first) => {
                if let JsVal::Obj(o) = first {
                    let ab_buf = {
                        let g = o.borrow();
                        if g.byte_view.is_none() { g.buffer.clone() } else { None }
                    };
                    if let Some(buf) = ab_buf {
                        let ab_len = buf.borrow().len();
                        let off = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(0.0, JsVal::to_num);
                        if !off.is_finite() || off < 0.0 || (off as usize) > ab_len {
                            return Err(JsErr::Throw(make_error_obj("RangeError", "Start offset is outside bounds")));
                        }
                        let off_u = off as usize;
                        let len = match a.get(2).filter(|v| !matches!(v, JsVal::Undef)) {
                            Some(v) => {
                                let l = v.to_num();
                                if !l.is_finite() || l < 0.0 || off_u.saturating_add(l as usize) > ab_len {
                                    return Err(JsErr::Throw(make_error_obj("RangeError", "Invalid typed array length")));
                                }
                                l as usize
                            }
                            None => ab_len - off_u,
                        };
                        return Ok(make_uint8_array_obj(buf, off_u, len, first.clone(), u8_proto_c.clone()));
                    }
                }
                let bytes = extract_bytes(first).unwrap_or_else(|| iter_to_vec(first).iter().map(to_u8_wrap).collect());
                let len = bytes.len();
                let buf = Rc::new(RefCell::new(bytes));
                let ab = make_array_buffer_obj(buf.clone(), ab_proto_u8.clone());
                Ok(make_uint8_array_obj(buf, 0, len, ab, u8_proto_c.clone()))
            }
        }
    });
    let u8_proto_from = u8_proto.clone();
    let ab_proto_from = ab_proto.clone();
    u8_cls.statics.borrow_mut().props.insert("from".into(), nf(move |c, _, a| {
        let Some(src) = a.first() else {
            let buf = Rc::new(RefCell::new(Vec::new()));
            let ab = make_array_buffer_obj(buf.clone(), ab_proto_from.clone());
            return Ok(make_uint8_array_obj(buf, 0, 0, ab, u8_proto_from.clone()));
        };
        let items: Vec<JsVal> = extract_bytes(src)
            .map(|bs| bs.into_iter().map(|b| JsVal::Num(b as f64)).collect())
            .unwrap_or_else(|| iter_to_vec(src));
        let map_fn = a.get(1).filter(|v| matches!(v, JsVal::Func(_) | JsVal::Class(_)));
        let mut bytes = Vec::with_capacity(items.len());
        for (i, item) in items.into_iter().enumerate() {
            let v = match map_fn {
                Some(f) => call_val(c, f, JsVal::Undef, vec![item, JsVal::Num(i as f64)])?,
                None => item,
            };
            bytes.push(to_u8_wrap(&v));
        }
        let len = bytes.len();
        let buf = Rc::new(RefCell::new(bytes));
        let ab = make_array_buffer_obj(buf.clone(), ab_proto_from.clone());
        Ok(make_uint8_array_obj(buf, 0, len, ab, u8_proto_from.clone()))
    }));
    global.borrow_mut().define("Uint8Array".into(), JsVal::Class(u8_cls), false);

    let te_proto = make_obj();
    let u8_proto_te = u8_proto;
    let ab_proto_te = ab_proto.clone();
    te_proto.borrow_mut().props.insert("encode".into(), nf(move |_, _, a| {
        let bytes = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_default().into_bytes();
        let len = bytes.len();
        let buf = Rc::new(RefCell::new(bytes));
        let ab = make_array_buffer_obj(buf.clone(), ab_proto_te.clone());
        Ok(make_uint8_array_obj(buf, 0, len, ab, u8_proto_te.clone()))
    }));
    let te_proto_c = te_proto.clone();
    let te_cls = make_native_class(Some("TextEncoder"), te_proto, move |_, _, _| {
        let o = JsObject::with_proto(te_proto_c.clone());
        o.borrow_mut().props.insert("encoding".into(), JsVal::Str("utf-8".into()));
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("TextEncoder".into(), JsVal::Class(te_cls), false);

    let td_proto = make_obj();
    td_proto.borrow_mut().props.insert("decode".into(), nf(|_, this, a| {
        let Some(input) = a.first().filter(|v| !matches!(v, JsVal::Undef)) else {
            return Ok(JsVal::Str(String::new()));
        };
        let bytes = extract_bytes(input).ok_or_else(|| JsErr::Throw(make_error_obj("TypeError", "Invalid buffer")))?;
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
    let td_cls = make_native_class(Some("TextDecoder"), td_proto, move |_, _, a| {
        let raw = a.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_else(|| "utf-8".into()).to_ascii_lowercase();
        let encoding = match raw.as_str() {
            "utf8" | "utf-8" | "" => "utf-8",
            "latin1" | "iso-8859-1" | "windows-1252" => "iso-8859-1",
            "ascii" | "us-ascii" => "utf-8",
            other => return Err(JsErr::Throw(make_error_obj("RangeError", &format!("Unsupported encoding: {other}")))),
        };
        let o = JsObject::with_proto(td_proto_c.clone());
        o.borrow_mut().props.insert("encoding".into(), JsVal::Str(encoding.into()));
        Ok(JsVal::Obj(o))
    });
    global.borrow_mut().define("TextDecoder".into(), JsVal::Class(td_cls), false);

    let blob_proto = make_obj();
    let blob_weak = Rc::downgrade(&blob_proto);
    let ab_proto_blob = ab_proto;
    {
        let mut bp = blob_proto.borrow_mut();
        bp.props.insert("text".into(), nf(|c, this, _| {
            let p = c.new_promise();
            let bytes = match this { JsVal::Obj(o) => o.borrow().buffer.as_ref().map(|b| b.borrow().clone()).unwrap_or_default(), _ => Vec::new() };
            c.resolve_promise(&p, JsVal::Str(String::from_utf8_lossy(&bytes).into_owned()));
            Ok(JsVal::Promise(p))
        }));
        bp.props.insert("arrayBuffer".into(), nf(move |c, this, _| {
            let p = c.new_promise();
            let bytes = match this { JsVal::Obj(o) => o.borrow().buffer.as_ref().map(|b| b.borrow().clone()).unwrap_or_default(), _ => Vec::new() };
            c.resolve_promise(&p, make_array_buffer_obj(Rc::new(RefCell::new(bytes)), ab_proto_blob.clone()));
            Ok(JsVal::Promise(p))
        }));
        bp.props.insert("slice".into(), nf(move |_, this, a| {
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
    let blob_cls = make_native_class(Some("Blob"), blob_proto, move |_, _, a| {
        let mut bytes = Vec::new();
        if let Some(parts) = a.first().filter(|v| !matches!(v, JsVal::Undef)) {
            for part in iter_to_vec(parts) {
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

    // Real async fetch(url, init) -> Promise<Response>
    global.borrow_mut().define("fetch".into(), nf(|c, _, a| {
        let raw_url = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let resolved = ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw_url)).map(|u| u.raw).unwrap_or(raw_url);
        let mut method = "GET".to_string();
        let mut headers = Vec::new();
        let mut body = None;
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
                    JsVal::Arr(ha) => for row in ha.borrow().iter() {
                        if let JsVal::Arr(pair) = row {
                            let pb = pair.borrow();
                            if let (Some(k), Some(v)) = (pb.first(), pb.get(1)) { headers.push((k.to_str_val(), v.to_str_val())); }
                        }
                    },
                    _ => {}
                }
            }
            if let Some(b) = g.props.get("body").filter(|v| !matches!(v, JsVal::Undef | JsVal::Null)) {
                body = Some(b.to_str_val().into_bytes());
            }
            if let Some(r) = g.props.get("redirect") {
                redirect = match r.to_str_val().as_str() { "manual" => RedirectMode::Manual, "error" => RedirectMode::Error, _ => RedirectMode::Follow };
            }
            if let Some(cr) = g.props.get("credentials") {
                credentials = match cr.to_str_val().as_str() { "omit" => CredentialsMode::Omit, "include" => CredentialsMode::Include, _ => CredentialsMode::SameOrigin };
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
            if let Some((bytes, _)) = rt.read_file(&eid, &decoded) {
                if let Ok(code) = String::from_utf8(bytes) {
                    if let Ok(toks) = lex_spanned_at(&code, 0) {
                        if let Ok(stmts) = Parser::with_source(toks, &code).parse_program() {
                            hoist_decls(&g_env, &stmts, None);
                            let _ = exec_block(c, &g_env, &stmts, None);
                        }
                    }
                }
            }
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
        lp.getters.insert("search".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Str(ParsedUrl::parse(&c.page_url).and_then(|p| p.query).filter(|s| !s.is_empty()).map(|q| format!("?{q}")).unwrap_or_default()))
        }))));
        lp.getters.insert("hash".into(), Rc::new(JsFunc::Native(Rc::new(|c, _, _| {
            Ok(JsVal::Str(ParsedUrl::parse(&c.page_url).and_then(|p| p.fragment).filter(|s| !s.is_empty()).map(|f| format!("#{f}")).unwrap_or_default()))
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
                c.nav_request = Some(ParsedUrl::parse(&c.page_url).and_then(|b| b.resolve(&raw)).map(|p| p.raw).unwrap_or(raw));
            }
            Ok(JsVal::Undef)
        }));
        lp.props.insert("reload".into(), nf(|c, _, _| { c.nav_request = Some(c.page_url.clone()); Ok(JsVal::Undef) }));
        lp.props.insert("toString".into(), nf(|c, _, _| Ok(JsVal::Str(c.page_url.clone()))));
    }
    global.borrow_mut().define("location".into(), JsVal::Obj(loc.clone()), false);

    if ctx.doc.is_some() {
        let doc_obj = make_obj();
        {
            let mut dp = doc_obj.borrow_mut();
            dp.props.insert("__madify_doc".into(), JsVal::Bool(true));
            dp.props.insert("readyState".into(), JsVal::Str("complete".into()));
            dp.props.insert("URL".into(), JsVal::Str(ctx.page_url.clone()));
            dp.props.insert("location".into(), JsVal::Obj(loc));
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
                Ok(JsVal::Arr(Rc::new(RefCell::new(list))))
            }));
            dp.props.insert("getElementsByTagName".into(), nf(|c, _, a| {
                let tag = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let list = c.doc.as_ref().map(|d| { let db = d.borrow(); db.get_elements_by_tag_name(db.root, &tag).into_iter().map(JsVal::Node).collect() }).unwrap_or_default();
                Ok(JsVal::Arr(Rc::new(RefCell::new(list))))
            }));
            dp.props.insert("getElementsByClassName".into(), nf(|c, _, a| {
                let cls = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let list = c.doc.as_ref().map(|d| { let db = d.borrow(); db.get_elements_by_class_name(db.root, &cls).into_iter().map(JsVal::Node).collect() }).unwrap_or_default();
                Ok(JsVal::Arr(Rc::new(RefCell::new(list))))
            }));
            dp.props.insert("createElement".into(), nf(|c, _, a| {
                let tag = a.first().map(JsVal::to_str_val).unwrap_or_else(|| "div".into());
                Ok(c.doc.as_ref().map(|d| JsVal::Node(d.borrow_mut().create_element(&tag, Vec::new()))).unwrap_or(JsVal::Null))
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
            dp.props.insert("addEventListener".into(), nf(|c, _, a| {
                if let (Some(ev), Some(cb)) = (a.first(), a.get(1)) {
                    let root = c.doc.as_ref().map(|d| d.borrow().root).unwrap_or(NodeId(0));
                    c.listeners.entry((root, ev.to_str_val())).or_default().push(cb.clone());
                }
                Ok(JsVal::Undef)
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

fn build_chrome_api(global: &EnvRef, rt: Arc<ExtRuntime>, ext_id: &str) {
    let chrome = make_obj();
    let eid_s = ext_id.to_string();

    let mk_rpc = |rt: Arc<ExtRuntime>, eid: String, method: &'static str, pack: fn(Vec<JsVal>) -> Value| -> JsVal {
        nf(move |c, _, mut args| {
            let cb = if args.last().is_some_and(|v| matches!(v, JsVal::Func(_))) { args.pop() } else { None };
            let payload = pack(args);
            let mut emitted = Vec::new();
            let res = rt.handle_rpc(&eid, method, payload, &mut |cmd| emitted.push(cmd));
            c.host_cmds.extend(emitted);
            let p = c.new_promise();
            match res {
                Ok(v) => {
                    c.last_error = None;
                    let jv = JsVal::from_json(&v);
                    if let Some(f) = cb { let _ = call_val(c, &f, JsVal::Undef, vec![jv.clone()]); }
                    c.resolve_promise(&p, jv);
                }
                Err(e) => {
                    c.last_error = Some(e.clone());
                    if let Some(f) = cb { let _ = call_val(c, &f, JsVal::Undef, vec![JsVal::Undef]); }
                    c.reject_promise(&p, make_error_obj("Error", &e));
                }
            }
            Ok(JsVal::Promise(p))
        })
    };
    let obj0 = |a: Vec<JsVal>| a.first().map(JsVal::to_json).unwrap_or(json!({}));
    let id0 = |a: Vec<JsVal>| json!({ "tabId": a.first().map(JsVal::to_json).unwrap_or(Value::Null) });
    let empty_o = |_: Vec<JsVal>| json!({});

    // runtime
    let runtime = make_obj();
    {
        let mut r = runtime.borrow_mut();
        r.props.insert("id".into(), JsVal::Str(eid_s.clone()));
        let rt1 = rt.clone(); let e1 = eid_s.clone();
        r.props.insert("getManifest".into(), nf(move |_, _, _| Ok(rt1.meta(&e1).map(|m| JsVal::from_json(&m.manifest)).unwrap_or(JsVal::Null))));
        let e2 = eid_s.clone();
        r.props.insert("getURL".into(), nf(move |_, _, a| {
            let p = a.first().map(JsVal::to_str_val).unwrap_or_default();
            Ok(JsVal::Str(format!("chrome-extension://{e2}/{}", p.trim_start_matches('/'))))
        }));
        r.props.insert("openOptionsPage".into(), mk_rpc(rt.clone(), eid_s.clone(), "runtime.openOptionsPage", empty_o));
        let e3 = eid_s.clone();
        r.props.insert("sendMessage".into(), nf(move |c, _, mut a| {
            let cb = if a.last().is_some_and(|v| matches!(v, JsVal::Func(_))) { a.pop() } else { None };
            let msg = if a.len() >= 2 { a[1].to_json() } else { a.first().map(JsVal::to_json).unwrap_or(Value::Null) };
            let p = c.new_promise();
            if let Some(f) = cb {
                let p_c = p.clone();
                c.promise_then(&p_c, Some(f), None);
            }
            c.out_ext_msgs.push(OutExtMsg::RuntimeSend { ext_id: e3.clone(), message: msg, reply: p.clone() });
            Ok(JsVal::Promise(p))
        }));
        let e4 = eid_s.clone();
        r.props.insert("connect".into(), nf(move |c, _, a| {
            let name = a.first().and_then(|v| if let JsVal::Obj(o) = v { o.borrow().props.get("name").map(JsVal::to_str_val) } else { None }).unwrap_or_default();
            let port_id = PORT_SEQ.fetch_add(1, Ordering::Relaxed);
            let port = make_port_obj(c, e4.clone(), port_id, name.clone(), None);
            c.out_ext_msgs.push(OutExtMsg::PortConnect { ext_id: e4.clone(), port_id, name });
            Ok(port)
        }));
        for ev in ["onMessage", "onConnect", "onInstalled", "onStartup"] {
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
                let cb = if a.last().is_some_and(|v| matches!(v, JsVal::Func(_))) { a.pop() } else { None };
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
                        let jv = JsVal::from_json(&v);
                        if let Some(f) = cb { let _ = call_val(c, &f, JsVal::Undef, vec![jv.clone()]); }
                        c.resolve_promise(&p, jv);
                    }
                    Err(e) => {
                        c.last_error = Some(e.clone());
                        if let Some(f) = cb { let _ = call_val(c, &f, JsVal::Undef, vec![JsVal::Undef]); }
                        c.reject_promise(&p, make_error_obj("Error", &e));
                    }
                }
                Ok(JsVal::Promise(p))
            }));
        }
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
    let et = eid_s.clone();
    tabs.borrow_mut().props.insert("sendMessage".into(), nf(move |c, _, mut a| {
        let cb = if a.last().is_some_and(|v| matches!(v, JsVal::Func(_))) { a.pop() } else { None };
        let tab_id = a.first().map(JsVal::to_num).unwrap_or(0.0) as u64;
        let msg = a.get(1).map(JsVal::to_json).unwrap_or(Value::Null);
        let p = c.new_promise();
        if let Some(f) = cb { let pc = p.clone(); c.promise_then(&pc, Some(f), None); }
        c.out_ext_msgs.push(OutExtMsg::TabSend { ext_id: et.clone(), tab_id, message: msg, reply: p.clone() });
        Ok(JsVal::Promise(p))
    }));
    for ev in ["onUpdated", "onActivated", "onCreated", "onRemoved"] {
        tabs.borrow_mut().props.insert(ev.into(), make_event_obj(&format!("tabs.{ev}")));
    }
    chrome.borrow_mut().props.insert("tabs".into(), JsVal::Obj(tabs));

    // windows
    let wins = make_obj();
    for m in ["getCurrent", "getLastFocused", "get", "getAll", "create"] {
        let rn: &'static str = match m {
            "getCurrent" => "windows.getCurrent", "getLastFocused" => "windows.getLastFocused",
            "get" => "windows.get", "getAll" => "windows.getAll", _ => "windows.create",
        };
        wins.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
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
    for (m, rn) in [("register", "userScripts.register"), ("unregister", "userScripts.unregister"), ("getScripts", "userScripts.getScripts")] {
        us.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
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
    ] {
        dnr.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
    chrome.borrow_mut().props.insert("declarativeNetRequest".into(), JsVal::Obj(dnr));

    // action
    let act = make_obj();
    for (m, rn) in [
        ("setBadgeText", "action.setBadgeText"), ("getBadgeText", "action.getBadgeText"),
        ("setBadgeBackgroundColor", "action.setBadgeBackgroundColor"), ("getBadgeBackgroundColor", "action.getBadgeBackgroundColor"),
        ("setBadgeTextColor", "action.setBadgeTextColor"),
        ("setTitle", "action.setTitle"), ("getTitle", "action.getTitle"),
        ("setPopup", "action.setPopup"), ("getPopup", "action.getPopup"),
    ] {
        act.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
    act.borrow_mut().props.insert("onClicked".into(), make_event_obj("action.onClicked"));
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

    // permissions, cookies, downloads, contextMenus, notifications, webNavigation
    let perms = make_obj();
    for (m, rn) in [("contains", "permissions.contains"), ("request", "permissions.request"), ("remove", "permissions.remove"), ("getAll", "permissions.getAll")] {
        perms.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
    chrome.borrow_mut().props.insert("permissions".into(), JsVal::Obj(perms));

    let cookies = make_obj();
    for (m, rn) in [("get", "cookies.get"), ("getAll", "cookies.getAll"), ("set", "cookies.set"), ("remove", "cookies.remove")] {
        cookies.borrow_mut().props.insert(m.into(), mk_rpc(rt.clone(), eid_s.clone(), rn, obj0));
    }
    chrome.borrow_mut().props.insert("cookies".into(), JsVal::Obj(cookies));

    let dl = make_obj();
    dl.borrow_mut().props.insert("download".into(), mk_rpc(rt.clone(), eid_s.clone(), "downloads.download", obj0));
    chrome.borrow_mut().props.insert("downloads".into(), JsVal::Obj(dl));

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
    for ev in ["onBeforeNavigate", "onCommitted", "onDOMContentLoaded", "onCompleted"] {
        wn.borrow_mut().props.insert(ev.into(), make_event_obj(&format!("webNavigation.{ev}")));
    }
    chrome.borrow_mut().props.insert("webNavigation".into(), JsVal::Obj(wn));

    let i18n = make_obj();
    let rt_i1 = rt.clone(); let ei1 = eid_s.clone();
    i18n.borrow_mut().props.insert("getMessage".into(), nf(move |_, _, a| {
        let k = a.first().map(JsVal::to_str_val).unwrap_or_default();
        let subs: Vec<String> = match a.get(1) {
            Some(JsVal::Arr(arr)) => arr.borrow().iter().map(JsVal::to_str_val).collect(),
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

fn iter_to_vec(v: &JsVal) -> Vec<JsVal> {
    match v {
        JsVal::Arr(a) => a.borrow().clone(),
        JsVal::Str(s) => s.chars().map(|c| JsVal::Str(c.to_string())).collect(),
        JsVal::Set(s) => s.borrow().clone(),
        JsVal::Map(m) => m.borrow().iter().map(|(k, val)| JsVal::Arr(Rc::new(RefCell::new(vec![k.clone(), val.clone()])))).collect(),
        JsVal::Obj(o) => {
            let g = o.borrow();
            match (&g.buffer, g.byte_view) {
                (Some(buf), Some((off, len))) => {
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
enum TmplPart { Lit(String), Expr(Vec<SpannedTok>) }

#[derive(Clone, Debug, PartialEq)]
struct SpannedTok {
    tok: Tok,
    start: usize,
    end: usize,
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64), Str(String), Ident(String), Regex(String, String), Template(Vec<TmplPart>),
    Op(String), Punct(char), Eof,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    Ok(lex_spanned_at(src, 0)?.into_iter().map(|s| s.tok).collect())
}

fn lex_spanned_at(src: &str, base: usize) -> Result<Vec<SpannedTok>, String> {
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let byte_at = |idx: usize| -> usize { chars.get(idx).map_or(src.len(), |&(b, _)| b) };
    let mut i = 0usize;
    let mut out = Vec::new();
    let mut can_regex = true;
    while i < chars.len() {
        let ch = chars[i].1;
        if ch.is_whitespace() { i += 1; continue; }
        if ch == '/' && i + 1 < chars.len() && chars[i + 1].1 == '/' {
            while i < chars.len() && chars[i].1 != '\n' { i += 1; }
            continue;
        }
        if ch == '/' && i + 1 < chars.len() && chars[i + 1].1 == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i].1 == '*' && chars[i + 1].1 == '/') { i += 1; }
            i = (i + 2).min(chars.len());
            continue;
        }
        let tok_start = i;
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
            out.push(SpannedTok { tok: Tok::Regex(pat, flags), start: base + byte_at(tok_start), end: base + byte_at(i) });
            can_regex = false;
            continue;
        }
        if ch == '`' {
            let parts = lex_template(src, &chars, &mut i, base)?;
            out.push(SpannedTok { tok: Tok::Template(parts), start: base + byte_at(tok_start), end: base + byte_at(i) });
            can_regex = false;
            continue;
        }
        if ch == '"' || ch == '\'' {
            let q = ch; i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i].1 != q {
                if chars[i].1 == '\\' && i + 1 < chars.len() { s.push(read_escape(&chars, &mut i)); }
                else { s.push(chars[i].1); i += 1; }
            }
            if i < chars.len() { i += 1; }
            out.push(SpannedTok { tok: Tok::Str(s), start: base + byte_at(tok_start), end: base + byte_at(i) });
            can_regex = false;
            continue;
        }
        if ch.is_ascii_digit() {
            let start = i;
            if ch == '0' && i + 1 < chars.len() && matches!(chars[i + 1].1, 'x' | 'X' | 'b' | 'B' | 'o' | 'O') {
                let base_num = match chars[i + 1].1 { 'x' | 'X' => 16, 'b' | 'B' => 2, _ => 8 };
                i += 2;
                let ds = i;
                while i < chars.len() && (chars[i].1.is_digit(base_num) || chars[i].1 == '_') { i += 1; }
                let digits: String = chars[ds..i].iter().filter(|&&(_, c)| c != '_').map(|&(_, c)| c).collect();
                let n = u64::from_str_radix(&digits, base_num).unwrap_or(0) as f64;
                out.push(SpannedTok { tok: Tok::Num(n), start: base + byte_at(tok_start), end: base + byte_at(i) });
            } else {
                while i < chars.len() && (chars[i].1.is_ascii_digit() || chars[i].1 == '.' || chars[i].1 == '_') { i += 1; }
                if i < chars.len() && matches!(chars[i].1, 'e' | 'E') {
                    i += 1;
                    if i < chars.len() && matches!(chars[i].1, '+' | '-') { i += 1; }
                    while i < chars.len() && chars[i].1.is_ascii_digit() { i += 1; }
                }
                let raw: String = chars[start..i].iter().filter(|&&(_, c)| c != '_').map(|&(_, c)| c).collect();
                out.push(SpannedTok { tok: Tok::Num(raw.parse::<f64>().unwrap_or(0.0)), start: base + byte_at(tok_start), end: base + byte_at(i) });
            }
            can_regex = false;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            while i < chars.len() && (chars[i].1.is_ascii_alphanumeric() || chars[i].1 == '_' || chars[i].1 == '$') { i += 1; }
            let word = src[byte_at(start)..byte_at(i)].to_string();
            can_regex = matches!(word.as_str(), "return" | "throw" | "case" | "in" | "of" | "new" | "typeof" | "void" | "delete" | "await" | "else" | "do" | "instanceof");
            out.push(SpannedTok { tok: Tok::Ident(word), start: base + byte_at(tok_start), end: base + byte_at(i) });
            continue;
        }
        let s4 = &src[byte_at(i)..byte_at((i + 4).min(chars.len()))];
        if s4 == ">>>=" {
            i += 4;
            out.push(SpannedTok { tok: Tok::Op(s4.to_string()), start: base + byte_at(tok_start), end: base + byte_at(i) });
            can_regex = true;
            continue;
        }
        let s3 = &src[byte_at(i)..byte_at((i + 3).min(chars.len()))];
        if matches!(s3, "===" | "!==" | "..." | ">>>" | "**=" | "&&=" | "||=" | "??=" | "<<=" | ">>=") {
            i += 3;
            out.push(SpannedTok { tok: Tok::Op(s3.to_string()), start: base + byte_at(tok_start), end: base + byte_at(i) });
            can_regex = true;
            continue;
        }
        let s2 = &src[byte_at(i)..byte_at((i + 2).min(chars.len()))];
        if matches!(s2, "==" | "!=" | "<=" | ">=" | "&&" | "||" | "??" | "=>" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "++" | "--" | "?." | "**" | "<<" | ">>") {
            let cr = !matches!(s2, "++" | "--");
            i += 2;
            out.push(SpannedTok { tok: Tok::Op(s2.to_string()), start: base + byte_at(tok_start), end: base + byte_at(i) });
            can_regex = cr;
            continue;
        }
        i += 1;
        if matches!(ch, '(' | ')' | '{' | '}' | '[' | ']' | ',' | ';' | ':' | '.') {
            can_regex = !matches!(ch, ')' | ']' | '}');
            out.push(SpannedTok { tok: Tok::Punct(ch), start: base + byte_at(tok_start), end: base + byte_at(i) });
        } else {
            can_regex = true;
            out.push(SpannedTok { tok: Tok::Op(ch.to_string()), start: base + byte_at(tok_start), end: base + byte_at(i) });
        }
    }
    let eof_b = base + src.len();
    out.push(SpannedTok { tok: Tok::Eof, start: eof_b, end: eof_b });
    Ok(out)
}

fn read_escape(chars: &[(usize, char)], i: &mut usize) -> char {
    *i += 1;
    let esc = chars[*i].1;
    *i += 1;
    match esc {
        'n' => '\n', 'r' => '\r', 't' => '\t', '0' => '\0', '\\' => '\\', '\'' => '\'', '"' => '"', '`' => '`',
        'x' if *i + 2 <= chars.len() => {
            let h: String = chars[*i..*i + 2].iter().map(|&(_, c)| c).collect();
            *i += 2;
            u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('?')
        }
        'u' => {
            if chars.get(*i).map(|&(_, c)| c) == Some('{') {
                *i += 1;
                let s = *i;
                while *i < chars.len() && chars[*i].1 != '}' { *i += 1; }
                let h: String = chars[s..*i].iter().map(|&(_, c)| c).collect();
                if *i < chars.len() { *i += 1; }
                u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('?')
            } else if *i + 4 <= chars.len() {
                let h: String = chars[*i..*i + 4].iter().map(|&(_, c)| c).collect();
                *i += 4;
                u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('?')
            } else { 'u' }
        }
        other => other,
    }
}

fn lex_template(src: &str, chars: &[(usize, char)], i: &mut usize, base: usize) -> Result<Vec<TmplPart>, String> {
    *i += 1;
    let mut parts = Vec::new();
    let mut cur = String::new();
    while *i < chars.len() {
        let ch = chars[*i].1;
        if ch == '`' { *i += 1; break; }
        if ch == '\\' && *i + 1 < chars.len() { cur.push(read_escape(chars, i)); continue; }
        if ch == '$' && chars.get(*i + 1).map(|&(_, c)| c) == Some('{') {
            if !cur.is_empty() { parts.push(TmplPart::Lit(std::mem::take(&mut cur))); }
            *i += 2;
            let expr_start = chars.get(*i).map_or(src.len(), |&(b, _)| b);
            let mut depth = 1usize;
            while *i < chars.len() && depth > 0 {
                match chars[*i].1 {
                    '{' => depth += 1,
                    '}' => { depth -= 1; if depth == 0 { break; } }
                    '"' | '\'' => {
                        let q = chars[*i].1; *i += 1;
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
            parts.push(TmplPart::Expr(lex_spanned_at(&src[expr_start..expr_end], base + expr_start)?));
            continue;
        }
        cur.push(ch);
        *i += 1;
    }
    if !cur.is_empty() { parts.push(TmplPart::Lit(cur)); }
    Ok(parts)
}

// ---------- AST ----------

#[derive(Clone, Debug)]
pub enum Pattern {
    Ident(String),
    Arr(Vec<PatElem>),
    Obj(Vec<(String, Pattern, Option<Expr>)>, Option<String>),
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
    pub is_static: bool,
    pub kind: MemberKind,
    pub func: (Vec<Param>, Vec<Stmt>, bool),
    pub init: Option<Expr>,
    pub source: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKind { Method, Get, Set, Field }

#[derive(Clone, Debug)]
pub enum ImportItem { Default(String), Namespace(String), Named(String, String) }

#[derive(Clone, Debug)]
pub enum Stmt {
    Block(Vec<Stmt>),
    Decl { pat: Pattern, init: Option<Expr>, is_const: bool, is_var: bool },
    Decls(Vec<Stmt>),
    AwaitAssign { target: String, expr: Expr },
    Expr(Expr),
    Return(Option<Expr>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    AsyncWhile { cond: Expr, update: Vec<Stmt>, body: Vec<Stmt> },
    DoWhile(Box<Stmt>, Expr),
    For { init: Option<Box<Stmt>>, cond: Option<Expr>, update: Option<Expr>, body: Box<Stmt> },
    ForOf { pat: Pattern, expr: Expr, body: Box<Stmt>, is_in: bool, is_var: bool },
    Switch(Expr, Vec<(Option<Expr>, Vec<Stmt>)>),
    FnDecl { name: String, params: Vec<Param>, body: Vec<Stmt>, is_async: bool, source: String },
    ClassDecl { name: String, super_expr: Option<Expr>, members: Vec<ClassMember> },
    Try { body: Vec<Stmt>, catch_pat: Option<String>, catch_body: Option<Vec<Stmt>>, finally_body: Option<Vec<Stmt>> },
    Throw(Expr),
    Break,
    Continue,
    Import { spec: String, items: Vec<ImportItem> },
    ExportDefault(Expr),
    ExportNamed(Vec<(String, String)>),
    ExportDecl(Box<Stmt>),
    ExportReexport { spec: String, all: bool, names: Vec<(String, String)> },
    Empty,
}

#[derive(Clone, Debug)]
pub enum Expr {
    Undef, Null, Bool(bool), Num(f64), Str(String),
    Regex(String, String),
    Template(Vec<TmplPartExpr>),
    Ident(String),
    This,
    Super,
    Arr(Vec<ArrElem>),
    Obj(Vec<ObjProp>),
    Fn { params: Vec<Param>, body: Vec<Stmt>, is_async: bool, is_arrow: bool, source: String },
    Class { super_expr: Option<Box<Expr>>, members: Vec<ClassMember> },
    Member(Box<Expr>, String, bool),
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
    DynImport(Box<Expr>),
    ImportMeta,
}

#[derive(Clone, Debug)]
pub enum TmplPartExpr { Lit(String), Expr(Expr) }
#[derive(Clone, Debug)]
pub enum ArrElem { Val(Expr), Spread(Expr) }
#[derive(Clone, Debug)]
pub enum ObjProp {
    Prop(String, Expr),
    Computed(Expr, Expr),
    Spread(Expr),
    Getter(String, Vec<Param>, Vec<Stmt>, String),
    Setter(String, Vec<Param>, Vec<Stmt>, String),
}
#[derive(Clone, Debug)]
pub enum CallArg { Val(Expr), Spread(Expr) }

// ---------- PARSER ----------

struct Parser<'a> {
    tokens: Vec<Tok>,
    spans: Vec<(usize, usize)>,
    src: &'a str,
    pos: usize,
}

impl Parser<'static> {
    fn new(tokens: Vec<Tok>) -> Self {
        Self { tokens, spans: Vec::new(), src: "", pos: 0 }
    }
}

impl<'a> Parser<'a> {
    fn with_source(spanned: Vec<SpannedTok>, src: &'a str) -> Self {
        let mut tokens = Vec::with_capacity(spanned.len());
        let mut spans = Vec::with_capacity(spanned.len());
        for s in spanned {
            tokens.push(s.tok);
            spans.push((s.start, s.end));
        }
        Self { tokens, spans, src, pos: 0 }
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
                    let e = if matches!(self.peek(), Tok::Punct(';') | Tok::Punct('}') | Tok::Eof) { None } else { Some(self.parse_expr()?) };
                    let _ = self.eat_punct(';');
                    return Ok(Stmt::Return(e));
                }
                "break" => { self.pos += 1; let _ = self.eat_punct(';'); return Ok(Stmt::Break); }
                "continue" => { self.pos += 1; let _ = self.eat_punct(';'); return Ok(Stmt::Continue); }
                "throw" => { self.pos += 1; let e = self.parse_expr()?; let _ = self.eat_punct(';'); return Ok(Stmt::Throw(e)); }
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
                    let name = self.expect_ident()?;
                    let params = self.parse_params()?;
                    let body = self.parse_block_vec()?;
                    let source = self.slice_span(fn_start, self.pos);
                    return Ok(Stmt::FnDecl { name, params, body, is_async: true, source });
                }
                "function" => {
                    let fn_start = self.pos;
                    self.pos += 1;
                    let name = self.expect_ident()?;
                    let params = self.parse_params()?;
                    let body = self.parse_block_vec()?;
                    let source = self.slice_span(fn_start, self.pos);
                    return Ok(Stmt::FnDecl { name, params, body, is_async: false, source });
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
                        if self.eat_punct('(') { catch_pat = Some(self.expect_ident()?); self.eat_punct(')'); }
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
                return Ok(Stmt::ForOf { pat, expr, body: Box::new(self.parse_stmt()?), is_in: false, is_var: kw == "var" });
            }
            if self.eat_ident("in") {
                let expr = self.parse_expr()?; self.eat_punct(')');
                return Ok(Stmt::ForOf { pat, expr, body: Box::new(self.parse_stmt()?), is_in: true, is_var: kw == "var" });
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
        let init = if self.eat_punct(';') { None } else { let s = self.parse_expr()?; self.eat_punct(';'); Some(Box::new(Stmt::Expr(s))) };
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
                let key = self.expect_ident()?;
                let pat = if self.eat_punct(':') { self.parse_pattern()? } else { Pattern::Ident(key.clone()) };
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
            let kind = if matches!(self.peek(), Tok::Ident(w) if w == "get") && is_modifier_ahead(self) {
                self.pos += 1; MemberKind::Get
            } else if matches!(self.peek(), Tok::Ident(w) if w == "set") && is_modifier_ahead(self) {
                self.pos += 1; MemberKind::Set
            } else { MemberKind::Method };
            let name = match self.next() {
                Tok::Ident(s) | Tok::Str(s) => s,
                Tok::Num(n) => n.to_string(),
                o => return Err(format!("expected class member name, got {o:?}")),
            };
            if self.peek() == &Tok::Punct('(') {
                let params_start = self.pos;
                let params = self.parse_params()?;
                let body = self.parse_block_vec()?;
                let sig_body = self.slice_span(params_start, self.pos);
                let source = if sig_body.is_empty() { String::new() } else { format!("{}function{sig_body}", if is_async { "async " } else { "" }) };
                members.push(ClassMember { name, is_static, kind, func: (params, body, is_async), init: None, source });
            } else {
                let init = if self.eat_op("=") { Some(self.parse_assign()?) } else { None };
                let _ = self.eat_punct(';');
                members.push(ClassMember { name, is_static, kind: MemberKind::Field, func: (Vec::new(), Vec::new(), false), init, source: String::new() });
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
                "new" => {
                    self.pos += 1;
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
                let prop = self.expect_ident()?;
                expr = Expr::Member(Box::new(expr), prop, false);
            } else if self.eat_op("?.") {
                if self.eat_punct('[') {
                    let idx = self.parse_expr()?; self.eat_punct(']');
                    expr = Expr::Index(Box::new(expr), Box::new(idx), true);
                } else if self.eat_punct('(') {
                    let args = self.parse_call_args()?;
                    expr = Expr::Call(Box::new(expr), args, true);
                } else {
                    let prop = self.expect_ident()?;
                    expr = Expr::Member(Box::new(expr), prop, true);
                }
            } else if self.eat_punct('[') {
                let idx = self.parse_expr()?; self.eat_punct(']');
                expr = Expr::Index(Box::new(expr), Box::new(idx), false);
            } else if self.eat_punct('(') {
                let args = self.parse_call_args()?;
                expr = Expr::Call(Box::new(expr), args, false);
            } else if self.eat_op("++") {
                expr = Expr::PostInc(Box::new(expr), true);
            } else if self.eat_op("--") {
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
                return Ok(Expr::Fn { params, body, is_async: true, is_arrow: true, source });
            }
            if w == "async" && matches!(self.tokens.get(self.pos + 1), Some(Tok::Ident(f)) if f == "function") {
                let fn_start = self.pos;
                self.pos += 2;
                if matches!(self.peek(), Tok::Ident(_)) { self.pos += 1; }
                let params = self.parse_params()?;
                let body = self.parse_block_vec()?;
                let source = self.slice_span(fn_start, self.pos);
                return Ok(Expr::Fn { params, body, is_async: true, is_arrow: false, source });
            }
            if self.is_arrow_ahead_at(self.pos) {
                let fn_start = self.pos;
                let params = self.parse_arrow_params()?;
                self.eat_op("=>");
                let body = if self.peek() == &Tok::Punct('{') { self.parse_block_vec()? } else { vec![Stmt::Return(Some(self.parse_assign()?))] };
                let source = self.slice_span(fn_start, self.pos);
                return Ok(Expr::Fn { params, body, is_async: false, is_arrow: true, source });
            }
        }
        if self.peek() == &Tok::Punct('(') && self.is_arrow_ahead_at(self.pos) {
            let fn_start = self.pos;
            let params = self.parse_params()?;
            self.eat_op("=>");
            let body = if self.peek() == &Tok::Punct('{') { self.parse_block_vec()? } else { vec![Stmt::Return(Some(self.parse_assign()?))] };
            let source = self.slice_span(fn_start, self.pos);
            return Ok(Expr::Fn { params, body, is_async: false, is_arrow: true, source });
        }

        let tok_start = self.pos;
        match self.next() {
            Tok::Num(n) => Ok(Expr::Num(n)),
            Tok::Str(s) => Ok(Expr::Str(s)),
            Tok::Regex(p, f) => Ok(Expr::Regex(p, f)),
            Tok::Template(parts) => {
                let mut out = Vec::new();
                for p in parts {
                    match p {
                        TmplPart::Lit(s) => out.push(TmplPartExpr::Lit(s)),
                        TmplPart::Expr(toks) => out.push(TmplPartExpr::Expr(Parser::with_source(toks, self.src).parse_expr()?)),
                    }
                }
                Ok(Expr::Template(out))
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
                    if matches!(self.peek(), Tok::Ident(_)) { self.pos += 1; }
                    let params = self.parse_params()?;
                    let body = self.parse_block_vec()?;
                    let source = self.slice_span(tok_start, self.pos);
                    Ok(Expr::Fn { params, body, is_async: false, is_arrow: false, source })
                }
                "class" => {
                    if matches!(self.peek(), Tok::Ident(_)) { self.pos += 1; }
                    let super_expr = if self.eat_ident("extends") { Some(Box::new(self.parse_unary()?)) } else { None };
                    Ok(Expr::Class { super_expr, members: self.parse_class_body()? })
                }
                _ => Ok(Expr::Ident(w)),
            },
            Tok::Punct('(') => { let e = self.parse_expr()?; self.eat_punct(')'); Ok(e) }
            Tok::Punct('[') => {
                let mut elems = Vec::new();
                while !self.eat_punct(']') && !matches!(self.peek(), Tok::Eof) {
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
                    if self.eat_punct('[') {
                        let ke = self.parse_expr()?; self.eat_punct(']'); self.eat_punct(':');
                        props.push(ObjProp::Computed(ke, self.parse_assign()?));
                        let _ = self.eat_punct(','); continue;
                    }
                    let is_obj_mod = !matches!(self.tokens.get(self.pos + 1), Some(Tok::Punct(':') | Tok::Punct('(') | Tok::Punct(',') | Tok::Punct('}')));
                    if is_obj_mod && matches!(self.peek(), Tok::Ident(w) if matches!(w.as_str(), "get" | "set" | "async")) {
                        let modifier = match self.next() { Tok::Ident(s) => s, _ => unreachable!() };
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
                                let source = if sig_body.is_empty() { String::new() } else { format!("async function{sig_body}") };
                                props.push(ObjProp::Prop(key, Expr::Fn { params, body, is_async: true, is_arrow: false, source }));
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
                        let source = if sig_body.is_empty() { String::new() } else { format!("function{sig_body}") };
                        props.push(ObjProp::Prop(key, Expr::Fn { params, body, is_async: false, is_arrow: false, source }));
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
            Some(Tok::Ident(_)) => self.tokens.get(start + 1) == Some(&Tok::Op("=>".into())),
            Some(Tok::Punct('(')) => {
                let mut i = start; let mut depth = 0i32;
                while i < self.tokens.len() {
                    match &self.tokens[i] {
                        Tok::Punct('(') => depth += 1,
                        Tok::Punct(')') => { depth -= 1; if depth == 0 { return self.tokens.get(i + 1) == Some(&Tok::Op("=>".into())); } }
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

// ---------- ASYNC LOWERING & STEPPER ----------

fn expr_has_await(e: &Expr) -> bool {
    match e {
        Expr::Await(_) => true,
        Expr::Fn { .. } | Expr::Class { .. } => false,
        Expr::Template(ps) => ps.iter().any(|p| matches!(p, TmplPartExpr::Expr(x) if expr_has_await(x))),
        Expr::Arr(es) => es.iter().any(|x| match x { ArrElem::Val(e) | ArrElem::Spread(e) => expr_has_await(e) }),
        Expr::Obj(ps) => ps.iter().any(|p| match p {
            ObjProp::Prop(_, e) | ObjProp::Spread(e) => expr_has_await(e),
            ObjProp::Computed(k, v) => expr_has_await(k) || expr_has_await(v),
            ObjProp::Getter(_, _, _, _) | ObjProp::Setter(_, _, _, _) => false,
        }),
        Expr::Member(b, _, _) | Expr::Unary(_, b) | Expr::PostInc(b, _) | Expr::DynImport(b) => expr_has_await(b),
        Expr::Index(b, i, _) => expr_has_await(b) || expr_has_await(i),
        Expr::Call(f, args, _) | Expr::New(f, args) => expr_has_await(f) || args.iter().any(|a| match a { CallArg::Val(x) | CallArg::Spread(x) => expr_has_await(x) }),
        Expr::Assign(_, l, r) | Expr::Binary(_, l, r) => expr_has_await(l) || expr_has_await(r),
        Expr::Cond(c, t, f) => expr_has_await(c) || expr_has_await(t) || expr_has_await(f),
        Expr::Seq(es) => es.iter().any(expr_has_await),
        _ => false,
    }
}

fn lower_expr(e: Expr, pre: &mut Vec<Stmt>, seq: &mut usize) -> Expr {
    if !expr_has_await(&e) { return e; }
    match e {
        Expr::Await(inner) => {
            let li = lower_expr(*inner, pre, seq);
            let tmp = format!("__await_{}", *seq); *seq += 1;
            pre.push(Stmt::AwaitAssign { target: tmp.clone(), expr: li });
            Expr::Ident(tmp)
        }
        Expr::Binary(op, l, r) if matches!(op.as_str(), "&&" | "||" | "??") => {
            let ll = lower_expr(*l, pre, seq);
            let tmp = format!("__await_{}", *seq); *seq += 1;
            pre.push(Stmt::Decl { pat: Pattern::Ident(tmp.clone()), init: Some(ll), is_const: false, is_var: false });
            let mut r_pre = Vec::new();
            let rl = lower_expr(*r, &mut r_pre, seq);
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
            let ll = lower_expr(*l, pre, seq);
            let rl = lower_expr(*r, pre, seq);
            Expr::Binary(op, Box::new(ll), Box::new(rl))
        }
        Expr::Cond(c, t, f) => {
            let lc = lower_expr(*c, pre, seq);
            let tmp = format!("__await_{}", *seq); *seq += 1;
            pre.push(Stmt::Decl { pat: Pattern::Ident(tmp.clone()), init: Some(Expr::Undef), is_const: false, is_var: false });
            let mut tp = Vec::new(); let lt = lower_expr(*t, &mut tp, seq);
            tp.push(Stmt::Expr(Expr::Assign("=".into(), Box::new(Expr::Ident(tmp.clone())), Box::new(lt))));
            let mut fp = Vec::new(); let lf = lower_expr(*f, &mut fp, seq);
            fp.push(Stmt::Expr(Expr::Assign("=".into(), Box::new(Expr::Ident(tmp.clone())), Box::new(lf))));
            pre.push(Stmt::If(lc, Box::new(Stmt::Block(tp)), Some(Box::new(Stmt::Block(fp)))));
            Expr::Ident(tmp)
        }
        Expr::Call(f, args, opt) => {
            let lf = lower_expr(*f, pre, seq);
            let la = args.into_iter().map(|a| match a {
                CallArg::Val(x) => CallArg::Val(lower_expr(x, pre, seq)),
                CallArg::Spread(x) => CallArg::Spread(lower_expr(x, pre, seq)),
            }).collect();
            Expr::Call(Box::new(lf), la, opt)
        }
        Expr::Member(b, p, opt) => Expr::Member(Box::new(lower_expr(*b, pre, seq)), p, opt),
        Expr::Index(b, i, opt) => {
            let lb = lower_expr(*b, pre, seq);
            let li = lower_expr(*i, pre, seq);
            Expr::Index(Box::new(lb), Box::new(li), opt)
        }
        Expr::Assign(op, l, r) => Expr::Assign(op, l, Box::new(lower_expr(*r, pre, seq))),
        Expr::Unary(op, b) => Expr::Unary(op, Box::new(lower_expr(*b, pre, seq))),
        Expr::Arr(es) => Expr::Arr(es.into_iter().map(|x| match x {
            ArrElem::Val(v) => ArrElem::Val(lower_expr(v, pre, seq)),
            ArrElem::Spread(v) => ArrElem::Spread(lower_expr(v, pre, seq)),
        }).collect()),
        Expr::Obj(ps) => Expr::Obj(ps.into_iter().map(|p| match p {
            ObjProp::Prop(k, v) => ObjProp::Prop(k, lower_expr(v, pre, seq)),
            ObjProp::Computed(k, v) => { let lk = lower_expr(k, pre, seq); ObjProp::Computed(lk, lower_expr(v, pre, seq)) }
            ObjProp::Spread(v) => ObjProp::Spread(lower_expr(v, pre, seq)),
            other => other,
        }).collect()),
        Expr::Template(ps) => Expr::Template(ps.into_iter().map(|p| match p {
            TmplPartExpr::Lit(s) => TmplPartExpr::Lit(s),
            TmplPartExpr::Expr(x) => TmplPartExpr::Expr(lower_expr(x, pre, seq)),
        }).collect()),
        Expr::Seq(es) => Expr::Seq(es.into_iter().map(|x| lower_expr(x, pre, seq)).collect()),
        Expr::DynImport(s) => Expr::DynImport(Box::new(lower_expr(*s, pre, seq))),
        other => other,
    }
}

fn lower_stmt(s: Stmt, out: &mut Vec<Stmt>, seq: &mut usize) {
    match s {
        Stmt::Block(bs) => out.push(Stmt::Block(lower_stmts(bs, seq))),
        Stmt::Decls(ds) => {
            for d in ds { lower_stmt(d, out, seq); }
        }
        Stmt::Decl { pat, init: Some(e), is_const, is_var } => {
            let le = lower_expr(e, out, seq);
            out.push(Stmt::Decl { pat, init: Some(le), is_const, is_var });
        }
        Stmt::Expr(e) => {
            let le = lower_expr(e, out, seq);
            out.push(Stmt::Expr(le));
        }
        Stmt::Return(Some(e)) => {
            let le = lower_expr(e, out, seq);
            out.push(Stmt::Return(Some(le)));
        }
        Stmt::Throw(e) => {
            let le = lower_expr(e, out, seq);
            out.push(Stmt::Throw(le));
        }
        Stmt::If(c, t, f) => {
            let lc = lower_expr(c, out, seq);
            let mut lt = Vec::new(); lower_stmt(*t, &mut lt, seq);
            let lf = f.map(|x| { let mut v = Vec::new(); lower_stmt(*x, &mut v, seq); Box::new(Stmt::Block(v)) });
            out.push(Stmt::If(lc, Box::new(Stmt::Block(lt)), lf));
        }
        Stmt::While(c, b) => {
            let mut lb = Vec::new(); lower_stmt(*b, &mut lb, seq);
            if expr_has_await(&c) {
                let mut head = Vec::new();
                let lc = lower_expr(c, &mut head, seq);
                head.push(Stmt::If(Expr::Unary("!".into(), Box::new(lc)), Box::new(Stmt::Break), None));
                head.extend(lb);
                out.push(Stmt::While(Expr::Bool(true), Box::new(Stmt::Block(head))));
            } else {
                out.push(Stmt::While(c, Box::new(Stmt::Block(lb))));
            }
        }
        Stmt::For { init, cond, update, body } => {
            if let Some(i) = init { lower_stmt(*i, out, seq); }
            let mut lb = Vec::new(); lower_stmt(*body, &mut lb, seq);
            let mut u_stmts = Vec::new();
            if let Some(u) = update {
                let lu = lower_expr(u, &mut u_stmts, seq);
                u_stmts.push(Stmt::Expr(lu));
            }
            if let Some(c) = cond {
                if expr_has_await(&c) {
                    let mut head = Vec::new();
                    let lc = lower_expr(c, &mut head, seq);
                    head.push(Stmt::If(Expr::Unary("!".into(), Box::new(lc)), Box::new(Stmt::Break), None));
                    head.extend(lb);
                    out.push(Stmt::AsyncWhile { cond: Expr::Bool(true), update: u_stmts, body: head });
                } else {
                    out.push(Stmt::AsyncWhile { cond: c, update: u_stmts, body: lb });
                }
            } else {
                out.push(Stmt::AsyncWhile { cond: Expr::Bool(true), update: u_stmts, body: lb });
            }
        }
        Stmt::ForOf { pat, expr, body, is_in, is_var } => {
            let le = lower_expr(expr, out, seq);
            let mut lb = Vec::new(); lower_stmt(*body, &mut lb, seq);
            out.push(Stmt::ForOf { pat, expr: le, body: Box::new(Stmt::Block(lb)), is_in, is_var });
        }
        Stmt::Try { body, catch_pat, catch_body, finally_body } => {
            out.push(Stmt::Try {
                body: lower_stmts(body, seq),
                catch_pat,
                catch_body: catch_body.map(|cb| lower_stmts(cb, seq)),
                finally_body: finally_body.map(|fb| lower_stmts(fb, seq)),
            });
        }
        other => out.push(other),
    }
}

fn lower_stmts(stmts: Vec<Stmt>, seq: &mut usize) -> Vec<Stmt> {
    let mut out = Vec::new();
    for s in stmts { lower_stmt(s, &mut out, seq); }
    out
}

enum TryState { InTry, InCatch, InFinally(PendingUnwind) }
#[derive(Clone)]
enum PendingUnwind { None, Return(JsVal), Throw(JsVal), Break, Continue }

enum AsyncFrame {
    Block { stmts: Vec<Stmt>, idx: usize, env: EnvRef },
    While { cond: Expr, update: Vec<Stmt>, body: Vec<Stmt>, env: EnvRef, ran_body: bool },
    ForOf { pat: Pattern, items: Vec<JsVal>, idx: usize, body: Vec<Stmt>, env: EnvRef, is_var: bool },
    Try { catch_pat: Option<String>, catch_body: Option<Vec<Stmt>>, finally_body: Option<Vec<Stmt>>, env: EnvRef, state: TryState },
}

struct AsyncTask {
    frames: Vec<AsyncFrame>,
    promise: PromiseHandle,
    this_val: JsVal,
    bound_super: Option<Rc<JsClass>>,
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
    }
    if let Err(e) = bind_params(ctx, &fn_env, params, &args, bound_super.clone()) {
        let p = ctx.new_promise();
        ctx.reject_promise(&p, e.to_js());
        return JsVal::Promise(p);
    }
    let mut seq = 0usize;
    let lowered = lower_stmts(body.to_vec(), &mut seq);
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

fn step_async(ctx: &mut JsCtx, mut task: AsyncTask, resume: Option<(JsVal, bool)>) {
    let mut pending_throw: Option<JsVal> = None;
    if let Some((val, rejected)) = resume {
        if rejected {
            pending_throw = Some(val);
        } else if let Some(AsyncFrame::Block { stmts, idx, env }) = task.frames.last_mut() {
            if *idx > 0 {
                if let Some(Stmt::AwaitAssign { target, .. }) = stmts.get(*idx - 1) {
                    env.borrow_mut().define(target.clone(), val, false);
                }
            }
        }
    }

    loop {
        if let Some(err) = pending_throw.take() {
            match unwind_async(&mut task, PendingUnwind::Throw(err)) {
                Ok(true) => continue,
                Ok(false) => { ctx.reject_promise(&task.promise, JsVal::Undef); return; }
                Err(unhandled) => { ctx.reject_promise(&task.promise, unhandled); return; }
            }
        }
        let Some(frame) = task.frames.last_mut() else {
            ctx.resolve_promise(&task.promise, JsVal::Undef);
            return;
        };
        match frame {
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
                    Stmt::AwaitAssign { expr, .. } => {
                        match eval_expr(ctx, &cur_env, &expr, task.this_val.clone(), task.bound_super.clone()) {
                            Ok(v) => {
                                let pr = match v {
                                    JsVal::Promise(p) => p,
                                    other => { let p = ctx.new_promise(); ctx.resolve_promise(&p, other); p }
                                };
                                let next = ctx.new_promise();
                                let slot = Rc::new(RefCell::new(Some(task)));
                                ctx.promise_then_raw(
                                    &pr,
                                    Some(ReactionTarget::ResumeAsync(slot.clone())),
                                    Some(ReactionTarget::ResumeAsync(slot)),
                                    next,
                                );
                                return;
                            }
                            Err(e) => pending_throw = Some(e.to_js()),
                        }
                    }
                    Stmt::Return(oe) => {
                        let rv = match oe {
                            Some(e) => match eval_expr(ctx, &cur_env, &e, task.this_val.clone(), task.bound_super.clone()) {
                                Ok(v) => v,
                                Err(err) => { pending_throw = Some(err.to_js()); continue; }
                            },
                            None => JsVal::Undef,
                        };
                        match unwind_async(&mut task, PendingUnwind::Return(rv.clone())) {
                            Ok(true) => continue,
                            Ok(false) | Err(_) => { ctx.resolve_promise(&task.promise, rv); return; }
                        }
                    }
                    Stmt::Break => {
                        let _ = unwind_async(&mut task, PendingUnwind::Break);
                    }
                    Stmt::Continue => {
                        let _ = unwind_async(&mut task, PendingUnwind::Continue);
                    }
                    Stmt::Throw(e) => {
                        match eval_expr(ctx, &cur_env, &e, task.this_val.clone(), task.bound_super.clone()) {
                            Ok(v) => pending_throw = Some(v),
                            Err(err) => pending_throw = Some(err.to_js()),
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
                            Err(e) => pending_throw = Some(e.to_js()),
                        }
                    }
                    Stmt::While(c, b) => {
                        let bs = match *b { Stmt::Block(v) => v, o => vec![o] };
                        task.frames.push(AsyncFrame::While { cond: c, update: Vec::new(), body: bs, env: cur_env, ran_body: false });
                    }
                    Stmt::AsyncWhile { cond, update, body } => {
                        task.frames.push(AsyncFrame::While { cond, update, body, env: cur_env, ran_body: false });
                    }
                    Stmt::ForOf { pat, expr, body, is_in, is_var } => {
                        match eval_expr(ctx, &cur_env, &expr, task.this_val.clone(), task.bound_super.clone()) {
                            Ok(v) => {
                                let items = if is_in { for_in_keys(&v) } else { iter_to_vec(&v) };
                                let bs = match *body { Stmt::Block(v) => v, o => vec![o] };
                                task.frames.push(AsyncFrame::ForOf { pat, items, idx: 0, body: bs, env: cur_env, is_var });
                            }
                            Err(e) => pending_throw = Some(e.to_js()),
                        }
                    }
                    Stmt::Try { body, catch_pat, catch_body, finally_body } => {
                        task.frames.push(AsyncFrame::Try { catch_pat, catch_body, finally_body, env: cur_env.clone(), state: TryState::InTry });
                        task.frames.push(AsyncFrame::Block { stmts: body, idx: 0, env: Scope::new(Some(cur_env)) });
                    }
                    other => {
                        if let Err(e) = exec_stmt(ctx, &cur_env, &other, task.this_val.clone(), task.bound_super.clone()) {
                            pending_throw = Some(e.to_js());
                        }
                    }
                }
            }
            AsyncFrame::While { cond, update, body, env, ran_body } => {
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
                    Err(e) => pending_throw = Some(e.to_js()),
                }
            }
            AsyncFrame::ForOf { pat, items, idx, body, env, is_var } => {
                if *idx >= items.len() { task.frames.pop(); continue; }
                let item = items[*idx].clone(); *idx += 1;
                let p = pat.clone(); let b = body.clone(); let cur_env = env.clone(); let iv = *is_var;
                let scope = Scope::new(Some(cur_env.clone()));
                let bind_env = if iv { find_var_scope(&cur_env) } else { scope.clone() };
                if let Err(e) = bind_pattern(ctx, &bind_env, &p, item, false, task.bound_super.clone()) {
                    pending_throw = Some(e.to_js());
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
                            PendingUnwind::Return(rv) => match unwind_async(&mut task, PendingUnwind::Return(rv.clone())) {
                                Ok(true) => continue,
                                _ => { ctx.resolve_promise(&task.promise, rv); return; }
                            },
                            PendingUnwind::Throw(ev) => pending_throw = Some(ev),
                            PendingUnwind::Break => { let _ = unwind_async(&mut task, PendingUnwind::Break); }
                            PendingUnwind::Continue => { let _ = unwind_async(&mut task, PendingUnwind::Continue); }
                        }
                    }
                }
            }
        }
    }
}

fn unwind_async(task: &mut AsyncTask, why: PendingUnwind) -> Result<bool, JsVal> {
    while let Some(frame) = task.frames.pop() {
        match frame {
            AsyncFrame::While { .. } | AsyncFrame::ForOf { .. } => match why {
                PendingUnwind::Break => return Ok(true),
                PendingUnwind::Continue => { task.frames.push(frame); return Ok(true); }
                _ => {}
            },
            AsyncFrame::Try { catch_pat, mut catch_body, mut finally_body, env, state } => match state {
                TryState::InTry => {
                    if let PendingUnwind::Throw(ref err) = why {
                        if let Some(cb) = catch_body.take() {
                            let cenv = Scope::new(Some(env.clone()));
                            if let Some(name) = &catch_pat { cenv.borrow_mut().define(name.clone(), err.clone(), false); }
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
            },
            AsyncFrame::Block { .. } => {}
        }
    }
    match why {
        PendingUnwind::Throw(e) => Err(e),
        _ => Ok(false),
    }
}

// ---------- EXECUTOR ----------

enum Flow { None(JsVal), Return(JsVal), Break, Continue }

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

fn exec_stmt(ctx: &mut JsCtx, env: &EnvRef, stmt: &Stmt, this_val: JsVal, bound_super: Option<Rc<JsClass>>) -> Result<Flow, JsErr> {
    ctx.steps += 1;
    if ctx.steps > MAX_STEPS { return Err("script step limit exceeded".into()); }
    match stmt {
        Stmt::Empty | Stmt::Import { .. } | Stmt::ExportNamed(_) | Stmt::ExportReexport { .. } => Ok(Flow::None(JsVal::Undef)),
        Stmt::Block(bs) => exec_block(ctx, &Scope::new(Some(env.clone())), bs, bound_super),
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
        Stmt::Expr(e) => Ok(Flow::None(eval_expr(ctx, env, e, this_val, bound_super)?)),
        Stmt::Return(oe) => Ok(Flow::Return(match oe { Some(e) => eval_expr(ctx, env, e, this_val, bound_super)?, None => JsVal::Undef })),
        Stmt::Break => Ok(Flow::Break),
        Stmt::Continue => Ok(Flow::Continue),
        Stmt::Throw(e) => Err(JsErr::Throw(eval_expr(ctx, env, e, this_val, bound_super)?)),
        Stmt::If(c, t, f) => {
            if eval_expr(ctx, env, c, this_val.clone(), bound_super.clone())?.is_truthy() {
                exec_stmt(ctx, env, t, this_val, bound_super)
            } else if let Some(fb) = f {
                exec_stmt(ctx, env, fb, this_val, bound_super)
            } else { Ok(Flow::None(JsVal::Undef)) }
        }
        Stmt::While(c, b) => {
            while eval_expr(ctx, env, c, this_val.clone(), bound_super.clone())?.is_truthy() {
                match exec_stmt(ctx, env, b, this_val.clone(), bound_super.clone())? {
                    Flow::Break => break,
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    _ => {}
                }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::AsyncWhile { cond, update, body } => {
            while eval_expr(ctx, env, cond, this_val.clone(), bound_super.clone())?.is_truthy() {
                let b_res = exec_block_with_this(ctx, &Scope::new(Some(env.clone())), body, this_val.clone(), bound_super.clone())?;
                match b_res {
                    Flow::Break => break,
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    _ => {}
                }
                let _ = exec_block_with_this(ctx, env, update, this_val.clone(), bound_super.clone())?;
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::DoWhile(b, c) => {
            loop {
                match exec_stmt(ctx, env, b, this_val.clone(), bound_super.clone())? {
                    Flow::Break => break,
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    _ => {}
                }
                if !eval_expr(ctx, env, c, this_val.clone(), bound_super.clone())?.is_truthy() { break; }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::For { init, cond, update, body } => {
            let fenv = Scope::new(Some(env.clone()));
            if let Some(i) = init { let _ = exec_stmt(ctx, &fenv, i, this_val.clone(), bound_super.clone())?; }
            loop {
                if let Some(c) = cond {
                    if !eval_expr(ctx, &fenv, c, this_val.clone(), bound_super.clone())?.is_truthy() { break; }
                }
                match exec_stmt(ctx, &fenv, body, this_val.clone(), bound_super.clone())? {
                    Flow::Break => break,
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    _ => {}
                }
                if let Some(u) = update { let _ = eval_expr(ctx, &fenv, u, this_val.clone(), bound_super.clone())?; }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::ForOf { pat, expr, body, is_in, is_var } => {
            let target = eval_expr(ctx, env, expr, this_val.clone(), bound_super.clone())?;
            let items = if *is_in { for_in_keys(&target) } else { iter_to_vec(&target) };
            let var_env = if *is_var { Some(find_var_scope(env)) } else { None };
            for it in items {
                let senv = Scope::new(Some(env.clone()));
                let bind_env = var_env.as_ref().unwrap_or(&senv);
                bind_pattern(ctx, bind_env, pat, it, false, bound_super.clone())?;
                match exec_stmt(ctx, &senv, body, this_val.clone(), bound_super.clone())? {
                    Flow::Break => break,
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    _ => {}
                }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::Switch(disc, cases) => {
            let val = eval_expr(ctx, env, disc, this_val.clone(), bound_super.clone())?;
            let mut matched = false;
            let mut def_idx = None;
            for (i, (lbl, _)) in cases.iter().enumerate() {
                if lbl.is_none() { def_idx = Some(i); continue; }
                if !matched {
                    let lv = eval_expr(ctx, env, lbl.as_ref().unwrap(), this_val.clone(), bound_super.clone())?;
                    if strict_eq(&val, &lv) { matched = true; }
                }
                if matched {
                    match exec_block(ctx, env, &cases[i].1, bound_super.clone())? {
                        Flow::Break => return Ok(Flow::None(JsVal::Undef)),
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                }
            }
            if !matched {
                if let Some(di) = def_idx {
                    for (_, body) in &cases[di..] {
                        match exec_block(ctx, env, body, bound_super.clone())? {
                            Flow::Break => return Ok(Flow::None(JsVal::Undef)),
                            Flow::Return(v) => return Ok(Flow::Return(v)),
                            _ => {}
                        }
                    }
                }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::FnDecl { name, params, body, is_async, source } => {
            let f = JsVal::Func(Rc::new(JsFunc::User {
                name: name.clone(), params: params.clone(), body: body.clone(), env: env.clone(),
                is_async: *is_async, is_arrow: false, bound_super, source: source.clone(),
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
            let res = exec_block(ctx, &Scope::new(Some(env.clone())), body, bound_super.clone());
            let final_res = match res {
                Err(e) => {
                    if let Some(cb) = catch_body {
                        let cenv = Scope::new(Some(env.clone()));
                        if let Some(n) = catch_pat { cenv.borrow_mut().define(n.clone(), e.to_js(), false); }
                        exec_block(ctx, &cenv, cb, bound_super.clone())
                    } else { Err(e) }
                }
                ok => ok,
            };
            if let Some(fb) = finally_body {
                let _ = exec_block(ctx, &Scope::new(Some(env.clone())), fb, bound_super)?;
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
        Stmt::ForOf { pat, body, is_var, .. } => {
            if *is_var {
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
        if let Some(Stmt::FnDecl { name, params, body, is_async, source }) = fn_stmt {
            let f = JsVal::Func(Rc::new(JsFunc::User {
                name: name.clone(), params: params.clone(), body: body.clone(), env: env.clone(),
                is_async: *is_async, is_arrow: false, bound_super: bound_super.clone(), source: source.clone(),
            }));
            env.borrow_mut().define(name.clone(), f, false);
        }
    }
    for s in stmts {
        hoist_vars_in_stmt(env, s);
    }
}

fn for_in_keys(v: &JsVal) -> Vec<JsVal> {
    match v {
        JsVal::Obj(o) => o.borrow().props.keys().filter(|k| !k.starts_with("__madify_")).map(|k| JsVal::Str(k.clone())).collect(),
        JsVal::Arr(a) => (0..a.borrow().len()).map(|i| JsVal::Str(i.to_string())).collect(),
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
            let items = iter_to_vec(&val);
            for (i, el) in elems.iter().enumerate() {
                match el {
                    PatElem::Hole => {}
                    PatElem::Rest(name) => {
                        let rest = if i < items.len() { items[i..].to_vec() } else { Vec::new() };
                        env.borrow_mut().define(name.clone(), JsVal::Arr(Rc::new(RefCell::new(rest))), is_const);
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
            for (k, sub, def) in props {
                used.push(k.clone());
                let mut v = get_prop(ctx, &val, k)?;
                if matches!(v, JsVal::Undef) {
                    if let Some(d) = def { v = eval_expr(ctx, env, d, JsVal::Undef, bs.clone())?; }
                }
                bind_pattern(ctx, env, sub, v, is_const, bs.clone())?;
            }
            if let Some(rname) = rest {
                let ro = make_obj();
                if let JsVal::Obj(o) = val {
                    for (k, v) in &o.borrow().props {
                        if !used.contains(k) && !k.starts_with("__madify_") { ro.borrow_mut().props.insert(k.clone(), v.clone()); }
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
            bind_pattern(ctx, env, &p.pat, JsVal::Arr(Rc::new(RefCell::new(rest))), false, bs.clone())?;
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

fn build_class(ctx: &mut JsCtx, env: &EnvRef, _name: &str, super_expr: Option<&Expr>, members: &[ClassMember]) -> Result<Rc<JsClass>, JsErr> {
    let super_cls = match super_expr {
        Some(e) => match eval_expr(ctx, env, e, JsVal::Undef, None)? {
            JsVal::Class(c) => Some(c),
            _ => None,
        },
        None => None,
    };
    let prototype = match &super_cls {
        Some(sc) => JsObject::with_proto(sc.prototype.clone()),
        None => make_obj(),
    };
    let statics = make_obj();
    let mut ctor = None;
    let mut fields = Vec::new();
    for m in members {
        if m.kind == MemberKind::Field {
            if m.is_static {
                let val = match &m.init {
                    Some(e) => eval_expr(ctx, env, e, JsVal::Undef, super_cls.clone())?,
                    None => JsVal::Undef,
                };
                statics.borrow_mut().props.insert(m.name.clone(), val);
            } else {
                fields.push((m.name.clone(), m.init.clone()));
            }
            continue;
        }
        let f = Rc::new(JsFunc::User {
            name: m.name.clone(), params: m.func.0.clone(), body: m.func.1.clone(), env: env.clone(),
            is_async: m.func.2, is_arrow: false, bound_super: super_cls.clone(), source: m.source.clone(),
        });
        if m.name == "constructor" && !m.is_static {
            ctor = Some(f);
            continue;
        }
        let target = if m.is_static { &statics } else { &prototype };
        match m.kind {
            MemberKind::Method => { target.borrow_mut().props.insert(m.name.clone(), JsVal::Func(f)); }
            MemberKind::Get => { target.borrow_mut().getters.insert(m.name.clone(), f); }
            MemberKind::Set => { target.borrow_mut().setters.insert(m.name.clone(), f); }
            MemberKind::Field => {}
        }
    }
    Ok(Rc::new(JsClass { ctor, prototype, statics, fields, field_env: Some(env.clone()) }))
}

fn init_class_fields(ctx: &mut JsCtx, cls: &JsClass, this_val: &JsVal) -> Result<(), JsErr> {
    if cls.fields.is_empty() { return Ok(()); }
    let Some(base_env) = &cls.field_env else { return Ok(()) };
    let fenv = Scope::new_fn(base_env.clone());
    fenv.borrow_mut().define("this".into(), this_val.clone(), false);
    for (name, init) in &cls.fields {
        let v = match init {
            Some(e) => eval_expr(ctx, &fenv, e, this_val.clone(), None)?,
            None => JsVal::Undef,
        };
        set_prop(ctx, this_val, name, v)?;
    }
    Ok(())
}

fn call_val(ctx: &mut JsCtx, callee: &JsVal, this_val: JsVal, args: Vec<JsVal>) -> Result<JsVal, JsErr> {
    ctx.depth += 1;
    if ctx.depth > MAX_DEPTH { ctx.depth -= 1; return Err("call stack exceeded".into()); }
    let res = match callee {
        JsVal::Func(f) => match f.as_ref() {
            JsFunc::Native(n) => n(ctx, this_val, args),
            JsFunc::User { params, body, env, is_async, is_arrow, bound_super, .. } => {
                if *is_async {
                    Ok(start_async_fn(ctx, params, body, env, this_val, bound_super.clone(), args, *is_arrow))
                } else {
                    let fenv = Scope::new_fn(env.clone());
                    if !*is_arrow { fenv.borrow_mut().define("this".into(), this_val.clone(), false); }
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
                        init_class_fields(ctx, cls, &this_val)?;
                        let fenv = Scope::new_fn(env.clone());
                        fenv.borrow_mut().define("this".into(), this_val.clone(), false);
                        bind_params(ctx, &fenv, params, &args, bound_super.clone())?;
                        hoist_decls(&fenv, body, bound_super.clone());
                        match exec_block_with_this(ctx, &fenv, body, this_val.clone(), bound_super.clone())? {
                            Flow::Return(v) if matches!(v, JsVal::Obj(_)) => Ok(v),
                            _ => Ok(this_val),
                        }
                    }
                }
            } else {
                init_class_fields(ctx, cls, &this_val)?;
                Ok(this_val)
            }
        }
        _ => Err(JsErr::Throw(make_error_obj("TypeError", "Value is not a function"))),
    };
    ctx.depth -= 1;
    res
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
            CallArg::Spread(e) => out.extend(iter_to_vec(&eval_expr(ctx, env, e, this_val.clone(), bs.clone())?)),
        }
    }
    Ok(out)
}

fn eval_expr(ctx: &mut JsCtx, env: &EnvRef, expr: &Expr, this_val: JsVal, bs: Option<Rc<JsClass>>) -> Result<JsVal, JsErr> {
    ctx.steps += 1;
    if ctx.steps > MAX_STEPS { return Err("script step limit exceeded".into()); }
    match expr {
        Expr::Undef => Ok(JsVal::Undef),
        Expr::Null => Ok(JsVal::Null),
        Expr::Bool(b) => Ok(JsVal::Bool(*b)),
        Expr::Num(n) => Ok(JsVal::Num(*n)),
        Expr::Str(s) => Ok(JsVal::Str(s.clone())),
        Expr::Regex(p, f) => {
            let flags = RegexFlags::parse(f).map_err(|e| JsErr::Throw(make_error_obj("SyntaxError", &e)))?;
            let re = JsRegex::compile(p, flags).map_err(|e| JsErr::Throw(make_error_obj("SyntaxError", &e)))?;
            Ok(JsVal::RegExp(Rc::new(RefCell::new(JsRegExp { inner: re, last_index: 0 }))))
        }
        Expr::Template(parts) => {
            let mut s = String::new();
            for p in parts {
                match p {
                    TmplPartExpr::Lit(l) => s.push_str(l),
                    TmplPartExpr::Expr(e) => s.push_str(&eval_expr(ctx, env, e, this_val.clone(), bs.clone())?.to_str_val()),
                }
            }
            Ok(JsVal::Str(s))
        }
        Expr::This => Ok(env.borrow().get("this").unwrap_or(this_val)),
        Expr::Super => Ok(bs.map(JsVal::Class).unwrap_or(JsVal::Undef)),
        Expr::ImportMeta => {
            let o = make_obj();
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
                    ArrElem::Val(e) => out.push(eval_expr(ctx, env, e, this_val.clone(), bs.clone())?),
                    ArrElem::Spread(e) => out.extend(iter_to_vec(&eval_expr(ctx, env, e, this_val.clone(), bs.clone())?)),
                }
            }
            Ok(JsVal::Arr(Rc::new(RefCell::new(out))))
        }
        Expr::Obj(props) => {
            let o = make_obj();
            for prop in props {
                match prop {
                    ObjProp::Prop(k, v) => { let val = eval_expr(ctx, env, v, this_val.clone(), bs.clone())?; o.borrow_mut().props.insert(k.clone(), val); }
                    ObjProp::Computed(ke, ve) => {
                        let k = eval_expr(ctx, env, ke, this_val.clone(), bs.clone())?.to_str_val();
                        let v = eval_expr(ctx, env, ve, this_val.clone(), bs.clone())?;
                        o.borrow_mut().props.insert(k, v);
                    }
                    ObjProp::Spread(e) => {
                        if let JsVal::Obj(src) = eval_expr(ctx, env, e, this_val.clone(), bs.clone())? {
                            for (k, v) in &src.borrow().props { o.borrow_mut().props.insert(k.clone(), v.clone()); }
                        }
                    }
                    ObjProp::Getter(k, params, body, source) => {
                        o.borrow_mut().getters.insert(k.clone(), Rc::new(JsFunc::User {
                            name: format!("get {k}"), params: params.clone(), body: body.clone(),
                            env: env.clone(), is_async: false, is_arrow: false, bound_super: bs.clone(), source: source.clone(),
                        }));
                    }
                    ObjProp::Setter(k, params, body, source) => {
                        o.borrow_mut().setters.insert(k.clone(), Rc::new(JsFunc::User {
                            name: format!("set {k}"), params: params.clone(), body: body.clone(),
                            env: env.clone(), is_async: false, is_arrow: false, bound_super: bs.clone(), source: source.clone(),
                        }));
                    }
                }
            }
            Ok(JsVal::Obj(o))
        }
        Expr::Fn { params, body, is_async, is_arrow, source } => Ok(JsVal::Func(Rc::new(JsFunc::User {
            name: String::new(), params: params.clone(), body: body.clone(), env: env.clone(),
            is_async: *is_async, is_arrow: *is_arrow, bound_super: bs, source: source.clone(),
        }))),
        Expr::Class { super_expr, members } => {
            Ok(JsVal::Class(build_class(ctx, env, "", super_expr.as_deref(), members)?))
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
        Expr::Member(base, prop, opt) => {
            let b = eval_expr(ctx, env, base, this_val, bs)?;
            if *opt && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
            if matches!(base.as_ref(), Expr::Super) {
                if let JsVal::Class(sc) = b { return get_obj_prop(ctx, &sc.prototype, prop, this_val_or(&env)); }
            }
            get_prop(ctx, &b, prop)
        }
        Expr::Index(base, idx, opt) => {
            let b = eval_expr(ctx, env, base, this_val.clone(), bs.clone())?;
            if *opt && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
            let k = eval_expr(ctx, env, idx, this_val, bs)?;
            get_prop(ctx, &b, &k.to_str_val())
        }
        Expr::New(callee, args_ast) => {
            let cval = eval_expr(ctx, env, callee, this_val.clone(), bs.clone())?;
            let args = eval_call_args(ctx, env, args_ast, this_val, bs)?;
            match cval {
                JsVal::Class(cls) => {
                    if let Some(JsFunc::Native(_)) = cls.ctor.as_deref() {
                        return call_val(ctx, &JsVal::Class(cls), JsVal::Undef, args);
                    }
                    let inst = JsVal::Obj(JsObject::with_proto(cls.prototype.clone()));
                    call_val(ctx, &JsVal::Class(cls), inst, args)
                }
                JsVal::Func(_) => {
                    let inst = JsVal::Obj(make_obj());
                    let r = call_val(ctx, &cval, inst.clone(), args)?;
                    Ok(if matches!(r, JsVal::Obj(_) | JsVal::Promise(_) | JsVal::RegExp(_) | JsVal::Map(_) | JsVal::Set(_)) { r } else { inst })
                }
                _ => Err(JsErr::Throw(make_error_obj("TypeError", "Value is not a constructor"))),
            }
        }
        Expr::Call(callee, args_ast, opt) => {
            if matches!(callee.as_ref(), Expr::Super) {
                let args = eval_call_args(ctx, env, args_ast, this_val.clone(), bs.clone())?;
                if let Some(sc) = bs {
                    return call_val(ctx, &JsVal::Class(sc), env.borrow().get("this").unwrap_or(this_val), args);
                }
                return Ok(JsVal::Undef);
            }
            let (cv, recv) = match callee.as_ref() {
                Expr::Member(base, prop, mopt) => {
                    let b = eval_expr(ctx, env, base, this_val.clone(), bs.clone())?;
                    if (*mopt || *opt) && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
                    let f = if matches!(base.as_ref(), Expr::Super) {
                        if let JsVal::Class(sc) = &b { get_obj_prop(ctx, &sc.prototype, prop, env.borrow().get("this").unwrap_or(this_val.clone()))? } else { JsVal::Undef }
                    } else { get_prop(ctx, &b, prop)? };
                    let recv_obj = if matches!(base.as_ref(), Expr::Super) { env.borrow().get("this").unwrap_or(this_val.clone()) } else { b };
                    (f, recv_obj)
                }
                Expr::Index(base, idx, mopt) => {
                    let b = eval_expr(ctx, env, base, this_val.clone(), bs.clone())?;
                    if (*mopt || *opt) && matches!(b, JsVal::Null | JsVal::Undef) { return Ok(JsVal::Undef); }
                    let k = eval_expr(ctx, env, idx, this_val.clone(), bs.clone())?;
                    let f = get_prop(ctx, &b, &k.to_str_val())?;
                    (f, b)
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
            let old = eval_expr(ctx, env, lhs, this_val.clone(), bs.clone())?.to_num();
            let new_v = JsVal::Num(if *inc { old + 1.0 } else { old - 1.0 });
            assign_target(ctx, env, lhs, new_v, this_val, bs)?;
            Ok(JsVal::Num(old))
        }
        Expr::Assign(op, lhs, rhs) => {
            if op == "=" {
                let val = eval_expr(ctx, env, rhs, this_val.clone(), bs.clone())?;
                assign_target(ctx, env, lhs, val.clone(), this_val, bs)?;
                return Ok(val);
            }
            let cur = eval_expr(ctx, env, lhs, this_val.clone(), bs.clone())?;
            let rv = eval_expr(ctx, env, rhs, this_val.clone(), bs.clone())?;
            let next = match op.as_str() {
                "+=" => add_vals(&cur, &rv),
                "-=" => JsVal::Num(cur.to_num() - rv.to_num()),
                "*=" => JsVal::Num(cur.to_num() * rv.to_num()),
                "/=" => JsVal::Num(cur.to_num() / rv.to_num()),
                "%=" => JsVal::Num(cur.to_num() % rv.to_num()),
                "**=" => JsVal::Num(cur.to_num().powf(rv.to_num())),
                "&=" => JsVal::Num((cur.to_num() as i32 & rv.to_num() as i32) as f64),
                "|=" => JsVal::Num((cur.to_num() as i32 | rv.to_num() as i32) as f64),
                "^=" => JsVal::Num((cur.to_num() as i32 ^ rv.to_num() as i32) as f64),
                "<<=" => JsVal::Num(((cur.to_num() as i32) << (rv.to_num() as u32 & 31)) as f64),
                ">>=" => JsVal::Num(((cur.to_num() as i32) >> (rv.to_num() as u32 & 31)) as f64),
                ">>>=" => JsVal::Num(((cur.to_num() as u32) >> (rv.to_num() as u32 & 31)) as f64),
                "&&=" => if cur.is_truthy() { rv } else { cur },
                "||=" => if cur.is_truthy() { cur } else { rv },
                "??=" => if matches!(cur, JsVal::Null | JsVal::Undef) { rv } else { cur },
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
                        delete_prop(ctx, &bv, p);
                    }
                    Expr::Index(b, i, _) => {
                        let bv = eval_expr(ctx, env, b, this_val.clone(), bs.clone())?;
                        let k = eval_expr(ctx, env, i, this_val, bs)?.to_str_val();
                        delete_prop(ctx, &bv, &k);
                    }
                    _ => {}
                }
                return Ok(JsVal::Bool(true));
            }
            if matches!(op.as_str(), "++" | "--") {
                let cur = eval_expr(ctx, env, inner, this_val.clone(), bs.clone())?.to_num();
                let next = JsVal::Num(if op == "++" { cur + 1.0 } else { cur - 1.0 });
                assign_target(ctx, env, inner, next.clone(), this_val, bs)?;
                return Ok(next);
            }
            let v = eval_expr(ctx, env, inner, this_val, bs)?;
            Ok(match op.as_str() {
                "!" => JsVal::Bool(!v.is_truthy()),
                "-" => JsVal::Num(-v.to_num()),
                "+" => JsVal::Num(v.to_num()),
                "~" => JsVal::Num(!(v.to_num() as i32) as f64),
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
                "+" => add_vals(&lv, &rv),
                "-" => JsVal::Num(lv.to_num() - rv.to_num()),
                "*" => JsVal::Num(lv.to_num() * rv.to_num()),
                "/" => JsVal::Num(lv.to_num() / rv.to_num()),
                "%" => JsVal::Num(lv.to_num() % rv.to_num()),
                "**" => JsVal::Num(lv.to_num().powf(rv.to_num())),
                "&" => JsVal::Num((lv.to_num() as i32 & rv.to_num() as i32) as f64),
                "|" => JsVal::Num((lv.to_num() as i32 | rv.to_num() as i32) as f64),
                "^" => JsVal::Num((lv.to_num() as i32 ^ rv.to_num() as i32) as f64),
                "<<" => JsVal::Num(((lv.to_num() as i32) << (rv.to_num() as u32 & 31)) as f64),
                ">>" => JsVal::Num(((lv.to_num() as i32) >> (rv.to_num() as u32 & 31)) as f64),
                ">>>" => JsVal::Num(((lv.to_num() as u32) >> (rv.to_num() as u32 & 31)) as f64),
                "===" => JsVal::Bool(strict_eq(&lv, &rv)),
                "!==" => JsVal::Bool(!strict_eq(&lv, &rv)),
                "==" => JsVal::Bool(loose_eq(&lv, &rv)),
                "!=" => JsVal::Bool(!loose_eq(&lv, &rv)),
                "<" | "<=" | ">" | ">=" => JsVal::Bool(rel_cmp(&lv, &rv, op)),
                "in" => {
                    let key = lv.to_str_val();
                    JsVal::Bool(matches!(rv, JsVal::Obj(o) if o.borrow().props.contains_key(&key)))
                }
                "instanceof" => JsVal::Bool(check_instanceof(&lv, &rv)),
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

fn delete_prop(ctx: &mut JsCtx, target: &JsVal, prop: &str) {
    match target {
        JsVal::Obj(o) => {
            let ds_node = o.borrow().props.get("__madify_dataset_node").map(|v| v.to_num() as usize);
            o.borrow_mut().props.remove(prop);
            if let (Some(nid), Some(d)) = (ds_node, &ctx.doc) {
                d.borrow_mut().remove_attr(NodeId(nid), &format!("data-{}", camel_to_kebab(prop)));
            }
        }
        JsVal::Node(id) => {
            if let Some(m) = ctx.node_expandos.get_mut(id) { m.remove(prop); }
        }
        _ => {}
    }
}

fn this_val_or(env: &EnvRef) -> JsVal { env.borrow().get("this").unwrap_or(JsVal::Undef) }

fn check_instanceof(inst: &JsVal, cls: &JsVal) -> bool {
    let JsVal::Class(target) = cls else { return false };
    if let Some(JsVal::Str(tag)) = target.statics.borrow().props.get("__madify_builtin") {
        let matched = match (inst, tag.as_str()) {
            (JsVal::Arr(_), "Array")
            | (JsVal::Map(_), "Map")
            | (JsVal::Set(_), "Set")
            | (JsVal::RegExp(_), "RegExp")
            | (JsVal::Promise(_), "Promise") => true,
            _ => false,
        };
        if matched { return true; }
    }
    let JsVal::Obj(o) = inst else { return false };
    let mut cur = o.borrow().proto.clone();
    while let Some(p) = cur {
        if Rc::ptr_eq(&p, &target.prototype) { return true; }
        cur = p.borrow().proto.clone();
    }
    if let (Some(JsVal::Str(err_kind)), Some(JsVal::Str(target_kind))) = (
        o.borrow().props.get("__madify_err_kind"),
        target.statics.borrow().props.get("__madify_err_class"),
    ) {
        return target_kind == "Error" || target_kind == err_kind;
    }
    false
}

fn add_vals(a: &JsVal, b: &JsVal) -> JsVal {
    if matches!(a, JsVal::Str(_)) || matches!(b, JsVal::Str(_)) { JsVal::Str(format!("{}{}", a.to_str_val(), b.to_str_val())) }
    else { JsVal::Num(a.to_num() + b.to_num()) }
}

fn assign_target(ctx: &mut JsCtx, env: &EnvRef, lhs: &Expr, val: JsVal, this_val: JsVal, bs: Option<Rc<JsClass>>) -> Result<(), JsErr> {
    match lhs {
        Expr::Ident(n) => env.borrow_mut().set(n, val),
        Expr::Member(b, p, _) => { let bv = eval_expr(ctx, env, b, this_val, bs)?; set_prop(ctx, &bv, p, val) }
        Expr::Index(b, i, _) => {
            let bv = eval_expr(ctx, env, b, this_val.clone(), bs.clone())?;
            let k = eval_expr(ctx, env, i, this_val, bs)?.to_str_val();
            set_prop(ctx, &bv, &k, val)
        }
        _ => Ok(()),
    }
}

fn get_obj_prop(ctx: &mut JsCtx, obj: &Rc<RefCell<JsObject>>, prop: &str, this_val: JsVal) -> Result<JsVal, JsErr> {
    let mut cur = Some(obj.clone());
    while let Some(c) = cur {
        let (getter, val, next) = {
            let g = c.borrow();
            (g.getters.get(prop).cloned(), g.props.get(prop).cloned(), g.proto.clone())
        };
        if let Some(gt) = getter { return call_val(ctx, &JsVal::Func(gt), this_val, Vec::new()); }
        if let Some(v) = val { return Ok(v); }
        cur = next;
    }
    Ok(JsVal::Undef)
}

fn get_prop(ctx: &mut JsCtx, target: &JsVal, prop: &str) -> Result<JsVal, JsErr> {
    match target {
        JsVal::Obj(o) => {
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
                g.buffer.clone().zip(g.byte_view)
            };
            if let Some((buf, (off, len))) = view {
                if let Ok(idx) = prop.parse::<usize>() {
                    return Ok(if idx < len {
                        buf.borrow().get(off + idx).map(|&b| JsVal::Num(b as f64)).unwrap_or(JsVal::Undef)
                    } else {
                        JsVal::Undef
                    });
                }
            }
            get_obj_prop(ctx, o, prop, target.clone())
        }
        JsVal::Func(f) => {
            let fval = target.clone();
            Ok(match prop {
                "call" => nf(move |c, _, a| {
                    let this_arg = a.first().cloned().unwrap_or(JsVal::Undef);
                    let rest = if a.len() > 1 { a[1..].to_vec() } else { Vec::new() };
                    call_val(c, &fval, this_arg, rest)
                }),
                "apply" => nf(move |c, _, a| {
                    let this_arg = a.first().cloned().unwrap_or(JsVal::Undef);
                    let rest = a.get(1).map(iter_to_vec).unwrap_or_default();
                    call_val(c, &fval, this_arg, rest)
                }),
                "bind" => nf(move |_, _, a| {
                    let f2 = fval.clone();
                    let bound_this = a.first().cloned().unwrap_or(JsVal::Undef);
                    let bound_args = if a.len() > 1 { a[1..].to_vec() } else { Vec::new() };
                    Ok(nf(move |c2, _, call_args| {
                        let mut all = bound_args.clone();
                        all.extend(call_args);
                        call_val(c2, &f2, bound_this.clone(), all)
                    }))
                }),
                "length" => {
                    let n = match f.as_ref() {
                        JsFunc::User { params, .. } => params.iter().take_while(|p| !p.rest && p.default.is_none()).count(),
                        JsFunc::Native(_) => 0,
                    };
                    JsVal::Num(n as f64)
                }
                "name" => {
                    let n = match f.as_ref() {
                        JsFunc::User { name, .. } => name.clone(),
                        JsFunc::Native(_) => String::new(),
                    };
                    JsVal::Str(n)
                }
                _ => JsVal::Undef,
            })
        }
        JsVal::Class(cls) => get_obj_prop(ctx, &cls.statics, prop, target.clone()),
        JsVal::Node(id) => node_get_prop(ctx, *id, prop),
        JsVal::Promise(p) => match prop {
            "then" => { let pr = p.clone(); Ok(nf(move |c, _, a| Ok(JsVal::Promise(c.promise_then(&pr, a.first().cloned(), a.get(1).cloned()))))) }
            "catch" => { let pr = p.clone(); Ok(nf(move |c, _, a| Ok(JsVal::Promise(c.promise_then(&pr, None, a.first().cloned()))))) }
            "finally" => {
                let pr = p.clone();
                Ok(nf(move |c, _, a| {
                    let Some(cb) = a.into_iter().next() else { return Ok(JsVal::Promise(pr.clone())) };
                    let cb2 = cb.clone();
                    let on_f = nf(move |c2, _, ra| { let v = ra.into_iter().next().unwrap_or(JsVal::Undef); let _ = call_val(c2, &cb, JsVal::Undef, Vec::new())?; Ok(v) });
                    let on_r = nf(move |c2, _, ra| { let e = ra.into_iter().next().unwrap_or(JsVal::Undef); let _ = call_val(c2, &cb2, JsVal::Undef, Vec::new())?; Err(JsErr::Throw(e)) });
                    Ok(JsVal::Promise(c.promise_then(&pr, Some(on_f), Some(on_r))))
                }))
            }
            _ => Ok(JsVal::Undef),
        },
        JsVal::RegExp(r) => regex_get_prop(r, prop),
        JsVal::Map(m) => map_get_prop(m, prop),
        JsVal::Set(s) => set_get_prop(s, prop),
        JsVal::Arr(arr) => arr_get_prop(arr, prop),
        JsVal::Str(s) => str_get_prop(s, prop),
        JsVal::Num(n) => {
            let num = *n;
            Ok(match prop {
                "toFixed" => nf(move |_, _, a| { let d = a.first().map_or(0, |v| v.to_num().max(0.0).min(20.0) as usize); Ok(JsVal::Str(format!("{num:.d$}"))) }),
                "toString" => nf(move |_, _, _| Ok(JsVal::Str(JsVal::Num(num).to_str_val()))),
                _ => JsVal::Undef,
            })
        }
        _ => Ok(JsVal::Undef),
    }
}

fn regex_get_prop(r: &Rc<RefCell<JsRegExp>>, prop: &str) -> Result<JsVal, JsErr> {
    let rc = r.clone();
    Ok(match prop {
        "source" => JsVal::Str(r.borrow().inner.pattern.clone()),
        "flags" => JsVal::Str(r.borrow().inner.flags.as_string()),
        "global" => JsVal::Bool(r.borrow().inner.flags.global),
        "ignoreCase" => JsVal::Bool(r.borrow().inner.flags.ignore_case),
        "multiline" => JsVal::Bool(r.borrow().inner.flags.multiline),
        "dotAll" => JsVal::Bool(r.borrow().inner.flags.dot_all),
        "sticky" => JsVal::Bool(r.borrow().inner.flags.sticky),
        "lastIndex" => JsVal::Num(r.borrow().last_index as f64),
        "exec" => nf(move |_, _, a| {
            let s = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let mut g = rc.borrow_mut();
            let start = if g.inner.flags.global || g.inner.flags.sticky { g.last_index } else { 0 };
            let m = g.inner.exec_at(&s, start).map_err(|e| JsErr::Throw(make_error_obj("Error", &e)))?;
            match m {
                Some(mat) => {
                    if g.inner.flags.global || g.inner.flags.sticky { g.last_index = mat.end; }
                    let arr: Vec<JsVal> = mat.groups.into_iter().map(|opt| opt.map(JsVal::Str).unwrap_or(JsVal::Undef)).collect();
                    Ok(JsVal::Arr(Rc::new(RefCell::new(arr))))
                }
                None => { g.last_index = 0; Ok(JsVal::Null) }
            }
        }),
        "test" => nf(move |_, _, a| {
            let s = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let mut g = rc.borrow_mut();
            let start = if g.inner.flags.global || g.inner.flags.sticky { g.last_index } else { 0 };
            match g.inner.exec_at(&s, start).map_err(|e| JsErr::Throw(make_error_obj("Error", &e)))? {
                Some(mat) => { if g.inner.flags.global || g.inner.flags.sticky { g.last_index = mat.end; } Ok(JsVal::Bool(true)) }
                None => { g.last_index = 0; Ok(JsVal::Bool(false)) }
            }
        }),
        _ => JsVal::Undef,
    })
}

fn map_get_prop(m: &Rc<RefCell<Vec<(JsVal, JsVal)>>>, prop: &str) -> Result<JsVal, JsErr> {
    let mc = m.clone();
    Ok(match prop {
        "size" => JsVal::Num(m.borrow().len() as f64),
        "get" => nf(move |_, _, a| { let k = a.first().unwrap_or(&JsVal::Undef); Ok(mc.borrow().iter().find(|(ek, _)| same_value_zero(ek, k)).map(|(_, v)| v.clone()).unwrap_or(JsVal::Undef)) }),
        "has" => nf(move |_, _, a| { let k = a.first().unwrap_or(&JsVal::Undef); Ok(JsVal::Bool(mc.borrow().iter().any(|(ek, _)| same_value_zero(ek, k)))) }),
        "set" => nf(move |_, this, a| {
            let k = a.first().cloned().unwrap_or(JsVal::Undef);
            let v = a.get(1).cloned().unwrap_or(JsVal::Undef);
            let mut g = mc.borrow_mut();
            if let Some((_, slot)) = g.iter_mut().find(|(ek, _)| same_value_zero(ek, &k)) { *slot = v; } else { g.push((k, v)); }
            Ok(this)
        }),
        "delete" => nf(move |_, _, a| {
            let k = a.first().unwrap_or(&JsVal::Undef);
            let mut g = mc.borrow_mut(); let before = g.len(); g.retain(|(ek, _)| !same_value_zero(ek, k)); Ok(JsVal::Bool(g.len() != before))
        }),
        "clear" => nf(move |_, _, _| { mc.borrow_mut().clear(); Ok(JsVal::Undef) }),
        "keys" => nf(move |_, _, _| Ok(JsVal::Arr(Rc::new(RefCell::new(mc.borrow().iter().map(|(k, _)| k.clone()).collect()))))),
        "values" => nf(move |_, _, _| Ok(JsVal::Arr(Rc::new(RefCell::new(mc.borrow().iter().map(|(_, v)| v.clone()).collect()))))),
        "entries" => nf(move |_, _, _| Ok(JsVal::Arr(Rc::new(RefCell::new(mc.borrow().iter().map(|(k, v)| JsVal::Arr(Rc::new(RefCell::new(vec![k.clone(), v.clone()])))).collect()))))),
        "forEach" => nf(move |c, _, a| {
            let Some(cb) = a.first() else { return Ok(JsVal::Undef) };
            for (k, v) in mc.borrow().clone() { call_val(c, cb, JsVal::Undef, vec![v, k])?; }
            Ok(JsVal::Undef)
        }),
        _ => JsVal::Undef,
    })
}

fn set_get_prop(s: &Rc<RefCell<Vec<JsVal>>>, prop: &str) -> Result<JsVal, JsErr> {
    let sc = s.clone();
    Ok(match prop {
        "size" => JsVal::Num(s.borrow().len() as f64),
        "add" => nf(move |_, this, a| {
            let v = a.into_iter().next().unwrap_or(JsVal::Undef);
            let mut g = sc.borrow_mut();
            if !g.iter().any(|x| same_value_zero(x, &v)) { g.push(v); }
            Ok(this)
        }),
        "has" => nf(move |_, _, a| { let v = a.first().unwrap_or(&JsVal::Undef); Ok(JsVal::Bool(sc.borrow().iter().any(|x| same_value_zero(x, v)))) }),
        "delete" => nf(move |_, _, a| { let v = a.first().unwrap_or(&JsVal::Undef); let mut g = sc.borrow_mut(); let b = g.len(); g.retain(|x| !same_value_zero(x, v)); Ok(JsVal::Bool(g.len() != b)) }),
        "clear" => nf(move |_, _, _| { sc.borrow_mut().clear(); Ok(JsVal::Undef) }),
        "values" | "keys" => nf(move |_, _, _| Ok(JsVal::Arr(Rc::new(RefCell::new(sc.borrow().clone()))))),
        "forEach" => nf(move |c, _, a| { let Some(cb) = a.first() else { return Ok(JsVal::Undef) }; for v in sc.borrow().clone() { call_val(c, cb, JsVal::Undef, vec![v.clone(), v])?; } Ok(JsVal::Undef) }),
        _ => JsVal::Undef,
    })
}

fn arr_get_prop(arr: &Rc<RefCell<Vec<JsVal>>>, prop: &str) -> Result<JsVal, JsErr> {
    if let Ok(idx) = prop.parse::<usize>() { return Ok(arr.borrow().get(idx).cloned().unwrap_or(JsVal::Undef)); }
    let a = arr.clone();
    Ok(match prop {
        "length" => JsVal::Num(arr.borrow().len() as f64),
        "push" => nf(move |_, _, args| { let mut g = a.borrow_mut(); g.extend(args); Ok(JsVal::Num(g.len() as f64)) }),
        "pop" => nf(move |_, _, _| Ok(a.borrow_mut().pop().unwrap_or(JsVal::Undef))),
        "shift" => nf(move |_, _, _| { let mut g = a.borrow_mut(); Ok(if g.is_empty() { JsVal::Undef } else { g.remove(0) }) }),
        "unshift" => nf(move |_, _, args| { let mut g = a.borrow_mut(); for (i, v) in args.into_iter().enumerate() { g.insert(i, v); } Ok(JsVal::Num(g.len() as f64)) }),
        "join" => nf(move |_, _, args| {
            let sep = args.first().filter(|v| !matches!(v, JsVal::Undef)).map(JsVal::to_str_val).unwrap_or_else(|| ",".into());
            let out = a.borrow().iter().map(|v| match v {
                JsVal::Null | JsVal::Undef => String::new(),
                x => x.to_str_val(),
            }).collect::<Vec<_>>().join(&sep);
            Ok(JsVal::Str(out))
        }),
        "includes" => nf(move |_, _, args| { let needle = args.first().unwrap_or(&JsVal::Undef); Ok(JsVal::Bool(a.borrow().iter().any(|x| same_value_zero(x, needle)))) }),
        "indexOf" => nf(move |_, _, args| { let needle = args.first().unwrap_or(&JsVal::Undef); Ok(JsVal::Num(a.borrow().iter().position(|x| strict_eq(x, needle)).map(|i| i as f64).unwrap_or(-1.0))) }),
        "slice" => nf(move |_, _, args| {
            let g = a.borrow(); let len = g.len() as i64;
            let s = norm_idx(args.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), len);
            let e = norm_idx(args.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(len, |v| v.to_num() as i64), len);
            Ok(JsVal::Arr(Rc::new(RefCell::new(if e > s { g[s..e].to_vec() } else { Vec::new() }))))
        }),
        "concat" => nf(move |_, _, args| {
            let mut out = a.borrow().clone();
            for x in args { if let JsVal::Arr(oa) = x { out.extend(oa.borrow().clone()); } else { out.push(x); } }
            Ok(JsVal::Arr(Rc::new(RefCell::new(out))))
        }),
        "reverse" => nf(move |_, this, _| { a.borrow_mut().reverse(); Ok(this) }),
        "flat" => nf(move |_, _, _| {
            let mut out = Vec::new();
            for x in a.borrow().iter() { if let JsVal::Arr(inner) = x { out.extend(inner.borrow().clone()); } else { out.push(x.clone()); } }
            Ok(JsVal::Arr(Rc::new(RefCell::new(out))))
        }),
        "at" => nf(move |_, _, args| {
            let g = a.borrow(); let i = args.first().map_or(0, |v| v.to_num() as i64);
            let idx = if i < 0 { g.len() as i64 + i } else { i };
            Ok(if idx >= 0 { g.get(idx as usize).cloned().unwrap_or(JsVal::Undef) } else { JsVal::Undef })
        }),
        "splice" => nf(move |_, _, args| {
            let mut g = a.borrow_mut(); let len = g.len() as i64;
            let s = norm_idx(args.first().map_or(0, |v| v.to_num() as i64), len);
            let dc = args.get(1).map_or(g.len() - s, |v| v.to_num().max(0.0) as usize).min(g.len() - s);
            let mut removed: Vec<JsVal> = g.drain(s..s + dc).collect();
            for (i, item) in args.into_iter().skip(2).enumerate() { g.insert(s + i, item); }
            Ok(JsVal::Arr(Rc::new(RefCell::new(std::mem::take(&mut removed)))))
        }),
        "forEach" => nf(move |c, _, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Undef) };
            for (i, v) in a.borrow().clone().into_iter().enumerate() { call_val(c, cb, JsVal::Undef, vec![v, JsVal::Num(i as f64)])?; }
            Ok(JsVal::Undef)
        }),
        "map" => nf(move |c, _, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Arr(Rc::new(RefCell::new(Vec::new())))) };
            let mut out = Vec::new();
            for (i, v) in a.borrow().clone().into_iter().enumerate() { out.push(call_val(c, cb, JsVal::Undef, vec![v, JsVal::Num(i as f64)])?); }
            Ok(JsVal::Arr(Rc::new(RefCell::new(out))))
        }),
        "filter" => nf(move |c, _, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Arr(Rc::new(RefCell::new(Vec::new())))) };
            let mut out = Vec::new();
            for (i, v) in a.borrow().clone().into_iter().enumerate() {
                if call_val(c, cb, JsVal::Undef, vec![v.clone(), JsVal::Num(i as f64)])?.is_truthy() { out.push(v); }
            }
            Ok(JsVal::Arr(Rc::new(RefCell::new(out))))
        }),
        "find" => nf(move |c, _, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Undef) };
            for (i, v) in a.borrow().clone().into_iter().enumerate() {
                if call_val(c, cb, JsVal::Undef, vec![v.clone(), JsVal::Num(i as f64)])?.is_truthy() { return Ok(v); }
            }
            Ok(JsVal::Undef)
        }),
        "findIndex" => nf(move |c, _, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Num(-1.0)) };
            for (i, v) in a.borrow().clone().into_iter().enumerate() {
                if call_val(c, cb, JsVal::Undef, vec![v, JsVal::Num(i as f64)])?.is_truthy() { return Ok(JsVal::Num(i as f64)); }
            }
            Ok(JsVal::Num(-1.0))
        }),
        "some" => nf(move |c, _, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Bool(false)) };
            for (i, v) in a.borrow().clone().into_iter().enumerate() {
                if call_val(c, cb, JsVal::Undef, vec![v, JsVal::Num(i as f64)])?.is_truthy() { return Ok(JsVal::Bool(true)); }
            }
            Ok(JsVal::Bool(false))
        }),
        "every" => nf(move |c, _, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Bool(true)) };
            for (i, v) in a.borrow().clone().into_iter().enumerate() {
                if !call_val(c, cb, JsVal::Undef, vec![v, JsVal::Num(i as f64)])?.is_truthy() { return Ok(JsVal::Bool(false)); }
            }
            Ok(JsVal::Bool(true))
        }),
        "reduce" => nf(move |c, _, args| {
            let Some(cb) = args.first() else { return Ok(JsVal::Undef) };
            let items = a.borrow().clone();
            let (mut acc, start) = if let Some(init) = args.get(1) { (init.clone(), 0) } else if !items.is_empty() { (items[0].clone(), 1) } else { return Ok(JsVal::Undef) };
            for (i, v) in items.into_iter().enumerate().skip(start) { acc = call_val(c, cb, JsVal::Undef, vec![acc, v, JsVal::Num(i as f64)])?; }
            Ok(acc)
        }),
        "sort" => nf(move |c, this, args| {
            let mut items = a.borrow().clone();
            if let Some(cmp) = args.first().filter(|v| matches!(v, JsVal::Func(_))) {
                let n = items.len();
                for i in 0..n {
                    for j in i + 1..n {
                        if call_val(c, cmp, JsVal::Undef, vec![items[i].clone(), items[j].clone()])?.to_num() > 0.0 { items.swap(i, j); }
                    }
                }
            } else {
                items.sort_by_key(JsVal::to_str_val);
            }
            *a.borrow_mut() = items;
            Ok(this)
        }),
        _ => JsVal::Undef,
    })
}

fn norm_idx(i: i64, len: i64) -> usize {
    if i < 0 { (len + i).max(0) as usize } else { i.min(len) as usize }
}

fn str_get_prop(s: &str, prop: &str) -> Result<JsVal, JsErr> {
    if let Ok(idx) = prop.parse::<usize>() {
        return Ok(s.chars().nth(idx).map(|c| JsVal::Str(c.to_string())).unwrap_or(JsVal::Undef));
    }
    let owned = s.to_string();
    Ok(match prop {
        "length" => JsVal::Num(s.chars().count() as f64),
        "toUpperCase" => nf(move |_, _, _| Ok(JsVal::Str(owned.to_uppercase()))),
        "toLowerCase" => nf(move |_, _, _| Ok(JsVal::Str(owned.to_lowercase()))),
        "trim" => nf(move |_, _, _| Ok(JsVal::Str(owned.trim().to_string()))),
        "trimStart" => nf(move |_, _, _| Ok(JsVal::Str(owned.trim_start().to_string()))),
        "trimEnd" => nf(move |_, _, _| Ok(JsVal::Str(owned.trim_end().to_string()))),
        "includes" => nf(move |_, _, a| Ok(JsVal::Bool(owned.contains(&a.first().map(JsVal::to_str_val).unwrap_or_default())))),
        "startsWith" => nf(move |_, _, a| Ok(JsVal::Bool(owned.starts_with(&a.first().map(JsVal::to_str_val).unwrap_or_default())))),
        "endsWith" => nf(move |_, _, a| Ok(JsVal::Bool(owned.ends_with(&a.first().map(JsVal::to_str_val).unwrap_or_default())))),
        "indexOf" => nf(move |_, _, a| {
            let n = a.first().map(JsVal::to_str_val).unwrap_or_default();
            Ok(JsVal::Num(owned.find(&n).map(|b| owned[..b].chars().count() as f64).unwrap_or(-1.0)))
        }),
        "lastIndexOf" => nf(move |_, _, a| {
            let n = a.first().map(JsVal::to_str_val).unwrap_or_default();
            Ok(JsVal::Num(owned.rfind(&n).map(|b| owned[..b].chars().count() as f64).unwrap_or(-1.0)))
        }),
        "slice" => nf(move |_, _, a| {
            let chars: Vec<char> = owned.chars().collect();
            let len = chars.len() as i64;
            let st = norm_idx(a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num() as i64), len);
            let en = norm_idx(a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(len, |v| v.to_num() as i64), len);
            Ok(JsVal::Str(if en > st { chars[st..en].iter().collect() } else { String::new() }))
        }),
        "substring" => nf(move |_, _, a| {
            let chars: Vec<char> = owned.chars().collect();
            let len = chars.len();
            let s1 = a.first().filter(|v| !matches!(v, JsVal::Undef)).map_or(0, |v| v.to_num().max(0.0) as usize).min(len);
            let s2 = a.get(1).filter(|v| !matches!(v, JsVal::Undef)).map_or(len, |v| v.to_num().max(0.0) as usize).min(len);
            let (st, en) = if s1 > s2 { (s2, s1) } else { (s1, s2) };
            Ok(JsVal::Str(chars[st..en].iter().collect()))
        }),
        "charAt" => nf(move |_, _, a| {
            let i = a.first().map_or(0, |v| v.to_num().max(0.0) as usize);
            Ok(JsVal::Str(owned.chars().nth(i).map(|c| c.to_string()).unwrap_or_default()))
        }),
        "repeat" => nf(move |_, _, a| Ok(JsVal::Str(owned.repeat(a.first().map_or(0, |v| v.to_num().max(0.0) as usize).min(1000))))),
        "match" => nf(move |_, _, a| {
            let re = match a.first() {
                Some(JsVal::RegExp(r)) => r.borrow().inner.clone(),
                Some(v) => JsRegex::compile(&v.to_str_val(), RegexFlags::default()).map_err(|e| JsErr::Throw(make_error_obj("SyntaxError", &e)))?,
                None => return Ok(JsVal::Null),
            };
            if re.flags.global {
                let all = re.find_all(&owned).map_err(|e| JsErr::Throw(make_error_obj("Error", &e)))?;
                if all.is_empty() { return Ok(JsVal::Null); }
                Ok(JsVal::Arr(Rc::new(RefCell::new(all.into_iter().map(|m| JsVal::Str(m.groups[0].clone().unwrap_or_default())).collect()))))
            } else {
                match re.exec_at(&owned, 0).map_err(|e| JsErr::Throw(make_error_obj("Error", &e)))? {
                    Some(m) => Ok(JsVal::Arr(Rc::new(RefCell::new(m.groups.into_iter().map(|g| g.map(JsVal::Str).unwrap_or(JsVal::Undef)).collect())))),
                    None => Ok(JsVal::Null),
                }
            }
        }),
        "search" => nf(move |_, _, a| {
            let re = match a.first() {
                Some(JsVal::RegExp(r)) => r.borrow().inner.clone(),
                Some(v) => JsRegex::compile(&v.to_str_val(), RegexFlags::default()).map_err(|e| JsErr::Throw(make_error_obj("SyntaxError", &e)))?,
                None => return Ok(JsVal::Num(0.0)),
            };
            Ok(JsVal::Num(re.exec_at(&owned, 0).ok().flatten().map(|m| m.start as f64).unwrap_or(-1.0)))
        }),
        "replace" | "replaceAll" => {
            let is_all_method = prop == "replaceAll";
            nf(move |c, _, a| {
                let Some(pat) = a.first() else { return Ok(JsVal::Str(owned.clone())) };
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
                    }).map_err(|e| JsErr::Throw(make_error_obj("Error", &e)))?;
                    if let Some(e) = err_opt { return Err(e); }
                    return Ok(JsVal::Str(out));
                }
                let needle = pat.to_str_val();
                let rep_s = if let JsVal::Func(_) = &repl {
                    call_val(c, &repl, JsVal::Undef, vec![JsVal::Str(needle.clone())])?.to_str_val()
                } else { repl.to_str_val() };
                Ok(JsVal::Str(if is_all_method { owned.replace(&needle, &rep_s) } else { owned.replacen(&needle, &rep_s, 1) }))
            })
        }
        "split" => nf(move |_, _, a| {
            let limit = a.get(1).map(|v| v.to_num().max(0.0) as usize);
            match a.first() {
                Some(JsVal::RegExp(r)) => {
                    let re = r.borrow().inner.clone();
                    let parts = re.split(&owned, limit).map_err(|e| JsErr::Throw(make_error_obj("Error", &e)))?;
                    Ok(JsVal::Arr(Rc::new(RefCell::new(parts.into_iter().map(|p| p.map(JsVal::Str).unwrap_or(JsVal::Undef)).collect()))))
                }
                Some(v) => {
                    let sep = v.to_str_val();
                    let mut parts: Vec<JsVal> = if sep.is_empty() { owned.chars().map(|ch| JsVal::Str(ch.to_string())).collect() } else { owned.split(&sep).map(|p| JsVal::Str(p.to_string())).collect() };
                    if let Some(l) = limit { parts.truncate(l); }
                    Ok(JsVal::Arr(Rc::new(RefCell::new(parts))))
                }
                None => Ok(JsVal::Arr(Rc::new(RefCell::new(vec![JsVal::Str(owned.clone())])))),
            }
        }),
        _ => JsVal::Undef,
    })
}

fn node_get_prop(ctx: &JsCtx, id: NodeId, prop: &str) -> Result<JsVal, JsErr> {
    let doc = ctx.doc.as_ref().ok_or("no document")?;
    Ok(match prop {
        "textContent" | "innerText" => JsVal::Str(doc.borrow().text_content(id)),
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
                NodeKind::Fragment => 11,
                NodeKind::Element(_) => 1,
                NodeKind::Text(_) => 3,
                NodeKind::Comment(_) => 8,
            }).unwrap_or(0);
            JsVal::Num(nt as f64)
        }
        "nodeName" => {
            let nn = doc.borrow().nodes.get(id.0).map(|n| match &n.kind {
                NodeKind::Document => "#document".to_string(),
                NodeKind::Fragment => "#document-fragment".to_string(),
                NodeKind::Element(e) => e.tag.to_ascii_uppercase(),
                NodeKind::Text(_) => "#text".to_string(),
                NodeKind::Comment(_) => "#comment".to_string(),
            }).unwrap_or_default();
            JsVal::Str(nn)
        }
        "parentNode" | "parentElement" => doc.borrow().parent_of(id).map(JsVal::Node).unwrap_or(JsVal::Null),
        "children" => JsVal::Arr(Rc::new(RefCell::new(doc.borrow().element_children_of(id).into_iter().map(JsVal::Node).collect()))),
        "childNodes" => JsVal::Arr(Rc::new(RefCell::new(doc.borrow().children_of(id).into_iter().map(JsVal::Node).collect()))),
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
                if let Some(d) = &c.doc { d.borrow_mut().set_attr(id, &k.to_str_val(), &v.to_str_val()); }
            }
            Ok(JsVal::Undef)
        }),
        "removeAttribute" => nf(move |c, _, a| {
            if let Some(k) = a.first() {
                if let Some(d) = &c.doc { d.borrow_mut().remove_attr(id, &k.to_str_val()); }
            }
            Ok(JsVal::Undef)
        }),
        "appendChild" => nf(move |c, _, a| {
            if let Some(JsVal::Node(ch)) = a.first() { if let Some(d) = &c.doc { d.borrow_mut().append_child(id, *ch); } return Ok(JsVal::Node(*ch)); }
            Ok(JsVal::Undef)
        }),
        "insertBefore" => nf(move |c, _, a| {
            if let Some(JsVal::Node(nc)) = a.first() {
                let ref_n = match a.get(1) { Some(JsVal::Node(r)) => Some(*r), _ => None };
                if let Some(d) = &c.doc { d.borrow_mut().insert_before(id, *nc, ref_n); }
                return Ok(JsVal::Node(*nc));
            }
            Ok(JsVal::Undef)
        }),
        "replaceChild" => nf(move |c, _, a| {
            if let (Some(JsVal::Node(nc)), Some(JsVal::Node(oc))) = (a.first(), a.get(1)) {
                if let Some(d) = &c.doc { d.borrow_mut().replace_child(id, *nc, *oc); }
                return Ok(JsVal::Node(*oc));
            }
            Ok(JsVal::Undef)
        }),
        "removeChild" => nf(move |c, _, a| {
            if let Some(JsVal::Node(ch)) = a.first() { if let Some(d) = &c.doc { d.borrow_mut().remove_node(*ch); } return Ok(JsVal::Node(*ch)); }
            Ok(JsVal::Undef)
        }),
        "remove" => nf(move |c, _, _| { if let Some(d) = &c.doc { d.borrow_mut().remove_node(id); } Ok(JsVal::Undef) }),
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
            Ok(JsVal::Arr(Rc::new(RefCell::new(list))))
        }),
        "addEventListener" => nf(move |c, _, a| {
            if let (Some(ev), Some(cb)) = (a.first(), a.get(1)) { c.listeners.entry((id, ev.to_str_val())).or_default().push(cb.clone()); }
            Ok(JsVal::Undef)
        }),
        "click" => nf(move |c, _, _| {
            let cbs = c.listeners.get(&(id, "click".into())).cloned().unwrap_or_default();
            for cb in cbs { let _ = call_val(c, &cb, JsVal::Node(id), Vec::new()); }
            Ok(JsVal::Undef)
        }),
        "style" => {
            let st_o = make_obj();
            {
                let mut sp = st_o.borrow_mut();
                sp.props.insert("__madify_style_node".into(), JsVal::Num(id.0 as f64));
                if let Some(raw) = doc.borrow().get_attr(id, "style") {
                    for decl in crate::web::css::parse_decls(raw) {
                        sp.props.insert(kebab_to_camel(&decl.prop), JsVal::Str(decl.val));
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
                let key = kebab_to_camel(&a.first().map(JsVal::to_str_val).unwrap_or_default());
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
                let key = kebab_to_camel(&a.first().map(JsVal::to_str_val).unwrap_or_default());
                let v = o.borrow().props.get(&key).filter(|v| !matches!(v, JsVal::Func(_))).map(JsVal::to_str_val).unwrap_or_default();
                Ok(JsVal::Str(v))
            }));
            sp.props.insert("removeProperty".into(), nf(move |c, _, a| {
                let Some(o) = w3.upgrade() else { return Ok(JsVal::Str(String::new())) };
                let key = kebab_to_camel(&a.first().map(JsVal::to_str_val).unwrap_or_default());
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
                        g.props.insert(kebab_to_camel(&decl.prop), JsVal::Str(decl.val));
                    }
                }
                sync_style_attr(c, id, &o);
                Ok(JsVal::Undef)
            }))));
            drop(sp);
            JsVal::Obj(st_o)
        }
        "dataset" => {
            let ds = make_obj();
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
        "classList" => {
            let cl = make_obj();
            cl.borrow_mut().props.insert("add".into(), nf(move |c, _, a| { if let Some(d) = &c.doc { for x in a { d.borrow_mut().add_class(id, &x.to_str_val()); } } Ok(JsVal::Undef) }));
            cl.borrow_mut().props.insert("remove".into(), nf(move |c, _, a| { if let Some(d) = &c.doc { for x in a { d.borrow_mut().remove_class(id, &x.to_str_val()); } } Ok(JsVal::Undef) }));
            cl.borrow_mut().props.insert("toggle".into(), nf(move |c, _, a| {
                let Some(cls) = a.first() else { return Ok(JsVal::Bool(false)) };
                Ok(JsVal::Bool(c.doc.as_ref().is_some_and(|d| d.borrow_mut().toggle_class(id, &cls.to_str_val()))))
            }));
            cl.borrow_mut().props.insert("contains".into(), nf(move |c, _, a| {
                let Some(cls) = a.first() else { return Ok(JsVal::Bool(false)) };
                Ok(JsVal::Bool(c.doc.as_ref().is_some_and(|d| d.borrow().has_class(id, &cls.to_str_val()))))
            }));
            JsVal::Obj(cl)
        }
        _ => ctx.node_expandos.get(&id).and_then(|m| m.get(prop)).cloned().unwrap_or(JsVal::Undef),
    })
}

fn sync_style_attr(ctx: &JsCtx, id: NodeId, st_o: &Rc<RefCell<JsObject>>) {
    let Some(d) = &ctx.doc else { return };
    let css_str: String = st_o
        .borrow()
        .props
        .iter()
        .filter(|(k, v)| !k.starts_with("__madify_") && !matches!(v, JsVal::Func(_)))
        .map(|(k, v)| format!("{}:{};", camel_to_kebab(k), v.to_str_val()))
        .collect();
    if css_str.is_empty() {
        d.borrow_mut().remove_attr(id, "style");
    } else {
        d.borrow_mut().set_attr(id, "style", &css_str);
    }
}

fn set_prop(ctx: &mut JsCtx, target: &JsVal, prop: &str, val: JsVal) -> Result<(), JsErr> {
    match target {
        JsVal::Obj(o) => {
            let (is_doc, is_global, style_node, dataset_node, setter) = {
                let g = o.borrow();
                (
                    g.props.contains_key("__madify_doc"),
                    g.props.contains_key("__madify_global"),
                    g.props.get("__madify_style_node").map(|v| v.to_num() as usize),
                    g.props.get("__madify_dataset_node").map(|v| v.to_num() as usize),
                    g.setters.get(prop).cloned(),
                )
            };
            if let Some(st) = setter {
                let _ = call_val(ctx, &JsVal::Func(st), target.clone(), vec![val])?;
                return Ok(());
            }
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
                g.buffer.clone().zip(g.byte_view)
            };
            if let Some((buf, (off, len))) = view {
                if let Ok(idx) = prop.parse::<usize>() {
                    if idx < len {
                        if let Some(slot) = buf.borrow_mut().get_mut(off + idx) {
                            *slot = to_u8_wrap(&val);
                        }
                    }
                    return Ok(());
                }
            }
            o.borrow_mut().props.insert(prop.to_string(), val);
            Ok(())
        }
        JsVal::Node(id) => {
            match prop {
                "textContent" | "innerText" => { if let Some(d) = &ctx.doc { d.borrow_mut().set_text_content(*id, &val.to_str_val()); } }
                "innerHTML" => { if let Some(d) = &ctx.doc { d.borrow_mut().set_inner_html(*id, &val.to_str_val()); } }
                "value" => { if let Some(d) = &ctx.doc { if let Some(e) = d.borrow_mut().elem_mut(*id) { e.value = val.to_str_val(); } } }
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
                    if let Some(d) = &ctx.doc { d.borrow_mut().set_attr(*id, prop, &val.to_str_val()); }
                }
                "className" => { if let Some(d) = &ctx.doc { d.borrow_mut().set_attr(*id, "class", &val.to_str_val()); } }
                _ => { ctx.node_expandos.entry(*id).or_default().insert(prop.to_string(), val); }
            }
            Ok(())
        }
        JsVal::Arr(a) => {
            if prop == "length" {
                let n = val.to_num();
                if n.is_finite() && n >= 0.0 && n.fract() == 0.0 {
                    let new_len = n as usize;
                    let mut g = a.borrow_mut();
                    if new_len < g.len() { g.truncate(new_len); }
                    else if new_len > g.len() { g.resize(new_len, JsVal::Undef); }
                }
                return Ok(());
            }
            if let Ok(idx) = prop.parse::<usize>() {
                let mut g = a.borrow_mut();
                if idx >= g.len() { g.resize(idx + 1, JsVal::Undef); }
                g[idx] = val;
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
        assert!(ext_js.ctx.out_ext_msgs.iter().any(|m| matches!(m, OutExtMsg::PortMessage { port_id: pid, from_bg: true, .. } if *pid == port_id)));
        ext_js.dispatch_port_message(port_id, &json!({ "k": "pong" }));
        ext_js.dispatch_port_disconnect(port_id);
        assert_eq!(ext_js.eval("portMsgs.join(',') + '|' + portClosed").unwrap().to_str_val(), "pong|true");

        let mut bg2 = JsEngine::new(None, "chrome-extension://ext_p2/bg.js", Some(rt), Some("ext_p2"));
        bg2.eval("let gotPort = ''; chrome.runtime.onConnect.addListener(p => { gotPort = p.name; p.onMessage.addListener(m => { gotPort += ':' + m.x; }); });").unwrap();
        bg2.dispatch_port_connect("ext_p2", 9001, "from-tab", &json!({ "tab": { "id": 1 } }));
        bg2.dispatch_port_message(9001, &json!({ "x": 7 }));
        assert_eq!(bg2.eval("gotPort").unwrap().to_str_val(), "from-tab:7");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
