use crate::store::host_of;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const UNSUPPORTED_APIS: &[&str] = &["tabCapture", "debugger", "proxy", "nativeMessaging"];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TabSnap {
    pub id: u64,
    pub index: usize,
    pub window_id: u64,
    pub active: bool,
    pub pinned: bool,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub audible: bool,
    pub muted: bool,
}

#[derive(Clone, Debug)]
pub enum HostCmd {
    TabCreate { url: String, active: bool },
    TabUpdate { tab_id: Option<u64>, url: Option<String>, active: Option<bool>, pinned: Option<bool>, muted: Option<bool> },
    TabRemove { tab_ids: Vec<u64> },
    TabReload { tab_id: Option<u64> },
    TabBack { tab_id: Option<u64> },
    TabForward { tab_id: Option<u64> },
    WindowCreate { url: Option<String>, incognito: bool },
    OpenOptions { ext_id: String },
    ActionClicked,
    Download { url: String, filename: Option<String> },
    InjectScript { tab_id: u64, js: String },
    InjectCss { tab_id: u64, css: String },
    Notify { title: String, message: String },
    CookiesGet { url: String, name: Option<String>, reply: std::sync::mpsc::Sender<Value> },
    CookiesSet { url: String, name: String, value: String, domain: Option<String>, path: Option<String> },
    CookiesRemove { url: String, name: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContentScriptRule {
    pub id: String,
    pub matches: Vec<String>,
    #[serde(default)]
    pub exclude_matches: Vec<String>,
    #[serde(default)]
    pub include_globs: Vec<String>,
    #[serde(default)]
    pub exclude_globs: Vec<String>,
    #[serde(default)]
    pub js: Vec<String>,
    #[serde(default)]
    pub css: Vec<String>,
    #[serde(default)]
    pub js_code: Vec<String>,
    #[serde(default = "default_run_at")]
    pub run_at: String,
    #[serde(default)]
    pub all_frames: bool,
    #[serde(default)]
    pub world: String,
}

fn default_run_at() -> String {
    "document_idle".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DnrRule {
    pub id: i64,
    #[serde(default = "default_priority")]
    pub priority: i64,
    pub action: DnrAction,
    pub condition: DnrCondition,
}

fn default_priority() -> i64 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DnrAction {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub redirect: Option<DnrRedirect>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DnrRedirect {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub extension_path: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DnrCondition {
    #[serde(rename = "urlFilter", default)]
    pub url_filter: Option<String>,
    #[serde(rename = "isUrlFilterCaseSensitive", default)]
    pub case_sensitive: bool,
    #[serde(rename = "initiatorDomains", default)]
    pub initiator_domains: Vec<String>,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(rename = "excludedInitiatorDomains", default)]
    pub excluded_initiator_domains: Vec<String>,
    #[serde(rename = "excludedDomains", default)]
    pub excluded_domains: Vec<String>,
    #[serde(rename = "requestDomains", default)]
    pub request_domains: Vec<String>,
    #[serde(rename = "excludedRequestDomains", default)]
    pub excluded_request_domains: Vec<String>,
    #[serde(rename = "resourceTypes", default)]
    pub resource_types: Vec<String>,
    #[serde(rename = "excludedResourceTypes", default)]
    pub excluded_resource_types: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DnrVerdict {
    None,
    Allow,
    Block,
    Redirect(String),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ExtStorage {
    #[serde(default)]
    local: BTreeMap<String, Value>,
    #[serde(default)]
    sync: BTreeMap<String, Value>,
    #[serde(skip)]
    session: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AlarmInfo {
    name: String,
    scheduled_ms: u64,
    period_ms: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct LoadedExtMeta {
    #[cfg(test)]
    pub name: String,
    pub manifest: Value,
}

#[derive(Clone, Debug)]
struct LoadedExt {
    id: String,
    dir: PathBuf,
    on: bool,
    manifest: Value,
    #[cfg(test)]
    name: String,
    options_page: String,
    popup_page: String,
    service_worker: String,
    permissions: Vec<String>,
    content_scripts: Vec<ContentScriptRule>,
    dynamic_scripts: Vec<ContentScriptRule>,
    dnr_static: Vec<DnrRule>,
    dnr_dynamic: Vec<DnrRule>,
    locales: HashMap<String, Value>,
    storage: ExtStorage,
    alarms: HashMap<String, AlarmInfo>,
    badge_text: String,
    badge_color: String,
    context_menus: Vec<Value>,
}

struct RuntimeInner {
    data_dir: PathBuf,
    exts: HashMap<String, LoadedExt>,
    tabs: Vec<TabSnap>,
    pending_alarms: VecDeque<(String, Value)>,
    last_alarm_check: Instant,
    locale: String,
}

pub struct ExtRuntime {
    inner: Mutex<RuntimeInner>,
}

impl ExtRuntime {
    pub fn new(data_dir: PathBuf, locale: &str) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RuntimeInner {
                data_dir,
                exts: HashMap::new(),
                tabs: Vec::new(),
                pending_alarms: VecDeque::new(),
                last_alarm_check: Instant::now(),
                locale: locale.to_string(),
            }),
        })
    }

    pub fn set_locale(&self, locale: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.locale = locale.to_string();
        }
    }

    pub fn locale(&self) -> String {
        self.inner.lock().map(|g| g.locale.clone()).unwrap_or_else(|_| "en".into())
    }

    pub fn update_tabs(&self, tabs: Vec<TabSnap>) {
        if let Ok(mut g) = self.inner.lock() {
            g.tabs = tabs;
        }
    }

    pub fn sync(&self, want: &[(String, PathBuf, bool, bool)]) -> (Vec<(String, String)>, Vec<String>) {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return (Vec::new(), Vec::new()),
        };
        let data_dir = g.data_dir.clone();
        let locale = g.locale.clone();
        let mut added = Vec::new();
        for (id, dir, on, gone) in want {
            if *gone {
                g.exts.remove(id);
                continue;
            }
            if let Some(ext) = g.exts.get_mut(id) {
                ext.on = *on;
                continue;
            }
            if let Ok(ext) = load_ext_from_dir(id, dir, &data_dir, &locale, *on) {
                g.exts.insert(id.clone(), ext);
                added.push(id.clone());
            }
        }
        let bg = g
            .exts
            .values()
            .filter(|e| e.on && !e.service_worker.is_empty())
            .map(|e| (e.id.clone(), e.service_worker.clone()))
            .collect();
        (bg, added)
    }

    pub fn reload_one(&self, id: &str, dir: &Path, on: bool) -> Result<Option<String>, String> {
        let mut g = self.inner.lock().map_err(|_| "lock poisoned".to_string())?;
        let data_dir = g.data_dir.clone();
        let locale = g.locale.clone();
        let ext = load_ext_from_dir(id, dir, &data_dir, &locale, on)?;
        let bg = (ext.on && !ext.service_worker.is_empty()).then(|| ext.service_worker.clone());
        g.exts.insert(id.to_string(), ext);
        Ok(bg)
    }

    pub fn meta(&self, id: &str) -> Option<LoadedExtMeta> {
        let g = self.inner.lock().ok()?;
        let e = g.exts.get(id)?;
        Some(LoadedExtMeta {
            #[cfg(test)]
            name: e.name.clone(),
            manifest: e.manifest.clone(),
        })
    }

    pub fn popup_or_options(&self, id: &str) -> (String, String) {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.exts.get(id).map(|e| (e.popup_page.clone(), e.options_page.clone())))
            .unwrap_or_default()
    }

    pub fn read_file(&self, ext_id: &str, rel_path: &str) -> Option<(Vec<u8>, &'static str)> {
        let g = self.inner.lock().ok()?;
        let ext = g.exts.get(ext_id)?;
        let bytes = read_ext_file(&ext.dir, rel_path)?;
        Some((bytes, mime_for(rel_path)))
    }

    pub fn check_dnr(&self, url: &str, initiator: Option<&str>, resource_type: &str) -> DnrVerdict {
        let g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return DnrVerdict::None,
        };
        let mut best: Option<(i64, DnrVerdict)> = None;
        for ext in g.exts.values().filter(|e| e.on) {
            for rule in ext.dnr_static.iter().chain(ext.dnr_dynamic.iter()) {
                if !dnr_matches(&rule.condition, url, initiator, resource_type) {
                    continue;
                }
                let verdict = match rule.action.kind.as_str() {
                    "block" => DnrVerdict::Block,
                    "allow" | "allowAllRequests" => DnrVerdict::Allow,
                    "redirect" => {
                        let target = rule.action.redirect.as_ref().and_then(|r| {
                            if let Some(u) = &r.url {
                                Some(u.clone())
                            } else {
                                r.extension_path.as_ref().map(|p| {
                                    format!("chrome-extension://{}/{}", ext.id, p.trim_start_matches('/'))
                                })
                            }
                        });
                        match target {
                            Some(t) => DnrVerdict::Redirect(t),
                            None => continue,
                        }
                    }
                    _ => continue,
                };
                let replace = match &best {
                    None => true,
                    Some((prio, _)) => {
                        rule.priority > *prio
                            || (rule.priority == *prio && verdict == DnrVerdict::Allow)
                    }
                };
                if replace {
                    best = Some((rule.priority, verdict));
                }
            }
        }
        best.map(|(_, v)| v).unwrap_or(DnrVerdict::None)
    }

    pub fn scripts_for_url(&self, url: &str, phase: &str) -> Vec<(String, Vec<String>, Vec<String>)> {
        let g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        for ext in g.exts.values().filter(|e| e.on) {
            let mut css_out = Vec::new();
            let mut js_out = Vec::new();
            for rule in ext.content_scripts.iter().chain(ext.dynamic_scripts.iter()) {
                let run_at = if rule.run_at.is_empty() { "document_idle" } else { rule.run_at.as_str() };
                if run_at != phase || !matches_content_script(rule, url) {
                    continue;
                }
                for rel in &rule.css {
                    if let Some(bytes) = read_ext_file(&ext.dir, rel) {
                        if let Ok(text) = String::from_utf8(bytes) {
                            css_out.push(text);
                        }
                    }
                }
                for rel in &rule.js {
                    if let Some(bytes) = read_ext_file(&ext.dir, rel) {
                        if let Ok(text) = String::from_utf8(bytes) {
                            js_out.push(text);
                        }
                    }
                }
                js_out.extend(rule.js_code.iter().cloned());
            }
            if !css_out.is_empty() || !js_out.is_empty() {
                out.push((ext.id.clone(), css_out, js_out));
            }
        }
        out
    }

    pub fn tick_alarms(&self) -> Vec<(String, Value)> {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        if g.last_alarm_check.elapsed() < Duration::from_millis(500) {
            return g.pending_alarms.drain(..).collect();
        }
        g.last_alarm_check = Instant::now();
        let now = now_ms();
        let mut fired = Vec::new();
        for ext in g.exts.values_mut().filter(|e| e.on) {
            let mut drop_names = Vec::new();
            for alarm in ext.alarms.values_mut() {
                if now >= alarm.scheduled_ms {
                    fired.push((
                        ext.id.clone(),
                        json!({
                            "name": alarm.name,
                            "scheduledTime": alarm.scheduled_ms,
                            "periodInMinutes": alarm.period_ms.map(|p| p as f64 / 60_000.0)
                        }),
                    ));
                    if let Some(period) = alarm.period_ms.filter(|&p| p > 0) {
                        alarm.scheduled_ms = now + period;
                    } else {
                        drop_names.push(alarm.name.clone());
                    }
                }
            }
            for n in drop_names {
                ext.alarms.remove(&n);
            }
        }
        g.pending_alarms.extend(fired);
        g.pending_alarms.drain(..).collect()
    }

    pub fn i18n_message(&self, ext_id: &str, key: &str, subs: &[String]) -> String {
        let Ok(g) = self.inner.lock() else { return String::new() };
        let Some(ext) = g.exts.get(ext_id) else { return String::new() };
        resolve_i18n_msg(&ext.locales, key, subs).unwrap_or_default()
    }

    pub fn handle_rpc(
        &self,
        ext_id: &str,
        method: &str,
        args: Value,
        emit_host: &mut dyn FnMut(HostCmd),
    ) -> Result<Value, String> {
        for api in UNSUPPORTED_APIS {
            if method.starts_with(&format!("{api}.")) {
                return Err(format!("501 NOT_IMPLEMENTED: chrome.{method} is not supported on Madify Engine"));
            }
        }
        let mut g = self.inner.lock().map_err(|_| "extension runtime lock poisoned".to_string())?;
        if !g.exts.contains_key(ext_id) {
            return Err(format!("extension {ext_id} not loaded"));
        }

        match method {
            "runtime.openOptionsPage" => {
                emit_host(HostCmd::OpenOptions { ext_id: ext_id.into() });
                Ok(Value::Null)
            }
            "storage.get" => {
                let area = args["area"].as_str().unwrap_or("local");
                let ext = g.exts.get(ext_id).unwrap();
                let map = match area {
                    "sync" => &ext.storage.sync,
                    "session" => &ext.storage.session,
                    _ => &ext.storage.local,
                };
                Ok(storage_get(map, args.get("keys")))
            }
            "storage.set" => {
                let area = args["area"].as_str().unwrap_or("local").to_string();
                let Some(items) = args.get("items").and_then(Value::as_object) else {
                    return Err("items must be object".into());
                };
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                let map = match area.as_str() {
                    "sync" => &mut ext.storage.sync,
                    "session" => &mut ext.storage.session,
                    _ => &mut ext.storage.local,
                };
                for (k, v) in items {
                    map.insert(k.clone(), v.clone());
                }
                if area != "session" {
                    save_storage(&data_dir, ext_id, &ext.storage);
                }
                Ok(Value::Null)
            }
            "storage.remove" => {
                let area = args["area"].as_str().unwrap_or("local").to_string();
                let keys: Vec<String> = match args.get("keys") {
                    Some(Value::String(s)) => vec![s.clone()],
                    Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_str).map(String::from).collect(),
                    _ => Vec::new(),
                };
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                let map = match area.as_str() {
                    "sync" => &mut ext.storage.sync,
                    "session" => &mut ext.storage.session,
                    _ => &mut ext.storage.local,
                };
                for k in keys {
                    map.remove(&k);
                }
                if area != "session" {
                    save_storage(&data_dir, ext_id, &ext.storage);
                }
                Ok(Value::Null)
            }
            "storage.clear" => {
                let area = args["area"].as_str().unwrap_or("local").to_string();
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                let map = match area.as_str() {
                    "sync" => &mut ext.storage.sync,
                    "session" => &mut ext.storage.session,
                    _ => &mut ext.storage.local,
                };
                map.clear();
                if area != "session" {
                    save_storage(&data_dir, ext_id, &ext.storage);
                }
                Ok(Value::Null)
            }
            "tabs.query" => Ok(Value::Array(query_tabs(&g.tabs, &args))),
            "tabs.get" => {
                let id = args["tabId"].as_u64().unwrap_or(0);
                g.tabs.iter().find(|t| t.id == id).map(tab_to_json).ok_or_else(|| "tab not found".into())
            }
            "tabs.getCurrent" => Ok(g.tabs.iter().find(|t| t.active).map(tab_to_json).unwrap_or(Value::Null)),
            "tabs.create" => {
                let url = args["url"].as_str().unwrap_or("madify://home").to_string();
                let active = args["active"].as_bool().unwrap_or(true);
                emit_host(HostCmd::TabCreate { url: url.clone(), active });
                Ok(json!({ "url": url, "active": active }))
            }
            "tabs.update" => {
                let tab_id = args["tabId"].as_u64();
                let url = args["url"].as_str().map(String::from);
                let active = args["active"].as_bool();
                let pinned = args["pinned"].as_bool();
                let muted = args["muted"].as_bool();
                emit_host(HostCmd::TabUpdate { tab_id, url, active, pinned, muted });
                Ok(tab_id
                    .and_then(|id| g.tabs.iter().find(|t| t.id == id))
                    .or_else(|| g.tabs.iter().find(|t| t.active))
                    .map(tab_to_json)
                    .unwrap_or(Value::Null))
            }
            "tabs.remove" => {
                let tab_ids = match args.get("tabIds") {
                    Some(Value::Number(n)) => n.as_u64().into_iter().collect(),
                    Some(Value::Array(a)) => a.iter().filter_map(Value::as_u64).collect(),
                    _ => Vec::new(),
                };
                emit_host(HostCmd::TabRemove { tab_ids });
                Ok(Value::Null)
            }
            "tabs.reload" => {
                emit_host(HostCmd::TabReload { tab_id: args["tabId"].as_u64() });
                Ok(Value::Null)
            }
            "tabs.goBack" => {
                emit_host(HostCmd::TabBack { tab_id: args["tabId"].as_u64() });
                Ok(Value::Null)
            }
            "tabs.goForward" => {
                emit_host(HostCmd::TabForward { tab_id: args["tabId"].as_u64() });
                Ok(Value::Null)
            }
            "windows.getCurrent" | "windows.getLastFocused" | "windows.get" => {
                let pop = args["populate"].as_bool().unwrap_or(false);
                Ok(window_json(&g.tabs, pop))
            }
            "windows.getAll" => {
                let pop = args["populate"].as_bool().unwrap_or(false);
                Ok(Value::Array(vec![window_json(&g.tabs, pop)]))
            }
            "windows.create" => {
                let url = args["url"].as_str().map(String::from);
                let incognito = args["incognito"].as_bool().unwrap_or(false);
                emit_host(HostCmd::WindowCreate { url, incognito });
                Ok(window_json(&g.tabs, false))
            }
            "scripting.executeScript" => {
                let tab_id = args["target"]["tabId"].as_u64().unwrap_or(0);
                let ext = g.exts.get(ext_id).unwrap();
                let mut js = String::new();
                for f in args["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    if let Some(bytes) = read_ext_file(&ext.dir, f) {
                        if let Ok(text) = String::from_utf8(bytes) {
                            js.push_str(&text);
                            js.push('\n');
                        }
                    }
                }
                if let Some(code) = args["func"].as_str() {
                    js.push_str(code);
                }
                emit_host(HostCmd::InjectScript { tab_id, js });
                Ok(json!([]))
            }
            "scripting.insertCSS" => {
                let tab_id = args["target"]["tabId"].as_u64().unwrap_or(0);
                let ext = g.exts.get(ext_id).unwrap();
                let mut css = args["css"].as_str().unwrap_or("").to_string();
                for f in args["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    if let Some(bytes) = read_ext_file(&ext.dir, f) {
                        if let Ok(text) = String::from_utf8(bytes) {
                            css.push_str(&text);
                            css.push('\n');
                        }
                    }
                }
                emit_host(HostCmd::InjectCss { tab_id, css });
                Ok(Value::Null)
            }
            "scripting.registerContentScripts" | "userScripts.register" => {
                let Some(arr) = args.as_array() else {
                    return Err("scripts must be array".into());
                };
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                for item in arr {
                    let rule = parse_dynamic_script(item);
                    if !rule.id.is_empty() {
                        ext.dynamic_scripts.retain(|s| s.id != rule.id);
                        ext.dynamic_scripts.push(rule);
                    }
                }
                save_dynamic_scripts(&data_dir, ext_id, &ext.dynamic_scripts);
                Ok(Value::Null)
            }
            "scripting.unregisterContentScripts" | "userScripts.unregister" => {
                let ids: Option<Vec<String>> = args["ids"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect());
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                match ids {
                    Some(list) => ext.dynamic_scripts.retain(|s| !list.contains(&s.id)),
                    None => ext.dynamic_scripts.clear(),
                }
                save_dynamic_scripts(&data_dir, ext_id, &ext.dynamic_scripts);
                Ok(Value::Null)
            }
            "scripting.getRegisteredContentScripts" | "userScripts.getScripts" => {
                let ext = g.exts.get(ext_id).unwrap();
                Ok(serde_json::to_value(&ext.dynamic_scripts).unwrap_or(json!([])))
            }
            "declarativeNetRequest.getDynamicRules" => {
                let ext = g.exts.get(ext_id).unwrap();
                Ok(serde_json::to_value(&ext.dnr_dynamic).unwrap_or(json!([])))
            }
            "declarativeNetRequest.updateDynamicRules" => {
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                if let Some(rm) = args["removeRuleIds"].as_array() {
                    let drop_ids: Vec<i64> = rm.iter().filter_map(Value::as_i64).collect();
                    ext.dnr_dynamic.retain(|r| !drop_ids.contains(&r.id));
                }
                if let Some(add) = args["addRules"].as_array() {
                    for r in add {
                        if let Ok(rule) = serde_json::from_value::<DnrRule>(r.clone()) {
                            ext.dnr_dynamic.retain(|x| x.id != rule.id);
                            ext.dnr_dynamic.push(rule);
                        }
                    }
                }
                save_dnr_dynamic(&data_dir, ext_id, &ext.dnr_dynamic);
                Ok(Value::Null)
            }
            "action.setBadgeText" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                ext.badge_text = args["text"].as_str().unwrap_or("").into();
                Ok(Value::Null)
            }
            "action.getBadgeText" => Ok(Value::String(g.exts.get(ext_id).unwrap().badge_text.clone())),
            "action.setBadgeBackgroundColor" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                ext.badge_color = args["color"].to_string();
                Ok(Value::Null)
            }
            "action.clicked" => {
                emit_host(HostCmd::ActionClicked);
                Ok(Value::Null)
            }
            "alarms.create" => {
                let name = args["name"].as_str().unwrap_or("").to_string();
                let info = &args["alarmInfo"];
                let now = now_ms();
                let when = info["when"].as_f64().map(|w| w.max(0.0) as u64);
                let delay = info["delayInMinutes"].as_f64().map(|m| (m.max(0.0) * 60_000.0) as u64);
                let period = info["periodInMinutes"].as_f64().map(|m| (m.max(0.0) * 60_000.0) as u64);
                let scheduled_ms = when.or_else(|| delay.map(|d| now + d)).or_else(|| period.map(|p| now + p)).unwrap_or(now);
                let ext = g.exts.get_mut(ext_id).unwrap();
                ext.alarms.insert(name.clone(), AlarmInfo { name, scheduled_ms, period_ms: period });
                Ok(Value::Null)
            }
            "alarms.get" => {
                let name = args["name"].as_str().unwrap_or("");
                let ext = g.exts.get(ext_id).unwrap();
                Ok(ext
                    .alarms
                    .get(name)
                    .map(|a| json!({ "name": a.name, "scheduledTime": a.scheduled_ms, "periodInMinutes": a.period_ms.map(|p| p as f64 / 60_000.0) }))
                    .unwrap_or(Value::Null))
            }
            "alarms.getAll" => {
                let ext = g.exts.get(ext_id).unwrap();
                Ok(Value::Array(
                    ext.alarms
                        .values()
                        .map(|a| json!({ "name": a.name, "scheduledTime": a.scheduled_ms, "periodInMinutes": a.period_ms.map(|p| p as f64 / 60_000.0) }))
                        .collect(),
                ))
            }
            "alarms.clear" => {
                let name = args["name"].as_str().unwrap_or("");
                Ok(Value::Bool(g.exts.get_mut(ext_id).unwrap().alarms.remove(name).is_some()))
            }
            "alarms.clearAll" => {
                g.exts.get_mut(ext_id).unwrap().alarms.clear();
                Ok(Value::Bool(true))
            }
            "permissions.contains" | "permissions.request" => {
                let ext = g.exts.get(ext_id).unwrap();
                let has_p = args["permissions"].as_array().into_iter().flatten().filter_map(Value::as_str).all(|p| ext.permissions.iter().any(|h| h == p));
                let has_o = args["origins"].as_array().into_iter().flatten().filter_map(Value::as_str).all(|o| ext.permissions.iter().any(|h| h == o || h == "<all_urls>" || match_pattern(h, o)));
                Ok(Value::Bool(has_p && has_o))
            }
            "permissions.getAll" => {
                let ext = g.exts.get(ext_id).unwrap();
                let origins: Vec<&String> = ext.permissions.iter().filter(|p| p.contains("://") || *p == "<all_urls>").collect();
                let permissions: Vec<&String> = ext.permissions.iter().filter(|p| !p.contains("://") && *p != "<all_urls>").collect();
                Ok(json!({ "permissions": permissions, "origins": origins }))
            }
            "cookies.get" | "cookies.getAll" => {
                let url = args["url"].as_str().unwrap_or("").to_string();
                let name = args["name"].as_str().map(String::from);
                drop(g);
                let (tx, rx) = std::sync::mpsc::channel();
                emit_host(HostCmd::CookiesGet { url, name, reply: tx });
                rx.recv_timeout(Duration::from_secs(2)).map_err(|_| "cookies request timed out".into())
            }
            "cookies.set" => {
                emit_host(HostCmd::CookiesSet {
                    url: args["url"].as_str().unwrap_or("").to_string(),
                    name: args["name"].as_str().unwrap_or("").to_string(),
                    value: args["value"].as_str().unwrap_or("").to_string(),
                    domain: args["domain"].as_str().map(String::from),
                    path: args["path"].as_str().map(String::from),
                });
                Ok(args)
            }
            "cookies.remove" => {
                emit_host(HostCmd::CookiesRemove {
                    url: args["url"].as_str().unwrap_or("").to_string(),
                    name: args["name"].as_str().unwrap_or("").to_string(),
                });
                Ok(args)
            }
            "downloads.download" => {
                let Some(url) = args["url"].as_str().map(String::from) else {
                    return Err("url required".into());
                };
                emit_host(HostCmd::Download { url, filename: args["filename"].as_str().map(String::from) });
                Ok(json!(1))
            }
            "contextMenus.create" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let id = args["id"].as_str().map(String::from).unwrap_or_else(|| format!("menu_{}", ext.context_menus.len()));
                ext.context_menus.push(args);
                Ok(Value::String(id))
            }
            "contextMenus.removeAll" => {
                g.exts.get_mut(ext_id).unwrap().context_menus.clear();
                Ok(Value::Null)
            }
            "notifications.create" => {
                let title = args["options"]["title"].as_str().unwrap_or("Extension").to_string();
                let message = args["options"]["message"].as_str().unwrap_or("").to_string();
                emit_host(HostCmd::Notify { title, message });
                Ok(Value::String(args["notificationId"].as_str().unwrap_or("notif").to_string()))
            }
            _ => Err(format!("501 NOT_IMPLEMENTED: chrome.{method} is not implemented on Madify Engine")),
        }
    }
}

fn load_ext_from_dir(id: &str, dir: &Path, data_dir: &Path, locale: &str, on: bool) -> Result<LoadedExt, String> {
    let manifest_raw = std::fs::read(dir.join("manifest.json")).map_err(|e| e.to_string())?;
    let manifest: Value = serde_json::from_slice(manifest_raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&manifest_raw)).map_err(|e| e.to_string())?;
    if manifest["manifest_version"].as_u64() != Some(3) {
        return Err("Only Manifest V3 extensions are supported".into());
    }
    let default_locale = manifest["default_locale"].as_str().unwrap_or("en").to_string();
    let locales = load_locales(dir, locale, &default_locale);
    let list_str = |v: &Value| -> Vec<String> {
        v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
    };
    let mut permissions = list_str(&manifest["permissions"]);
    permissions.extend(list_str(&manifest["host_permissions"]));

    let content_scripts: Vec<ContentScriptRule> = manifest["content_scripts"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(idx, cs)| ContentScriptRule {
            id: format!("__manifest_{idx}"),
            matches: list_str(&cs["matches"]),
            exclude_matches: list_str(&cs["exclude_matches"]),
            include_globs: list_str(&cs["include_globs"]),
            exclude_globs: list_str(&cs["exclude_globs"]),
            js: list_str(&cs["js"]),
            css: list_str(&cs["css"]),
            js_code: Vec::new(),
            run_at: cs["run_at"].as_str().unwrap_or("document_idle").into(),
            all_frames: cs["all_frames"].as_bool().unwrap_or(false),
            world: cs["world"].as_str().unwrap_or("ISOLATED").into(),
        })
        .collect();

    let mut dnr_static = Vec::new();
    for res in manifest["declarative_net_request"]["rule_resources"].as_array().into_iter().flatten() {
        if !res["enabled"].as_bool().unwrap_or(false) {
            continue;
        }
        if let Some(p) = res["path"].as_str() {
            if let Some(bytes) = read_ext_file(dir, p) {
                if let Ok(rules) = serde_json::from_slice::<Vec<DnrRule>>(&bytes) {
                    dnr_static.extend(rules);
                }
            }
        }
    }

    let options_page = manifest["options_ui"]["page"].as_str().or_else(|| manifest["options_page"].as_str()).unwrap_or("").trim_start_matches('/').to_string();
    let popup_page = manifest["action"]["default_popup"].as_str().unwrap_or("").trim_start_matches('/').to_string();
    let service_worker = manifest["background"]["service_worker"].as_str().unwrap_or("").trim_start_matches('/').to_string();
    #[cfg(test)]
    let raw_name = manifest["name"].as_str().unwrap_or(id);
    #[cfg(test)]
    let name = resolve_i18n_msg(&locales, raw_name, &[]).unwrap_or_else(|| raw_name.to_string());

    Ok(LoadedExt {
        id: id.into(),
        dir: dir.to_path_buf(),
        on,
        manifest,
        #[cfg(test)]
        name,
        options_page,
        popup_page,
        service_worker,
        permissions,
        content_scripts,
        dynamic_scripts: load_dynamic_scripts(data_dir, id),
        dnr_static,
        dnr_dynamic: load_dnr_dynamic(data_dir, id),
        locales,
        storage: load_storage(data_dir, id),
        alarms: HashMap::new(),
        badge_text: String::new(),
        badge_color: String::new(),
        context_menus: Vec::new(),
    })
}

fn load_locales(dir: &Path, locale: &str, default_locale: &str) -> HashMap<String, Value> {
    let mut map = HashMap::new();
    let norm = locale.replace('-', "_");
    let lang_only = norm.split('_').next().unwrap_or("en");
    for cand in ["en", default_locale, lang_only, norm.as_str()] {
        if cand.is_empty() {
            continue;
        }
        let path = dir.join("_locales").join(cand).join("messages.json");
        let Ok(raw) = std::fs::read(path) else { continue };
        let Ok(Value::Object(obj)) = serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw)) else { continue };
        for (k, v) in obj {
            map.insert(k.to_ascii_lowercase(), v);
        }
    }
    map
}

pub fn resolve_i18n_msg(locales: &HashMap<String, Value>, key: &str, subs: &[String]) -> Option<String> {
    let name = key.strip_prefix("__MSG_").and_then(|s| s.strip_suffix("__")).unwrap_or(key);
    let entry = locales.get(&name.to_ascii_lowercase())?;
    let mut msg = entry["message"].as_str()?.to_string();
    if let Some(placeholders) = entry["placeholders"].as_object() {
        for (ph_name, ph_val) in placeholders {
            if let Some(content) = ph_val["content"].as_str() {
                let mut val = content.to_string();
                for (idx, sub) in subs.iter().enumerate() {
                    val = val.replace(&format!("${}", idx + 1), sub);
                }
                let needle = format!("${}$", ph_name.to_ascii_uppercase());
                msg = replace_ascii_ci(&msg, &needle, &val);
            }
        }
    }
    for (idx, sub) in subs.iter().enumerate() {
        msg = msg.replace(&format!("${}", idx + 1), sub);
    }
    Some(msg.replace("$$", "$"))
}

fn replace_ascii_ci(haystack: &str, needle_upper: &str, repl: &str) -> String {
    let h_up = haystack.to_ascii_uppercase();
    let mut out = String::with_capacity(haystack.len());
    let mut i = 0;
    while let Some(pos) = h_up[i..].find(needle_upper) {
        let start = i + pos;
        out.push_str(&haystack[i..start]);
        out.push_str(repl);
        i = start + needle_upper.len();
    }
    out.push_str(&haystack[i..]);
    out
}

fn ext_data_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("ekstensi_data")
}

fn load_storage(data_dir: &Path, id: &str) -> ExtStorage {
    std::fs::read(ext_data_dir(data_dir).join(format!("{id}.storage.json")))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_storage(data_dir: &Path, id: &str, storage: &ExtStorage) {
    let dir = ext_data_dir(data_dir);
    let _ = std::fs::create_dir_all(&dir);
    let tmp = dir.join(format!("{id}.storage.tmp"));
    let dst = dir.join(format!("{id}.storage.json"));
    if let Ok(bytes) = serde_json::to_vec(storage) {
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &dst);
        }
    }
}

fn load_dynamic_scripts(data_dir: &Path, id: &str) -> Vec<ContentScriptRule> {
    std::fs::read(ext_data_dir(data_dir).join(format!("{id}.scripts.json")))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_dynamic_scripts(data_dir: &Path, id: &str, rules: &[ContentScriptRule]) {
    let dir = ext_data_dir(data_dir);
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(bytes) = serde_json::to_vec(rules) {
        let _ = std::fs::write(dir.join(format!("{id}.scripts.json")), bytes);
    }
}

fn load_dnr_dynamic(data_dir: &Path, id: &str) -> Vec<DnrRule> {
    std::fs::read(ext_data_dir(data_dir).join(format!("{id}.dnr.json")))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_dnr_dynamic(data_dir: &Path, id: &str, rules: &[DnrRule]) {
    let dir = ext_data_dir(data_dir);
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(bytes) = serde_json::to_vec(rules) {
        let _ = std::fs::write(dir.join(format!("{id}.dnr.json")), bytes);
    }
}

fn storage_get(map: &BTreeMap<String, Value>, keys: Option<&Value>) -> Value {
    let mut out = serde_json::Map::new();
    match keys {
        None | Some(Value::Null) => {
            for (k, v) in map {
                out.insert(k.clone(), v.clone());
            }
        }
        Some(Value::String(k)) => {
            if let Some(v) = map.get(k) {
                out.insert(k.clone(), v.clone());
            }
        }
        Some(Value::Array(arr)) => {
            for k in arr.iter().filter_map(Value::as_str) {
                if let Some(v) = map.get(k) {
                    out.insert(k.into(), v.clone());
                }
            }
        }
        Some(Value::Object(defaults)) => {
            for (k, def_v) in defaults {
                out.insert(k.clone(), map.get(k).cloned().unwrap_or_else(|| def_v.clone()));
            }
        }
        _ => {}
    }
    Value::Object(out)
}

fn parse_dynamic_script(item: &Value) -> ContentScriptRule {
    let list = |v: &Value| -> Vec<String> {
        v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
    };
    ContentScriptRule {
        id: item["id"].as_str().unwrap_or("").into(),
        matches: list(&item["matches"]),
        exclude_matches: list(&item["excludeMatches"]),
        include_globs: list(&item["includeGlobs"]),
        exclude_globs: list(&item["excludeGlobs"]),
        js: list(&item["js"]),
        css: list(&item["css"]),
        js_code: Vec::new(),
        run_at: item["runAt"].as_str().unwrap_or("document_idle").into(),
        all_frames: item["allFrames"].as_bool().unwrap_or(false),
        world: item["world"].as_str().unwrap_or("ISOLATED").into(),
    }
}

fn query_tabs(tabs: &[TabSnap], info: &Value) -> Vec<Value> {
    tabs.iter()
        .filter(|t| {
            info["active"].as_bool().is_none_or(|a| t.active == a)
                && info["pinned"].as_bool().is_none_or(|p| t.pinned == p)
                && info["audible"].as_bool().is_none_or(|a| t.audible == a)
                && info["url"].as_str().is_none_or(|pat| match_pattern(pat, &t.url))
        })
        .map(tab_to_json)
        .collect()
}

fn tab_to_json(t: &TabSnap) -> Value {
    json!({
        "id": t.id, "index": t.index, "windowId": t.window_id,
        "active": t.active, "highlighted": t.active, "selected": t.active,
        "pinned": t.pinned, "url": t.url, "title": t.title,
        "status": if t.loading { "loading" } else { "complete" },
        "audible": t.audible, "mutedInfo": { "muted": t.muted }
    })
}

fn window_json(tabs: &[TabSnap], populate: bool) -> Value {
    let mut w = json!({ "id": 1, "focused": true, "incognito": false, "alwaysOnTop": false, "state": "normal", "type": "normal" });
    if populate {
        w["tabs"] = Value::Array(tabs.iter().map(tab_to_json).collect());
    }
    w
}

pub fn is_safe_rel_path(rel: &str) -> bool {
    !rel.is_empty() && !rel.contains('\0') && !rel.contains('\\') && !rel.contains(':') && !rel.split('/').any(|s| s == "..")
}

fn read_ext_file(dir: &Path, rel: &str) -> Option<Vec<u8>> {
    let clean = rel.trim_start_matches('/');
    if !is_safe_rel_path(clean) {
        return None;
    }
    std::fs::read(dir.join(clean.replace('/', "\\"))).ok()
}

pub fn mime_for(path: &str) -> &'static str {
    match path.split(['?', '#']).next().unwrap_or(path).rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" | "cjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti, mut star_p, mut star_t) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn match_pattern(pattern: &str, url: &str) -> bool {
    if pattern == "<all_urls>" {
        return url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file://") || url.starts_with("ftp://");
    }
    let (Some((p_scheme, p_rest)), Some((u_scheme, u_rest))) = (pattern.split_once("://"), url.split_once("://")) else {
        return false;
    };
    let scheme_ok = if p_scheme == "*" {
        u_scheme.eq_ignore_ascii_case("http") || u_scheme.eq_ignore_ascii_case("https")
    } else {
        p_scheme.eq_ignore_ascii_case(u_scheme)
    };
    if !scheme_ok {
        return false;
    }
    let (p_host, p_path) = p_rest.find('/').map_or((p_rest, "/*"), |i| (&p_rest[..i], &p_rest[i..]));
    let (u_host_port, u_path) = u_rest.find('/').map_or((u_rest, "/"), |i| (&u_rest[..i], &u_rest[i..]));
    let u_host = u_host_port.split(':').next().unwrap_or(u_host_port).to_ascii_lowercase();
    let p_host_low = p_host.split(':').next().unwrap_or(p_host).to_ascii_lowercase();
    let host_ok = if p_host_low == "*" || p_host_low.is_empty() {
        true
    } else if let Some(suf) = p_host_low.strip_prefix("*.") {
        u_host == suf || (u_host.len() > suf.len() && u_host.ends_with(suf) && u_host.as_bytes()[u_host.len() - suf.len() - 1] == b'.')
    } else {
        u_host == p_host_low
    };
    host_ok && glob_match(p_path, u_path.split('#').next().unwrap_or(u_path))
}

pub fn matches_content_script(rule: &ContentScriptRule, url: &str) -> bool {
    let inc = rule.matches.iter().any(|p| match_pattern(p, url)) || rule.include_globs.iter().any(|g| glob_match(g, url));
    inc && !rule.exclude_matches.iter().any(|p| match_pattern(p, url)) && !rule.exclude_globs.iter().any(|g| glob_match(g, url))
}

fn domain_matches(host: &str, domain: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    let d = domain.trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    h == d || (h.len() > d.len() && h.ends_with(&d) && h.as_bytes()[h.len() - d.len() - 1] == b'.')
}

fn dnr_matches(cond: &DnrCondition, url: &str, initiator: Option<&str>, resource_type: &str) -> bool {
    if !cond.resource_types.is_empty() && !cond.resource_types.iter().any(|t| t.eq_ignore_ascii_case(resource_type)) {
        return false;
    }
    if cond.excluded_resource_types.iter().any(|t| t.eq_ignore_ascii_case(resource_type)) {
        return false;
    }
    let req_host = host_of(url);
    if !cond.request_domains.is_empty() && !cond.request_domains.iter().any(|d| domain_matches(req_host, d)) {
        return false;
    }
    if cond.excluded_request_domains.iter().any(|d| domain_matches(req_host, d)) {
        return false;
    }
    let init_host = initiator.map(host_of).unwrap_or("");
    let init_inc: Vec<&String> = cond.initiator_domains.iter().chain(cond.domains.iter()).collect();
    if !init_inc.is_empty() && !init_inc.iter().any(|d| domain_matches(init_host, d)) {
        return false;
    }
    if cond.excluded_initiator_domains.iter().chain(cond.excluded_domains.iter()).any(|d| domain_matches(init_host, d)) {
        return false;
    }
    cond.url_filter.as_deref().is_none_or(|f| dnr_url_filter_matches(f, url, cond.case_sensitive))
}

pub fn dnr_url_filter_matches(filter: &str, url: &str, case_sensitive: bool) -> bool {
    let (f, u) = if case_sensitive { (filter.to_string(), url.to_string()) } else { (filter.to_ascii_lowercase(), url.to_ascii_lowercase()) };
    if f.is_empty() || f == "*" {
        return true;
    }
    let (domain_anchor, f) = f.strip_prefix("||").map_or((false, f.as_str()), |r| (true, r));
    let (start_anchor, f) = if !domain_anchor { f.strip_prefix('|').map_or((false, f), |r| (true, r)) } else { (false, f) };
    let (end_anchor, f) = f.strip_suffix('|').map_or((false, f), |r| (true, r));
    if domain_anchor {
        let Some(after) = u.split_once("://").map(|(_, r)| r) else { return false };
        if dnr_match_at(f, after, end_anchor) {
            return true;
        }
        for (idx, b) in after.bytes().enumerate() {
            if matches!(b, b'/' | b'?' | b'#') {
                break;
            }
            if b == b'.' && dnr_match_at(f, &after[idx + 1..], end_anchor) {
                return true;
            }
        }
        false
    } else if start_anchor {
        dnr_match_at(f, &u, end_anchor)
    } else {
        (0..=u.len()).any(|s| u.is_char_boundary(s) && dnr_match_at(f, &u[s..], end_anchor))
    }
}

fn dnr_match_at(filter: &str, text: &str, end_anchor: bool) -> bool {
    let (fb, tb) = (filter.as_bytes(), text.as_bytes());
    let (mut fi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while fi < fb.len() {
        let fc = fb[fi];
        if fc == b'*' {
            star = Some((fi + 1, ti));
            fi += 1;
            continue;
        }
        let matched = if fc == b'^' {
            ti == tb.len() || !(tb[ti].is_ascii_alphanumeric() || matches!(tb[ti], b'_' | b'-' | b'.' | b'%'))
        } else {
            ti < tb.len() && tb[ti] == fc
        };
        if matched {
            fi += 1;
            if !(fc == b'^' && ti == tb.len()) {
                ti += 1;
            }
        } else if let Some((sf, st)) = star {
            if st < tb.len() {
                star = Some((sf, st + 1));
                fi = sf;
                ti = st + 1;
            } else {
                return false;
            }
        } else {
            return false;
        }
    }
    !end_anchor || ti == tb.len()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mv3_manifest_dnr_storage_i18n_and_errors() {
        let tmp = std::env::temp_dir().join(format!("madify-own-ext-{}", std::process::id()));
        let ext_dir = tmp.join("ext1");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(ext_dir.join("_locales/en")).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"__MSG_name__","version":"1.0","default_locale":"en",
                "permissions":["storage","declarativeNetRequest"],"host_permissions":["<all_urls>"],
                "content_scripts":[{"matches":["https://example.com/*"],"js":["cs.js"],"run_at":"document_end"}],
                "declarative_net_request":{"rule_resources":[{"id":"r","enabled":true,"path":"rules.json"}]}}"#,
        ).unwrap();
        std::fs::write(ext_dir.join("_locales/en/messages.json"), r#"{"name":{"message":"Test $W$","placeholders":{"w":{"content":"$1"}}}}"#).unwrap();
        std::fs::write(ext_dir.join("cs.js"), "document.title = 'Patched';").unwrap();
        std::fs::write(ext_dir.join("rules.json"), r#"[{"id":1,"priority":1,"action":{"type":"block"},"condition":{"urlFilter":"||ads.example^","resourceTypes":["script"]}},{"id":2,"priority":2,"action":{"type":"allow"},"condition":{"urlFilter":"||ok.ads.example^","resourceTypes":["script"]}}]"#).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en");
        rt.sync(&[("ext1".into(), ext_dir.clone(), true, false)]);
        assert_eq!(rt.meta("ext1").unwrap().name, "Test $1");
        assert_eq!(rt.check_dnr("https://ads.example/a.js", None, "script"), DnrVerdict::Block);
        assert_eq!(rt.check_dnr("https://ok.ads.example/a.js", None, "script"), DnrVerdict::Allow);
        assert_eq!(rt.scripts_for_url("https://example.com/", "document_end").len(), 1);
        assert!(rt.handle_rpc("ext1", "storage.set", json!({"area":"local","items":{"k":7}}), &mut |_| {}).is_ok());

        let rt2 = ExtRuntime::new(tmp.clone(), "en");
        rt2.sync(&[("ext1".into(), ext_dir, true, false)]);
        assert_eq!(rt2.handle_rpc("ext1", "storage.get", json!({"area":"local","keys":["k"]}), &mut |_| {}).unwrap()["k"], 7);
        assert!(rt2.handle_rpc("ext1", "tabCapture.capture", json!({}), &mut |_| {}).unwrap_err().contains("501"));
        assert!(!is_safe_rel_path("../secret"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
