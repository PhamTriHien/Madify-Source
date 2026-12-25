use crate::store::host_of;
use crate::web::net::CookieJar;
use crate::web::regex::{JsRegex, RegexFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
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
    TabCreate { url: String, active: bool, reply_id: u64 },
    TabUpdate { tab_id: Option<u64>, url: Option<String>, active: Option<bool>, pinned: Option<bool>, muted: Option<bool>, reply_id: u64 },
    TabRemove { tab_ids: Vec<u64> },
    TabReload { tab_id: Option<u64> },
    TabBack { tab_id: Option<u64> },
    TabForward { tab_id: Option<u64> },
    WindowCreate { url: Option<String>, incognito: bool },
    OpenOptions { ext_id: String },
    ActionClicked { ext_id: String },
    ActionUpdated,
    Download { url: String, filename: Option<String>, reply_id: u64 },
    InjectScript { ext_id: String, tab_id: u64, js: String, world: String, reply_id: u64 },
    InjectCss { ext_id: String, tab_id: u64, css: String },
    RemoveCss { ext_id: String, tab_id: u64, css_key: Option<String> },
    StorageChanged { ext_id: String, area: String, changes: Value },
    Notify { title: String, message: String },
    BookmarkCreate { title: String, url: String, folder: String, reply_id: u64 },
    BookmarkRemove { id: String, reply_id: u64 },
    CaptureVisibleTab { tab_id: Option<u64>, format: String, reply_id: u64 },
    HistoryDeleteUrl { url: String },
    HistoryDeleteAll,
    DownloadAct { id: u64, act: u8 },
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

fn default_user_script_world() -> String {
    "USER_SCRIPT".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserScriptEntry {
    pub id: String,
    #[serde(default)]
    pub matches: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_matches: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include_globs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_globs: Vec<String>,
    #[serde(default = "default_run_at")]
    pub run_at: String,
    #[serde(default)]
    pub all_frames: bool,
    #[serde(default = "default_user_script_world")]
    pub world: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world_id: Option<String>,
    #[serde(default)]
    pub js: Vec<Value>,
}

#[derive(Clone, Debug)]
pub struct MatchedScript {
    pub ext_id: String,
    pub world: String,
    pub css: Vec<String>,
    pub js: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DnrHeaderOp {
    pub header: String,
    pub operation: String,
    #[serde(default)]
    pub value: Option<String>,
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
    #[serde(rename = "requestHeaders", default)]
    pub request_headers: Vec<DnrHeaderOp>,
    #[serde(rename = "responseHeaders", default)]
    pub response_headers: Vec<DnrHeaderOp>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DnrRedirect {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(rename = "extensionPath", alias = "extension_path", default)]
    pub extension_path: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DnrCondition {
    #[serde(rename = "urlFilter", default)]
    pub url_filter: Option<String>,
    #[serde(rename = "regexFilter", default)]
    pub regex_filter: Option<String>,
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
    #[serde(default, rename = "domainType")]
    pub domain_type: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DnrVerdict {
    #[default]
    None,
    Allow,
    Block,
    Redirect(String),
}

#[derive(Clone, Debug, Default)]
pub struct DnrDecision {
    pub verdict: DnrVerdict,
    pub req_headers: Vec<DnrHeaderOp>,
    pub resp_headers: Vec<DnrHeaderOp>,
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

#[derive(Clone, Debug, Default)]
struct ActionState {
    badge_text: String,
    badge_color: u32,
    badge_text_color: String,
    title: String,
    popup: String,
    tab_badge_text: HashMap<u64, String>,
    tab_badge_color: HashMap<u64, u32>,
    tab_badge_text_color: HashMap<u64, String>,
    tab_title: HashMap<u64, String>,
    tab_popup: HashMap<u64, String>,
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
    service_worker_module: bool,
    bg_scripts: Vec<String>,
    permissions: Vec<String>,
    optional_granted: HashSet<String>,
    content_scripts: Vec<ContentScriptRule>,
    dynamic_scripts: Vec<ContentScriptRule>,
    user_scripts: Vec<UserScriptEntry>,
    user_script_worlds: HashMap<String, Value>,
    dnr_static_sets: Vec<(String, Vec<DnrRule>)>,
    enabled_rulesets: HashSet<String>,
    dnr_dynamic: Vec<DnrRule>,
    dnr_session: Vec<DnrRule>,
    locales: HashMap<String, Value>,
    storage: ExtStorage,
    alarms: HashMap<String, AlarmInfo>,
    action: ActionState,
    context_menus: Vec<Value>,
    notifications: HashMap<String, Value>,
}

struct RuntimeInner {
    data_dir: PathBuf,
    exts: HashMap<String, LoadedExt>,
    tabs: Vec<TabSnap>,
    bookmarks: Vec<Value>,
    history: Vec<Value>,
    downloads: Vec<Value>,
    pending_alarms: VecDeque<(String, Value)>,
    last_alarm_check: Instant,
    locale: String,
    initialized: bool,
}

pub struct ExtRuntime {
    inner: Mutex<RuntimeInner>,
    jar: Arc<CookieJar>,
}

impl ExtRuntime {
    pub fn new(data_dir: PathBuf, locale: &str, jar: Arc<CookieJar>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RuntimeInner {
                data_dir,
                exts: HashMap::new(),
                tabs: Vec::new(),
                bookmarks: Vec::new(),
                history: Vec::new(),
                downloads: Vec::new(),
                pending_alarms: VecDeque::new(),
                last_alarm_check: Instant::now(),
                locale: locale.to_string(),
                initialized: false,
            }),
            jar,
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

    pub fn sync_bookmarks(&self, items: Vec<Value>) {
        if let Ok(mut g) = self.inner.lock() {
            g.bookmarks = items;
        }
    }

    pub fn sync_history(&self, items: Vec<Value>) {
        if let Ok(mut g) = self.inner.lock() {
            g.history = items;
        }
    }

    pub fn sync_downloads(&self, items: Vec<Value>) {
        if let Ok(mut g) = self.inner.lock() {
            g.downloads = items;
        }
    }

    pub fn tabs_snapshot(&self) -> Vec<TabSnap> {
        self.inner.lock().map(|g| g.tabs.clone()).unwrap_or_default()
    }

    pub fn tab_json_by_id(&self, tab_id: u64) -> Value {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.tabs.iter().find(|t| t.id == tab_id).map(tab_to_json))
            .unwrap_or(Value::Null)
    }

    pub fn sync(&self, want: &[(String, PathBuf, bool, bool)]) -> (Vec<(String, Vec<String>)>, Vec<String>, Vec<(String, String)>) {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return (Vec::new(), Vec::new(), Vec::new()),
        };
        let first_sync = !g.initialized;
        g.initialized = true;
        let data_dir = g.data_dir.clone();
        let locale = g.locale.clone();
        let mut added = Vec::new();
        let mut failed = Vec::new();
        for (id, dir, on, gone) in want {
            if *gone {
                g.exts.remove(id);
                continue;
            }
            if let Some(ext) = g.exts.get_mut(id) {
                ext.on = *on;
                continue;
            }
            match load_ext_from_dir(id, dir, &data_dir, &locale, *on) {
                Ok(ext) => {
                    g.exts.insert(id.clone(), ext);
                    if !first_sync {
                        added.push(id.clone());
                    }
                }
                Err(e) => failed.push((id.clone(), e)),
            }
        }
        let bg = g
            .exts
            .values()
            .filter(|e| e.on)
            .filter_map(|e| {
                let scripts = bg_entries_for(e);
                (!scripts.is_empty()).then(|| (e.id.clone(), scripts))
            })
            .collect();
        (bg, added, failed)
    }

    pub fn bg_entry_scripts(&self, id: &str) -> Vec<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.exts.get(id).map(bg_entries_for))
            .unwrap_or_default()
    }

    pub fn ext_ids_enabled(&self) -> HashSet<String> {
        self.inner
            .lock()
            .map(|g| g.exts.values().filter(|e| e.on).map(|e| e.id.clone()).collect())
            .unwrap_or_default()
    }

    pub fn user_script_world_config(&self, ext_id: &str, world_id: &str) -> (String, bool) {
        let Ok(g) = self.inner.lock() else { return (String::new(), false) };
        let Some(ext) = g.exts.get(ext_id) else { return (String::new(), false) };
        let Some(cfg) = ext.user_script_worlds.get(world_id) else { return (String::new(), false) };
        let csp = cfg["csp"].as_str().unwrap_or("").to_string();
        let messaging = cfg["messaging"].as_bool().unwrap_or(false);
        (csp, messaging)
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

    pub fn service_worker_is_module(&self, id: &str) -> bool {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.exts.get(id).map(|e| e.service_worker_module))
            .unwrap_or(false)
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

    pub fn badge_for(&self, ext_id: &str, tab_id: Option<u64>) -> Option<(String, u32, u32)> {
        let g = self.inner.lock().ok()?;
        let e = g.exts.get(ext_id)?;
        let txt = tab_id
            .and_then(|id| e.action.tab_badge_text.get(&id))
            .unwrap_or(&e.action.badge_text);
        if txt.is_empty() {
            return None;
        }
        let col = tab_id
            .and_then(|id| e.action.tab_badge_color.get(&id).copied())
            .unwrap_or(if e.action.badge_color != 0 { e.action.badge_color } else { 0xffe0_3e3e });
        let text_col_s = tab_id
            .and_then(|id| e.action.tab_badge_text_color.get(&id))
            .map(String::as_str)
            .unwrap_or(e.action.badge_text_color.as_str());
        let text_col = if text_col_s.is_empty() {
            0xffff_ffff
        } else {
            crate::web::css::parse_color(text_col_s)
                .map(|c| c.argb())
                .unwrap_or(0xffff_ffff)
        };
        Some((txt.clone(), col, text_col))
    }

    pub fn popup_for(&self, ext_id: &str, tab_id: Option<u64>) -> Option<String> {
        let g = self.inner.lock().ok()?;
        let e = g.exts.get(ext_id)?;
        let p = tab_id
            .and_then(|id| e.action.tab_popup.get(&id))
            .map(String::as_str)
            .unwrap_or(e.popup_page.as_str());
        Some(p.to_string())
    }

    pub fn clear_tab_action_state(&self, tab_id: u64) {
        if let Ok(mut g) = self.inner.lock() {
            for ext in g.exts.values_mut() {
                ext.action.tab_badge_text.remove(&tab_id);
                ext.action.tab_badge_color.remove(&tab_id);
                ext.action.tab_badge_text_color.remove(&tab_id);
                ext.action.tab_title.remove(&tab_id);
                ext.action.tab_popup.remove(&tab_id);
            }
        }
    }

    pub fn context_menus_for(
        &self,
        has_sel: bool,
        has_link: bool,
        has_img: bool,
        page_url: &str,
    ) -> Vec<(String, String, String)> {
        let Ok(g) = self.inner.lock() else { return Vec::new() };
        let mut exts: Vec<&LoadedExt> = g.exts.values().filter(|e| e.on && !e.context_menus.is_empty()).collect();
        exts.sort_by(|a, b| a.id.cmp(&b.id));
        let mut out = Vec::new();
        let is_page = !has_sel && !has_link && !has_img;
        for ext in exts {
            for item in &ext.context_menus {
                if item["visible"].as_bool() == Some(false)
                    || item["enabled"].as_bool() == Some(false)
                    || item["type"].as_str() == Some("separator")
                {
                    continue;
                }
                let Some(menu_id) = item["id"].as_str().filter(|s| !s.is_empty()) else { continue };
                let Some(title) = item["title"].as_str().filter(|s| !s.is_empty()) else { continue };
                let ctx_ok = match item.get("contexts").and_then(Value::as_array).filter(|a| !a.is_empty()) {
                    Some(ctxs) => ctxs.iter().filter_map(Value::as_str).any(|c| match c {
                        "all" => true,
                        "page" => is_page,
                        "selection" => has_sel,
                        "link" => has_link,
                        "image" => has_img,
                        _ => false,
                    }),
                    None => is_page,
                };
                if !ctx_ok {
                    continue;
                }
                let url_ok = match item.get("documentUrlPatterns").and_then(Value::as_array).filter(|a| !a.is_empty()) {
                    Some(pats) => pats.iter().filter_map(Value::as_str).any(|p| match_pattern(p, page_url)),
                    None => true,
                };
                if !url_ok {
                    continue;
                }
                out.push((ext.id.clone(), menu_id.to_string(), title.to_string()));
            }
        }
        out
    }

    #[cfg(test)]
    pub fn context_menu_item(&self, ext_id: &str, menu_id: &str) -> Option<Value> {
        let g = self.inner.lock().ok()?;
        let ext = g.exts.get(ext_id).filter(|e| e.on)?;
        ext.context_menus.iter().find(|m| m["id"].as_str() == Some(menu_id)).cloned()
    }

    pub fn read_file(&self, ext_id: &str, rel_path: &str) -> Option<(Vec<u8>, &'static str)> {
        let g = self.inner.lock().ok()?;
        let ext = g.exts.get(ext_id)?;
        let bytes = read_ext_file(&ext.dir, rel_path)?;
        Some((bytes, mime_for(rel_path)))
    }

    pub fn evaluate_dnr(&self, url: &str, initiator: Option<&str>, resource_type: &str) -> DnrDecision {
        let g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return DnrDecision::default(),
        };
        let mut best: Option<(i64, DnrVerdict)> = None;
        let mut req_ops: Vec<(i64, DnrHeaderOp)> = Vec::new();
        let mut resp_ops: Vec<(i64, DnrHeaderOp)> = Vec::new();

        for ext in g.exts.values().filter(|e| e.on) {
            let static_iter = ext
                .dnr_static_sets
                .iter()
                .filter(|(id, _)| ext.enabled_rulesets.contains(id))
                .flat_map(|(_, rules)| rules.iter());
            for rule in static_iter.chain(ext.dnr_dynamic.iter()).chain(ext.dnr_session.iter()) {
                if !dnr_matches(&rule.condition, url, initiator, resource_type) {
                    continue;
                }
                match rule.action.kind.as_str() {
                    "modifyHeaders" => {
                        for op in &rule.action.request_headers {
                            req_ops.push((rule.priority, op.clone()));
                        }
                        for op in &rule.action.response_headers {
                            resp_ops.push((rule.priority, op.clone()));
                        }
                    }
                    "block" => update_verdict(&mut best, rule.priority, DnrVerdict::Block),
                    "allow" | "allowAllRequests" => update_verdict(&mut best, rule.priority, DnrVerdict::Allow),
                    "redirect" => {
                        if let Some(target) = rule.action.redirect.as_ref().and_then(|r| {
                            r.url.clone().or_else(|| {
                                r.extension_path.as_ref().map(|p| {
                                    format!("chrome-extension://{}/{}", ext.id, p.trim_start_matches('/'))
                                })
                            })
                        }) {
                            update_verdict(&mut best, rule.priority, DnrVerdict::Redirect(target));
                        }
                    }
                    _ => {}
                }
            }
        }
        req_ops.sort_by_key(|(p, _)| *p);
        resp_ops.sort_by_key(|(p, _)| *p);
        DnrDecision {
            verdict: best.map(|(_, v)| v).unwrap_or(DnrVerdict::None),
            req_headers: req_ops.into_iter().map(|(_, op)| op).collect(),
            resp_headers: resp_ops.into_iter().map(|(_, op)| op).collect(),
        }
    }

    pub fn scripts_for_url(&self, url: &str, phase: &str) -> Vec<MatchedScript> {
        let g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let locale = g.locale.clone();
        let mut out = Vec::new();
        for ext in g.exts.values().filter(|e| e.on) {
            let mut css_iso = Vec::new();
            let mut js_iso = Vec::new();
            let mut js_user = Vec::new();
            let mut js_main = Vec::new();
            let mut ext_msgs: Option<HashMap<String, String>> = None;
            for rule in ext.content_scripts.iter().chain(ext.dynamic_scripts.iter()) {
                let run_at = if rule.run_at.is_empty() { "document_idle" } else { rule.run_at.as_str() };
                if run_at != phase || !matches_content_script(rule, url) {
                    continue;
                }
                for rel in &rule.css {
                    if let Some(bytes) = read_ext_file(&ext.dir, rel) {
                        if let Ok(text) = String::from_utf8(bytes) {
                            let localized = if text.contains("__MSG_") {
                                let msgs = ext_msgs.get_or_insert_with(|| locales_to_msgs(&ext.locales, &ext.id, &locale));
                                localize_text_with_msgs(&ext.id, &locale, msgs, &text)
                            } else {
                                text
                            };
                            css_iso.push(localized);
                        }
                    }
                }
                let target_js = if rule.world.eq_ignore_ascii_case("MAIN") {
                    &mut js_main
                } else {
                    &mut js_iso
                };
                for rel in &rule.js {
                    if let Some(bytes) = read_ext_file(&ext.dir, rel) {
                        if let Ok(text) = String::from_utf8(bytes) {
                            target_js.push(text);
                        }
                    }
                }
                target_js.extend(rule.js_code.iter().cloned());
            }
            for rule in &ext.user_scripts {
                let run_at = if rule.run_at.is_empty() { "document_idle" } else { rule.run_at.as_str() };
                if run_at != phase
                    || !matches_url_rules(
                        &rule.matches,
                        &rule.exclude_matches,
                        &rule.include_globs,
                        &rule.exclude_globs,
                        url,
                    )
                {
                    continue;
                }
                let target_js = if rule.world.eq_ignore_ascii_case("MAIN") {
                    &mut js_main
                } else {
                    &mut js_user
                };
                for src in &rule.js {
                    if let Some(s) = src.as_str() {
                        if let Some(bytes) = read_ext_file(&ext.dir, s) {
                            if let Ok(text) = String::from_utf8(bytes) {
                                target_js.push(text);
                            }
                        }
                    } else if let Some(obj) = src.as_object() {
                        if let Some(code) = obj.get("code").and_then(Value::as_str) {
                            target_js.push(code.to_string());
                        } else if let Some(rel) = obj.get("file").and_then(Value::as_str) {
                            if let Some(bytes) = read_ext_file(&ext.dir, rel) {
                                if let Ok(text) = String::from_utf8(bytes) {
                                    target_js.push(text);
                                }
                            }
                        }
                    }
                }
            }
            if !css_iso.is_empty() || !js_iso.is_empty() {
                out.push(MatchedScript {
                    ext_id: ext.id.clone(),
                    world: "ISOLATED".into(),
                    css: css_iso,
                    js: js_iso,
                });
            }
            if !js_user.is_empty() {
                out.push(MatchedScript {
                    ext_id: ext.id.clone(),
                    world: "USER_SCRIPT".into(),
                    css: Vec::new(),
                    js: js_user,
                });
            }
            if !js_main.is_empty() {
                out.push(MatchedScript {
                    ext_id: ext.id.clone(),
                    world: "MAIN".into(),
                    css: Vec::new(),
                    js: js_main,
                });
            }
        }
        out
    }

    pub fn tick_alarms(&self) -> Vec<(String, Value)> {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        if g.last_alarm_check.elapsed() < Duration::from_millis(250) {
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

    pub fn next_alarm_deadline(&self) -> Option<Instant> {
        let g = self.inner.lock().ok()?;
        let now = now_ms();
        let min_ms = g
            .exts
            .values()
            .filter(|e| e.on)
            .flat_map(|e| e.alarms.values())
            .map(|a| a.scheduled_ms.saturating_sub(now))
            .min()?;
        Some(Instant::now() + Duration::from_millis(min_ms.clamp(50, 60_000)))
    }

    pub fn i18n_message(&self, ext_id: &str, key: &str, subs: &[String]) -> String {
        let Ok(g) = self.inner.lock() else { return String::new() };
        let Some(ext) = g.exts.get(ext_id) else { return String::new() };
        resolve_i18n_msg_ctx(&ext.locales, ext_id, &g.locale, key, subs).unwrap_or_default()
    }

    pub fn localize_css(&self, ext_id: &str, css: &str) -> String {
        if !css.contains("__MSG_") {
            return css.to_string();
        }
        let Ok(g) = self.inner.lock() else { return css.to_string() };
        let Some(ext) = g.exts.get(ext_id) else { return css.to_string() };
        let msgs = locales_to_msgs(&ext.locales, ext_id, &g.locale);
        localize_text_with_msgs(ext_id, &g.locale, &msgs, css)
    }

    pub fn handle_rpc(
        &self,
        ext_id: &str,
        method: &str,
        args: Value,
        emit_host: &mut dyn FnMut(HostCmd),
    ) -> Result<Value, String> {
        self.handle_rpc_with_reply(ext_id, method, args, None, 0, emit_host)
            .map(|o| o.unwrap_or(Value::Null))
    }

    pub fn handle_rpc_with_reply(
        &self,
        ext_id: &str,
        method: &str,
        args: Value,
        caller_tab_id: Option<u64>,
        reply_id: u64,
        emit_host: &mut dyn FnMut(HostCmd),
    ) -> Result<Option<Value>, String> {
        for api in UNSUPPORTED_APIS {
            if method.starts_with(&format!("{api}.")) {
                return Err(format!("501 NOT_IMPLEMENTED: chrome.{method} is not supported on Madify Engine"));
            }
        }
        if let Some(rest) = method.strip_prefix("cookies.") {
            return self.handle_cookies(rest, args).map(Some);
        }

        let mut g = self.inner.lock().map_err(|_| "extension runtime lock poisoned".to_string())?;
        if !g.exts.contains_key(ext_id) {
            return Err(format!("extension {ext_id} not loaded"));
        }

        let out: Result<Value, String> = match method {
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
            "storage.getBytesInUse" => {
                let area = args["area"].as_str().unwrap_or("local");
                let ext = g.exts.get(ext_id).unwrap();
                let map = match area {
                    "sync" => &ext.storage.sync,
                    "session" => &ext.storage.session,
                    _ => &ext.storage.local,
                };
                Ok(json!(storage_bytes_in_use(map, args.get("keys"))))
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
                let mut changes = serde_json::Map::new();
                for (k, v) in items {
                    let old = map.insert(k.clone(), v.clone());
                    let mut entry = serde_json::Map::new();
                    if let Some(ov) = old {
                        entry.insert("oldValue".into(), ov);
                    }
                    entry.insert("newValue".into(), v.clone());
                    changes.insert(k.clone(), Value::Object(entry));
                }
                if area != "session" {
                    save_storage(&data_dir, ext_id, &ext.storage);
                }
                if !changes.is_empty() {
                    emit_host(HostCmd::StorageChanged {
                        ext_id: ext_id.into(),
                        area,
                        changes: Value::Object(changes),
                    });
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
                let mut changes = serde_json::Map::new();
                for k in keys {
                    if let Some(ov) = map.remove(&k) {
                        changes.insert(k, json!({ "oldValue": ov }));
                    }
                }
                if area != "session" {
                    save_storage(&data_dir, ext_id, &ext.storage);
                }
                if !changes.is_empty() {
                    emit_host(HostCmd::StorageChanged {
                        ext_id: ext_id.into(),
                        area,
                        changes: Value::Object(changes),
                    });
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
                let mut changes = serde_json::Map::new();
                for (k, v) in std::mem::take(map) {
                    changes.insert(k, json!({ "oldValue": v }));
                }
                if area != "session" {
                    save_storage(&data_dir, ext_id, &ext.storage);
                }
                if !changes.is_empty() {
                    emit_host(HostCmd::StorageChanged {
                        ext_id: ext_id.into(),
                        area,
                        changes: Value::Object(changes),
                    });
                }
                Ok(Value::Null)
            }
            "tabs.query" => Ok(Value::Array(query_tabs(&g.tabs, &args))),
            "tabs.get" => {
                let id = args["tabId"].as_u64().or_else(|| args.as_u64()).unwrap_or(0);
                g.tabs.iter().find(|t| t.id == id).map(tab_to_json).ok_or_else(|| "tab not found".into())
            }
            "tabs.getCurrent" => Ok(match caller_tab_id {
                Some(tid) if tid != u64::MAX => g.tabs.iter().find(|t| t.id == tid).map(tab_to_json).unwrap_or(Value::Null),
                _ => Value::Null,
            }),
            "tabs.captureVisibleTab" => {
                let tab_id = args["tabId"].as_u64();
                let fmt_raw = args["format"]
                    .as_str()
                    .or_else(|| args["options"]["format"].as_str())
                    .unwrap_or("png");
                let format = if fmt_raw.eq_ignore_ascii_case("jpeg") || fmt_raw.eq_ignore_ascii_case("jpg") {
                    "jpeg".to_string()
                } else {
                    "png".to_string()
                };
                emit_host(HostCmd::CaptureVisibleTab { tab_id, format, reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(Value::Null)
            }
            "tabs.create" => {
                let url = args["url"].as_str().unwrap_or("madify://home").to_string();
                let active = args["active"].as_bool().unwrap_or(true);
                emit_host(HostCmd::TabCreate { url: url.clone(), active, reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(json!({ "url": url, "active": active }))
            }
            "tabs.update" => {
                let tab_id = args["tabId"].as_u64();
                let url = args["url"].as_str().map(String::from);
                let active = args["active"].as_bool();
                let pinned = args["pinned"].as_bool();
                let muted = args["muted"].as_bool();
                emit_host(HostCmd::TabUpdate { tab_id, url, active, pinned, muted, reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(tab_id
                    .and_then(|id| g.tabs.iter().find(|t| t.id == id))
                    .or_else(|| g.tabs.iter().find(|t| t.active))
                    .map(tab_to_json)
                    .unwrap_or(Value::Null))
            }
            "tabs.remove" => {
                let tab_ids = match args.get("tabIds").or(Some(&args)) {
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
                let world = args["world"].as_str().unwrap_or("ISOLATED").to_string();
                let call_args = args["args"].as_array().cloned().unwrap_or_default();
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
                if let Some(func) = args["func"].as_str() {
                    let args_csv = call_args
                        .iter()
                        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "null".into()))
                        .collect::<Vec<_>>()
                        .join(", ");
                    js.push_str(&format!("({func})({args_csv});"));
                }
                emit_host(HostCmd::InjectScript {
                    ext_id: ext_id.into(),
                    tab_id,
                    js,
                    world,
                    reply_id,
                });
                if reply_id != 0 { return Ok(None); }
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
                emit_host(HostCmd::InjectCss { ext_id: ext_id.into(), tab_id, css });
                Ok(Value::Null)
            }
            "scripting.removeCSS" => {
                let tab_id = args["target"]["tabId"].as_u64().unwrap_or(0);
                let css_key = css_injection_key(args["css"].as_str(), args["files"].as_array().map(Vec::as_slice));
                emit_host(HostCmd::RemoveCss { ext_id: ext_id.into(), tab_id, css_key: Some(css_key) });
                Ok(Value::Null)
            }
            "scripting.registerContentScripts" => {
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
            "scripting.updateContentScripts" => {
                let Some(arr) = args.as_array() else {
                    return Err("scripts must be array".into());
                };
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                for item in arr {
                    let updated = parse_dynamic_script(item);
                    if let Some(slot) = ext.dynamic_scripts.iter_mut().find(|s| s.id == updated.id) {
                        *slot = updated;
                    }
                }
                save_dynamic_scripts(&data_dir, ext_id, &ext.dynamic_scripts);
                Ok(Value::Null)
            }
            "scripting.unregisterContentScripts" => {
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
            "scripting.getRegisteredContentScripts" => {
                let ext = g.exts.get(ext_id).unwrap();
                Ok(serde_json::to_value(&ext.dynamic_scripts).unwrap_or(json!([])))
            }
            "userScripts.register" => {
                let Some(arr) = args.as_array() else {
                    return Err("scripts must be array".into());
                };
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                for item in arr {
                    let rule = parse_user_script(item);
                    if !rule.id.is_empty() {
                        ext.user_scripts.retain(|s| s.id != rule.id);
                        ext.user_scripts.push(rule);
                    }
                }
                save_user_scripts(&data_dir, ext_id, &ext.user_scripts);
                Ok(Value::Null)
            }
            "userScripts.unregister" => {
                let ids: Option<Vec<String>> = args["ids"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect());
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                match ids {
                    Some(list) => ext.user_scripts.retain(|s| !list.contains(&s.id)),
                    None => ext.user_scripts.clear(),
                }
                save_user_scripts(&data_dir, ext_id, &ext.user_scripts);
                Ok(Value::Null)
            }
            "userScripts.update" => {
                let Some(arr) = args.as_array() else {
                    return Err("scripts must be array".into());
                };
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                for item in arr {
                    let Some(id) = item["id"].as_str() else { continue };
                    if let Some(slot) = ext.user_scripts.iter_mut().find(|s| s.id == id) {
                        merge_user_script(slot, item);
                    }
                }
                save_user_scripts(&data_dir, ext_id, &ext.user_scripts);
                Ok(Value::Null)
            }
            "userScripts.getScripts" => {
                let ids: Option<Vec<String>> = args["ids"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect());
                let ext = g.exts.get(ext_id).unwrap();
                let filtered: Vec<&UserScriptEntry> = ext
                    .user_scripts
                    .iter()
                    .filter(|s| ids.as_ref().is_none_or(|list| list.contains(&s.id)))
                    .collect();
                Ok(serde_json::to_value(filtered).unwrap_or(json!([])))
            }
            "userScripts.configureWorld" => {
                let data_dir = g.data_dir.clone();
                let world_id = args["worldId"].as_str().unwrap_or("").to_string();
                let mut cfg = serde_json::Map::new();
                if let Some(csp) = args.get("csp").filter(|v| !v.is_null()) {
                    cfg.insert("csp".into(), csp.clone());
                }
                if let Some(messaging) = args.get("messaging").filter(|v| !v.is_null()) {
                    cfg.insert("messaging".into(), messaging.clone());
                }
                if !world_id.is_empty() {
                    cfg.insert("worldId".into(), Value::String(world_id.clone()));
                }
                let ext = g.exts.get_mut(ext_id).unwrap();
                ext.user_script_worlds.insert(world_id, Value::Object(cfg));
                save_user_script_worlds(&data_dir, ext_id, &ext.user_script_worlds);
                Ok(Value::Null)
            }
            "userScripts.resetWorldConfiguration" => {
                let data_dir = g.data_dir.clone();
                let world_id = args["worldId"].as_str().or_else(|| args.as_str()).unwrap_or("");
                let ext = g.exts.get_mut(ext_id).unwrap();
                ext.user_script_worlds.remove(world_id);
                save_user_script_worlds(&data_dir, ext_id, &ext.user_script_worlds);
                Ok(Value::Null)
            }
            "userScripts.getWorldConfigurations" => {
                let ext = g.exts.get(ext_id).unwrap();
                let mut entries: Vec<(&String, &Value)> = ext.user_script_worlds.iter().collect();
                entries.sort_by(|(a, _), (b, _)| a.cmp(b));
                Ok(Value::Array(entries.into_iter().map(|(_, v)| v.clone()).collect()))
            }
            "declarativeNetRequest.getDynamicRules" => {
                let ext = g.exts.get(ext_id).unwrap();
                Ok(serde_json::to_value(&ext.dnr_dynamic).unwrap_or(json!([])))
            }
            "declarativeNetRequest.updateDynamicRules" => {
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                apply_dnr_updates(&mut ext.dnr_dynamic, &args);
                save_dnr_dynamic(&data_dir, ext_id, &ext.dnr_dynamic);
                Ok(Value::Null)
            }
            "declarativeNetRequest.getSessionRules" => {
                let ext = g.exts.get(ext_id).unwrap();
                Ok(serde_json::to_value(&ext.dnr_session).unwrap_or(json!([])))
            }
            "declarativeNetRequest.updateSessionRules" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                apply_dnr_updates(&mut ext.dnr_session, &args);
                Ok(Value::Null)
            }
            "declarativeNetRequest.getEnabledRulesets" => {
                let ext = g.exts.get(ext_id).unwrap();
                let list: Vec<&String> = ext.enabled_rulesets.iter().collect();
                Ok(serde_json::to_value(list).unwrap_or(json!([])))
            }
            "declarativeNetRequest.updateEnabledRulesets" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                if let Some(disable) = args["disableRulesetIds"].as_array() {
                    for id in disable.iter().filter_map(Value::as_str) {
                        ext.enabled_rulesets.remove(id);
                    }
                }
                if let Some(enable) = args["enableRulesetIds"].as_array() {
                    for id in enable.iter().filter_map(Value::as_str) {
                        if ext.dnr_static_sets.iter().any(|(sid, _)| sid == id) {
                            ext.enabled_rulesets.insert(id.to_string());
                        }
                    }
                }
                Ok(Value::Null)
            }
            "action.setBadgeText" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let text = args["text"].as_str().unwrap_or("").to_string();
                if let Some(tid) = args["tabId"].as_u64() {
                    ext.action.tab_badge_text.insert(tid, text);
                } else {
                    ext.action.badge_text = text;
                }
                emit_host(HostCmd::ActionUpdated);
                Ok(Value::Null)
            }
            "action.getBadgeText" => {
                let ext = g.exts.get(ext_id).unwrap();
                let val = args["tabId"]
                    .as_u64()
                    .and_then(|id| ext.action.tab_badge_text.get(&id))
                    .unwrap_or(&ext.action.badge_text);
                Ok(Value::String(val.clone()))
            }
            "action.setBadgeBackgroundColor" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let argb = parse_badge_color(&args["color"]);
                if let Some(tid) = args["tabId"].as_u64() {
                    ext.action.tab_badge_color.insert(tid, argb);
                } else {
                    ext.action.badge_color = argb;
                }
                emit_host(HostCmd::ActionUpdated);
                Ok(Value::Null)
            }
            "action.getBadgeBackgroundColor" => {
                let ext = g.exts.get(ext_id).unwrap();
                let c = args["tabId"]
                    .as_u64()
                    .and_then(|id| ext.action.tab_badge_color.get(&id).copied())
                    .unwrap_or(if ext.action.badge_color != 0 { ext.action.badge_color } else { 0xffe0_3e3e });
                Ok(json!([((c >> 16) & 255), ((c >> 8) & 255), (c & 255), ((c >> 24) & 255)]))
            }
            "action.setBadgeTextColor" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let color = match &args["color"] {
                    Value::String(s) => s.clone(),
                    Value::Array(arr) => {
                        let r = arr.first().and_then(Value::as_u64).unwrap_or(255) as u32;
                        let g_c = arr.get(1).and_then(Value::as_u64).unwrap_or(255) as u32;
                        let b = arr.get(2).and_then(Value::as_u64).unwrap_or(255) as u32;
                        let a = arr.get(3).and_then(Value::as_u64).unwrap_or(255) as u32;
                        if a < 255 {
                            format!("rgba({r},{g_c},{b},{})", a as f64 / 255.0)
                        } else {
                            format!("#{r:02x}{g_c:02x}{b:02x}")
                        }
                    }
                    _ => String::new(),
                };
                if let Some(tid) = args["tabId"].as_u64() {
                    ext.action.tab_badge_text_color.insert(tid, color);
                } else {
                    ext.action.badge_text_color = color;
                }
                emit_host(HostCmd::ActionUpdated);
                Ok(Value::Null)
            }
            "action.getBadgeTextColor" => {
                let ext = g.exts.get(ext_id).unwrap();
                let c = args["tabId"]
                    .as_u64()
                    .and_then(|id| ext.action.tab_badge_text_color.get(&id))
                    .unwrap_or(&ext.action.badge_text_color);
                Ok(Value::String(c.clone()))
            }
            "action.setTitle" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let title = args["title"].as_str().unwrap_or("").to_string();
                if let Some(tid) = args["tabId"].as_u64() {
                    ext.action.tab_title.insert(tid, title);
                } else {
                    ext.action.title = title;
                }
                Ok(Value::Null)
            }
            "action.getTitle" => {
                let ext = g.exts.get(ext_id).unwrap();
                let t = args["tabId"]
                    .as_u64()
                    .and_then(|id| ext.action.tab_title.get(&id))
                    .unwrap_or(&ext.action.title);
                Ok(Value::String(t.clone()))
            }
            "action.setPopup" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let popup = args["popup"].as_str().unwrap_or("").to_string();
                if let Some(tid) = args["tabId"].as_u64() {
                    ext.action.tab_popup.insert(tid, popup);
                } else {
                    ext.action.popup = popup.clone();
                    ext.popup_page = popup;
                }
                Ok(Value::Null)
            }
            "action.getPopup" => {
                let ext = g.exts.get(ext_id).unwrap();
                let p = args["tabId"]
                    .as_u64()
                    .and_then(|id| ext.action.tab_popup.get(&id))
                    .unwrap_or(&ext.action.popup);
                Ok(Value::String(p.clone()))
            }
            "action.clicked" => {
                emit_host(HostCmd::ActionClicked { ext_id: ext_id.into() });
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
            "permissions.contains" => {
                let ext = g.exts.get(ext_id).unwrap();
                let has_p = args["permissions"].as_array().into_iter().flatten().filter_map(Value::as_str).all(|p| ext.permissions.iter().any(|h| h == p) || ext.optional_granted.contains(p));
                let has_o = args["origins"].as_array().into_iter().flatten().filter_map(Value::as_str).all(|o| ext.permissions.iter().any(|h| h == o || h == "<all_urls>" || match_pattern(h, o)) || ext.optional_granted.contains(o));
                Ok(Value::Bool(has_p && has_o))
            }
            "permissions.request" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                for p in args["permissions"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    if !UNSUPPORTED_APIS.contains(&p) {
                        ext.optional_granted.insert(p.to_string());
                    }
                }
                for o in args["origins"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    ext.optional_granted.insert(o.to_string());
                }
                Ok(Value::Bool(true))
            }
            "permissions.remove" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                for p in args["permissions"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    ext.optional_granted.remove(p);
                }
                for o in args["origins"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    ext.optional_granted.remove(o);
                }
                Ok(Value::Bool(true))
            }
            "permissions.getAll" => {
                let ext = g.exts.get(ext_id).unwrap();
                let mut perms: Vec<String> = ext.permissions.clone();
                for p in &ext.optional_granted {
                    if !perms.contains(p) {
                        perms.push(p.clone());
                    }
                }
                let origins: Vec<String> = perms.iter().filter(|p| p.contains("://") || *p == "<all_urls>").cloned().collect();
                let permissions: Vec<String> = perms.into_iter().filter(|p| !p.contains("://") && p != "<all_urls>").collect();
                Ok(json!({ "permissions": permissions, "origins": origins }))
            }
            "downloads.download" => {
                let Some(url) = args["url"].as_str().map(String::from) else {
                    return Err("url required".into());
                };
                emit_host(HostCmd::Download { url, filename: args["filename"].as_str().map(String::from), reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(json!(1))
            }
            "downloads.search" => {
                Ok(Value::Array(search_downloads(&g.downloads, &args)))
            }
            "downloads.pause" => {
                let id = args["downloadId"].as_u64().or_else(|| args.as_u64()).ok_or("downloadId required")?;
                emit_host(HostCmd::DownloadAct { id, act: 1 });
                Ok(Value::Null)
            }
            "downloads.resume" => {
                let id = args["downloadId"].as_u64().or_else(|| args.as_u64()).ok_or("downloadId required")?;
                emit_host(HostCmd::DownloadAct { id, act: 2 });
                Ok(Value::Null)
            }
            "downloads.cancel" => {
                let id = args["downloadId"].as_u64().or_else(|| args.as_u64()).ok_or("downloadId required")?;
                emit_host(HostCmd::DownloadAct { id, act: 3 });
                Ok(Value::Null)
            }
            "bookmarks.getTree" => {
                Ok(json!([build_bookmark_tree(&g.bookmarks)]))
            }
            "bookmarks.getSubTree" => {
                let id = args["id"].as_str().or_else(|| args.as_str()).unwrap_or("0");
                let tree = build_bookmark_tree(&g.bookmarks);
                find_bookmark_node(&tree, id)
                    .cloned()
                    .map(|n| json!([n]))
                    .ok_or_else(|| format!("Can't find bookmark for id {id}"))
            }
            "bookmarks.search" => {
                Ok(Value::Array(search_bookmarks(&g.bookmarks, &args)))
            }
            "bookmarks.create" => {
                let title = args["title"].as_str().unwrap_or("").to_string();
                let url = args["url"].as_str().unwrap_or("").to_string();
                let folder = args["folder"]
                    .as_str()
                    .or_else(|| args["parentId"].as_str().and_then(|p| p.strip_prefix("folder:")))
                    .unwrap_or("")
                    .to_string();
                emit_host(HostCmd::BookmarkCreate { title: title.clone(), url: url.clone(), folder: folder.clone(), reply_id });
                if reply_id != 0 { return Ok(None); }
                let next_id = g
                    .bookmarks
                    .iter()
                    .filter_map(|b| b["id"].as_str().and_then(|s| s.parse::<u64>().ok()))
                    .max()
                    .unwrap_or(9)
                    .max(9)
                    + 1;
                let id = next_id.to_string();
                let index = g.bookmarks.len();
                let parent_id = if folder.is_empty() { "1".to_string() } else { format!("folder:{folder}") };
                g.bookmarks.push(json!({
                    "id": id,
                    "title": title,
                    "url": url,
                    "folder": folder,
                    "index": index,
                }));
                let mut node = json!({
                    "id": id,
                    "parentId": parent_id,
                    "index": index,
                    "title": title,
                });
                if !url.is_empty() {
                    node["url"] = Value::String(url);
                }
                Ok(node)
            }
            "bookmarks.remove" => {
                let id = args["id"].as_str().or_else(|| args.as_str()).unwrap_or("").to_string();
                if id.is_empty() {
                    return Err("id required".into());
                }
                if reply_id != 0 {
                    emit_host(HostCmd::BookmarkRemove { id, reply_id });
                    return Ok(None);
                }
                let before = g.bookmarks.len();
                g.bookmarks.retain(|b| b["id"].as_str() != Some(id.as_str()));
                if g.bookmarks.len() == before {
                    return Err(format!("Can't find bookmark for id {id}"));
                }
                emit_host(HostCmd::BookmarkRemove { id, reply_id: 0 });
                Ok(Value::Null)
            }
            "history.search" => {
                Ok(Value::Array(search_history(&g.history, &args)))
            }
            "history.deleteUrl" => {
                let url = args["url"].as_str().unwrap_or("").to_string();
                if url.is_empty() {
                    return Err("url required".into());
                }
                g.history.retain(|h| h["url"].as_str() != Some(url.as_str()));
                emit_host(HostCmd::HistoryDeleteUrl { url });
                Ok(Value::Null)
            }
            "history.deleteAll" => {
                g.history.clear();
                emit_host(HostCmd::HistoryDeleteAll);
                Ok(Value::Null)
            }
            "contextMenus.create" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let id = args["id"].as_str().map(String::from).unwrap_or_else(|| format!("menu_{}", ext.context_menus.len()));
                let mut item = args;
                if item.get("id").is_none() {
                    item["id"] = Value::String(id.clone());
                }
                ext.context_menus.retain(|m| m["id"].as_str() != Some(id.as_str()));
                ext.context_menus.push(item);
                Ok(Value::String(id))
            }
            "contextMenus.update" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let id = args["id"].as_str().unwrap_or("");
                if let Some(m) = ext.context_menus.iter_mut().find(|m| m["id"].as_str() == Some(id)) {
                    if let Some(props) = args["updateProperties"].as_object() {
                        if let Some(obj) = m.as_object_mut() {
                            for (k, v) in props {
                                obj.insert(k.clone(), v.clone());
                            }
                        }
                    }
                }
                Ok(Value::Null)
            }
            "contextMenus.remove" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let id = args["menuItemId"].as_str().or_else(|| args.as_str()).unwrap_or("");
                ext.context_menus.retain(|m| m["id"].as_str() != Some(id));
                Ok(Value::Null)
            }
            "contextMenus.removeAll" => {
                g.exts.get_mut(ext_id).unwrap().context_menus.clear();
                Ok(Value::Null)
            }
            "notifications.create" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let id = args["notificationId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| format!("notif_{}", ext.notifications.len() + 1));
                let title = args["options"]["title"].as_str().unwrap_or("Extension").to_string();
                let message = args["options"]["message"].as_str().unwrap_or("").to_string();
                ext.notifications.insert(id.clone(), args["options"].clone());
                emit_host(HostCmd::Notify { title, message });
                Ok(Value::String(id))
            }
            "notifications.clear" => {
                let id = args["notificationId"].as_str().or_else(|| args.as_str()).unwrap_or("");
                Ok(Value::Bool(g.exts.get_mut(ext_id).unwrap().notifications.remove(id).is_some()))
            }
            "notifications.getAll" => {
                let ext = g.exts.get(ext_id).unwrap();
                let mut out = serde_json::Map::new();
                for k in ext.notifications.keys() {
                    out.insert(k.clone(), Value::Bool(true));
                }
                Ok(Value::Object(out))
            }
            _ => Err(format!("501 NOT_IMPLEMENTED: chrome.{method} is not implemented on Madify Engine")),
        };
        out.map(Some)
    }

    fn handle_cookies(&self, sub: &str, args: Value) -> Result<Value, String> {
        match sub {
            "get" => {
                let url = args["url"].as_str().unwrap_or("");
                let name = args["name"].as_str().unwrap_or("");
                Ok(self.jar.ext_get(url, name).unwrap_or(Value::Null))
            }
            "getAll" => {
                let url = args["url"].as_str();
                let domain = args["domain"].as_str();
                let name = args["name"].as_str();
                Ok(Value::Array(self.jar.ext_get_all(url, domain, name)))
            }
            "set" => {
                self.jar.ext_set(&args);
                Ok(args)
            }
            "remove" => {
                let url = args["url"].as_str().unwrap_or("");
                let name = args["name"].as_str().unwrap_or("");
                self.jar.ext_remove(url, name);
                Ok(args)
            }
            _ => Err(format!("501 NOT_IMPLEMENTED: chrome.cookies.{sub}")),
        }
    }
}

fn update_verdict(best: &mut Option<(i64, DnrVerdict)>, prio: i64, verdict: DnrVerdict) {
    let replace = match best {
        None => true,
        Some((bp, _)) => prio > *bp || (prio == *bp && verdict == DnrVerdict::Allow),
    };
    if replace {
        *best = Some((prio, verdict));
    }
}

fn apply_dnr_updates(target: &mut Vec<DnrRule>, args: &Value) {
    if let Some(rm) = args["removeRuleIds"].as_array() {
        let drop_ids: Vec<i64> = rm.iter().filter_map(Value::as_i64).collect();
        target.retain(|r| !drop_ids.contains(&r.id));
    }
    if let Some(add) = args["addRules"].as_array() {
        for r in add {
            if let Ok(rule) = serde_json::from_value::<DnrRule>(r.clone()) {
                target.retain(|x| x.id != rule.id);
                target.push(rule);
            }
        }
    }
}

fn parse_badge_color(v: &Value) -> u32 {
    if let Some(arr) = v.as_array() {
        let r = arr.first().and_then(Value::as_u64).unwrap_or(224) as u32;
        let g = arr.get(1).and_then(Value::as_u64).unwrap_or(62) as u32;
        let b = arr.get(2).and_then(Value::as_u64).unwrap_or(62) as u32;
        let a = arr.get(3).and_then(Value::as_u64).unwrap_or(255) as u32;
        return (a << 24) | (r << 16) | (g << 8) | b;
    }
    if let Some(s) = v.as_str() {
        if let Some(c) = crate::web::css::parse_color(s) {
            return c.argb();
        }
    }
    0xffe0_3e3e
}

fn bg_entries_for(ext: &LoadedExt) -> Vec<String> {
    if !ext.service_worker.is_empty() {
        vec![ext.service_worker.clone()]
    } else {
        ext.bg_scripts.clone()
    }
}

fn css_injection_key(css: Option<&str>, files: Option<&[Value]>) -> String {
    let mut has_input = false;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    if let Some(c) = css.filter(|s| !s.is_empty()) {
        has_input = true;
        feed(&mut h, b"css:");
        feed(&mut h, c.as_bytes());
        feed(&mut h, &[0]);
    }
    if let Some(arr) = files {
        for f in arr.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()) {
            has_input = true;
            feed(&mut h, b"file:");
            feed(&mut h, f.as_bytes());
            feed(&mut h, &[0]);
        }
    }
    if has_input {
        format!("__inject_{h:016x}__")
    } else {
        "__inject__".to_string()
    }
}

fn resolve_rel_path(base_dir: &str, raw: &str) -> Option<String> {
    let trimmed = raw.trim().split(['?', '#']).next().unwrap_or("");
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.contains(':')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    if !trimmed.starts_with('/') && !base_dir.is_empty() {
        for seg in base_dir.split('/').filter(|s| !s.is_empty() && *s != ".") {
            parts.push(seg);
        }
    }
    for seg in trimmed.trim_start_matches('/').split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    let joined = parts.join("/");
    is_safe_rel_path(&joined).then_some(joined)
}

fn extract_bg_page_scripts(html: &str, base_dir: &str) -> Vec<String> {
    let doc = crate::web::html::parse_html(html);
    let mut out = Vec::new();
    let mut stack = vec![doc.root];
    while let Some(id) = stack.pop() {
        let Some(node) = doc.nodes.get(id.0) else { continue };
        if let crate::web::dom::NodeKind::Element(el) = &node.kind {
            if el.tag.eq_ignore_ascii_case("script") {
                if let Some(src) = el.get_attr("src") {
                    if let Some(rel) = resolve_rel_path(base_dir, src) {
                        out.push(rel);
                    }
                }
            }
        }
        for &child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    out
}

fn load_ext_from_dir(id: &str, dir: &Path, data_dir: &Path, locale: &str, on: bool) -> Result<LoadedExt, String> {
    let manifest_raw = std::fs::read(dir.join("manifest.json")).map_err(|e| e.to_string())?;
    let mut manifest: Value = serde_json::from_slice(manifest_raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&manifest_raw)).map_err(|e| e.to_string())?;
    let mv = manifest["manifest_version"].as_u64().unwrap_or(0);
    if mv != 2 && mv != 3 {
        return Err("Only Manifest V2 and V3 extensions are supported".into());
    }
    let default_locale = manifest["default_locale"].as_str().unwrap_or("en").to_string();
    let locales = load_locales(dir, locale, &default_locale);
    let msgs = locales_to_msgs(&locales, id, locale);
    localize_json_value(&mut manifest, id, locale, &msgs);
    if manifest.get("action").is_none_or(Value::is_null) {
        let src = manifest.get("browser_action").or_else(|| manifest.get("page_action")).cloned();
        if let Some(Value::Object(src_obj)) = src {
            let mut act = serde_json::Map::new();
            for k in ["default_popup", "default_title", "default_icon"] {
                if let Some(v) = src_obj.get(k) {
                    act.insert(k.to_string(), v.clone());
                }
            }
            if let Some(root) = manifest.as_object_mut() {
                root.insert("action".into(), Value::Object(act));
            }
        }
    }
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

    let mut dnr_static_sets = Vec::new();
    let mut enabled_rulesets = HashSet::new();
    for res in manifest["declarative_net_request"]["rule_resources"].as_array().into_iter().flatten() {
        let sid = res["id"].as_str().unwrap_or("").to_string();
        let enabled = res["enabled"].as_bool().unwrap_or(false);
        if let Some(p) = res["path"].as_str() {
            if let Some(bytes) = read_ext_file(dir, p) {
                if let Some(rules) = parse_dnr_rules(&bytes) {
                    if enabled && !sid.is_empty() {
                        enabled_rulesets.insert(sid.clone());
                    }
                    dnr_static_sets.push((sid, rules));
                }
            }
        }
    }

    let options_page = manifest["options_ui"]["page"].as_str().or_else(|| manifest["options_page"].as_str()).unwrap_or("").trim_start_matches('/').to_string();
    let popup_page = manifest["action"]["default_popup"].as_str().unwrap_or("").trim_start_matches('/').to_string();
    let service_worker = manifest["background"]["service_worker"].as_str().unwrap_or("").trim_start_matches('/').to_string();
    let service_worker_module = manifest["background"]["type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("module"));
    let mut bg_scripts = Vec::new();
    if service_worker.is_empty() {
        for s in list_str(&manifest["background"]["scripts"]) {
            let clean = s.trim_start_matches('/').to_string();
            if !clean.is_empty() {
                bg_scripts.push(clean);
            }
        }
        if bg_scripts.is_empty() {
            if let Some(page) = manifest["background"]["page"].as_str() {
                let page_clean = page.trim_start_matches('/');
                if let Some(bytes) = read_ext_file(dir, page_clean) {
                    if let Ok(html) = String::from_utf8(bytes) {
                        let base_dir = page_clean.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                        bg_scripts = extract_bg_page_scripts(&html, base_dir);
                    }
                }
            }
        }
    }
    #[cfg(test)]
    let name = manifest["name"].as_str().unwrap_or(id).to_string();

    Ok(LoadedExt {
        id: id.into(),
        dir: dir.to_path_buf(),
        on,
        manifest: manifest.clone(),
        #[cfg(test)]
        name,
        options_page,
        popup_page: popup_page.clone(),
        service_worker,
        service_worker_module,
        bg_scripts,
        permissions,
        optional_granted: HashSet::new(),
        content_scripts,
        dynamic_scripts: load_dynamic_scripts(data_dir, id),
        user_scripts: load_user_scripts(data_dir, id),
        user_script_worlds: load_user_script_worlds(data_dir, id),
        dnr_static_sets,
        enabled_rulesets,
        dnr_dynamic: load_dnr_dynamic(data_dir, id),
        dnr_session: Vec::new(),
        locales,
        storage: load_storage(data_dir, id),
        alarms: HashMap::new(),
        action: ActionState {
            popup: popup_page,
            title: manifest["action"]["default_title"].as_str().unwrap_or("").to_string(),
            ..ActionState::default()
        },
        context_menus: Vec::new(),
        notifications: HashMap::new(),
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

fn is_rtl_locale(locale: &str) -> bool {
    let lang = locale.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
    matches!(lang.as_str(), "ar" | "fa" | "he" | "iw" | "ur" | "ps" | "sd" | "ug" | "yi")
}

fn predefined_i18n_msg(name: &str, ext_id: &str, locale: &str) -> Option<String> {
    let ui_locale = locale.replace('-', "_");
    let rtl = is_rtl_locale(&ui_locale);
    match name {
        "@@extension_id" => Some(ext_id.to_string()),
        "@@ui_locale" => Some(ui_locale),
        "@@bidi_dir" => Some(if rtl { "rtl" } else { "ltr" }.to_string()),
        "@@bidi_reversed_dir" => Some(if rtl { "ltr" } else { "rtl" }.to_string()),
        "@@bidi_start_edge" => Some(if rtl { "right" } else { "left" }.to_string()),
        "@@bidi_end_edge" => Some(if rtl { "left" } else { "right" }.to_string()),
        _ => None,
    }
}

fn resolve_i18n_msg_ctx(
    locales: &HashMap<String, Value>,
    ext_id: &str,
    locale: &str,
    key: &str,
    subs: &[String],
) -> Option<String> {
    let name = key.strip_prefix("__MSG_").and_then(|s| s.strip_suffix("__")).unwrap_or(key);
    if let Some(pre) = predefined_i18n_msg(name, ext_id, locale) {
        return Some(pre);
    }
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

#[cfg(test)]
pub fn resolve_i18n_msg(locales: &HashMap<String, Value>, key: &str, subs: &[String]) -> Option<String> {
    resolve_i18n_msg_ctx(locales, "", "en", key, subs)
}

fn locales_to_msgs(locales: &HashMap<String, Value>, ext_id: &str, locale: &str) -> HashMap<String, String> {
    let mut msgs = HashMap::with_capacity(locales.len());
    for k in locales.keys() {
        if let Some(val) = resolve_i18n_msg_ctx(locales, ext_id, locale, k, &[]) {
            msgs.insert(k.clone(), val);
        }
    }
    msgs
}

pub fn localize_text_with_msgs(
    ext_id: &str,
    locale: &str,
    msgs: &HashMap<String, String>,
    input: &str,
) -> String {
    if !input.contains("__MSG_") {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("__MSG_") {
        out.push_str(&rest[..start]);
        let after_prefix = &rest[start + 6..];
        if let Some(end) = after_prefix.find("__") {
            let key = &after_prefix[..end];
            let valid_key = !key.is_empty()
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@'));
            if valid_key {
                if let Some(pre) = predefined_i18n_msg(key, ext_id, locale) {
                    out.push_str(&pre);
                } else if let Some(val) = msgs.get(key).or_else(|| msgs.get(&key.to_ascii_lowercase())) {
                    out.push_str(val);
                } else {
                    out.push_str(&rest[start..start + 6 + end + 2]);
                }
                rest = &after_prefix[end + 2..];
            } else {
                out.push_str("__MSG_");
                rest = after_prefix;
            }
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn localize_json_value(v: &mut Value, ext_id: &str, locale: &str, msgs: &HashMap<String, String>) {
    match v {
        Value::String(s) => {
            if s.contains("__MSG_") {
                *s = localize_text_with_msgs(ext_id, locale, msgs, s);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                localize_json_value(item, ext_id, locale, msgs);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                localize_json_value(val, ext_id, locale, msgs);
            }
        }
        _ => {}
    }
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

fn load_user_scripts(data_dir: &Path, id: &str) -> Vec<UserScriptEntry> {
    std::fs::read(ext_data_dir(data_dir).join(format!("{id}.user_scripts.json")))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_user_scripts(data_dir: &Path, id: &str, rules: &[UserScriptEntry]) {
    let dir = ext_data_dir(data_dir);
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(bytes) = serde_json::to_vec(rules) {
        let _ = std::fs::write(dir.join(format!("{id}.user_scripts.json")), bytes);
    }
}

fn load_user_script_worlds(data_dir: &Path, id: &str) -> HashMap<String, Value> {
    std::fs::read(ext_data_dir(data_dir).join(format!("{id}.user_script_worlds.json")))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_user_script_worlds(data_dir: &Path, id: &str, worlds: &HashMap<String, Value>) {
    let dir = ext_data_dir(data_dir);
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(bytes) = serde_json::to_vec(worlds) {
        let _ = std::fs::write(dir.join(format!("{id}.user_script_worlds.json")), bytes);
    }
}

fn parse_dnr_rules(bytes: &[u8]) -> Option<Vec<DnrRule>> {
    let clean = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let items: Vec<Value> = serde_json::from_slice(clean).ok()?;
    Some(
        items
            .into_iter()
            .filter_map(|v| serde_json::from_value::<DnrRule>(v).ok())
            .collect(),
    )
}

fn load_dnr_dynamic(data_dir: &Path, id: &str) -> Vec<DnrRule> {
    std::fs::read(ext_data_dir(data_dir).join(format!("{id}.dnr.json")))
        .ok()
        .and_then(|b| parse_dnr_rules(&b))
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

fn storage_bytes_in_use(map: &BTreeMap<String, Value>, keys: Option<&Value>) -> usize {
    let entry_bytes = |k: &str, v: &Value| k.len() + serde_json::to_vec(v).map(|b| b.len()).unwrap_or(0);
    match keys {
        None | Some(Value::Null) => map.iter().map(|(k, v)| entry_bytes(k, v)).sum(),
        Some(Value::String(k)) => map.get(k).map_or(0, |v| entry_bytes(k, v)),
        Some(Value::Array(arr)) => {
            let mut seen = HashSet::new();
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|k| seen.insert(*k))
                .filter_map(|k| map.get(k).map(|v| entry_bytes(k, v)))
                .sum()
        }
        _ => 0,
    }
}

fn parse_dynamic_script(item: &Value) -> ContentScriptRule {
    let list = |v: &Value| -> Vec<String> {
        v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
    };
    let mut js_files = Vec::new();
    let mut js_code = Vec::new();
    for entry in item["js"].as_array().into_iter().flatten() {
        if let Some(s) = entry.as_str() {
            js_files.push(s.to_string());
        } else if let Some(obj) = entry.as_object() {
            if let Some(f) = obj.get("file").and_then(Value::as_str) {
                js_files.push(f.to_string());
            }
            if let Some(c) = obj.get("code").and_then(Value::as_str) {
                js_code.push(c.to_string());
            }
        }
    }
    ContentScriptRule {
        id: item["id"].as_str().unwrap_or("").into(),
        matches: list(&item["matches"]),
        exclude_matches: list(&item["excludeMatches"]),
        include_globs: list(&item["includeGlobs"]),
        exclude_globs: list(&item["excludeGlobs"]),
        js: js_files,
        css: list(&item["css"]),
        js_code,
        run_at: item["runAt"].as_str().unwrap_or("document_idle").into(),
        all_frames: item["allFrames"].as_bool().unwrap_or(false),
        world: item["world"].as_str().unwrap_or("ISOLATED").into(),
    }
}

fn normalize_user_script_js(val: &Value) -> Vec<Value> {
    val.as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            if let Some(s) = entry.as_str() {
                Some(json!({ "file": s }))
            } else if let Some(obj) = entry.as_object() {
                let mut out = serde_json::Map::new();
                if let Some(code) = obj.get("code").and_then(Value::as_str) {
                    out.insert("code".into(), Value::String(code.to_string()));
                }
                if let Some(file) = obj.get("file").and_then(Value::as_str) {
                    out.insert("file".into(), Value::String(file.to_string()));
                }
                (!out.is_empty()).then_some(Value::Object(out))
            } else {
                None
            }
        })
        .collect()
}

fn parse_user_script(item: &Value) -> UserScriptEntry {
    let list = |v: &Value| -> Vec<String> {
        v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
    };
    let run_at = item["runAt"].as_str().filter(|s| !s.is_empty()).unwrap_or("document_idle").into();
    let world = item["world"].as_str().filter(|s| !s.is_empty()).unwrap_or("USER_SCRIPT").into();
    UserScriptEntry {
        id: item["id"].as_str().unwrap_or("").into(),
        matches: list(&item["matches"]),
        exclude_matches: list(&item["excludeMatches"]),
        include_globs: list(&item["includeGlobs"]),
        exclude_globs: list(&item["excludeGlobs"]),
        run_at,
        all_frames: item["allFrames"].as_bool().unwrap_or(false),
        world,
        world_id: item["worldId"].as_str().filter(|s| !s.is_empty()).map(String::from),
        js: normalize_user_script_js(&item["js"]),
    }
}

fn merge_user_script(slot: &mut UserScriptEntry, item: &Value) {
    let list = |v: &Value| -> Vec<String> {
        v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
    };
    if let Some(v) = item.get("matches").filter(|v| v.is_array()) {
        slot.matches = list(v);
    }
    if let Some(v) = item.get("excludeMatches").filter(|v| v.is_array()) {
        slot.exclude_matches = list(v);
    }
    if let Some(v) = item.get("includeGlobs").filter(|v| v.is_array()) {
        slot.include_globs = list(v);
    }
    if let Some(v) = item.get("excludeGlobs").filter(|v| v.is_array()) {
        slot.exclude_globs = list(v);
    }
    if let Some(s) = item.get("runAt").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        slot.run_at = s.into();
    }
    if let Some(b) = item.get("allFrames").and_then(Value::as_bool) {
        slot.all_frames = b;
    }
    if let Some(s) = item.get("world").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        slot.world = s.into();
    }
    if let Some(v) = item.get("worldId").filter(|v| !v.is_null()) {
        slot.world_id = v.as_str().filter(|s| !s.is_empty()).map(String::from);
    }
    if let Some(v) = item.get("js").filter(|v| v.is_array()) {
        slot.js = normalize_user_script_js(v);
    }
}

fn build_bookmark_tree(items: &[Value]) -> Value {
    let mut bar_children: Vec<Value> = Vec::new();
    let mut folder_pos: HashMap<String, usize> = HashMap::new();
    for (idx, item) in items.iter().enumerate() {
        let id = item["id"].as_str().map(String::from).unwrap_or_else(|| (idx + 10).to_string());
        let title = item["title"].as_str().unwrap_or("");
        let url = item["url"].as_str().unwrap_or("");
        let folder = item["folder"].as_str().unwrap_or("");
        if folder.is_empty() {
            let mut node = json!({
                "id": id,
                "parentId": "1",
                "index": bar_children.len(),
                "title": title,
            });
            if !url.is_empty() {
                node["url"] = Value::String(url.to_string());
            }
            bar_children.push(node);
        } else {
            let folder_id = format!("folder:{folder}");
            let pos = if let Some(&p) = folder_pos.get(folder) {
                p
            } else {
                let p = bar_children.len();
                bar_children.push(json!({
                    "id": folder_id,
                    "parentId": "1",
                    "index": p,
                    "title": folder,
                    "children": [],
                }));
                folder_pos.insert(folder.to_string(), p);
                p
            };
            if let Some(children) = bar_children[pos]["children"].as_array_mut() {
                let mut node = json!({
                    "id": id,
                    "parentId": folder_id,
                    "index": children.len(),
                    "title": title,
                });
                if !url.is_empty() {
                    node["url"] = Value::String(url.to_string());
                }
                children.push(node);
            }
        }
    }
    json!({
        "id": "0",
        "title": "",
        "children": [{
            "id": "1",
            "parentId": "0",
            "index": 0,
            "title": "Bookmarks bar",
            "children": bar_children,
        }],
    })
}

fn find_bookmark_node<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
    if node["id"].as_str() == Some(id) {
        return Some(node);
    }
    for child in node["children"].as_array().into_iter().flatten() {
        if let Some(found) = find_bookmark_node(child, id) {
            return Some(found);
        }
    }
    None
}

fn search_bookmarks(items: &[Value], args: &Value) -> Vec<Value> {
    let (query_text, url_exact, title_exact) = if let Some(s) = args.as_str() {
        (Some(s.to_ascii_lowercase()), None, None)
    } else if let Some(s) = args["query"].as_str() {
        (Some(s.to_ascii_lowercase()), args["url"].as_str(), args["title"].as_str())
    } else {
        (None, args["url"].as_str(), args["title"].as_str())
    };
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            let title = item["title"].as_str().unwrap_or("");
            let url = item["url"].as_str().unwrap_or("");
            let q_ok = query_text.as_ref().is_none_or(|q| {
                title.to_ascii_lowercase().contains(q) || url.to_ascii_lowercase().contains(q)
            });
            let u_ok = url_exact.is_none_or(|u| url == u);
            let t_ok = title_exact.is_none_or(|t| title.eq_ignore_ascii_case(t));
            q_ok && u_ok && t_ok
        })
        .map(|(idx, item)| {
            let id = item["id"].as_str().map(String::from).unwrap_or_else(|| (idx + 10).to_string());
            let folder = item["folder"].as_str().unwrap_or("");
            let parent_id = if folder.is_empty() { "1".to_string() } else { format!("folder:{folder}") };
            let mut node = json!({
                "id": id,
                "parentId": parent_id,
                "index": item["index"].as_u64().unwrap_or(idx as u64),
                "title": item["title"].as_str().unwrap_or(""),
            });
            if let Some(url) = item["url"].as_str().filter(|s| !s.is_empty()) {
                node["url"] = Value::String(url.to_string());
            }
            node
        })
        .collect()
}

fn search_history(items: &[Value], args: &Value) -> Vec<Value> {
    let text = args["text"].as_str().unwrap_or("").to_ascii_lowercase();
    let start_time = args["startTime"].as_f64();
    let end_time = args["endTime"].as_f64();
    let max_results = args["maxResults"].as_u64().unwrap_or(100) as usize;
    let mut out: Vec<Value> = items
        .iter()
        .filter(|item| {
            let url = item["url"].as_str().unwrap_or("");
            let title = item["title"].as_str().unwrap_or("");
            let text_ok = text.is_empty()
                || url.to_ascii_lowercase().contains(&text)
                || title.to_ascii_lowercase().contains(&text);
            let ts = item["lastVisitTime"].as_f64().unwrap_or(0.0);
            let start_ok = start_time.is_none_or(|st| ts >= st);
            let end_ok = end_time.is_none_or(|et| ts <= et);
            text_ok && start_ok && end_ok
        })
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        let ta = a["lastVisitTime"].as_f64().unwrap_or(0.0);
        let tb = b["lastVisitTime"].as_f64().unwrap_or(0.0);
        tb.total_cmp(&ta)
    });
    out.truncate(max_results);
    out
}

fn search_downloads(items: &[Value], args: &Value) -> Vec<Value> {
    let terms: Vec<String> = args["query"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let limit = args["limit"].as_u64().map(|l| l as usize).filter(|&l| l > 0);
    let mut out: Vec<Value> = items
        .iter()
        .filter(|item| {
            let url = item["url"].as_str().unwrap_or("");
            let filename = item["filename"].as_str().unwrap_or("");
            let url_low = url.to_ascii_lowercase();
            let file_low = filename.to_ascii_lowercase();
            args["id"].as_u64().is_none_or(|id| item["id"].as_u64() == Some(id))
                && args["url"].as_str().is_none_or(|u| url == u)
                && args["filename"].as_str().is_none_or(|f| filename == f)
                && args["state"].as_str().is_none_or(|s| item["state"].as_str() == Some(s))
                && args["paused"].as_bool().is_none_or(|p| item["paused"].as_bool() == Some(p))
                && args["exists"].as_bool().is_none_or(|e| item["exists"].as_bool() == Some(e))
                && terms.iter().all(|t| url_low.contains(t) || file_low.contains(t))
        })
        .cloned()
        .collect();
    if let Some(lim) = limit {
        out.truncate(lim);
    }
    out
}

fn query_tabs(tabs: &[TabSnap], info: &Value) -> Vec<Value> {
    let current_window_id = tabs.iter().find(|t| t.active).map(|t| t.window_id).unwrap_or(1);
    tabs.iter()
        .filter(|t| {
            let win_ok = match info.get("windowId").and_then(Value::as_i64) {
                None => true,
                Some(-2) => t.window_id == current_window_id,
                Some(wid) if wid >= 0 => t.window_id == wid as u64,
                Some(_) => false,
            };
            let cur_win_ok = info["currentWindow"]
                .as_bool()
                .is_none_or(|cw| (t.window_id == current_window_id) == cw);
            let last_win_ok = info["lastFocusedWindow"]
                .as_bool()
                .is_none_or(|lw| (t.window_id == current_window_id) == lw);
            let status_ok = info["status"]
                .as_str()
                .is_none_or(|s| (if t.loading { "loading" } else { "complete" }) == s);
            let muted_ok = info["muted"]
                .as_bool()
                .or_else(|| info["mutedInfo"]["muted"].as_bool())
                .is_none_or(|m| t.muted == m);
            let title_ok = info["title"].as_str().is_none_or(|pat| glob_match(pat, &t.title));
            let index_ok = info["index"].as_u64().is_none_or(|idx| t.index as u64 == idx);
            let url_ok = match info.get("url") {
                None | Some(Value::Null) => true,
                Some(Value::String(pat)) => match_pattern(pat, &t.url),
                Some(Value::Array(pats)) => pats.iter().filter_map(Value::as_str).any(|pat| match_pattern(pat, &t.url)),
                _ => false,
            };
            win_ok
                && cur_win_ok
                && last_win_ok
                && info["active"].as_bool().is_none_or(|a| t.active == a)
                && info["pinned"].as_bool().is_none_or(|p| t.pinned == p)
                && info["audible"].as_bool().is_none_or(|a| t.audible == a)
                && status_ok
                && muted_ok
                && title_ok
                && index_ok
                && url_ok
        })
        .map(tab_to_json)
        .collect()
}

pub fn tab_to_json(t: &TabSnap) -> Value {
    json!({
        "id": t.id, "index": t.index, "windowId": t.window_id,
        "active": t.active, "highlighted": t.active, "selected": t.active,
        "pinned": t.pinned, "url": t.url, "title": t.title,
        "status": if t.loading { "loading" } else { "complete" },
        "audible": t.audible, "mutedInfo": { "muted": t.muted },
        "lastAccessed": now_ms()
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
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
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

fn matches_url_rules(
    matches: &[String],
    exclude_matches: &[String],
    include_globs: &[String],
    exclude_globs: &[String],
    url: &str,
) -> bool {
    let inc_match = matches.iter().any(|p| match_pattern(p, url));
    let inc_glob = include_globs.is_empty() || include_globs.iter().any(|g| glob_match(g, url));
    inc_match
        && inc_glob
        && !exclude_matches.iter().any(|p| match_pattern(p, url))
        && !exclude_globs.iter().any(|g| glob_match(g, url))
}

pub fn matches_content_script(rule: &ContentScriptRule, url: &str) -> bool {
    matches_url_rules(
        &rule.matches,
        &rule.exclude_matches,
        &rule.include_globs,
        &rule.exclude_globs,
        url,
    )
}

fn registrable_domain(host: &str) -> &str {
    let h = host.trim_end_matches('.');
    let parts: Vec<&str> = h.split('.').collect();
    if parts.len() <= 2 {
        return h;
    }
    let sld = parts[parts.len() - 2];
    let tld = parts[parts.len() - 1];
    let two_part = matches!(sld.to_ascii_lowercase().as_str(), "co" | "com" | "net" | "org" | "gov" | "edu" | "ac")
        && tld.len() == 2;
    let keep = if two_part && parts.len() >= 3 { 3 } else { 2 };
    let skip = parts.len() - keep;
    let start: usize = parts[..skip].iter().map(|p| p.len() + 1).sum();
    &h[start..]
}

fn same_party_host(a: &str, b: &str) -> bool {
    let ah = a.trim_end_matches('.').to_ascii_lowercase();
    let bh = b.trim_end_matches('.').to_ascii_lowercase();
    if ah == bh {
        return true;
    }
    if ah.parse::<std::net::IpAddr>().is_ok() || bh.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    registrable_domain(&ah) == registrable_domain(&bh)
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
    if let Some(dt) = cond.domain_type.as_deref() {
        let same_party = !init_host.is_empty() && same_party_host(req_host, init_host);
        match dt {
            "firstParty" => {
                if !init_host.is_empty() && !same_party {
                    return false;
                }
            }
            "thirdParty" => {
                if init_host.is_empty() || same_party {
                    return false;
                }
            }
            _ => {}
        }
    }
    let init_inc: Vec<&String> = cond.initiator_domains.iter().chain(cond.domains.iter()).collect();
    if !init_inc.is_empty() && !init_inc.iter().any(|d| domain_matches(init_host, d)) {
        return false;
    }
    if cond.excluded_initiator_domains.iter().chain(cond.excluded_domains.iter()).any(|d| domain_matches(init_host, d)) {
        return false;
    }
    if let Some(f) = cond.url_filter.as_deref() {
        if !dnr_url_filter_matches(f, url, cond.case_sensitive) {
            return false;
        }
    }
    if let Some(rf) = cond.regex_filter.as_deref() {
        let flags = RegexFlags { ignore_case: !cond.case_sensitive, ..Default::default() };
        match JsRegex::compile(rf, flags) {
            Ok(re) => {
                if !re.is_match(url) {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    true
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
    fn mv3_manifest_dnr_modify_headers_cookies_and_storage() {
        let tmp = std::env::temp_dir().join(format!("madify-own-ext-{}", std::process::id()));
        let ext_dir = tmp.join("ext1");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(ext_dir.join("_locales/en")).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"__MSG_name__","version":"1.0","default_locale":"en",
                "permissions":["storage","declarativeNetRequest","cookies"],"host_permissions":["<all_urls>"],
                "content_scripts":[{"matches":["https://example.com/*"],"js":["cs.js"],"run_at":"document_end"}],
                "declarative_net_request":{"rule_resources":[{"id":"r","enabled":true,"path":"rules.json"}]}}"#,
        ).unwrap();
        std::fs::write(ext_dir.join("_locales/en/messages.json"), r#"{"name":{"message":"Test $W$","placeholders":{"w":{"content":"$1"}}}}"#).unwrap();
        std::fs::write(ext_dir.join("cs.js"), "document.title = 'Patched';").unwrap();
        std::fs::write(
            ext_dir.join("rules.json"),
            r#"[
                {"id":1,"priority":1,"action":{"type":"block"},"condition":{"urlFilter":"||ads.example^","resourceTypes":["script"]}},
                {"id":2,"priority":2,"action":{"type":"allow"},"condition":{"urlFilter":"||ok.ads.example^","resourceTypes":["script"]}},
                {"id":3,"priority":1,"action":{"type":"modifyHeaders","requestHeaders":[{"header":"X-Test","operation":"set","value":"1"}]},"condition":{"regexFilter":"^https://api\\.example/v\\d+"}}
            ]"#,
        ).unwrap();

        let jar = CookieJar::new(None);
        let rt = ExtRuntime::new(tmp.clone(), "en", jar);
        rt.sync(&[("ext1".into(), ext_dir.clone(), true, false)]);
        assert_eq!(rt.meta("ext1").unwrap().name, "Test $1");
        assert_eq!(rt.evaluate_dnr("https://ads.example/a.js", None, "script").verdict, DnrVerdict::Block);
        assert_eq!(rt.evaluate_dnr("https://ok.ads.example/a.js", None, "script").verdict, DnrVerdict::Allow);
        let mh = rt.evaluate_dnr("https://api.example/v2/items", None, "xmlhttprequest");
        assert_eq!(mh.req_headers.len(), 1);
        assert_eq!(mh.req_headers[0].header, "X-Test");
        assert_eq!(rt.scripts_for_url("https://example.com/", "document_end").len(), 1);

        let mut cmds = Vec::new();
        assert!(rt.handle_rpc("ext1", "storage.set", json!({"area":"local","items":{"k":7}}), &mut |c| cmds.push(c)).is_ok());
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::StorageChanged { .. })));

        assert!(rt.handle_rpc("ext1", "cookies.set", json!({"url":"https://example.com","name":"sid","value":"abc"}), &mut |_| {}).is_ok());
        assert_eq!(rt.handle_rpc("ext1", "cookies.get", json!({"url":"https://example.com","name":"sid"}), &mut |_| {}).unwrap()["value"], "abc");

        assert!(rt.handle_rpc("ext1", "userScripts.register", json!([{"id":"u1","matches":["https://example.com/*"],"js":[{"code":"1+1"}]}]), &mut |_| {}).is_ok());
        let rt2 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt2.sync(&[("ext1".into(), ext_dir, true, false)]);
        assert_eq!(rt2.handle_rpc("ext1", "storage.get", json!({"area":"local","keys":["k"]}), &mut |_| {}).unwrap()["k"], 7);
        assert!(rt2.handle_rpc("ext1", "tabCapture.capture", json!({}), &mut |_| {}).unwrap_err().contains("501"));
        assert!(!is_safe_rel_path("../secret"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn content_script_globs_dnr_domain_type_bom_and_first_sync() {
        let cs = ContentScriptRule {
            id: "c1".into(),
            matches: vec!["https://example.com/*".into()],
            exclude_matches: vec![],
            include_globs: vec!["*special*".into()],
            exclude_globs: vec![],
            js: vec![],
            css: vec![],
            js_code: vec![],
            run_at: "document_idle".into(),
            all_frames: false,
            world: "ISOLATED".into(),
        };
        assert!(!matches_content_script(&cs, "https://example.com/normal"));
        assert!(!matches_content_script(&cs, "https://other.com/special"));
        assert!(matches_content_script(&cs, "https://example.com/special"));

        let tmp = std::env::temp_dir().join(format!("madify-p3-ext-{}", std::process::id()));
        let ext1 = tmp.join("ext1");
        let ext2 = tmp.join("ext2");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext1).unwrap();
        std::fs::create_dir_all(&ext2).unwrap();
        std::fs::write(
            ext1.join("manifest.json"),
            r#"{"manifest_version":3,"name":"E1","version":"1.0",
                "declarative_net_request":{"rule_resources":[{"id":"r1","enabled":true,"path":"rules.json"}]}}"#,
        ).unwrap();
        std::fs::write(
            ext1.join("rules.json"),
            "\u{feff}[{\"id\":1,\"action\":{\"type\":\"block\"},\"condition\":{\"urlFilter\":\"||tracker.example^\",\"domainType\":\"thirdParty\"}},{\"id\":\"bad\",\"action\":{}}]",
        ).unwrap();
        std::fs::write(
            ext2.join("manifest.json"),
            r#"{"manifest_version":3,"name":"E2","version":"1.0"}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        let (_, added1, failed1) = rt.sync(&[("ext1".into(), ext1.clone(), true, false)]);
        assert!(added1.is_empty());
        assert!(failed1.is_empty());
        let (_, added2, failed2) = rt.sync(&[
            ("ext1".into(), ext1, true, false),
            ("ext2".into(), ext2, true, false),
        ]);
        assert_eq!(added2, vec!["ext2".to_string()]);
        assert!(failed2.is_empty());

        assert_eq!(
            rt.evaluate_dnr("https://tracker.example/x.js", Some("https://site.example/"), "script").verdict,
            DnrVerdict::Block
        );
        assert_eq!(
            rt.evaluate_dnr("https://tracker.example/x.js", Some("https://sub.tracker.example/"), "script").verdict,
            DnrVerdict::None
        );
        assert_eq!(
            rt.evaluate_dnr("https://tracker.example/x.js", None, "script").verdict,
            DnrVerdict::None
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn p2_tabs_query_action_cleanup_storage_bytes_and_exec_func() {
        let tmp = std::env::temp_dir().join(format!("madify-p2-ext-{}", std::process::id()));
        let ext_dir = tmp.join("ext_p2");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"P2","version":"1.0","permissions":["storage","tabs","scripting"],"action":{"default_popup":"default.html"}}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[("ext_p2".into(), ext_dir, true, false)]);
        rt.update_tabs(vec![
            TabSnap { id: 1, index: 0, window_id: 1, active: true, pinned: false, url: "https://a.example/x".into(), title: "Alpha Docs".into(), loading: false, audible: false, muted: true },
            TabSnap { id: 2, index: 1, window_id: 2, active: false, pinned: true, url: "https://b.example/y".into(), title: "Beta Home".into(), loading: true, audible: true, muted: false },
        ]);

        let q1 = rt.handle_rpc("ext_p2", "tabs.query", json!({ "currentWindow": true, "status": "complete", "mutedInfo": { "muted": true }, "title": "*Docs", "index": 0 }), &mut |_| {}).unwrap();
        assert_eq!(q1.as_array().unwrap().len(), 1);
        assert_eq!(q1[0]["id"], 1);

        let q2 = rt.handle_rpc("ext_p2", "tabs.query", json!({ "windowId": 2, "lastFocusedWindow": false, "status": "loading", "url": ["https://c.example/*", "https://b.example/*"] }), &mut |_| {}).unwrap();
        assert_eq!(q2.as_array().unwrap().len(), 1);
        assert_eq!(q2[0]["id"], 2);

        let q3 = rt.handle_rpc("ext_p2", "tabs.query", json!({ "windowId": -2, "url": "https://a.example/*" }), &mut |_| {}).unwrap();
        assert_eq!(q3.as_array().unwrap().len(), 1);
        assert_eq!(q3[0]["id"], 1);

        rt.handle_rpc("ext_p2", "storage.set", json!({ "area": "local", "items": { "k1": "hi", "k2": 123 } }), &mut |_| {}).unwrap();
        let all_bytes = rt.handle_rpc("ext_p2", "storage.getBytesInUse", json!({ "area": "local", "keys": null }), &mut |_| {}).unwrap().as_u64().unwrap();
        let k1_bytes = rt.handle_rpc("ext_p2", "storage.getBytesInUse", json!({ "area": "local", "keys": "k1" }), &mut |_| {}).unwrap().as_u64().unwrap();
        let dup_bytes = rt.handle_rpc("ext_p2", "storage.getBytesInUse", json!({ "area": "local", "keys": ["k1", "k1"] }), &mut |_| {}).unwrap().as_u64().unwrap();
        assert_eq!(k1_bytes, (2 + 4) as u64);
        assert_eq!(dup_bytes, k1_bytes);
        assert_eq!(all_bytes, (2 + 4 + 2 + 3) as u64);

        assert_eq!(rt.popup_for("ext_p2", None).as_deref(), Some("default.html"));
        assert_eq!(rt.popup_for("ext_p2", Some(1)).as_deref(), Some("default.html"));
        rt.handle_rpc("ext_p2", "action.setPopup", json!({ "tabId": 1, "popup": "tab1.html" }), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_p2", "action.setBadgeText", json!({ "tabId": 1, "text": "9" }), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_p2", "action.setBadgeTextColor", json!({ "tabId": 1, "color": [255, 255, 255, 255] }), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_p2", "action.setBadgeTextColor", json!({ "color": "#00ff00" }), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_p2", "action.setTitle", json!({ "tabId": 1, "title": "Tab1" }), &mut |_| {}).unwrap();
        assert_eq!(rt.popup_for("ext_p2", Some(1)).as_deref(), Some("tab1.html"));
        assert_eq!(rt.handle_rpc("ext_p2", "action.getBadgeTextColor", json!({ "tabId": 1 }), &mut |_| {}).unwrap(), "#ffffff");
        assert_eq!(rt.handle_rpc("ext_p2", "action.getBadgeTextColor", json!({}), &mut |_| {}).unwrap(), "#00ff00");

        rt.clear_tab_action_state(1);
        assert_eq!(rt.popup_for("ext_p2", Some(1)).as_deref(), Some("default.html"));
        assert_eq!(rt.badge_for("ext_p2", Some(1)), None);
        assert_eq!(rt.handle_rpc("ext_p2", "action.getBadgeTextColor", json!({ "tabId": 1 }), &mut |_| {}).unwrap(), "#00ff00");
        assert_eq!(rt.handle_rpc("ext_p2", "action.getTitle", json!({ "tabId": 1 }), &mut |_| {}).unwrap(), "");

        rt.handle_rpc("ext_p2", "action.setPopup", json!({ "tabId": 2, "popup": "" }), &mut |_| {}).unwrap();
        assert_eq!(rt.popup_for("ext_p2", Some(2)).as_deref(), Some(""));
        assert_eq!(rt.popup_for("missing_ext", None), None);

        let mut cmds = Vec::new();
        rt.handle_rpc("ext_p2", "scripting.executeScript", json!({ "target": { "tabId": 1 }, "func": "() => 1" }), &mut |c| cmds.push(c)).unwrap();
        rt.handle_rpc("ext_p2", "scripting.executeScript", json!({ "target": { "tabId": 1 }, "func": "(a, b) => a + b", "args": [2, "x"] }), &mut |c| cmds.push(c)).unwrap();
        let injected: Vec<&str> = cmds.iter().filter_map(|c| match c { HostCmd::InjectScript { js, .. } => Some(js.as_str()), _ => None }).collect();
        assert_eq!(injected, vec!["(() => 1)();", "((a, b) => a + b)(2, \"x\");"]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn context_menus_filtering_and_lookup() {
        let tmp = std::env::temp_dir().join(format!("madify-ctx-ext-{}", std::process::id()));
        let ext_dir = tmp.join("ext_ctx");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Ctx","version":"1.0","permissions":["contextMenus"]}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[("ext_ctx".into(), ext_dir.clone(), true, false)]);
        rt.handle_rpc("ext_ctx", "contextMenus.create", json!({"id":"default_page","title":"Page Only"}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_ctx", "contextMenus.create", json!({"id":"sel_item","title":"Search Sel","contexts":["selection"]}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_ctx", "contextMenus.create", json!({"id":"link_item","title":"Open Link","contexts":["link"],"documentUrlPatterns":["https://example.com/*"]}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_ctx", "contextMenus.create", json!({"id":"img_all","title":"Inspect","contexts":["all"]}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_ctx", "contextMenus.create", json!({"id":"hidden","title":"Hidden","contexts":["all"],"visible":false}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_ctx", "contextMenus.create", json!({"id":"disabled","title":"Disabled","contexts":["all"],"enabled":false}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_ctx", "contextMenus.create", json!({"id":"sep","type":"separator","title":"Sep","contexts":["all"]}), &mut |_| {}).unwrap();

        let ids = |sel, link, img, url| -> Vec<String> {
            rt.context_menus_for(sel, link, img, url).into_iter().map(|(_, id, _)| id).collect()
        };
        assert_eq!(ids(false, false, false, "https://example.com/p"), vec!["default_page", "img_all"]);
        assert_eq!(ids(true, false, false, "https://other.example/"), vec!["sel_item", "img_all"]);
        assert_eq!(ids(false, true, false, "https://example.com/p"), vec!["link_item", "img_all"]);
        assert_eq!(ids(false, true, false, "https://other.example/p"), vec!["img_all"]);
        assert_eq!(rt.context_menu_item("ext_ctx", "sel_item").unwrap()["title"], "Search Sel");

        rt.sync(&[("ext_ctx".into(), ext_dir, false, false)]);
        assert!(rt.context_menus_for(false, false, false, "https://example.com/").is_empty());
        assert!(rt.context_menu_item("ext_ctx", "sel_item").is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn user_scripts_isolated_from_content_scripts_and_world_configs() {
        let tmp = std::env::temp_dir().join(format!("madify-us-ext-{}", std::process::id()));
        let ext_dir = tmp.join("ext_us");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"US","version":"1.0","permissions":["scripting","userScripts"]}"#,
        ).unwrap();
        std::fs::write(ext_dir.join("u2.js"), "window.__u2 = 2;").unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[("ext_us".into(), ext_dir.clone(), true, false)]);

        rt.handle_rpc(
            "ext_us",
            "scripting.registerContentScripts",
            json!([{"id":"cs1","matches":["https://example.com/*"],"js":["u2.js"]}]),
            &mut |_| {},
        ).unwrap();
        rt.handle_rpc(
            "ext_us",
            "userScripts.register",
            json!([
                {
                    "id": "u1",
                    "matches": ["https://example.com/*"],
                    "excludeMatches": ["https://example.com/skip/*"],
                    "runAt": "document_start",
                    "allFrames": true,
                    "world": "USER_SCRIPT",
                    "js": [{"code": "globalThis.a = 1;"}]
                },
                {
                    "id": "u2",
                    "matches": ["https://example.com/*"],
                    "world": "MAIN",
                    "js": [{"file": "u2.js"}]
                }
            ]),
            &mut |_| {},
        ).unwrap();

        let cs = rt.handle_rpc("ext_us", "scripting.getRegisteredContentScripts", json!({}), &mut |_| {}).unwrap();
        assert_eq!(cs.as_array().unwrap().len(), 1);
        assert_eq!(cs[0]["id"], "cs1");

        let us_all = rt.handle_rpc("ext_us", "userScripts.getScripts", json!({}), &mut |_| {}).unwrap();
        assert_eq!(us_all.as_array().unwrap().len(), 2);
        let us_one = rt.handle_rpc("ext_us", "userScripts.getScripts", json!({"ids":["u1"]}), &mut |_| {}).unwrap();
        assert_eq!(us_one.as_array().unwrap().len(), 1);
        assert_eq!(us_one[0]["excludeMatches"], json!(["https://example.com/skip/*"]));
        assert_eq!(us_one[0]["runAt"], "document_start");
        assert_eq!(us_one[0]["allFrames"], true);
        assert_eq!(us_one[0]["world"], "USER_SCRIPT");
        assert_eq!(us_one[0]["js"], json!([{"code": "globalThis.a = 1;"}]));

        rt.handle_rpc(
            "ext_us",
            "userScripts.update",
            json!([{"id":"u1","runAt":"document_end","js":[{"code":"globalThis.a = 2;"}]}]),
            &mut |_| {},
        ).unwrap();
        let us_upd = rt.handle_rpc("ext_us", "userScripts.getScripts", json!({"ids":["u1"]}), &mut |_| {}).unwrap();
        assert_eq!(us_upd[0]["runAt"], "document_end");
        assert_eq!(us_upd[0]["matches"], json!(["https://example.com/*"]));
        assert_eq!(us_upd[0]["excludeMatches"], json!(["https://example.com/skip/*"]));
        assert_eq!(us_upd[0]["js"], json!([{"code": "globalThis.a = 2;"}]));

        let matched_end = rt.scripts_for_url("https://example.com/ok", "document_end");
        assert_eq!(matched_end.len(), 1);
        assert_eq!(matched_end[0].world, "USER_SCRIPT");
        assert_eq!(matched_end[0].js, vec!["globalThis.a = 2;"]);
        assert!(rt.scripts_for_url("https://example.com/skip/x", "document_end").is_empty());

        let matched_idle = rt.scripts_for_url("https://example.com/ok", "document_idle");
        let main_s = matched_idle.iter().find(|m| m.world == "MAIN").unwrap();
        assert_eq!(main_s.js, vec!["window.__u2 = 2;"]);

        rt.handle_rpc("ext_us", "userScripts.configureWorld", json!({"csp":"script-src 'self'","messaging":true}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_us", "userScripts.configureWorld", json!({"worldId":"alt","csp":"default-src 'none'","messaging":false}), &mut |_| {}).unwrap();
        let worlds = rt.handle_rpc("ext_us", "userScripts.getWorldConfigurations", json!({}), &mut |_| {}).unwrap();
        assert_eq!(worlds.as_array().unwrap().len(), 2);
        assert_eq!(worlds[0]["csp"], "script-src 'self'");
        assert_eq!(worlds[0]["messaging"], true);
        assert_eq!(worlds[1]["worldId"], "alt");
        rt.handle_rpc("ext_us", "userScripts.resetWorldConfiguration", json!({"worldId":"alt"}), &mut |_| {}).unwrap();
        let worlds_after = rt.handle_rpc("ext_us", "userScripts.getWorldConfigurations", json!({}), &mut |_| {}).unwrap();
        assert_eq!(worlds_after.as_array().unwrap().len(), 1);

        rt.handle_rpc("ext_us", "userScripts.unregister", json!({"ids":["u1"]}), &mut |_| {}).unwrap();
        assert_eq!(rt.handle_rpc("ext_us", "userScripts.getScripts", json!({}), &mut |_| {}).unwrap().as_array().unwrap().len(), 1);
        assert_eq!(rt.handle_rpc("ext_us", "scripting.getRegisteredContentScripts", json!({}), &mut |_| {}).unwrap().as_array().unwrap().len(), 1);

        let rt2 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt2.sync(&[("ext_us".into(), ext_dir, true, false)]);
        assert_eq!(rt2.handle_rpc("ext_us", "userScripts.getScripts", json!({}), &mut |_| {}).unwrap().as_array().unwrap().len(), 1);
        assert_eq!(rt2.handle_rpc("ext_us", "userScripts.getWorldConfigurations", json!({}), &mut |_| {}).unwrap().as_array().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn bookmarks_history_and_downloads_rpcs() {
        let tmp = std::env::temp_dir().join(format!("madify-bhd-ext-{}", std::process::id()));
        let ext_dir = tmp.join("ext_bhd");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"BHD","version":"1.0","permissions":["bookmarks","history","downloads"]}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[("ext_bhd".into(), ext_dir, true, false)]);

        rt.sync_bookmarks(vec![
            json!({"id":"10","title":"Rust","url":"https://www.rust-lang.org/","folder":"","index":0}),
            json!({"id":"11","title":"Docs","url":"https://docs.rs/","folder":"Dev","index":1}),
        ]);
        let tree = rt.handle_rpc("ext_bhd", "bookmarks.getTree", json!({}), &mut |_| {}).unwrap();
        assert_eq!(tree[0]["id"], "0");
        let bar = &tree[0]["children"][0]["children"];
        assert_eq!(bar.as_array().unwrap().len(), 2);
        assert_eq!(bar[1]["title"], "Dev");
        let sub = rt.handle_rpc("ext_bhd", "bookmarks.getSubTree", json!({"id":"folder:Dev"}), &mut |_| {}).unwrap();
        assert_eq!(sub[0]["children"][0]["title"], "Docs");
        let found = rt.handle_rpc("ext_bhd", "bookmarks.search", json!("rust"), &mut |_| {}).unwrap();
        assert_eq!(found.as_array().unwrap().len(), 1);
        assert_eq!(found[0]["url"], "https://www.rust-lang.org/");
        let mut cmds = Vec::new();
        let created = rt.handle_rpc("ext_bhd", "bookmarks.create", json!({"title":"Example","url":"https://example.com/"}), &mut |c| cmds.push(c)).unwrap();
        assert_eq!(created["title"], "Example");
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::BookmarkCreate { url, .. } if url == "https://example.com/")));
        rt.handle_rpc("ext_bhd", "bookmarks.remove", json!({"id": created["id"]}), &mut |c| cmds.push(c)).unwrap();
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::BookmarkRemove { id, .. } if Some(id.as_str()) == created["id"].as_str())));

        rt.sync_history(vec![
            json!({"id":"0","url":"https://a.example/","title":"Alpha","lastVisitTime":1000,"visitCount":1,"typedCount":0}),
            json!({"id":"1","url":"https://b.example/","title":"Beta Docs","lastVisitTime":5000,"visitCount":2,"typedCount":0}),
        ]);
        let h1 = rt.handle_rpc("ext_bhd", "history.search", json!({"text":"docs"}), &mut |_| {}).unwrap();
        assert_eq!(h1.as_array().unwrap().len(), 1);
        assert_eq!(h1[0]["url"], "https://b.example/");
        let h2 = rt.handle_rpc("ext_bhd", "history.search", json!({"startTime":2000}), &mut |_| {}).unwrap();
        assert_eq!(h2.as_array().unwrap().len(), 1);
        rt.handle_rpc("ext_bhd", "history.deleteUrl", json!({"url":"https://b.example/"}), &mut |c| cmds.push(c)).unwrap();
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::HistoryDeleteUrl { url } if url == "https://b.example/")));
        rt.handle_rpc("ext_bhd", "history.deleteAll", json!({}), &mut |c| cmds.push(c)).unwrap();
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::HistoryDeleteAll)));
        assert!(rt.handle_rpc("ext_bhd", "history.search", json!({}), &mut |_| {}).unwrap().as_array().unwrap().is_empty());

        rt.sync_downloads(vec![
            json!({"id":0,"url":"https://dl.example/a.zip","filename":"a.zip","state":"in_progress","paused":false,"exists":false}),
            json!({"id":1,"url":"https://dl.example/b.pdf","filename":"b.pdf","state":"complete","paused":false,"exists":true}),
        ]);
        let d1 = rt.handle_rpc("ext_bhd", "downloads.search", json!({"state":"in_progress","query":["zip"]}), &mut |_| {}).unwrap();
        assert_eq!(d1.as_array().unwrap().len(), 1);
        assert_eq!(d1[0]["filename"], "a.zip");
        rt.handle_rpc("ext_bhd", "downloads.pause", json!({"downloadId":0}), &mut |c| cmds.push(c)).unwrap();
        rt.handle_rpc("ext_bhd", "downloads.resume", json!({"downloadId":0}), &mut |c| cmds.push(c)).unwrap();
        rt.handle_rpc("ext_bhd", "downloads.cancel", json!({"downloadId":0}), &mut |c| cmds.push(c)).unwrap();
        let acts: Vec<(u64, u8)> = cmds.iter().filter_map(|c| match c { HostCmd::DownloadAct { id, act } => Some((*id, *act)), _ => None }).collect();
        assert_eq!(acts, vec![(0, 1), (0, 2), (0, 3)]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mv2_background_scripts_page_and_browser_action() {
        let tmp = std::env::temp_dir().join(format!("madify-mv2-ext-{}", std::process::id()));
        let ext_scripts = tmp.join("ext_scripts");
        let ext_page = tmp.join("ext_page");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_scripts).unwrap();
        std::fs::create_dir_all(ext_page.join("bg/js")).unwrap();
        std::fs::write(
            ext_scripts.join("manifest.json"),
            r#"{"manifest_version":2,"name":"MV2 Scripts","version":"1.0",
                "background":{"scripts":["/lib.js","bg.js"]},
                "browser_action":{"default_popup":"popup.html","default_title":"Click me","default_icon":{"16":"i16.png"}}}"#,
        ).unwrap();
        std::fs::write(
            ext_page.join("manifest.json"),
            r#"{"manifest_version":2,"name":"MV2 Page","version":"1.0",
                "background":{"page":"bg/index.html"},
                "page_action":{"default_popup":"pa.html","default_title":"Page Action"}}"#,
        ).unwrap();
        std::fs::write(
            ext_page.join("bg/index.html"),
            r#"<!doctype html><html><head><script src="js/first.js"></script><script src="/root.js?v=1"></script><script src="https://cdn.example/skip.js"></script></head></html>"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        let (bg, _, failed) = rt.sync(&[
            ("ext_scripts".into(), ext_scripts, true, false),
            ("ext_page".into(), ext_page, true, false),
        ]);
        assert!(failed.is_empty());
        assert_eq!(rt.bg_entry_scripts("ext_scripts"), vec!["lib.js", "bg.js"]);
        assert_eq!(rt.bg_entry_scripts("ext_page"), vec!["bg/js/first.js", "root.js"]);
        assert_eq!(bg.len(), 2);

        let m1 = rt.meta("ext_scripts").unwrap().manifest;
        assert_eq!(m1["action"]["default_popup"], "popup.html");
        assert_eq!(m1["action"]["default_title"], "Click me");
        assert_eq!(m1["action"]["default_icon"]["16"], "i16.png");
        assert_eq!(rt.popup_for("ext_scripts", None).as_deref(), Some("popup.html"));
        assert_eq!(rt.popup_for("ext_page", None).as_deref(), Some("pa.html"));
        assert_eq!(rt.handle_rpc("ext_page", "action.getTitle", json!({}), &mut |_| {}).unwrap(), "Page Action");

        let enabled = rt.ext_ids_enabled();
        assert!(enabled.contains("ext_scripts") && enabled.contains("ext_page"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn i18n_predefined_manifest_and_css_localization() {
        let tmp = std::env::temp_dir().join(format!("madify-i18n-ext-{}", std::process::id()));
        let ext_dir = tmp.join("ext_i18n");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(ext_dir.join("_locales/ar")).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"__MSG_appName__","version":"1.0","default_locale":"ar",
                "description":"id=__MSG_@@extension_id__ loc=__MSG_@@ui_locale__",
                "action":{"default_title":"__MSG_appName__"},
                "content_scripts":[{"matches":["https://example.com/*"],"css":["s.css"],"run_at":"document_end"}]}"#,
        ).unwrap();
        std::fs::write(
            ext_dir.join("_locales/ar/messages.json"),
            r##"{"appName":{"message":"مرحبا"},"accent":{"message":"#123456"}}"##,
        ).unwrap();
        std::fs::write(
            ext_dir.join("s.css"),
            "body { direction: __MSG_@@bidi_dir__; text-align: __MSG_@@bidi_start_edge__; color: __MSG_accent__; background: url(chrome-extension://__MSG_@@extension_id__/bg.png); }",
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "ar-SA", CookieJar::new(None));
        let (_, _, failed) = rt.sync(&[("ext_i18n".into(), ext_dir, true, false)]);
        assert!(failed.is_empty());

        assert_eq!(rt.i18n_message("ext_i18n", "@@extension_id", &[]), "ext_i18n");
        assert_eq!(rt.i18n_message("ext_i18n", "@@ui_locale", &[]), "ar_SA");
        assert_eq!(rt.i18n_message("ext_i18n", "@@bidi_dir", &[]), "rtl");
        assert_eq!(rt.i18n_message("ext_i18n", "@@bidi_reversed_dir", &[]), "ltr");
        assert_eq!(rt.i18n_message("ext_i18n", "@@bidi_start_edge", &[]), "right");
        assert_eq!(rt.i18n_message("ext_i18n", "@@bidi_end_edge", &[]), "left");
        assert_eq!(resolve_i18n_msg(&HashMap::new(), "@@bidi_dir", &[]).as_deref(), Some("ltr"));

        let manifest = rt.meta("ext_i18n").unwrap().manifest;
        assert_eq!(manifest["name"], "مرحبا");
        assert_eq!(manifest["description"], "id=ext_i18n loc=ar_SA");
        assert_eq!(manifest["action"]["default_title"], "مرحبا");

        let expected_css = "body { direction: rtl; text-align: right; color: #123456; background: url(chrome-extension://ext_i18n/bg.png); }";
        assert_eq!(rt.localize_css("ext_i18n", "body { direction: __MSG_@@bidi_dir__; text-align: __MSG_@@bidi_start_edge__; color: __MSG_accent__; background: url(chrome-extension://__MSG_@@extension_id__/bg.png); }"), expected_css);
        let matched = rt.scripts_for_url("https://example.com/", "document_end");
        assert_eq!(matched[0].css, vec![expected_css]);

        let mut msgs = HashMap::new();
        msgs.insert("k".into(), "V".into());
        assert_eq!(localize_text_with_msgs("id1", "en-US", &msgs, "__MSG_k__/__MSG_@@ui_locale__/__MSG_bad key __MSG_k__/__MSG_missing__"), "V/en_US/__MSG_bad key V/__MSG_missing__");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deferred_rpc_replies_badge_text_color_popup_clear_world_cfg_and_sync_errors() {
        let tmp = std::env::temp_dir().join(format!("madify-def-ext-{}", std::process::id()));
        let ext_ok = tmp.join("ext_ok");
        let ext_bad = tmp.join("ext_bad");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_ok).unwrap();
        std::fs::create_dir_all(&ext_bad).unwrap();
        std::fs::write(
            ext_ok.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Def","version":"1.0","action":{"default_popup":"p.html"}}"#,
        ).unwrap();
        std::fs::write(ext_bad.join("manifest.json"), r#"{"manifest_version":1,"name":"Old"}"#).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        let (_, _, failed) = rt.sync(&[
            ("ext_ok".into(), ext_ok, true, false),
            ("ext_bad".into(), ext_bad, true, false),
        ]);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, "ext_bad");
        assert!(rt.ext_ids_enabled().contains("ext_ok"));
        assert!(!rt.ext_ids_enabled().contains("ext_bad"));

        rt.update_tabs(vec![TabSnap { id: 42, index: 0, window_id: 1, active: true, url: "https://ex.com/".into(), ..TabSnap::default() }]);
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "tabs.getCurrent", json!({}), None, 0, &mut |_| {}).unwrap(), Some(Value::Null));
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "tabs.getCurrent", json!({}), Some(u64::MAX), 0, &mut |_| {}).unwrap(), Some(Value::Null));
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "tabs.getCurrent", json!({}), Some(42), 0, &mut |_| {}).unwrap().unwrap()["id"], 42);

        let mut cmds = Vec::new();
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "tabs.create", json!({"url":"https://n.ex","active":false}), None, 11, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "tabs.update", json!({"tabId":42,"pinned":true}), None, 12, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "scripting.executeScript", json!({"target":{"tabId":42},"func":"() => 7"}), None, 13, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "downloads.download", json!({"url":"https://ex.com/f.zip"}), None, 14, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "bookmarks.create", json!({"title":"BM","url":"https://ex.com/","parentId":"folder:Dev"}), None, 15, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "bookmarks.remove", json!({"id":"10"}), None, 16, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "tabs.captureVisibleTab", json!({"options":{"format":"jpeg"}}), None, 17, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "scripting.removeCSS", json!({"target":{"tabId":42},"css":"a{}"}), None, 0, &mut |c| cmds.push(c)).unwrap(), Some(Value::Null));
        assert_eq!(rt.handle_rpc_with_reply("ext_ok", "scripting.removeCSS", json!({"target":{"tabId":42}}), None, 0, &mut |c| cmds.push(c)).unwrap(), Some(Value::Null));

        assert!(cmds.iter().any(|c| matches!(c, HostCmd::TabCreate { reply_id: 11, active: false, .. })));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::TabUpdate { reply_id: 12, tab_id: Some(42), pinned: Some(true), .. })));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::InjectScript { reply_id: 13, tab_id: 42, .. })));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::Download { reply_id: 14, .. })));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::BookmarkCreate { reply_id: 15, folder, .. } if folder == "Dev")));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::BookmarkRemove { reply_id: 16, id } if id == "10")));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::CaptureVisibleTab { reply_id: 17, format, .. } if format == "jpeg")));
        let rm_keys: Vec<Option<&str>> = cmds.iter().filter_map(|c| match c { HostCmd::RemoveCss { css_key, .. } => Some(css_key.as_deref()), _ => None }).collect();
        assert_eq!(rm_keys.len(), 2);
        assert!(rm_keys[0].is_some_and(|k| k.starts_with("__inject_")));
        assert_eq!(rm_keys[1], Some("__inject__"));

        rt.handle_rpc("ext_ok", "action.setBadgeText", json!({"text":"5"}), &mut |_| {}).unwrap();
        assert_eq!(rt.badge_for("ext_ok", None), Some(("5".into(), 0xffe0_3e3e, 0xffff_ffff)));
        rt.handle_rpc("ext_ok", "action.setBadgeTextColor", json!({"color":"#112233"}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_ok", "action.setBadgeBackgroundColor", json!({"color":"#445566"}), &mut |_| {}).unwrap();
        assert_eq!(rt.badge_for("ext_ok", None), Some(("5".into(), 0xff44_5566, 0xff11_2233)));

        rt.handle_rpc("ext_ok", "action.setPopup", json!({"tabId":42,"popup":""}), &mut |_| {}).unwrap();
        assert_eq!(rt.popup_for("ext_ok", Some(42)).as_deref(), Some(""));
        assert_eq!(rt.popup_for("not_loaded", None), None);

        rt.handle_rpc("ext_ok", "userScripts.configureWorld", json!({"worldId":"w1","csp":"default-src 'self'","messaging":true}), &mut |_| {}).unwrap();
        assert_eq!(rt.user_script_world_config("ext_ok", "w1"), ("default-src 'self'".into(), true));
        assert_eq!(rt.user_script_world_config("ext_ok", "missing"), (String::new(), false));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
