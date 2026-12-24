use crate::web::dom::{Document, NodeId};
use crate::web::ext_runtime::{ExtRuntime, HostCmd};
use crate::web::url::{b64_decode, b64_encode, encode_uri_component, percent_decode};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

const MAX_STEPS: usize = 250_000;
const MAX_DEPTH: usize = 96;

#[derive(Clone)]
pub enum JsVal {
    Undef,
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Rc<RefCell<Vec<JsVal>>>),
    Obj(Rc<RefCell<HashMap<String, JsVal>>>),
    Func(Rc<JsFunc>),
    Node(NodeId),
}

pub enum JsFunc {
    User {
        params: Vec<String>,
        body: Vec<Stmt>,
        env: EnvRef,
    },
    Native(Rc<dyn Fn(&mut JsCtx, JsVal, Vec<JsVal>) -> Result<JsVal, String>>),
}

impl JsVal {
    pub fn truthy(&self) -> bool {
        match self {
            JsVal::Undef | JsVal::Null => false,
            JsVal::Bool(b) => *b,
            JsVal::Num(n) => *n != 0.0 && !n.is_nan(),
            JsVal::Str(s) => !s.is_empty(),
            _ => true,
        }
    }

    pub fn to_str_val(&self) -> String {
        match self {
            JsVal::Undef => "undefined".into(),
            JsVal::Null => "null".into(),
            JsVal::Bool(b) => b.to_string(),
            JsVal::Num(n) => {
                if n.is_nan() {
                    "NaN".into()
                } else if n.fract() == 0.0 && n.abs() < 1e15 {
                    format!("{}", *n as i64)
                } else {
                    n.to_string()
                }
            }
            JsVal::Str(s) => s.clone(),
            JsVal::Arr(a) => a.borrow().iter().map(JsVal::to_str_val).collect::<Vec<_>>().join(","),
            JsVal::Obj(_) => "[object Object]".into(),
            JsVal::Func(_) => "[Function]".into(),
            JsVal::Node(id) => format!("[Node {}]", id.0),
        }
    }

    pub fn to_num(&self) -> f64 {
        match self {
            JsVal::Num(n) => *n,
            JsVal::Bool(true) => 1.0,
            JsVal::Bool(false) | JsVal::Null => 0.0,
            JsVal::Str(s) => {
                let t = s.trim();
                if t.is_empty() { 0.0 } else { t.parse::<f64>().unwrap_or(f64::NAN) }
            }
            _ => f64::NAN,
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            JsVal::Undef | JsVal::Null | JsVal::Func(_) | JsVal::Node(_) => Value::Null,
            JsVal::Bool(b) => Value::Bool(*b),
            JsVal::Num(n) => serde_json::Number::from_f64(*n).map_or(Value::Null, Value::Number),
            JsVal::Str(s) => Value::String(s.clone()),
            JsVal::Arr(a) => Value::Array(a.borrow().iter().map(JsVal::to_json).collect()),
            JsVal::Obj(o) => Value::Object(
                o.borrow()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.to_json()))
                    .collect(),
            ),
        }
    }

    pub fn from_json(v: &Value) -> Self {
        match v {
            Value::Null => JsVal::Null,
            Value::Bool(b) => JsVal::Bool(*b),
            Value::Number(n) => JsVal::Num(n.as_f64().unwrap_or(0.0)),
            Value::String(s) => JsVal::Str(s.clone()),
            Value::Array(arr) => JsVal::Arr(Rc::new(RefCell::new(arr.iter().map(JsVal::from_json).collect()))),
            Value::Object(map) => JsVal::Obj(Rc::new(RefCell::new(
                map.iter().map(|(k, val)| (k.clone(), JsVal::from_json(val))).collect(),
            ))),
        }
    }

    fn obj(entries: Vec<(&str, JsVal)>) -> Self {
        let mut m = HashMap::new();
        for (k, v) in entries {
            m.insert(k.to_string(), v);
        }
        JsVal::Obj(Rc::new(RefCell::new(m)))
    }

    fn native(f: impl Fn(&mut JsCtx, JsVal, Vec<JsVal>) -> Result<JsVal, String> + 'static) -> Self {
        JsVal::Func(Rc::new(JsFunc::Native(Rc::new(f))))
    }
}

type EnvRef = Rc<RefCell<Scope>>;

pub struct Scope {
    vars: HashMap<String, JsVal>,
    parent: Option<EnvRef>,
}

impl Scope {
    fn new(parent: Option<EnvRef>) -> EnvRef {
        Rc::new(RefCell::new(Self { vars: HashMap::new(), parent }))
    }

    fn get(scope: &EnvRef, name: &str) -> JsVal {
        let mut cur = Some(scope.clone());
        while let Some(s) = cur {
            if let Some(v) = s.borrow().vars.get(name) {
                return v.clone();
            }
            cur = s.borrow().parent.clone();
        }
        JsVal::Undef
    }

    fn set(scope: &EnvRef, name: &str, val: JsVal) {
        let mut cur = Some(scope.clone());
        while let Some(s) = cur {
            let has = s.borrow().vars.contains_key(name);
            if has {
                s.borrow_mut().vars.insert(name.to_string(), val);
                return;
            }
            cur = s.borrow().parent.clone();
        }
        scope.borrow_mut().vars.insert(name.to_string(), val);
    }

    fn define(scope: &EnvRef, name: &str, val: JsVal) {
        scope.borrow_mut().vars.insert(name.to_string(), val);
    }
}

pub struct JsCtx {
    pub doc: Option<Rc<RefCell<Document>>>,
    pub page_url: String,
    pub host_cmds: Vec<HostCmd>,
    pub logs: Vec<String>,
    pub nav_request: Option<String>,
    pub listeners: HashMap<(NodeId, String), Vec<JsVal>>,
    steps: usize,
    depth: usize,
}

impl JsCtx {
    fn step(&mut self) -> Result<(), String> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return Err("JavaScript step limit exceeded".into());
        }
        Ok(())
    }

    fn emit_host(&mut self, cmd: HostCmd) {
        self.host_cmds.push(cmd);
    }
}

pub struct JsEngine {
    pub global: EnvRef,
    pub ctx: JsCtx,
}

impl JsEngine {
    pub fn new(doc: Option<Rc<RefCell<Document>>>, page_url: &str, ext: Option<Arc<ExtRuntime>>, ext_id: Option<&str>) -> Self {
        let global = Scope::new(None);
        let ctx = JsCtx {
            doc,
            page_url: page_url.to_string(),
            host_cmds: Vec::new(),
            logs: Vec::new(),
            nav_request: None,
            listeners: HashMap::new(),
            steps: 0,
            depth: 0,
        };
        let eng = Self { global, ctx };
        eng.install_builtins();
        if let (Some(rt), Some(id)) = (ext, ext_id) {
            eng.install_chrome_api(rt, id);
        }
        eng
    }

    pub fn eval(&mut self, source: &str) -> Result<JsVal, String> {
        self.ctx.steps = 0;
        let tokens = lex(source)?;
        let stmts = Parser::new(tokens).parse_program()?;
        match exec_block(&mut self.ctx, &self.global, &stmts)? {
            Flow::Return(v) | Flow::None(v) => Ok(v),
            Flow::Break | Flow::Continue => Ok(JsVal::Undef),
        }
    }

    pub fn dispatch_event(&mut self, node: NodeId, event: &str) {
        let handlers = self.ctx.listeners.get(&(node, event.to_string())).cloned().unwrap_or_default();
        for h in handlers {
            let ev = JsVal::obj(vec![
                ("type", JsVal::Str(event.to_string())),
                ("target", JsVal::Node(node)),
                ("preventDefault", JsVal::native(|_, _, _| Ok(JsVal::Undef))),
                ("stopPropagation", JsVal::native(|_, _, _| Ok(JsVal::Undef))),
            ]);
            let _ = call_val(&mut self.ctx, &h, JsVal::Node(node), vec![ev]);
        }
    }

    fn install_builtins(&self) {
        let g = &self.global;
        Scope::define(g, "undefined", JsVal::Undef);
        Scope::define(g, "NaN", JsVal::Num(f64::NAN));
        Scope::define(g, "Infinity", JsVal::Num(f64::INFINITY));
        Scope::define(g, "globalThis", JsVal::obj(vec![]));
        Scope::define(g, "window", JsVal::obj(vec![]));

        let console = JsVal::obj(vec![
            ("log", JsVal::native(|ctx, _, args| { ctx.logs.push(args.iter().map(JsVal::to_str_val).collect::<Vec<_>>().join(" ")); Ok(JsVal::Undef) })),
            ("warn", JsVal::native(|ctx, _, args| { ctx.logs.push(args.iter().map(JsVal::to_str_val).collect::<Vec<_>>().join(" ")); Ok(JsVal::Undef) })),
            ("error", JsVal::native(|ctx, _, args| { ctx.logs.push(args.iter().map(JsVal::to_str_val).collect::<Vec<_>>().join(" ")); Ok(JsVal::Undef) })),
        ]);
        Scope::define(g, "console", console);

        let math = JsVal::obj(vec![
            ("PI", JsVal::Num(std::f64::consts::PI)),
            ("floor", JsVal::native(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).floor())))),
            ("ceil", JsVal::native(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).ceil())))),
            ("round", JsVal::native(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).round())))),
            ("abs", JsVal::native(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).abs())))),
            ("sqrt", JsVal::native(|_, _, a| Ok(JsVal::Num(a.first().map_or(0.0, JsVal::to_num).sqrt())))),
            ("max", JsVal::native(|_, _, a| Ok(JsVal::Num(a.iter().map(JsVal::to_num).fold(f64::NEG_INFINITY, f64::max))))),
            ("min", JsVal::native(|_, _, a| Ok(JsVal::Num(a.iter().map(JsVal::to_num).fold(f64::INFINITY, f64::min))))),
        ]);
        Scope::define(g, "Math", math);

        let json_obj = JsVal::obj(vec![
            ("parse", JsVal::native(|_, _, a| {
                let s = a.first().map_or("", |v| match v { JsVal::Str(s) => s.as_str(), _ => "" });
                let v: Value = serde_json::from_str(s).map_err(|e| e.to_string())?;
                Ok(JsVal::from_json(&v))
            })),
            ("stringify", JsVal::native(|_, _, a| {
                let v = a.first().cloned().unwrap_or(JsVal::Null).to_json();
                Ok(JsVal::Str(v.to_string()))
            })),
        ]);
        Scope::define(g, "JSON", json_obj);

        Scope::define(g, "parseInt", JsVal::native(|_, _, a| {
            let s = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let radix = a.get(1).map_or(10, |v| v.to_num() as u32).clamp(2, 36);
            Ok(JsVal::Num(i64::from_str_radix(s.trim(), radix).map_or(f64::NAN, |n| n as f64)))
        }));
        Scope::define(g, "parseFloat", JsVal::native(|_, _, a| Ok(JsVal::Num(a.first().map(JsVal::to_num).unwrap_or(f64::NAN)))));
        Scope::define(g, "encodeURIComponent", JsVal::native(|_, _, a| Ok(JsVal::Str(encode_uri_component(&a.first().map(JsVal::to_str_val).unwrap_or_default())))));
        Scope::define(g, "decodeURIComponent", JsVal::native(|_, _, a| Ok(JsVal::Str(percent_decode(&a.first().map(JsVal::to_str_val).unwrap_or_default())))));
        Scope::define(g, "btoa", JsVal::native(|_, _, a| Ok(JsVal::Str(b64_encode(a.first().map(JsVal::to_str_val).unwrap_or_default().as_bytes())))));
        Scope::define(g, "atob", JsVal::native(|_, _, a| {
            let s = a.first().map(JsVal::to_str_val).unwrap_or_default();
            let bytes = b64_decode(&s).ok_or_else(|| "Invalid base64".to_string())?;
            Ok(JsVal::Str(String::from_utf8_lossy(&bytes).into_owned()))
        }));
        Scope::define(g, "setTimeout", JsVal::native(|ctx, _, a| {
            if let Some(f) = a.first().cloned() {
                let _ = call_val(ctx, &f, JsVal::Undef, Vec::new());
            }
            Ok(JsVal::Num(1.0))
        }));
        Scope::define(g, "clearTimeout", JsVal::native(|_, _, _| Ok(JsVal::Undef)));
        Scope::define(g, "Promise", JsVal::obj(vec![
            ("resolve", JsVal::native(|_, _, a| Ok(make_promise(Ok(a.into_iter().next().unwrap_or(JsVal::Undef)))))),
            ("reject", JsVal::native(|_, _, a| Ok(make_promise(Err(a.into_iter().next().map_or_else(|| "Rejected".into(), |v| v.to_str_val())))))),
        ]));
        Scope::define(g, "location", JsVal::obj(vec![
            ("href", JsVal::Str(self.ctx.page_url.clone())),
            ("assign", JsVal::native(|ctx, _, a| {
                if let Some(u) = a.first() { ctx.nav_request = Some(u.to_str_val()); }
                Ok(JsVal::Undef)
            })),
        ]));
        let document = JsVal::obj(vec![
            ("getElementById", JsVal::native(|ctx, _, a| {
                let Some(doc) = &ctx.doc else { return Ok(JsVal::Null) };
                let id = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(doc.borrow().get_element_by_id(&id).map_or(JsVal::Null, JsVal::Node))
            })),
            ("querySelector", JsVal::native(|ctx, _, a| {
                let Some(doc) = &ctx.doc else { return Ok(JsVal::Null) };
                let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let d = doc.borrow();
                Ok(d.query_selector(d.root, &sel).map_or(JsVal::Null, JsVal::Node))
            })),
            ("querySelectorAll", JsVal::native(|ctx, _, a| {
                let Some(doc) = &ctx.doc else { return Ok(JsVal::Arr(Rc::new(RefCell::new(Vec::new())))) };
                let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let d = doc.borrow();
                Ok(JsVal::Arr(Rc::new(RefCell::new(d.query_selector_all(d.root, &sel).into_iter().map(JsVal::Node).collect()))))
            })),
            ("createElement", JsVal::native(|ctx, _, a| {
                let Some(doc) = &ctx.doc else { return Ok(JsVal::Null) };
                let tag = a.first().map(JsVal::to_str_val).unwrap_or_else(|| "div".into());
                Ok(JsVal::Node(doc.borrow_mut().create_element(&tag, Vec::new())))
            })),
            ("createTextNode", JsVal::native(|ctx, _, a| {
                let Some(doc) = &ctx.doc else { return Ok(JsVal::Null) };
                let t = a.first().map(JsVal::to_str_val).unwrap_or_default();
                Ok(JsVal::Node(doc.borrow_mut().create_text(&t)))
            })),
            ("addEventListener", JsVal::native(|ctx, _, a| {
                if let (Some(ev), Some(cb)) = (a.first(), a.get(1)) {
                    let root = ctx.doc.as_ref().map(|d| d.borrow().root).unwrap_or(NodeId(0));
                    ctx.listeners.entry((root, ev.to_str_val())).or_default().push(cb.clone());
                }
                Ok(JsVal::Undef)
            })),
        ]);
        Scope::define(g, "document", document);
    }

    fn install_chrome_api(&self, rt: Arc<ExtRuntime>, ext_id: &str) {
        let eid = ext_id.to_string();
        let make_rpc = |rt: Arc<ExtRuntime>, eid: String, method: &'static str| {
            JsVal::native(move |ctx, _, mut args| {
                let cb = args.last().filter(|v| matches!(v, JsVal::Func(_))).cloned();
                if cb.is_some() {
                    args.pop();
                }
                let payload = match method {
                    "storage.get" => json!({ "area": "local", "keys": args.first().map(JsVal::to_json) }),
                    "storage.set" => json!({ "area": "local", "items": args.first().map(JsVal::to_json).unwrap_or(json!({})) }),
                    "storage.remove" => json!({ "area": "local", "keys": args.first().map(JsVal::to_json) }),
                    "storage.clear" => json!({ "area": "local" }),
                    _ => args.first().map(JsVal::to_json).unwrap_or(json!({})),
                };
                let mut emitted = Vec::new();
                let res = rt.handle_rpc(&eid, method, payload, &mut |cmd| emitted.push(cmd));
                for cmd in emitted {
                    ctx.emit_host(cmd);
                }
                match res {
                    Ok(v) => {
                        let jv = JsVal::from_json(&v);
                        if let Some(c) = cb {
                            let _ = call_val(ctx, &c, JsVal::Undef, vec![jv.clone()]);
                        }
                        Ok(make_promise(Ok(jv)))
                    }
                    Err(e) => {
                        if let Some(c) = cb {
                            let _ = call_val(ctx, &c, JsVal::Undef, vec![]);
                        }
                        Ok(make_promise(Err(e)))
                    }
                }
            })
        };

        let storage_area = |area: &'static str| {
            let mk = |op: &'static str, rt: Arc<ExtRuntime>, eid: String| {
                JsVal::native(move |ctx, _, mut args| {
                    let cb = args.last().filter(|v| matches!(v, JsVal::Func(_))).cloned();
                    if cb.is_some() { args.pop(); }
                    let payload = match op {
                        "storage.get" => json!({ "area": area, "keys": args.first().map(JsVal::to_json) }),
                        "storage.set" => json!({ "area": area, "items": args.first().map(JsVal::to_json).unwrap_or(json!({})) }),
                        "storage.remove" => json!({ "area": area, "keys": args.first().map(JsVal::to_json) }),
                        _ => json!({ "area": area }),
                    };
                    let mut cmds = Vec::new();
                    let res = rt.handle_rpc(&eid, op, payload, &mut |cmd| cmds.push(cmd));
                    for c in cmds { ctx.emit_host(c); }
                    match res {
                        Ok(v) => {
                            let jv = JsVal::from_json(&v);
                            if let Some(c) = cb { let _ = call_val(ctx, &c, JsVal::Undef, vec![jv.clone()]); }
                            Ok(make_promise(Ok(jv)))
                        }
                        Err(e) => Ok(make_promise(Err(e))),
                    }
                })
            };
            JsVal::obj(vec![
                ("get", mk("storage.get", rt.clone(), eid.clone())),
                ("set", mk("storage.set", rt.clone(), eid.clone())),
                ("remove", mk("storage.remove", rt.clone(), eid.clone())),
                ("clear", mk("storage.clear", rt.clone(), eid.clone())),
            ])
        };

        let rt_m = rt.clone();
        let eid_m = eid.clone();
        let eid_u = eid.clone();
        let rt_i = rt.clone();
        let eid_i = eid.clone();
        let chrome = JsVal::obj(vec![
            ("runtime", JsVal::obj(vec![
                ("id", JsVal::Str(eid.clone())),
                ("getManifest", JsVal::native(move |_, _, _| {
                    let v = rt_m.meta(&eid_m).map(|m| m.manifest).unwrap_or(json!({}));
                    Ok(JsVal::from_json(&v))
                })),
                ("getURL", JsVal::native(move |_, _, a| {
                    let p = a.first().map(JsVal::to_str_val).unwrap_or_default();
                    Ok(JsVal::Str(format!("chrome-extension://{eid_u}/{}", p.trim_start_matches('/'))))
                })),
                ("openOptionsPage", make_rpc(rt.clone(), eid.clone(), "runtime.openOptionsPage")),
            ])),
            ("storage", JsVal::obj(vec![
                ("local", storage_area("local")),
                ("sync", storage_area("sync")),
                ("session", storage_area("session")),
            ])),
            ("tabs", JsVal::obj(vec![
                ("query", make_rpc(rt.clone(), eid.clone(), "tabs.query")),
                ("get", make_rpc(rt.clone(), eid.clone(), "tabs.get")),
                ("getCurrent", make_rpc(rt.clone(), eid.clone(), "tabs.getCurrent")),
                ("create", make_rpc(rt.clone(), eid.clone(), "tabs.create")),
                ("update", make_rpc(rt.clone(), eid.clone(), "tabs.update")),
                ("remove", make_rpc(rt.clone(), eid.clone(), "tabs.remove")),
                ("reload", make_rpc(rt.clone(), eid.clone(), "tabs.reload")),
                ("goBack", make_rpc(rt.clone(), eid.clone(), "tabs.goBack")),
                ("goForward", make_rpc(rt.clone(), eid.clone(), "tabs.goForward")),
            ])),
            ("declarativeNetRequest", JsVal::obj(vec![
                ("getDynamicRules", make_rpc(rt.clone(), eid.clone(), "declarativeNetRequest.getDynamicRules")),
                ("updateDynamicRules", make_rpc(rt.clone(), eid.clone(), "declarativeNetRequest.updateDynamicRules")),
            ])),
            ("action", JsVal::obj(vec![
                ("setBadgeText", make_rpc(rt.clone(), eid.clone(), "action.setBadgeText")),
                ("getBadgeText", make_rpc(rt.clone(), eid.clone(), "action.getBadgeText")),
            ])),
            ("i18n", JsVal::obj(vec![
                ("getMessage", JsVal::native(move |_, _, a| {
                    let key = a.first().map(JsVal::to_str_val).unwrap_or_default();
                    Ok(JsVal::Str(rt_i.i18n_message(&eid_i, &key, &[])))
                })),
                ("getUILanguage", JsVal::native({
                    let rt_l = rt.clone();
                    move |_, _, _| Ok(JsVal::Str(rt_l.locale()))
                })),
            ])),
            ("cookies", JsVal::obj(vec![
                ("get", make_rpc(rt.clone(), eid.clone(), "cookies.get")),
                ("getAll", make_rpc(rt.clone(), eid.clone(), "cookies.getAll")),
                ("set", make_rpc(rt.clone(), eid.clone(), "cookies.set")),
                ("remove", make_rpc(rt.clone(), eid.clone(), "cookies.remove")),
            ])),
            ("downloads", JsVal::obj(vec![
                ("download", make_rpc(rt.clone(), eid.clone(), "downloads.download")),
            ])),
            ("tabCapture", JsVal::obj(vec![
                ("capture", make_rpc(rt.clone(), eid.clone(), "tabCapture.capture")),
                ("getMediaStreamId", make_rpc(rt.clone(), eid.clone(), "tabCapture.getMediaStreamId")),
            ])),
            ("debugger", JsVal::obj(vec![
                ("attach", make_rpc(rt.clone(), eid.clone(), "debugger.attach")),
            ])),
            ("proxy", JsVal::obj(vec![
                ("settings", JsVal::obj(vec![("set", make_rpc(rt.clone(), eid.clone(), "proxy.settings.set"))])),
            ])),
            ("nativeMessaging", JsVal::obj(vec![
                ("connectNative", make_rpc(rt, eid, "nativeMessaging.connectNative")),
            ])),
        ]);
        Scope::define(&self.global, "chrome", chrome.clone());
        Scope::define(&self.global, "browser", chrome);
    }
}

fn make_promise(res: Result<JsVal, String>) -> JsVal {
    let ok = res.clone();
    let er = res.clone();
    let p_obj = JsVal::obj(vec![
        ("then", JsVal::native(move |ctx, _, a| {
            match &ok {
                Ok(v) => {
                    if let Some(f) = a.first() {
                        let out = call_val(ctx, f, JsVal::Undef, vec![v.clone()])?;
                        Ok(make_promise(Ok(out)))
                    } else {
                        Ok(make_promise(Ok(v.clone())))
                    }
                }
                Err(e) => {
                    if let Some(f) = a.get(1) {
                        let out = call_val(ctx, f, JsVal::Undef, vec![JsVal::Str(e.clone())])?;
                        Ok(make_promise(Ok(out)))
                    } else {
                        Ok(make_promise(Err(e.clone())))
                    }
                }
            }
        })),
        ("catch", JsVal::native(move |ctx, _, a| {
            match &er {
                Ok(v) => Ok(make_promise(Ok(v.clone()))),
                Err(e) => {
                    if let Some(f) = a.first() {
                        let out = call_val(ctx, f, JsVal::Undef, vec![JsVal::Str(e.clone())])?;
                        Ok(make_promise(Ok(out)))
                    } else {
                        Ok(make_promise(Err(e.clone())))
                    }
                }
            }
        })),
    ]);
    if let JsVal::Obj(m) = &p_obj {
        match res {
            Ok(v) => {
                m.borrow_mut().insert("__value".into(), v);
                m.borrow_mut().insert("__ok".into(), JsVal::Bool(true));
            }
            Err(e) => {
                m.borrow_mut().insert("__error".into(), JsVal::Str(e));
                m.borrow_mut().insert("__ok".into(), JsVal::Bool(false));
            }
        }
    }
    p_obj
}

// ---- Lexer ----

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    Op(&'static str),
    LParen, RParen, LBrace, RBrace, LBracket, RBracket,
    Comma, Semi, Colon, Dot, Question,
    Eof,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let b = src.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' { i += 1; }
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') { i += 1; }
            i = (i + 2).min(b.len());
            continue;
        }
        if matches!(c, b'"' | b'\'' | b'`') {
            let q = c;
            i += 1;
            let mut s = String::new();
            while i < b.len() && b[i] != q {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 1;
                    s.push(match b[i] {
                        b'n' => '\n', b'r' => '\r', b't' => '\t', b'\\' => '\\',
                        b'\'' => '\'', b'"' => '"', b'`' => '`',
                        o => o as char,
                    });
                    i += 1;
                } else {
                    let ch = src[i..].chars().next().unwrap();
                    s.push(ch);
                    i += ch.len_utf8();
                }
            }
            if i < b.len() { i += 1; }
            out.push(Tok::Str(s));
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') { i += 1; }
            let n = src[start..i].parse::<f64>().unwrap_or(f64::NAN);
            out.push(Tok::Num(n));
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' || c == b'$' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'$')) { i += 1; }
            out.push(Tok::Ident(src[start..i].to_string()));
            continue;
        }
        let three = src.get(i..i + 3);
        if let Some(op) = three.and_then(|s| match s {
            "===" => Some("==="), "!==" => Some("!=="),
            _ => None,
        }) {
            out.push(Tok::Op(op));
            i += 3;
            continue;
        }
        let two = src.get(i..i + 2);
        if let Some(op) = two.and_then(|s| match s {
            "==" => Some("=="), "!=" => Some("!="), "<=" => Some("<="), ">=" => Some(">="),
            "&&" => Some("&&"), "||" => Some("||"), "??" => Some("??"), "=>" => Some("=>"),
            "+=" => Some("+="), "-=" => Some("-="), "++" => Some("++"), "--" => Some("--"),
            "?." => Some("?."),
            _ => None,
        }) {
            out.push(Tok::Op(op));
            i += 2;
            continue;
        }
        match c {
            b'(' => out.push(Tok::LParen),
            b')' => out.push(Tok::RParen),
            b'{' => out.push(Tok::LBrace),
            b'}' => out.push(Tok::RBrace),
            b'[' => out.push(Tok::LBracket),
            b']' => out.push(Tok::RBracket),
            b',' => out.push(Tok::Comma),
            b';' => out.push(Tok::Semi),
            b':' => out.push(Tok::Colon),
            b'.' => out.push(Tok::Dot),
            b'?' => out.push(Tok::Question),
            b'=' => out.push(Tok::Op("=")),
            b'+' => out.push(Tok::Op("+")),
            b'-' => out.push(Tok::Op("-")),
            b'*' => out.push(Tok::Op("*")),
            b'/' => out.push(Tok::Op("/")),
            b'%' => out.push(Tok::Op("%")),
            b'<' => out.push(Tok::Op("<")),
            b'>' => out.push(Tok::Op(">")),
            b'!' => out.push(Tok::Op("!")),
            _ => {}
        }
        i += 1;
    }
    out.push(Tok::Eof);
    Ok(out)
}

// ---- AST ----

#[derive(Clone)]
pub enum Stmt {
    Var(String, Expr),
    Expr(Expr),
    Return(Option<Expr>),
    If(Expr, Vec<Stmt>, Vec<Stmt>),
    While(Expr, Vec<Stmt>),
    For(Option<Box<Stmt>>, Option<Expr>, Option<Expr>, Vec<Stmt>),
    FnDecl(String, Vec<String>, Vec<Stmt>),
    Try(Vec<Stmt>, Option<(String, Vec<Stmt>)>, Vec<Stmt>),
    Throw(Expr),
    Break,
    Continue,
    Empty,
}

#[derive(Clone)]
pub enum Expr {
    Lit(JsLit),
    Ident(String),
    Arr(Vec<Expr>),
    Obj(Vec<(String, Expr)>),
    Fn(Vec<String>, Vec<Stmt>),
    Member(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Assign(Box<Expr>, &'static str, Box<Expr>),
    Unary(&'static str, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
}

#[derive(Clone)]
pub enum JsLit {
    Undef,
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
}

// ---- Parser ----

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn new(toks: Vec<Tok>) -> Self {
        Self { toks, pos: 0 }
    }

    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::Eof)
    }

    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn eat_semi(&mut self) {
        while matches!(self.peek(), Tok::Semi) {
            self.next();
        }
    }

    fn expect(&mut self, want: Tok) -> Result<(), String> {
        let got = self.next();
        if got == want { Ok(()) } else { Err(format!("Expected {want:?}, got {got:?}")) }
    }

    fn parse_program(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while !matches!(self.peek(), Tok::Eof) {
            out.push(self.parse_stmt()?);
            self.eat_semi();
        }
        Ok(out)
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        if !matches!(self.peek(), Tok::LBrace) {
            return Ok(vec![self.parse_stmt()?]);
        }
        self.next();
        let mut out = Vec::new();
        while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
            out.push(self.parse_stmt()?);
            self.eat_semi();
        }
        let _ = self.expect(Tok::RBrace);
        Ok(out)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        match self.peek().clone() {
            Tok::Semi => { self.next(); Ok(Stmt::Empty) }
            Tok::Ident(k) if matches!(k.as_str(), "let" | "const" | "var") => {
                self.next();
                let name = match self.next() {
                    Tok::Ident(n) => n,
                    o => return Err(format!("Expected identifier, got {o:?}")),
                };
                let init = if matches!(self.peek(), Tok::Op("=")) {
                    self.next();
                    self.parse_expr()?
                } else {
                    Expr::Lit(JsLit::Undef)
                };
                Ok(Stmt::Var(name, init))
            }
            Tok::Ident(k) if k == "return" => {
                self.next();
                if matches!(self.peek(), Tok::Semi | Tok::RBrace | Tok::Eof) {
                    Ok(Stmt::Return(None))
                } else {
                    Ok(Stmt::Return(Some(self.parse_expr()?)))
                }
            }
            Tok::Ident(k) if k == "break" => { self.next(); Ok(Stmt::Break) }
            Tok::Ident(k) if k == "continue" => { self.next(); Ok(Stmt::Continue) }
            Tok::Ident(k) if k == "throw" => { self.next(); Ok(Stmt::Throw(self.parse_expr()?)) }
            Tok::Ident(k) if k == "if" => {
                self.next();
                self.expect(Tok::LParen)?;
                let cond = self.parse_expr()?;
                self.expect(Tok::RParen)?;
                let then_b = self.parse_block()?;
                let else_b = if matches!(self.peek(), Tok::Ident(e) if e == "else") {
                    self.next();
                    self.parse_block()?
                } else {
                    Vec::new()
                };
                Ok(Stmt::If(cond, then_b, else_b))
            }
            Tok::Ident(k) if k == "while" => {
                self.next();
                self.expect(Tok::LParen)?;
                let cond = self.parse_expr()?;
                self.expect(Tok::RParen)?;
                let body = self.parse_block()?;
                Ok(Stmt::While(cond, body))
            }
            Tok::Ident(k) if k == "for" => {
                self.next();
                self.expect(Tok::LParen)?;
                let init = if matches!(self.peek(), Tok::Semi) {
                    self.next();
                    None
                } else {
                    let s = self.parse_stmt()?;
                    self.eat_semi();
                    Some(Box::new(s))
                };
                let cond = if matches!(self.peek(), Tok::Semi) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                self.eat_semi();
                let step = if matches!(self.peek(), Tok::RParen) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                self.expect(Tok::RParen)?;
                let body = self.parse_block()?;
                Ok(Stmt::For(init, cond, step, body))
            }
            Tok::Ident(k) if k == "function" => {
                self.next();
                let name = match self.next() {
                    Tok::Ident(n) => n,
                    _ => return Err("Expected function name".into()),
                };
                let params = self.parse_params()?;
                let body = self.parse_block()?;
                Ok(Stmt::FnDecl(name, params, body))
            }
            Tok::Ident(k) if k == "try" => {
                self.next();
                let body = self.parse_block()?;
                let catch = if matches!(self.peek(), Tok::Ident(c) if c == "catch") {
                    self.next();
                    let err_name = if matches!(self.peek(), Tok::LParen) {
                        self.next();
                        let n = match self.next() { Tok::Ident(n) => n, _ => "e".into() };
                        let _ = self.expect(Tok::RParen);
                        n
                    } else {
                        "e".into()
                    };
                    Some((err_name, self.parse_block()?))
                } else {
                    None
                };
                let finally = if matches!(self.peek(), Tok::Ident(f) if f == "finally") {
                    self.next();
                    self.parse_block()?
                } else {
                    Vec::new()
                };
                Ok(Stmt::Try(body, catch, finally))
            }
            _ => Ok(Stmt::Expr(self.parse_expr()?)),
        }
    }

    fn parse_params(&mut self) -> Result<Vec<String>, String> {
        self.expect(Tok::LParen)?;
        let mut params = Vec::new();
        while !matches!(self.peek(), Tok::RParen | Tok::Eof) {
            if let Tok::Ident(n) = self.next() {
                params.push(n);
            }
            if matches!(self.peek(), Tok::Comma) { self.next(); }
        }
        let _ = self.expect(Tok::RParen);
        Ok(params)
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_assign()
    }

    fn parse_assign(&mut self) -> Result<Expr, String> {
        let lhs = self.parse_cond()?;
        match self.peek().clone() {
            Tok::Op(op @ ("=" | "+=" | "-=")) => {
                self.next();
                let rhs = self.parse_assign()?;
                Ok(Expr::Assign(Box::new(lhs), op, Box::new(rhs)))
            }
            _ => Ok(lhs),
        }
    }

    fn parse_cond(&mut self) -> Result<Expr, String> {
        let cond = self.parse_binary(0)?;
        if matches!(self.peek(), Tok::Question) {
            self.next();
            let t = self.parse_expr()?;
            self.expect(Tok::Colon)?;
            let f = self.parse_expr()?;
            return Ok(Expr::Cond(Box::new(cond), Box::new(t), Box::new(f)));
        }
        Ok(cond)
    }

    fn parse_binary(&mut self, min_prec: u8) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            let (op, prec) = match self.peek() {
                Tok::Op("||") | Tok::Op("??") => (match self.peek() { Tok::Op(o) => *o, _ => unreachable!() }, 1),
                Tok::Op("&&") => ("&&", 2),
                Tok::Op(o @ ("==" | "!=" | "===" | "!==")) => (*o, 3),
                Tok::Op(o @ ("<" | ">" | "<=" | ">=")) => (*o, 4),
                Tok::Op(o @ ("+" | "-")) => (*o, 5),
                Tok::Op(o @ ("*" | "/" | "%")) => (*o, 6),
                _ => break,
            };
            if prec < min_prec { break; }
            self.next();
            let rhs = self.parse_binary(prec + 1)?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek().clone() {
            Tok::Op(op @ ("!" | "-" | "+")) => {
                self.next();
                Ok(Expr::Unary(op, Box::new(self.parse_unary()?)))
            }
            Tok::Ident(k) if k == "typeof" => {
                self.next();
                Ok(Expr::Unary("typeof", Box::new(self.parse_unary()?)))
            }
            Tok::Ident(k) if k == "await" => {
                self.next();
                self.parse_unary()
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek() {
                Tok::Dot | Tok::Op("?.") => {
                    self.next();
                    let name = match self.next() {
                        Tok::Ident(n) => n,
                        _ => return Err("Expected property name".into()),
                    };
                    expr = Expr::Member(Box::new(expr), name);
                }
                Tok::LBracket => {
                    self.next();
                    let idx = self.parse_expr()?;
                    self.expect(Tok::RBracket)?;
                    expr = Expr::Index(Box::new(expr), Box::new(idx));
                }
                Tok::LParen => {
                    self.next();
                    let mut args = Vec::new();
                    while !matches!(self.peek(), Tok::RParen | Tok::Eof) {
                        args.push(self.parse_expr()?);
                        if matches!(self.peek(), Tok::Comma) { self.next(); }
                    }
                    self.expect(Tok::RParen)?;
                    expr = Expr::Call(Box::new(expr), args);
                }
                Tok::Op("++") => {
                    self.next();
                    expr = Expr::Assign(Box::new(expr.clone()), "+=", Box::new(Expr::Lit(JsLit::Num(1.0))));
                }
                Tok::Op("--") => {
                    self.next();
                    expr = Expr::Assign(Box::new(expr.clone()), "-=", Box::new(Expr::Lit(JsLit::Num(1.0))));
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        // Check arrow function: `ident => ...`
        if let Tok::Ident(n) = self.peek().clone() {
            if matches!(self.toks.get(self.pos + 1), Some(Tok::Op("=>"))) {
                self.next();
                self.next();
                let body = if matches!(self.peek(), Tok::LBrace) {
                    self.parse_block()?
                } else {
                    vec![Stmt::Return(Some(self.parse_expr()?))]
                };
                return Ok(Expr::Fn(vec![n], body));
            }
        }
        // Check arrow function: `(a, b) => ...`
        if matches!(self.peek(), Tok::LParen) && self.is_arrow_ahead() {
            let params = self.parse_params()?;
            let _ = self.expect(Tok::Op("=>"));
            let body = if matches!(self.peek(), Tok::LBrace) {
                self.parse_block()?
            } else {
                vec![Stmt::Return(Some(self.parse_expr()?))]
            };
            return Ok(Expr::Fn(params, body));
        }
        match self.next() {
            Tok::Num(n) => Ok(Expr::Lit(JsLit::Num(n))),
            Tok::Str(s) => Ok(Expr::Lit(JsLit::Str(s))),
            Tok::Ident(k) if k == "true" => Ok(Expr::Lit(JsLit::Bool(true))),
            Tok::Ident(k) if k == "false" => Ok(Expr::Lit(JsLit::Bool(false))),
            Tok::Ident(k) if k == "null" => Ok(Expr::Lit(JsLit::Null)),
            Tok::Ident(k) if k == "undefined" => Ok(Expr::Lit(JsLit::Undef)),
            Tok::Ident(k) if k == "function" => {
                if matches!(self.peek(), Tok::Ident(_)) {
                    self.next();
                }
                let params = self.parse_params()?;
                let body = self.parse_block()?;
                Ok(Expr::Fn(params, body))
            }
            Tok::Ident(name) => Ok(Expr::Ident(name)),
            Tok::LParen => {
                let e = self.parse_expr()?;
                self.expect(Tok::RParen)?;
                Ok(e)
            }
            Tok::LBracket => {
                let mut items = Vec::new();
                while !matches!(self.peek(), Tok::RBracket | Tok::Eof) {
                    items.push(self.parse_expr()?);
                    if matches!(self.peek(), Tok::Comma) { self.next(); }
                }
                self.expect(Tok::RBracket)?;
                Ok(Expr::Arr(items))
            }
            Tok::LBrace => {
                let mut pairs = Vec::new();
                while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                    let key = match self.next() {
                        Tok::Ident(k) | Tok::Str(k) => k,
                        Tok::Num(n) => n.to_string(),
                        _ => return Err("Expected object key".into()),
                    };
                    let val = if matches!(self.peek(), Tok::Colon) {
                        self.next();
                        self.parse_expr()?
                    } else {
                        Expr::Ident(key.clone())
                    };
                    pairs.push((key, val));
                    if matches!(self.peek(), Tok::Comma) { self.next(); }
                }
                self.expect(Tok::RBrace)?;
                Ok(Expr::Obj(pairs))
            }
            o => Err(format!("Unexpected token: {o:?}")),
        }
    }

    fn is_arrow_ahead(&self) -> bool {
        let mut depth = 0i32;
        for idx in self.pos..self.toks.len() {
            match &self.toks[idx] {
                Tok::LParen => depth += 1,
                Tok::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return matches!(self.toks.get(idx + 1), Some(Tok::Op("=>")));
                    }
                }
                Tok::Eof => return false,
                _ => {}
            }
        }
        false
    }
}

// ---- Evaluator ----

enum Flow {
    None(JsVal),
    Return(JsVal),
    Break,
    Continue,
}

fn exec_block(ctx: &mut JsCtx, env: &EnvRef, stmts: &[Stmt]) -> Result<Flow, String> {
    let mut last = JsVal::Undef;
    for s in stmts {
        match exec_stmt(ctx, env, s)? {
            Flow::None(v) => last = v,
            other => return Ok(other),
        }
    }
    Ok(Flow::None(last))
}

fn exec_stmt(ctx: &mut JsCtx, env: &EnvRef, stmt: &Stmt) -> Result<Flow, String> {
    ctx.step()?;
    match stmt {
        Stmt::Empty => Ok(Flow::None(JsVal::Undef)),
        Stmt::Var(name, expr) => {
            let v = eval_expr(ctx, env, expr)?;
            Scope::define(env, name, v);
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::Expr(expr) => Ok(Flow::None(eval_expr(ctx, env, expr)?)),
        Stmt::Return(expr) => {
            let v = match expr {
                Some(e) => eval_expr(ctx, env, e)?,
                None => JsVal::Undef,
            };
            Ok(Flow::Return(v))
        }
        Stmt::If(cond, t, f) => {
            if eval_expr(ctx, env, cond)?.truthy() {
                exec_block(ctx, env, t)
            } else {
                exec_block(ctx, env, f)
            }
        }
        Stmt::While(cond, body) => {
            while eval_expr(ctx, env, cond)?.truthy() {
                match exec_block(ctx, env, body)? {
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    Flow::Break => break,
                    _ => {}
                }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::For(init, cond, step, body) => {
            let loop_env = Scope::new(Some(env.clone()));
            if let Some(i) = init {
                exec_stmt(ctx, &loop_env, i)?;
            }
            while cond.as_ref().is_none_or(|c| eval_expr(ctx, &loop_env, c).is_ok_and(|v| v.truthy())) {
                match exec_block(ctx, &loop_env, body)? {
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    Flow::Break => break,
                    _ => {}
                }
                if let Some(st) = step {
                    eval_expr(ctx, &loop_env, st)?;
                }
            }
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::FnDecl(name, params, body) => {
            let f = JsVal::Func(Rc::new(JsFunc::User { params: params.clone(), body: body.clone(), env: env.clone() }));
            Scope::define(env, name, f);
            Ok(Flow::None(JsVal::Undef))
        }
        Stmt::Try(body, catch, finally) => {
            let res = exec_block(ctx, env, body);
            let final_res = match res {
                Err(err) if catch.is_some() => {
                    let (en, cb) = catch.as_ref().unwrap();
                    let ce = Scope::new(Some(env.clone()));
                    Scope::define(&ce, en, JsVal::obj(vec![("message", JsVal::Str(err))]));
                    exec_block(ctx, &ce, cb)
                }
                other => other,
            };
            if !finally.is_empty() {
                let _ = exec_block(ctx, env, finally)?;
            }
            final_res
        }
        Stmt::Throw(e) => Err(eval_expr(ctx, env, e)?.to_str_val()),
        Stmt::Break => Ok(Flow::Break),
        Stmt::Continue => Ok(Flow::Continue),
    }
}

fn eval_expr(ctx: &mut JsCtx, env: &EnvRef, expr: &Expr) -> Result<JsVal, String> {
    ctx.step()?;
    match expr {
        Expr::Lit(l) => Ok(match l {
            JsLit::Undef => JsVal::Undef,
            JsLit::Null => JsVal::Null,
            JsLit::Bool(b) => JsVal::Bool(*b),
            JsLit::Num(n) => JsVal::Num(*n),
            JsLit::Str(s) => JsVal::Str(s.clone()),
        }),
        Expr::Ident(n) => Ok(Scope::get(env, n)),
        Expr::Arr(items) => {
            let mut v = Vec::with_capacity(items.len());
            for e in items { v.push(eval_expr(ctx, env, e)?); }
            Ok(JsVal::Arr(Rc::new(RefCell::new(v))))
        }
        Expr::Obj(pairs) => {
            let mut m = HashMap::new();
            for (k, e) in pairs { m.insert(k.clone(), eval_expr(ctx, env, e)?); }
            Ok(JsVal::Obj(Rc::new(RefCell::new(m))))
        }
        Expr::Fn(params, body) => Ok(JsVal::Func(Rc::new(JsFunc::User {
            params: params.clone(),
            body: body.clone(),
            env: env.clone(),
        }))),
        Expr::Member(obj, prop) => {
            let target = eval_expr(ctx, env, obj)?;
            Ok(get_prop(ctx, &target, prop))
        }
        Expr::Index(obj, idx) => {
            let target = eval_expr(ctx, env, obj)?;
            let key = eval_expr(ctx, env, idx)?;
            match target {
                JsVal::Arr(a) => Ok(a.borrow().get(key.to_num() as usize).cloned().unwrap_or(JsVal::Undef)),
                _ => Ok(get_prop(ctx, &target, &key.to_str_val())),
            }
        }
        Expr::Call(callee, args) => {
            let mut eval_args = Vec::with_capacity(args.len());
            for a in args { eval_args.push(eval_expr(ctx, env, a)?); }
            if let Expr::Member(obj, prop) = callee.as_ref() {
                let this = eval_expr(ctx, env, obj)?;
                let func = get_prop(ctx, &this, prop);
                call_val(ctx, &func, this, eval_args)
            } else {
                let func = eval_expr(ctx, env, callee)?;
                call_val(ctx, &func, JsVal::Undef, eval_args)
            }
        }
        Expr::Assign(lhs, op, rhs) => {
            let rval = eval_expr(ctx, env, rhs)?;
            let apply = |old: JsVal, new: JsVal| -> JsVal {
                match *op {
                    "+=" => match (&old, &new) {
                        (JsVal::Str(a), b) => JsVal::Str(format!("{a}{}", b.to_str_val())),
                        (a, JsVal::Str(b)) => JsVal::Str(format!("{}{b}", a.to_str_val())),
                        _ => JsVal::Num(old.to_num() + new.to_num()),
                    },
                    "-=" => JsVal::Num(old.to_num() - new.to_num()),
                    _ => new,
                }
            };
            match lhs.as_ref() {
                Expr::Ident(n) => {
                    let next = apply(Scope::get(env, n), rval);
                    Scope::set(env, n, next.clone());
                    Ok(next)
                }
                Expr::Member(obj, prop) => {
                    let target = eval_expr(ctx, env, obj)?;
                    let next = apply(get_prop(ctx, &target, prop), rval);
                    set_prop(ctx, &target, prop, next.clone());
                    Ok(next)
                }
                Expr::Index(obj, idx) => {
                    let target = eval_expr(ctx, env, obj)?;
                    let key = eval_expr(ctx, env, idx)?;
                    if let JsVal::Arr(a) = &target {
                        let i = key.to_num() as usize;
                        let mut b = a.borrow_mut();
                        if i >= b.len() { b.resize(i + 1, JsVal::Undef); }
                        let next = apply(b[i].clone(), rval);
                        b[i] = next.clone();
                        return Ok(next);
                    }
                    let k = key.to_str_val();
                    let next = apply(get_prop(ctx, &target, &k), rval);
                    set_prop(ctx, &target, &k, next.clone());
                    Ok(next)
                }
                _ => Err("Invalid assignment target".into()),
            }
        }
        Expr::Unary(op, e) => {
            let v = eval_expr(ctx, env, e)?;
            Ok(match *op {
                "!" => JsVal::Bool(!v.truthy()),
                "-" => JsVal::Num(-v.to_num()),
                "+" => JsVal::Num(v.to_num()),
                "typeof" => JsVal::Str(match v {
                    JsVal::Undef => "undefined",
                    JsVal::Null | JsVal::Obj(_) | JsVal::Arr(_) | JsVal::Node(_) => "object",
                    JsVal::Bool(_) => "boolean",
                    JsVal::Num(_) => "number",
                    JsVal::Str(_) => "string",
                    JsVal::Func(_) => "function",
                }.into()),
                _ => v,
            })
        }
        Expr::Binary(op, l, r) => {
            if *op == "&&" {
                let lv = eval_expr(ctx, env, l)?;
                return if lv.truthy() { eval_expr(ctx, env, r) } else { Ok(lv) };
            }
            if *op == "||" {
                let lv = eval_expr(ctx, env, l)?;
                return if lv.truthy() { Ok(lv) } else { eval_expr(ctx, env, r) };
            }
            if *op == "??" {
                let lv = eval_expr(ctx, env, l)?;
                return if matches!(lv, JsVal::Null | JsVal::Undef) { eval_expr(ctx, env, r) } else { Ok(lv) };
            }
            let a = eval_expr(ctx, env, l)?;
            let b = eval_expr(ctx, env, r)?;
            Ok(match *op {
                "+" => match (&a, &b) {
                    (JsVal::Str(sa), _) => JsVal::Str(format!("{sa}{}", b.to_str_val())),
                    (_, JsVal::Str(sb)) => JsVal::Str(format!("{}{sb}", a.to_str_val())),
                    _ => JsVal::Num(a.to_num() + b.to_num()),
                },
                "-" => JsVal::Num(a.to_num() - b.to_num()),
                "*" => JsVal::Num(a.to_num() * b.to_num()),
                "/" => JsVal::Num(a.to_num() / b.to_num()),
                "%" => JsVal::Num(a.to_num() % b.to_num()),
                "===" => JsVal::Bool(strict_eq(&a, &b)),
                "!==" => JsVal::Bool(!strict_eq(&a, &b)),
                "==" => JsVal::Bool(strict_eq(&a, &b) || a.to_str_val() == b.to_str_val()),
                "!=" => JsVal::Bool(!(strict_eq(&a, &b) || a.to_str_val() == b.to_str_val())),
                "<" => JsVal::Bool(a.to_num() < b.to_num()),
                ">" => JsVal::Bool(a.to_num() > b.to_num()),
                "<=" => JsVal::Bool(a.to_num() <= b.to_num()),
                ">=" => JsVal::Bool(a.to_num() >= b.to_num()),
                _ => JsVal::Undef,
            })
        }
        Expr::Cond(c, t, f) => {
            if eval_expr(ctx, env, c)?.truthy() {
                eval_expr(ctx, env, t)
            } else {
                eval_expr(ctx, env, f)
            }
        }
    }
}

fn strict_eq(a: &JsVal, b: &JsVal) -> bool {
    match (a, b) {
        (JsVal::Undef, JsVal::Undef) | (JsVal::Null, JsVal::Null) => true,
        (JsVal::Bool(x), JsVal::Bool(y)) => x == y,
        (JsVal::Num(x), JsVal::Num(y)) => x == y,
        (JsVal::Str(x), JsVal::Str(y)) => x == y,
        (JsVal::Node(x), JsVal::Node(y)) => x == y,
        _ => false,
    }
}

fn call_val(ctx: &mut JsCtx, func: &JsVal, this: JsVal, args: Vec<JsVal>) -> Result<JsVal, String> {
    ctx.depth += 1;
    if ctx.depth > MAX_DEPTH {
        ctx.depth -= 1;
        return Err("Call stack exceeded".into());
    }
    let res = match func {
        JsVal::Func(f) => match f.as_ref() {
            JsFunc::Native(n) => n(ctx, this, args),
            JsFunc::User { params, body, env } => {
                let fn_env = Scope::new(Some(env.clone()));
                Scope::define(&fn_env, "this", this);
                for (idx, p) in params.iter().enumerate() {
                    Scope::define(&fn_env, p, args.get(idx).cloned().unwrap_or(JsVal::Undef));
                }
                match exec_block(ctx, &fn_env, body)? {
                    Flow::Return(v) => Ok(v),
                    _ => Ok(JsVal::Undef),
                }
            }
        },
        _ => Err("Value is not a function".into()),
    };
    ctx.depth -= 1;
    res
}

fn get_prop(ctx: &JsCtx, target: &JsVal, prop: &str) -> JsVal {
    match target {
        JsVal::Obj(m) => {
            if let Some(v) = m.borrow().get(prop) {
                return v.clone();
            }
            if prop == "title" && ctx.doc.is_some() {
                if let Some(doc) = &ctx.doc {
                    return JsVal::Str(doc.borrow().title());
                }
            }
            JsVal::Undef
        }
        JsVal::Arr(a) => match prop {
            "length" => JsVal::Num(a.borrow().len() as f64),
            "push" => JsVal::native(|_, this, args| {
                if let JsVal::Arr(arr) = this {
                    arr.borrow_mut().extend(args);
                    return Ok(JsVal::Num(arr.borrow().len() as f64));
                }
                Ok(JsVal::Undef)
            }),
            "join" => JsVal::native(|_, this, args| {
                if let JsVal::Arr(arr) = this {
                    let sep = args.first().map_or(",".into(), JsVal::to_str_val);
                    return Ok(JsVal::Str(arr.borrow().iter().map(JsVal::to_str_val).collect::<Vec<_>>().join(&sep)));
                }
                Ok(JsVal::Str(String::new()))
            }),
            "map" => JsVal::native(|ctx, this, args| {
                if let (JsVal::Arr(arr), Some(f)) = (this, args.first()) {
                    let items = arr.borrow().clone();
                    let mut out = Vec::with_capacity(items.len());
                    for (i, item) in items.into_iter().enumerate() {
                        out.push(call_val(ctx, f, JsVal::Undef, vec![item, JsVal::Num(i as f64)])?);
                    }
                    return Ok(JsVal::Arr(Rc::new(RefCell::new(out))));
                }
                Ok(JsVal::Undef)
            }),
            "forEach" => JsVal::native(|ctx, this, args| {
                if let (JsVal::Arr(arr), Some(f)) = (this, args.first()) {
                    for (i, item) in arr.borrow().clone().into_iter().enumerate() {
                        let _ = call_val(ctx, f, JsVal::Undef, vec![item, JsVal::Num(i as f64)])?;
                    }
                }
                Ok(JsVal::Undef)
            }),
            _ => JsVal::Undef,
        },
        JsVal::Str(s) => match prop {
            "length" => JsVal::Num(s.chars().count() as f64),
            "toUpperCase" => JsVal::native(|_, this, _| Ok(JsVal::Str(this.to_str_val().to_uppercase()))),
            "toLowerCase" => JsVal::native(|_, this, _| Ok(JsVal::Str(this.to_str_val().to_lowercase()))),
            "trim" => JsVal::native(|_, this, _| Ok(JsVal::Str(this.to_str_val().trim().to_string()))),
            "includes" => JsVal::native(|_, this, a| Ok(JsVal::Bool(this.to_str_val().contains(&a.first().map(JsVal::to_str_val).unwrap_or_default())))),
            "split" => JsVal::native(|_, this, a| {
                let sep = a.first().map(JsVal::to_str_val).unwrap_or_default();
                let parts = this.to_str_val().split(&sep).map(|p| JsVal::Str(p.to_string())).collect();
                Ok(JsVal::Arr(Rc::new(RefCell::new(parts))))
            }),
            _ => JsVal::Undef,
        },
        JsVal::Node(id) => node_get_prop(ctx, *id, prop),
        _ => JsVal::Undef,
    }
}

fn node_get_prop(ctx: &JsCtx, id: NodeId, prop: &str) -> JsVal {
    let Some(doc) = &ctx.doc else { return JsVal::Undef };
    match prop {
        "textContent" | "innerText" => JsVal::Str(doc.borrow().text_content(id)),
        "innerHTML" => JsVal::Str(doc.borrow().inner_html(id)),
        "value" => JsVal::Str(doc.borrow().elem(id).map(|e| e.value.clone()).unwrap_or_default()),
        "tagName" => JsVal::Str(doc.borrow().elem(id).map(|e| e.tag.to_ascii_uppercase()).unwrap_or_default()),
        "getAttribute" => JsVal::native(|ctx, this, a| {
            let (Some(doc), JsVal::Node(id)) = (&ctx.doc, this) else { return Ok(JsVal::Null) };
            let name = a.first().map(JsVal::to_str_val).unwrap_or_default();
            Ok(doc.borrow().get_attr(id, &name).map_or(JsVal::Null, |v| JsVal::Str(v.to_string())))
        }),
        "setAttribute" => JsVal::native(|ctx, this, a| {
            if let (Some(doc), JsVal::Node(id), Some(k), Some(v)) = (&ctx.doc, this, a.first(), a.get(1)) {
                doc.borrow_mut().set_attr(id, &k.to_str_val(), &v.to_str_val());
            }
            Ok(JsVal::Undef)
        }),
        "appendChild" => JsVal::native(|ctx, this, a| {
            if let (Some(doc), JsVal::Node(parent), Some(JsVal::Node(child))) = (&ctx.doc, this, a.first()) {
                doc.borrow_mut().append_child(parent, *child);
                return Ok(JsVal::Node(*child));
            }
            Ok(JsVal::Undef)
        }),
        "remove" => JsVal::native(|ctx, this, _| {
            if let (Some(doc), JsVal::Node(id)) = (&ctx.doc, this) {
                doc.borrow_mut().remove_node(id);
            }
            Ok(JsVal::Undef)
        }),
        "addEventListener" => JsVal::native(|ctx, this, a| {
            if let (JsVal::Node(id), Some(ev), Some(cb)) = (this, a.first(), a.get(1)) {
                ctx.listeners.entry((id, ev.to_str_val())).or_default().push(cb.clone());
            }
            Ok(JsVal::Undef)
        }),
        "querySelector" => JsVal::native(|ctx, this, a| {
            let (Some(doc), JsVal::Node(id)) = (&ctx.doc, this) else { return Ok(JsVal::Null) };
            let sel = a.first().map(JsVal::to_str_val).unwrap_or_default();
            Ok(doc.borrow().query_selector(id, &sel).map_or(JsVal::Null, JsVal::Node))
        }),
        "classList" => JsVal::obj(vec![
            ("add", JsVal::native(move |ctx, _, a| {
                if let Some(doc) = &ctx.doc {
                    for c in a { doc.borrow_mut().add_class(id, &c.to_str_val()); }
                }
                Ok(JsVal::Undef)
            })),
            ("remove", JsVal::native(move |ctx, _, a| {
                if let Some(doc) = &ctx.doc {
                    for c in a { doc.borrow_mut().remove_class(id, &c.to_str_val()); }
                }
                Ok(JsVal::Undef)
            })),
            ("toggle", JsVal::native(move |ctx, _, a| {
                if let (Some(doc), Some(c)) = (&ctx.doc, a.first()) {
                    return Ok(JsVal::Bool(doc.borrow_mut().toggle_class(id, &c.to_str_val())));
                }
                Ok(JsVal::Bool(false))
            })),
            ("contains", JsVal::native(move |ctx, _, a| {
                if let (Some(doc), Some(c)) = (&ctx.doc, a.first()) {
                    return Ok(JsVal::Bool(doc.borrow().has_class(id, &c.to_str_val())));
                }
                Ok(JsVal::Bool(false))
            })),
        ]),
        _ => JsVal::Undef,
    }
}

fn set_prop(ctx: &mut JsCtx, target: &JsVal, prop: &str, val: JsVal) {
    match target {
        JsVal::Obj(m) => {
            if prop == "title" {
                if let Some(doc) = &ctx.doc {
                    doc.borrow_mut().set_title(&val.to_str_val());
                }
            }
            m.borrow_mut().insert(prop.to_string(), val);
        }
        JsVal::Node(id) => {
            if let Some(doc) = &ctx.doc {
                match prop {
                    "textContent" | "innerText" => doc.borrow_mut().set_text_content(*id, &val.to_str_val()),
                    "innerHTML" => doc.borrow_mut().set_inner_html(*id, &val.to_str_val()),
                    "value" => {
                        if let Some(e) = doc.borrow_mut().elem_mut(*id) {
                            e.value = val.to_str_val();
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::html;

    #[test]
    fn executes_closures_dom_mutation_and_mv3_extension() {
        let doc = Rc::new(RefCell::new(html::parse_html(
            "<html><head><title>Before</title></head><body><div id=\"out\">0</div></body></html>",
        )));
        let tmp = std::env::temp_dir().join(format!("madify-js-ext-{}", std::process::id()));
        let ext_dir = tmp.join("e1");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Demo","version":"1.0","permissions":["storage"],"content_scripts":[{"matches":["https://example.com/*"],"js":["cs.js"]}]}"#,
        ).unwrap();
        std::fs::write(
            ext_dir.join("cs.js"),
            r#"
            function makeAdder(x) { return y => x + y; }
            let add5 = makeAdder(5);
            let sum = add5(37);
            chrome.storage.local.set({ answer: sum });
            let got = 0;
            chrome.storage.local.get(['answer'], res => { got = res.answer; });
            let el = document.getElementById('out');
            el.textContent = 'ans=' + got;
            el.classList.add('patched');
            document.title = 'After ' + got;
            let errText = '';
            chrome.tabCapture.capture({}).catch(e => { errText = e; });
            console.log(errText);
            "#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en");
        rt.sync(&[("e1".into(), ext_dir, true, false)]);
        let scripts = rt.scripts_for_url("https://example.com/", "document_idle");
        let mut engine = JsEngine::new(Some(doc.clone()), "https://example.com/", Some(rt), Some("e1"));
        engine.eval(&scripts[0].2[0]).unwrap();

        let d = doc.borrow();
        assert_eq!(d.title(), "After 42");
        let out = d.get_element_by_id("out").unwrap();
        assert_eq!(d.text_content(out), "ans=42");
        assert!(d.has_class(out, "patched"));
        assert!(engine.ctx.logs[0].contains("501"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
