use crate::store::host_of;
use crate::web::net::CookieJar;
use crate::web::regex::{JsRegex, RegexFlags, RegexMatch};
use crate::web::sqlite_store::OriginKvDb;
use crate::web::url::{encode_uri_component, percent_decode, ParsedUrl};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT, VK_LEFT,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_NEXT,
    VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
    VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB,
    VK_UP,
};

const MAX_MATCHED_RULES: usize = 200;
const MAX_DNR_REGEX_CACHE: usize = 1024;
const DNR_GUARANTEED_MIN_STATIC_RULES: usize = 30_000;
const DNR_GLOBAL_STATIC_RULE_LIMIT: usize = 300_000;
const MAX_ALARM_DELAY_MS: f64 = 31_536_000_000.0;
const MAX_ALARM_WHEN_MS: f64 = 9_007_199_254_740_991.0;

const UNSUPPORTED_APIS: &[&str] = &["tabCapture", "debugger", "proxy", "nativeMessaging"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameSnap {
    pub frame_id: i64,
    pub parent_frame_id: i64,
    pub url: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TabSnap {
    pub id: u64,
    pub index: usize,
    pub window_id: u64,
    pub active: bool,
    pub pinned: bool,
    pub url: String,
    pub title: String,
    pub fav_icon_url: String,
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
    TabDuplicate { tab_id: u64, reply_id: u64 },
    TabMove { tab_id: u64, index: i32, reply_id: u64 },
    TabDiscard { tab_id: Option<u64>, reply_id: u64 },
    TabGetZoom { tab_id: Option<u64>, reply_id: u64 },
    TabSetZoom { tab_id: Option<u64>, zoom: f64, reply_id: u64 },
    WindowCreate { urls: Vec<String>, incognito: bool, reply_id: u64 },
    OpenOptions { ext_id: String },
    OpenPopup { ext_id: String },
    ReloadExt { ext_id: String },
    ActionClicked { ext_id: String },
    ActionUpdated,
    Download { url: String, filename: Option<String>, reply_id: u64 },
    InjectScript {
        ext_id: String,
        tab_id: u64,
        js: String,
        world: String,
        all_frames: bool,
        frame_ids: Option<Vec<i64>>,
        reply_id: u64,
    },
    InjectCss { ext_id: String, tab_id: u64, css: String, css_key: String },
    RemoveCss { ext_id: String, tab_id: u64, css_key: Option<String> },
    StorageChanged { ext_id: String, area: String, changes: Value },
    PermissionsChanged { ext_id: String, added: bool, permissions: Value },
    PermissionsRequest {
        ext_id: String,
        ext_name: String,
        permissions: Vec<String>,
        origins: Vec<String>,
        reply_id: u64,
    },
    Notify { title: String, message: String },
    BookmarkCreate { title: String, url: String, folder: String, reply_id: u64 },
    BookmarkRemove { id: String, reply_id: u64 },
    CaptureVisibleTab { tab_id: Option<u64>, format: String, reply_id: u64 },
    HistoryDeleteUrl { url: String },
    HistoryDeleteAll,
    DownloadAct { id: u64, act: u8 },
    CreateOffscreen { ext_id: String, url: String, reply_id: u64 },
    CloseOffscreen { ext_id: String, reply_id: u64 },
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DnrQueryKeyValue {
    pub key: String,
    pub value: String,
    #[serde(rename = "replaceOnly", default)]
    pub replace_only: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DnrQueryTransform {
    #[serde(rename = "removeParams", default)]
    pub remove_params: Vec<String>,
    #[serde(rename = "addOrReplaceParams", default)]
    pub add_or_replace_params: Vec<DnrQueryKeyValue>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DnrUrlTransform {
    #[serde(default)]
    pub scheme: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(rename = "queryTransform", default)]
    pub query_transform: Option<DnrQueryTransform>,
    #[serde(default)]
    pub fragment: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DnrRedirect {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(rename = "extensionPath", alias = "extension_path", default)]
    pub extension_path: Option<String>,
    #[serde(default)]
    pub transform: Option<DnrUrlTransform>,
    #[serde(rename = "regexSubstitution", alias = "regex_substitution", default)]
    pub regex_substitution: Option<String>,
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
    #[serde(rename = "tabIds", default)]
    pub tab_ids: Vec<i64>,
    #[serde(rename = "excludedTabIds", default)]
    pub excluded_tab_ids: Vec<i64>,
    #[serde(rename = "requestMethods", default)]
    pub request_methods: Vec<String>,
    #[serde(rename = "excludedRequestMethods", default)]
    pub excluded_request_methods: Vec<String>,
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
    #[serde(skip)]
    managed: BTreeMap<String, Value>,
    #[serde(skip)]
    session_access_level: String,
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
    icon: Value,
    disabled: bool,
    tab_badge_text: HashMap<u64, String>,
    tab_badge_color: HashMap<u64, u32>,
    tab_badge_text_color: HashMap<u64, String>,
    tab_title: HashMap<u64, String>,
    tab_popup: HashMap<u64, String>,
    tab_icon: HashMap<u64, Value>,
    tab_enabled: HashMap<u64, bool>,
}

#[derive(Clone, Debug)]
struct WebAccessibleRule {
    resources: Vec<String>,
    matches: Vec<String>,
    extension_ids: Vec<String>,
    mv2: bool,
}

#[cfg(test)]
#[derive(Clone, Debug)]
struct WebRequestFilter {
    urls: Vec<String>,
    types: Vec<String>,
    tab_id: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct ExtCommand {
    pub name: String,
    pub description: String,
    pub shortcut: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub vk: u32,
}

#[derive(Clone, Debug)]
pub struct BgScriptEntry {
    pub code: String,
    pub url: String,
    pub is_module: bool,
}

#[derive(Clone, Debug)]
pub struct BgLoadSpec {
    pub entries: Vec<BgScriptEntry>,
    pub page_html: Option<(String, String)>,
    pub is_sw: bool,
}

#[derive(Clone, Debug)]
pub struct WebRequestListener {
    pub listener_id: u64,
    pub ext_id: String,
    pub event: String,
    pub urls: Vec<String>,
    pub types: Vec<String>,
    pub tab_id: Option<i64>,
    pub blocking: bool,
    pub want_request_body: bool,
}

#[derive(Clone, Debug)]
pub struct ContextMenuItem {
    pub id: String,
    pub title: String,
    pub contexts: Vec<String>,
    pub document_url_patterns: Vec<String>,
    pub target_url_patterns: Vec<String>,
    pub parent_id: Option<String>,
    pub item_type: String,
    pub checked: bool,
    pub visible: bool,
    pub enabled: bool,
}

impl ContextMenuItem {
    #[cfg(test)]
    fn to_json(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("id".into(), Value::String(self.id.clone()));
        map.insert("title".into(), Value::String(self.title.clone()));
        map.insert("type".into(), Value::String(self.item_type.clone()));
        map.insert("checked".into(), Value::Bool(self.checked));
        map.insert("visible".into(), Value::Bool(self.visible));
        map.insert("enabled".into(), Value::Bool(self.enabled));
        if !self.contexts.is_empty() {
            map.insert("contexts".into(), json!(self.contexts));
        }
        if !self.document_url_patterns.is_empty() {
            map.insert("documentUrlPatterns".into(), json!(self.document_url_patterns));
        }
        if !self.target_url_patterns.is_empty() {
            map.insert("targetUrlPatterns".into(), json!(self.target_url_patterns));
        }
        if let Some(ref pid) = self.parent_id {
            map.insert("parentId".into(), Value::String(pid.clone()));
        }
        Value::Object(map)
    }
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
    name: String,
    options_page: String,
    popup_page: String,
    service_worker: String,
    service_worker_module: bool,
    bg_page: String,
    bg_scripts: Vec<String>,
    commands: Vec<ExtCommand>,
    permissions: Vec<String>,
    optional_granted: HashSet<String>,
    content_scripts: Vec<ContentScriptRule>,
    dynamic_scripts: Vec<ContentScriptRule>,
    user_scripts: Vec<UserScriptEntry>,
    user_script_worlds: HashMap<String, Value>,
    dnr_static_sets: Vec<(String, Vec<DnrRule>)>,
    enabled_rulesets: HashSet<String>,
    disabled_rule_ids: HashMap<String, HashSet<i64>>,
    dnr_dynamic: Vec<DnrRule>,
    dnr_session: Vec<DnrRule>,
    dnr_display_action_count: bool,
    dnr_tab_action_counts: HashMap<u64, i64>,
    locales: HashMap<String, Value>,
    storage: ExtStorage,
    alarms: HashMap<String, AlarmInfo>,
    action: ActionState,
    context_menus: Vec<ContextMenuItem>,
    notifications: HashMap<String, Value>,
    side_panel_options: HashMap<Option<u64>, Value>,
    side_panel_behavior: Value,
    offscreen_doc: Option<Value>,
    web_accessible: Vec<WebAccessibleRule>,
    #[cfg(test)]
    web_request_listeners: HashMap<String, Vec<WebRequestFilter>>,
}

#[derive(Default)]
struct DnrRegexCache {
    case_sensitive: HashMap<String, Option<Arc<JsRegex>>>,
    case_insensitive: HashMap<String, Option<Arc<JsRegex>>>,
}

impl DnrRegexCache {
    fn get_or_compile(&mut self, pattern: &str, case_sensitive: bool) -> Option<Arc<JsRegex>> {
        let map = if case_sensitive {
            &mut self.case_sensitive
        } else {
            &mut self.case_insensitive
        };
        if let Some(entry) = map.get(pattern) {
            return entry.clone();
        }
        let flags = RegexFlags {
            ignore_case: !case_sensitive,
            ..Default::default()
        };
        let compiled = JsRegex::compile(pattern, flags).ok().map(Arc::new);
        if self.case_sensitive.len() + self.case_insensitive.len() >= MAX_DNR_REGEX_CACHE {
            self.case_sensitive.clear();
            self.case_insensitive.clear();
        }
        let map = if case_sensitive {
            &mut self.case_sensitive
        } else {
            &mut self.case_insensitive
        };
        map.insert(pattern.to_string(), compiled.clone());
        compiled
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.case_sensitive.len() + self.case_insensitive.len()
    }
}

struct RuntimeInner {
    data_dir: PathBuf,
    exts: HashMap<String, LoadedExt>,
    installed_versions: HashMap<String, String>,
    allow_all_tabs: HashMap<(String, u64), i64>,
    active_tab_grants: HashSet<(String, u64)>,
    dnr_regex_cache: DnrRegexCache,
    matched_rules: HashMap<String, Vec<Value>>,
    next_wr_id: u64,
    wr_listeners_v2: Vec<WebRequestListener>,
    tabs: Vec<TabSnap>,
    tab_frames: HashMap<u64, Vec<FrameSnap>>,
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
    storage_db: Option<OriginKvDb>,
    #[cfg(test)]
    action_dirty: AtomicBool,
    action_dirty_cb: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl ExtRuntime {
    pub fn new(data_dir: PathBuf, locale: &str, jar: Arc<CookieJar>) -> Arc<Self> {
        let installed_versions = load_installed_versions(&data_dir);
        let storage_db = if data_dir.as_os_str().is_empty() {
            None
        } else {
            OriginKvDb::open(&ext_data_dir(&data_dir).join("ext_storage.sqlite")).ok()
        };
        Arc::new(Self {
            inner: Mutex::new(RuntimeInner {
                data_dir,
                exts: HashMap::new(),
                installed_versions,
                allow_all_tabs: HashMap::new(),
                active_tab_grants: HashSet::new(),
                dnr_regex_cache: DnrRegexCache::default(),
                matched_rules: HashMap::new(),
                next_wr_id: 1,
                wr_listeners_v2: Vec::new(),
                tabs: Vec::new(),
                tab_frames: HashMap::new(),
                bookmarks: Vec::new(),
                history: Vec::new(),
                downloads: Vec::new(),
                pending_alarms: VecDeque::new(),
                last_alarm_check: Instant::now(),
                locale: locale.to_string(),
                initialized: false,
            }),
            jar,
            storage_db,
            #[cfg(test)]
            action_dirty: AtomicBool::new(false),
            action_dirty_cb: Mutex::new(None),
        })
    }

    pub fn set_action_dirty_callback(&self, cb: Option<Arc<dyn Fn() + Send + Sync>>) {
        if let Ok(mut slot) = self.action_dirty_cb.lock() {
            *slot = cb;
        }
    }

    #[cfg(test)]
    pub fn take_action_dirty(&self) -> bool {
        self.action_dirty.swap(false, Ordering::AcqRel)
    }

    fn mark_action_dirty(&self) {
        #[cfg(test)]
        self.action_dirty.store(true, Ordering::Release);
        let cb = self
            .action_dirty_cb
            .lock()
            .ok()
            .and_then(|slot| slot.clone());
        if let Some(f) = cb {
            f();
        }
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
            let live: HashSet<u64> = tabs.iter().map(|t| t.id).collect();
            g.tab_frames.retain(|id, _| live.contains(id));
            g.active_tab_grants.retain(|(_, tid)| live.contains(tid));
            g.tabs = tabs;
        }
    }

    pub fn set_tab_frames(&self, tab_id: u64, frames: Vec<FrameSnap>) {
        if let Ok(mut g) = self.inner.lock() {
            if frames.is_empty() {
                g.tab_frames.remove(&tab_id);
            } else {
                g.tab_frames.insert(tab_id, frames);
            }
        }
    }

    pub fn remove_tab_frames(&self, tab_id: u64) {
        if let Ok(mut g) = self.inner.lock() {
            g.tab_frames.remove(&tab_id);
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

    pub fn tab_json_by_id(&self, tab_id: u64) -> Option<Value> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.tabs.iter().find(|t| t.id == tab_id).map(tab_to_json))
    }

    #[cfg(test)]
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
                g.wr_listeners_v2.retain(|l| l.ext_id != *id);
                g.matched_rules.remove(id);
                continue;
            }
            if let Some(ext) = g.exts.get_mut(id) {
                ext.on = *on;
                if !*on {
                    ext.offscreen_doc = None;
                }
                continue;
            }
            match load_ext_from_dir(id, dir, &data_dir, &locale, *on, self.storage_db.as_ref()) {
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

    pub fn sync_with_events(
        &self,
        items: Vec<(String, PathBuf, bool, bool)>,
    ) -> Vec<(String, String, Option<String>)> {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        g.initialized = true;
        let data_dir = g.data_dir.clone();
        let locale = g.locale.clone();
        let mut events = Vec::new();
        let mut versions_dirty = false;

        for (id, dir, on, gone) in items {
            if gone {
                g.exts.remove(&id);
                g.wr_listeners_v2.retain(|l| l.ext_id != id);
                g.matched_rules.remove(&id);
                if g.installed_versions.remove(&id).is_some() {
                    versions_dirty = true;
                }
                continue;
            }
            let newly_activated = if let Some(ext) = g.exts.get_mut(&id) {
                let was_on = ext.on;
                ext.on = on;
                if !on {
                    ext.offscreen_doc = None;
                }
                if was_on && !on {
                    g.wr_listeners_v2.retain(|l| l.ext_id != id);
                }
                !was_on && on
            } else {
                match load_ext_from_dir(&id, &dir, &data_dir, &locale, on, self.storage_db.as_ref()) {
                    Ok(ext) => {
                        g.exts.insert(id.clone(), ext);
                        on
                    }
                    Err(_) => false,
                }
            };
            if newly_activated {
                let cur_ver = g
                    .exts
                    .get(&id)
                    .and_then(|e| e.manifest["version"].as_str())
                    .unwrap_or("")
                    .to_string();
                let (reason, prev, dirty) =
                    record_ext_lifecycle_event(&mut g.installed_versions, &id, &cur_ver);
                versions_dirty |= dirty;
                events.push((id, reason, prev));
            }
        }

        if versions_dirty {
            save_installed_versions(&data_dir, &g.installed_versions);
        }
        events
    }

    pub fn reload_ext_with_event(
        &self,
        id: String,
        folder: &Path,
        on: bool,
        _allow_incognito: bool,
    ) -> Option<(String, Option<String>)> {
        let mut g = self.inner.lock().ok()?;
        let data_dir = g.data_dir.clone();
        let locale = g.locale.clone();
        let ext = load_ext_from_dir(&id, folder, &data_dir, &locale, on, self.storage_db.as_ref()).ok()?;
        g.wr_listeners_v2.retain(|l| l.ext_id != id);
        let enabled = ext.on;
        let cur_ver = ext.manifest["version"].as_str().unwrap_or("").to_string();
        g.exts.insert(id.clone(), ext);
        if !enabled {
            return None;
        }
        let (reason, prev, dirty) =
            record_ext_lifecycle_event(&mut g.installed_versions, &id, &cur_ver);
        if dirty {
            save_installed_versions(&data_dir, &g.installed_versions);
        }
        Some((reason, prev))
    }

    #[cfg(test)]
    pub fn bg_entry_scripts(&self, id: &str) -> Vec<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.exts.get(id).map(bg_entries_for))
            .unwrap_or_default()
    }

    pub fn bg_load_spec(&self, ext_id: &str) -> Option<BgLoadSpec> {
        let g = self.inner.lock().ok()?;
        let ext = g.exts.get(ext_id).filter(|e| e.on)?;
        if !ext.service_worker.is_empty() {
            let bytes = read_ext_file(&ext.dir, &ext.service_worker)?;
            let code = String::from_utf8(bytes).ok()?;
            let url = format!("chrome-extension://{ext_id}/{}", ext.service_worker);
            return Some(BgLoadSpec {
                entries: vec![BgScriptEntry {
                    code,
                    url,
                    is_module: ext.service_worker_module,
                }],
                page_html: None,
                is_sw: true,
            });
        }
        if !ext.bg_page.is_empty() {
            let bytes = read_ext_file(&ext.dir, &ext.bg_page)?;
            let html = String::from_utf8(bytes).ok()?;
            let page_url = format!("chrome-extension://{ext_id}/{}", ext.bg_page);
            let base_dir = ext.bg_page.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            let entries = extract_bg_page_entries(ext_id, &ext.dir, &html, base_dir, &page_url);
            return Some(BgLoadSpec {
                entries,
                page_html: Some((html, page_url)),
                is_sw: false,
            });
        }
        if !ext.bg_scripts.is_empty() {
            let mut entries = Vec::new();
            for rel in &ext.bg_scripts {
                if is_madify_shim_script(rel) {
                    continue;
                }
                if let Some(bytes) = read_ext_file(&ext.dir, rel) {
                    if let Ok(code) = String::from_utf8(bytes) {
                        entries.push(BgScriptEntry {
                            code,
                            url: format!("chrome-extension://{ext_id}/{rel}"),
                            is_module: false,
                        });
                    }
                }
            }
            if !entries.is_empty() {
                return Some(BgLoadSpec {
                    entries,
                    page_html: None,
                    is_sw: false,
                });
            }
        }
        None
    }

    pub fn match_command(&self, ctrl: bool, alt: bool, shift: bool, vk: u32) -> Vec<(String, String)> {
        if vk == 0 {
            return Vec::new();
        }
        let Ok(g) = self.inner.lock() else { return Vec::new() };
        let mut exts: Vec<&LoadedExt> = g.exts.values().filter(|e| e.on && !e.commands.is_empty()).collect();
        exts.sort_by(|a, b| a.id.cmp(&b.id));
        let mut out = Vec::new();
        for ext in exts {
            for cmd in &ext.commands {
                if cmd.vk == vk && cmd.ctrl == ctrl && cmd.alt == alt && cmd.shift == shift {
                    out.push((ext.id.clone(), cmd.name.clone()));
                }
            }
        }
        out
    }

    #[cfg(test)]
    pub fn has_host_permission(&self, ext_id: &str, url: &str) -> bool {
        let Ok(g) = self.inner.lock() else { return false };
        has_host_or_active_tab_locked(&g, ext_id, url, None)
    }

    pub fn grant_active_tab(&self, ext_id: &str, tab_id: u64) {
        if let Ok(mut g) = self.inner.lock() {
            g.active_tab_grants.insert((ext_id.to_string(), tab_id));
        }
    }

    #[cfg(test)]
    pub fn has_host_or_active_tab(&self, ext_id: &str, url: &str, tab_id: Option<u64>) -> bool {
        let Ok(g) = self.inner.lock() else { return false };
        has_host_or_active_tab_locked(&g, ext_id, url, tab_id)
    }

    pub fn allows_external_sender(&self, target_ext_id: &str, sender_ext_id: &str) -> bool {
        let Ok(g) = self.inner.lock() else { return false };
        let Some(ext) = g.exts.get(target_ext_id).filter(|e| e.on) else { return false };
        let Some(ids) = ext.manifest["externally_connectable"]["ids"].as_array() else {
            return false;
        };
        ids.iter()
            .filter_map(Value::as_str)
            .any(|id| id == "*" || id == sender_ext_id)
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

    #[cfg(test)]
    pub fn reload_one(&self, id: &str, dir: &Path, on: bool) -> Result<Option<String>, String> {
        let mut g = self.inner.lock().map_err(|_| "lock poisoned".to_string())?;
        let data_dir = g.data_dir.clone();
        let locale = g.locale.clone();
        let ext = load_ext_from_dir(id, dir, &data_dir, &locale, on, self.storage_db.as_ref())?;
        g.wr_listeners_v2.retain(|l| l.ext_id != id);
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

    pub fn has_bg_action(&self, ext_id: &str) -> bool {
        let Ok(g) = self.inner.lock() else { return false };
        g.exts.get(ext_id).filter(|e| e.on).is_some_and(|e| {
            let has_bg = !e.service_worker.is_empty()
                || !e.bg_page.is_empty()
                || !e.bg_scripts.is_empty();
            let has_action = e.manifest["action"].is_object()
                || e.manifest["browser_action"].is_object()
                || e.manifest["page_action"].is_object();
            has_bg && has_action
        })
    }

    pub fn clear_offscreen_doc(&self, ext_id: &str) {
        if let Ok(mut g) = self.inner.lock() {
            if let Some(ext) = g.exts.get_mut(ext_id) {
                ext.offscreen_doc = None;
            }
        }
    }

    pub fn badge_for(&self, ext_id: &str, tab_id: Option<u64>) -> Option<(String, u32, u32)> {
        let g = self.inner.lock().ok()?;
        let e = g.exts.get(ext_id)?;
        let txt_owned: String = if let Some(t) = tab_id.and_then(|id| e.action.tab_badge_text.get(&id)) {
            t.clone()
        } else if e.dnr_display_action_count {
            if let Some(cnt) = tab_id
                .and_then(|id| e.dnr_tab_action_counts.get(&id).copied())
                .filter(|&n| n > 0)
            {
                cnt.to_string()
            } else {
                e.action.badge_text.clone()
            }
        } else {
            e.action.badge_text.clone()
        };
        if txt_owned.is_empty() {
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
        Some((txt_owned, col, text_col))
    }

    pub fn icon_for(&self, ext_id: &str, tab_id: Option<u64>) -> Option<Value> {
        let g = self.inner.lock().ok()?;
        let e = g.exts.get(ext_id)?;
        let icon = tab_id
            .and_then(|id| e.action.tab_icon.get(&id))
            .unwrap_or(&e.action.icon);
        Some(icon.clone())
    }

    pub fn ext_action_enabled(&self, ext_id: &str, tab_id: Option<u64>) -> bool {
        let Ok(g) = self.inner.lock() else { return false };
        let Some(e) = g.exts.get(ext_id).filter(|e| e.on) else { return false };
        if let Some(tid) = tab_id {
            if let Some(&enabled) = e.action.tab_enabled.get(&tid) {
                return enabled;
            }
        }
        !e.action.disabled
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

    pub fn title_for(&self, ext_id: &str, tab_id: Option<u64>) -> Option<String> {
        let g = self.inner.lock().ok()?;
        let e = g.exts.get(ext_id)?;
        let t = tab_id
            .and_then(|id| e.action.tab_title.get(&id))
            .unwrap_or(&e.action.title);
        Some(t.clone())
    }

    pub fn clear_tab_action_state(&self, tab_id: u64) {
        if let Ok(mut g) = self.inner.lock() {
            g.active_tab_grants.retain(|(_, tid)| *tid != tab_id);
            for ext in g.exts.values_mut() {
                ext.action.tab_badge_text.remove(&tab_id);
                ext.action.tab_badge_color.remove(&tab_id);
                ext.action.tab_badge_text_color.remove(&tab_id);
                ext.action.tab_title.remove(&tab_id);
                ext.action.tab_popup.remove(&tab_id);
                ext.action.tab_icon.remove(&tab_id);
                ext.action.tab_enabled.remove(&tab_id);
            }
        }
    }

    #[cfg(test)]
    pub fn context_menus_for(
        &self,
        has_sel: bool,
        has_link: bool,
        has_img: bool,
        page_url: &str,
    ) -> Vec<(String, String, String)> {
        self.context_menus_for_ext(
            page_url,
            has_sel,
            has_link.then_some(""),
            has_img.then_some(""),
            None,
            false,
        )
    }

    pub fn context_menus_for_ext(
        &self,
        page_url: &str,
        has_sel: bool,
        link_url: Option<&str>,
        img_url: Option<&str>,
        media_type: Option<&str>,
        editable: bool,
    ) -> Vec<(String, String, String)> {
        let Ok(g) = self.inner.lock() else { return Vec::new() };
        let mut exts: Vec<&LoadedExt> = g.exts.values().filter(|e| e.on && !e.context_menus.is_empty()).collect();
        exts.sort_by(|a, b| a.id.cmp(&b.id));
        let has_link = link_url.is_some();
        let has_img = img_url.is_some() || media_type.is_some_and(|m| m.eq_ignore_ascii_case("image"));
        let is_video = media_type.is_some_and(|m| m.eq_ignore_ascii_case("video"));
        let is_audio = media_type.is_some_and(|m| m.eq_ignore_ascii_case("audio"));
        let is_page = !has_sel && !has_link && !has_img && !is_video && !is_audio && !editable;
        let mut out = Vec::new();
        for ext in exts {
            for item in &ext.context_menus {
                if !item.visible || !item.enabled || item.item_type == "separator" {
                    continue;
                }
                if let Some(ref pid) = item.parent_id {
                    if let Some(parent) = ext.context_menus.iter().find(|m| m.id == *pid) {
                        if !parent.visible || !parent.enabled {
                            continue;
                        }
                    }
                }
                if item.id.is_empty() || item.title.is_empty() {
                    continue;
                }
                let ctx_ok = if item.contexts.is_empty() {
                    is_page
                } else {
                    item.contexts.iter().any(|c| match c.as_str() {
                        "all" => true,
                        "page" => is_page,
                        "selection" => has_sel,
                        "link" => has_link,
                        "image" => has_img,
                        "video" => is_video,
                        "audio" => is_audio,
                        "editable" => editable,
                        _ => false,
                    })
                };
                if !ctx_ok {
                    continue;
                }
                let url_ok = item.document_url_patterns.is_empty()
                    || item.document_url_patterns.iter().any(|p| match_pattern(p, page_url));
                if !url_ok {
                    continue;
                }
                let target_ok = if item.target_url_patterns.is_empty() {
                    true
                } else {
                    [link_url, img_url]
                        .into_iter()
                        .flatten()
                        .filter(|u| !u.is_empty())
                        .any(|u| item.target_url_patterns.iter().any(|p| match_pattern(p, u)))
                };
                if !target_ok {
                    continue;
                }
                out.push((ext.id.clone(), item.id.clone(), item.title.clone()));
            }
        }
        out
    }

    #[cfg(test)]
    pub fn context_menu_item(&self, ext_id: &str, menu_id: &str) -> Option<Value> {
        let g = self.inner.lock().ok()?;
        let ext = g.exts.get(ext_id).filter(|e| e.on)?;
        ext.context_menus.iter().find(|m| m.id == menu_id).map(ContextMenuItem::to_json)
    }

    pub fn read_file(&self, ext_id: &str, rel_path: &str) -> Option<(Vec<u8>, &'static str)> {
        let g = self.inner.lock().ok()?;
        let ext = g.exts.get(ext_id).filter(|e| e.on)?;
        let bytes = read_ext_file(&ext.dir, rel_path)?;
        Some((bytes, mime_for(rel_path)))
    }

    pub fn can_access_resource(&self, ext_id: &str, rel_path: &str, initiator: Option<&str>) -> bool {
        let clean_rel = rel_path.split(['?', '#']).next().unwrap_or(rel_path).trim_start_matches('/');
        if !is_safe_rel_path(clean_rel) {
            return false;
        }
        let Ok(g) = self.inner.lock() else { return false };
        let Some(ext) = g.exts.get(ext_id).filter(|e| e.on) else { return false };
        let Some(init) = initiator.map(str::trim).filter(|s| !s.is_empty()) else {
            return true;
        };
        if let Some(rest) = strip_prefix_ascii_ci(init, "chrome-extension://") {
            let other_id = rest.split(['/', '?', '#']).next().unwrap_or("");
            if other_id.eq_ignore_ascii_case(ext_id) {
                return true;
            }
            return ext.web_accessible.iter().any(|rule| {
                rule.resources.iter().any(|pat| glob_match(pat, clean_rel))
                    && rule.extension_ids.iter().any(|id| id == "*" || id.eq_ignore_ascii_case(other_id))
            });
        }
        ext.web_accessible.iter().any(|rule| {
            rule.resources.iter().any(|pat| glob_match(pat, clean_rel))
                && (rule.mv2 || rule.matches.iter().any(|m| match_pattern(m, init)))
        })
    }

    #[cfg(test)]
    pub fn add_web_request_listener(&self, ext_id: &str, event: &str, urls: Vec<String>, types: Vec<String>, tab_id: Option<u64>) {
        if let Ok(mut g) = self.inner.lock() {
            if let Some(ext) = g.exts.get_mut(ext_id) {
                ext.web_request_listeners
                    .entry(event.to_string())
                    .or_default()
                    .push(WebRequestFilter { urls, types, tab_id });
            }
        }
    }

    #[cfg(test)]
    pub fn remove_web_request_listeners(&self, ext_id: &str, event: &str) {
        if let Ok(mut g) = self.inner.lock() {
            if let Some(ext) = g.exts.get_mut(ext_id) {
                ext.web_request_listeners.remove(event);
            }
        }
    }

    #[cfg(test)]
    pub fn add_web_request_listener_id(
        &self,
        ext_id: &str,
        event: &str,
        urls: Vec<String>,
        types: Vec<String>,
        tab_id: Option<i64>,
        blocking: bool,
    ) -> u64 {
        self.add_web_request_listener_id_ext(ext_id, event, urls, types, tab_id, blocking, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_web_request_listener_id_ext(
        &self,
        ext_id: &str,
        event: &str,
        urls: Vec<String>,
        types: Vec<String>,
        tab_id: Option<i64>,
        blocking: bool,
        want_request_body: bool,
    ) -> u64 {
        let Ok(mut g) = self.inner.lock() else { return 0 };
        let id = g.next_wr_id;
        g.next_wr_id = g.next_wr_id.wrapping_add(1).max(1);
        g.wr_listeners_v2.push(WebRequestListener {
            listener_id: id,
            ext_id: ext_id.to_string(),
            event: event.to_string(),
            urls,
            types,
            tab_id,
            blocking,
            want_request_body,
        });
        id
    }

    pub fn remove_web_request_listener_by_id(&self, listener_id: u64) {
        if let Ok(mut g) = self.inner.lock() {
            g.wr_listeners_v2.retain(|l| l.listener_id != listener_id);
        }
    }

    #[cfg(test)]
    pub fn remove_web_request_listeners_for_ext(&self, ext_id: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.wr_listeners_v2.retain(|l| l.ext_id != ext_id);
            if let Some(ext) = g.exts.get_mut(ext_id) {
                ext.web_request_listeners.clear();
            }
        }
    }

    pub fn has_blocking_web_request_listeners(&self, event: &str) -> bool {
        let Ok(g) = self.inner.lock() else { return false };
        g.wr_listeners_v2.iter().any(|l| {
            l.blocking && l.event == event && g.exts.get(&l.ext_id).is_some_and(|e| e.on)
        })
    }

    pub fn wants_web_request_body(&self, event: &str) -> bool {
        let Ok(g) = self.inner.lock() else { return false };
        g.wr_listeners_v2.iter().any(|l| {
            l.want_request_body && l.event == event && g.exts.get(&l.ext_id).is_some_and(|e| e.on)
        })
    }

    pub fn matching_web_request_listeners(
        &self,
        event: &str,
        url: &str,
        rtype: &str,
        tab_id: Option<u64>,
    ) -> Vec<(String, u64, bool)> {
        let Ok(g) = self.inner.lock() else { return Vec::new() };
        let mut out: Vec<(String, u64, bool)> = g
            .wr_listeners_v2
            .iter()
            .filter(|l| {
                if l.event != event || !g.exts.get(&l.ext_id).is_some_and(|e| e.on) {
                    return false;
                }
                let urls_ok = l.urls.is_empty() || l.urls.iter().any(|p| match_pattern(p, url));
                let types_ok = l.types.is_empty() || l.types.iter().any(|t| t.eq_ignore_ascii_case(rtype));
                let tab_ok = match l.tab_id {
                    None | Some(-1) => true,
                    Some(want) if want >= 0 => tab_id == Some(want as u64),
                    Some(_) => false,
                };
                urls_ok && types_ok && tab_ok
            })
            .map(|l| (l.ext_id.clone(), l.listener_id, l.blocking))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        out
    }

    pub fn has_web_request_listeners(&self, event: &str) -> bool {
        let Ok(g) = self.inner.lock() else { return false };
        #[cfg(test)]
        if g.exts
            .values()
            .any(|e| e.on && e.web_request_listeners.get(event).is_some_and(|v| !v.is_empty()))
        {
            return true;
        }
        g.wr_listeners_v2
            .iter()
            .any(|l| l.event == event && g.exts.get(&l.ext_id).is_some_and(|e| e.on))
    }

    #[cfg(test)]
    pub fn matching_web_request_exts(&self, event: &str, url: &str, rtype: &str, tab_id: Option<u64>) -> Vec<String> {
        let Ok(g) = self.inner.lock() else { return Vec::new() };
        let mut exts: Vec<&LoadedExt> = g.exts.values().filter(|e| e.on).collect();
        exts.sort_by(|a, b| a.id.cmp(&b.id));
        let mut out = Vec::new();
        for ext in exts {
            let Some(filters) = ext.web_request_listeners.get(event) else { continue };
            let matched = filters.iter().any(|f| {
                let urls_ok = f.urls.is_empty() || f.urls.iter().any(|p| match_pattern(p, url));
                let types_ok = f.types.is_empty() || f.types.iter().any(|t| t.eq_ignore_ascii_case(rtype));
                let tab_ok = f.tab_id.is_none_or(|want| tab_id == Some(want));
                urls_ok && types_ok && tab_ok
            });
            if matched {
                out.push(ext.id.clone());
            }
        }
        out
    }

    pub fn clear_tab_dnr_state(&self, tab_id: u64) {
        if let Ok(mut g) = self.inner.lock() {
            g.allow_all_tabs.retain(|(_, tid), _| *tid != tab_id);
            for ext in g.exts.values_mut() {
                ext.dnr_tab_action_counts.remove(&tab_id);
            }
        }
    }

    #[cfg(test)]
    pub fn evaluate_dnr(&self, url: &str, initiator: Option<&str>, resource_type: &str) -> DnrDecision {
        self.evaluate_dnr_ext(url, initiator, resource_type, None, "GET")
    }

    pub fn evaluate_dnr_ext(&self, url: &str, initiator: Option<&str>, resource_type: &str, tab_id: Option<u64>, method: &str) -> DnrDecision {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return DnrDecision::default(),
        };
        let inner = &mut *g;
        let is_main_frame = resource_type.eq_ignore_ascii_case("main_frame");
        let mut ext_ids: Vec<String> = inner.exts.values().filter(|e| e.on).map(|e| e.id.clone()).collect();
        ext_ids.sort();

        // Evaluate DNR rules per extension first so one extension's `allow` / `allowAllRequests`
        // can never suppress another extension's `block` or `redirect` verdict (MV3 isolation).
        let mut combined_best: Option<(i64, DnrActionRank, DnrVerdict, Option<DnrMatchMeta>)> = None;
        let mut combined_req_ops: Vec<(i64, DnrHeaderOp)> = Vec::new();
        let mut combined_resp_ops: Vec<(i64, DnrHeaderOp)> = Vec::new();
        let mut combined_mh_rules: Vec<(i64, DnrMatchMeta)> = Vec::new();
        let mut blocked_exts: Vec<String> = Vec::new();
        let mut acted_exts: Vec<String> = Vec::new();

        for eid in &ext_ids {
            let Some(ext) = inner.exts.get(eid) else { continue };
            let mut ext_state = DnrEvalState::default();
            if !is_main_frame {
                if let Some(tid) = tab_id {
                    if let Some(&prio) = inner.allow_all_tabs.get(&(eid.clone(), tid)) {
                        ext_state.best = Some((prio, DnrActionRank::AllowAllRequests, DnrVerdict::Allow, None));
                    }
                }
            }
            eval_ext_dnr_rules(
                ext,
                url,
                initiator,
                resource_type,
                tab_id,
                method,
                is_main_frame,
                &mut ext_state,
                &mut inner.dnr_regex_cache,
            );
            finalize_dnr_eval(&mut ext_state);

            if is_main_frame {
                if let Some(tid) = tab_id {
                    if let (Some(p), Some((_, DnrActionRank::AllowAllRequests, DnrVerdict::Allow, _))) =
                        (ext_state.best_allow_all, &ext_state.best)
                    {
                        inner.allow_all_tabs.insert((eid.clone(), tid), p);
                    } else {
                        inner.allow_all_tabs.remove(&(eid.clone(), tid));
                    }
                }
            }

            let ext_is_block = matches!(ext_state.best.as_ref().map(|(_, _, v, _)| v), Some(DnrVerdict::Block));
            let ext_is_action = ext_is_block
                || matches!(ext_state.best.as_ref().map(|(_, _, v, _)| v), Some(DnrVerdict::Redirect(_)))
                || !ext_state.mh_rules.is_empty();
            if ext_is_block {
                blocked_exts.push(eid.clone());
            }
            if ext_is_action {
                acted_exts.push(eid.clone());
            }

            if let Some((prio, rank, verdict, meta)) = ext_state.best {
                combine_cross_ext_verdict(&mut combined_best, prio, rank, verdict, meta);
            }
            combined_req_ops.extend(ext_state.req_ops);
            combined_resp_ops.extend(ext_state.resp_ops);
            combined_mh_rules.extend(ext_state.mh_rules);
        }

        let final_verdict = combined_best.as_ref().map(|(_, _, v, _)| v.clone()).unwrap_or(DnrVerdict::None);
        if final_verdict == DnrVerdict::Block {
            combined_req_ops.clear();
            combined_resp_ops.clear();
            combined_mh_rules.clear();
        }

        let mut badge_dirty = false;
        if let Some(tid) = tab_id {
            if is_main_frame {
                for eid in &ext_ids {
                    if let Some(ext) = inner.exts.get_mut(eid) {
                        if ext.dnr_tab_action_counts.remove(&tid).is_some()
                            && ext.dnr_display_action_count
                        {
                            badge_dirty = true;
                        }
                    }
                }
            }
            let count_targets = if final_verdict == DnrVerdict::Block {
                &blocked_exts
            } else {
                &acted_exts
            };
            for eid in count_targets {
                if let Some(ext) = inner.exts.get_mut(eid) {
                    let count = ext.dnr_tab_action_counts.entry(tid).or_insert(0);
                    *count = count.saturating_add(1);
                    if ext.dnr_display_action_count {
                        badge_dirty = true;
                    }
                }
            }
        }

        let ts = now_ms();
        let tid_i64 = tab_id.map_or(-1i64, |t| t as i64);
        if let Some((_, _, _, Some(meta))) = &combined_best {
            push_matched_rule(
                &mut inner.matched_rules,
                &meta.ext_id,
                json!({
                    "rule": { "ruleId": meta.rule_id, "rulesetId": meta.ruleset_id },
                    "tabId": tid_i64,
                    "timeStamp": ts,
                }),
            );
        }
        for (_, meta) in &combined_mh_rules {
            push_matched_rule(
                &mut inner.matched_rules,
                &meta.ext_id,
                json!({
                    "rule": { "ruleId": meta.rule_id, "rulesetId": meta.ruleset_id },
                    "tabId": tid_i64,
                    "timeStamp": ts,
                }),
            );
        }

        drop(g);
        if badge_dirty {
            self.mark_action_dirty();
        }

        combined_req_ops.sort_by_key(|(p, _)| *p);
        combined_resp_ops.sort_by_key(|(p, _)| *p);
        DnrDecision {
            verdict: final_verdict,
            req_headers: combined_req_ops.into_iter().map(|(_, op)| op).collect(),
            resp_headers: combined_resp_ops.into_iter().map(|(_, op)| op).collect(),
        }
    }

    pub fn scripts_for_url(&self, url: &str, phase: &str) -> Vec<MatchedScript> {
        self.scripts_for_url_in_frame(url, phase, false)
    }

    pub fn scripts_for_url_in_frame(&self, url: &str, phase: &str, is_subframe: bool) -> Vec<MatchedScript> {
        let g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let locale = g.locale.clone();
        let mut exts: Vec<&LoadedExt> = g.exts.values().filter(|e| e.on).collect();
        exts.sort_by(|a, b| a.id.cmp(&b.id));
        let mut out = Vec::new();
        for ext in exts {
            let mut css_iso = Vec::new();
            let mut js_iso = Vec::new();
            let mut js_user_worlds: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let mut js_main = Vec::new();
            let mut ext_msgs: Option<HashMap<String, String>> = None;
            for rule in ext.content_scripts.iter().chain(ext.dynamic_scripts.iter()) {
                if is_subframe && !rule.all_frames {
                    continue;
                }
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
                if is_subframe && !rule.all_frames {
                    continue;
                }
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
                    js_user_worlds
                        .entry(rule.world_id.as_deref().unwrap_or("").to_string())
                        .or_default()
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
            for (wid, js) in js_user_worlds {
                if !js.is_empty() {
                    out.push(MatchedScript {
                        ext_id: ext.id.clone(),
                        world: format!("USER_SCRIPT:{wid}"),
                        css: Vec::new(),
                        js,
                    });
                }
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
                        alarm.scheduled_ms = now.saturating_add(period);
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

    pub fn commit_permissions_request(
        &self,
        ext_id: &str,
        permissions: &[String],
        origins: &[String],
        granted: bool,
        out_cmds: &mut Vec<HostCmd>,
    ) -> bool {
        if !granted {
            return false;
        }
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        let data_dir = g.data_dir.clone();
        let Some(ext) = g.exts.get_mut(ext_id) else {
            return false;
        };
        apply_granted_permissions(ext, &data_dir, ext_id, permissions, origins, &mut |cmd| {
            out_cmds.push(cmd);
        });
        true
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
        self.handle_rpc_with_reply_ctx(ext_id, method, args, caller_tab_id, reply_id, true, emit_host)
    }

    pub fn handle_rpc_with_reply_ctx(
        &self,
        ext_id: &str,
        method: &str,
        args: Value,
        caller_tab_id: Option<u64>,
        reply_id: u64,
        is_trusted_context: bool,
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
            "runtime.getPlatformInfo" => {
                Ok(json!({ "os": "win", "arch": "x86-64", "nacl_arch": "x86-64" }))
            }
            "runtime.reload" => {
                emit_host(HostCmd::ReloadExt { ext_id: ext_id.into() });
                Ok(Value::Null)
            }
            "runtime.getContexts" => {
                let ext = g.exts.get(ext_id).unwrap();
                let filter = args.get("filter").and_then(Value::as_object);
                let mut contexts = Vec::new();
                if let Some(offscreen) = ext.offscreen_doc.as_ref() {
                    let doc_url = offscreen["url"].as_str().unwrap_or("");
                    let doc_origin = ParsedUrl::parse(doc_url)
                        .map(|p| p.origin())
                        .unwrap_or_default();
                    let ctx = json!({
                        "contextType": "OFFSCREEN_DOCUMENT",
                        "contextId": format!("{ext_id}:offscreen"),
                        "tabId": -1,
                        "frameId": -1,
                        "windowId": -1,
                        "documentUrl": doc_url,
                        "documentOrigin": doc_origin,
                        "incognito": false,
                    });
                    if filter.is_none_or(|f| runtime_context_matches(&ctx, f)) {
                        contexts.push(ctx);
                    }
                }
                Ok(Value::Array(contexts))
            }
            "storage.get" => {
                let area = args["area"].as_str().unwrap_or("local");
                let ext = g.exts.get(ext_id).unwrap();
                check_session_access(area, is_trusted_context, ext)?;
                let map = match area {
                    "sync" => &ext.storage.sync,
                    "session" => &ext.storage.session,
                    "managed" => &ext.storage.managed,
                    _ => &ext.storage.local,
                };
                Ok(storage_get(map, args.get("keys")))
            }
            "storage.getBytesInUse" => {
                let area = args["area"].as_str().unwrap_or("local");
                let ext = g.exts.get(ext_id).unwrap();
                check_session_access(area, is_trusted_context, ext)?;
                let map = match area {
                    "sync" => &ext.storage.sync,
                    "session" => &ext.storage.session,
                    "managed" => &ext.storage.managed,
                    _ => &ext.storage.local,
                };
                Ok(json!(storage_bytes_in_use(map, args.get("keys"))))
            }
            "storage.managed.get" => {
                let ext = g.exts.get(ext_id).unwrap();
                let keys = match &args {
                    Value::Object(m) if m.contains_key("keys") => m.get("keys"),
                    Value::Object(m) if m.is_empty() || (m.len() == 1 && m.contains_key("area")) => None,
                    Value::Null => None,
                    other => Some(other),
                };
                Ok(storage_get(&ext.storage.managed, keys))
            }
            "storage.managed.getBytesInUse" => {
                let ext = g.exts.get(ext_id).unwrap();
                let keys = match &args {
                    Value::Object(m) if m.contains_key("keys") => m.get("keys"),
                    Value::Object(m) if m.is_empty() || (m.len() == 1 && m.contains_key("area")) => None,
                    Value::Null => None,
                    other => Some(other),
                };
                Ok(json!(storage_bytes_in_use(&ext.storage.managed, keys)))
            }
            "storage.session.setAccessLevel" | "storage.setAccessLevel" => {
                if !is_trusted_context {
                    return Err("storage.session.setAccessLevel can only be called from trusted contexts".into());
                }
                let level = args["accessLevel"].as_str().unwrap_or("TRUSTED_CONTEXTS");
                if !matches!(level, "TRUSTED_CONTEXTS" | "TRUSTED_AND_UNTRUSTED_CONTEXTS") {
                    return Err(format!("invalid accessLevel: {level}"));
                }
                let ext = g.exts.get_mut(ext_id).unwrap();
                if ext.storage.session_access_level != level {
                    ext.storage.session_access_level = level.to_string();
                }
                Ok(Value::Null)
            }
            "storage.set" => {
                let area = args["area"].as_str().unwrap_or("local").to_string();
                if area == "managed" {
                    return Err("storage.managed is read-only".into());
                }
                let Some(items) = args.get("items").and_then(Value::as_object) else {
                    return Err("items must be object".into());
                };
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                check_session_access(&area, is_trusted_context, ext)?;
                let map = match area.as_str() {
                    "sync" => &mut ext.storage.sync,
                    "session" => &mut ext.storage.session,
                    _ => &mut ext.storage.local,
                };
                let mut changes = serde_json::Map::new();
                let mut modified_pairs: Vec<(String, String)> = Vec::new();
                for (k, v) in items {
                    if map.get(k) == Some(v) {
                        continue;
                    }
                    let old = map.insert(k.clone(), v.clone());
                    if area != "session" {
                        if let Ok(serialized) = serde_json::to_string(v) {
                            modified_pairs.push((k.clone(), serialized));
                        }
                    }
                    let mut entry = serde_json::Map::new();
                    if let Some(ov) = old {
                        entry.insert("oldValue".into(), ov);
                    }
                    entry.insert("newValue".into(), v.clone());
                    changes.insert(k.clone(), Value::Object(entry));
                }
                if !changes.is_empty() {
                    if area != "session" {
                        if let Some(db) = self.storage_db.as_ref() {
                            let scope = storage_scope(ext_id, &area);
                            let _ = db.set_batch(&scope, &modified_pairs);
                        } else {
                            save_storage(&data_dir, ext_id, &ext.storage);
                        }
                    }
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
                if area == "managed" {
                    return Err("storage.managed is read-only".into());
                }
                let keys: Vec<String> = match args.get("keys") {
                    Some(Value::String(s)) => vec![s.clone()],
                    Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_str).map(String::from).collect(),
                    _ => Vec::new(),
                };
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                check_session_access(&area, is_trusted_context, ext)?;
                let map = match area.as_str() {
                    "sync" => &mut ext.storage.sync,
                    "session" => &mut ext.storage.session,
                    _ => &mut ext.storage.local,
                };
                let mut changes = serde_json::Map::new();
                let mut removed_keys: Vec<String> = Vec::new();
                for k in keys {
                    if let Some(ov) = map.remove(&k) {
                        removed_keys.push(k.clone());
                        changes.insert(k, json!({ "oldValue": ov }));
                    }
                }
                if !removed_keys.is_empty() && area != "session" {
                    if let Some(db) = self.storage_db.as_ref() {
                        let scope = storage_scope(ext_id, &area);
                        for k in &removed_keys {
                            let _ = db.remove(&scope, k);
                        }
                    } else {
                        save_storage(&data_dir, ext_id, &ext.storage);
                    }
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
                if area == "managed" {
                    return Err("storage.managed is read-only".into());
                }
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                check_session_access(&area, is_trusted_context, ext)?;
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
                    if let Some(db) = self.storage_db.as_ref() {
                        let scope = storage_scope(ext_id, &area);
                        let _ = db.clear_scope(&scope);
                    } else {
                        save_storage(&data_dir, ext_id, &ext.storage);
                    }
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
                let tab_id = json_opt_tab_id(args.get("tabId"));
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
                let url = args["url"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| resolve_ext_url(ext_id, s))
                    .unwrap_or_else(|| "madify://home".to_string());
                let active = args["active"].as_bool().unwrap_or(true);
                emit_host(HostCmd::TabCreate { url: url.clone(), active, reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(json!({ "url": url, "active": active }))
            }
            "tabs.update" => {
                let tab_id = args["tabId"].as_u64();
                let url = args["url"].as_str().map(|s| resolve_ext_url(ext_id, s));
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
            "tabs.duplicate" => {
                let Some(tab_id) = args["tabId"].as_u64().or_else(|| args.as_u64()) else {
                    return Err("tabId required".into());
                };
                emit_host(HostCmd::TabDuplicate { tab_id, reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(g.tabs.iter().find(|t| t.id == tab_id).map(tab_to_json).unwrap_or(Value::Null))
            }
            "tabs.move" => {
                let Some(tab_id) = args["tabId"]
                    .as_u64()
                    .or_else(|| args["tabIds"].as_u64())
                    .or_else(|| args["tabIds"].as_array().and_then(|a| a.first()).and_then(Value::as_u64))
                else {
                    return Err("tabId required".into());
                };
                let index = args["index"]
                    .as_i64()
                    .or_else(|| args["moveProperties"]["index"].as_i64())
                    .unwrap_or(-1) as i32;
                emit_host(HostCmd::TabMove { tab_id, index, reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(g.tabs.iter().find(|t| t.id == tab_id).map(tab_to_json).unwrap_or(Value::Null))
            }
            "tabs.discard" => {
                let tab_id = args["tabId"].as_u64().or_else(|| args.as_u64());
                emit_host(HostCmd::TabDiscard { tab_id, reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(tab_id.and_then(|id| g.tabs.iter().find(|t| t.id == id)).map(tab_to_json).unwrap_or(Value::Null))
            }
            "tabs.getZoom" => {
                let tab_id = args["tabId"].as_u64().or_else(|| args.as_u64());
                emit_host(HostCmd::TabGetZoom { tab_id, reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(json!(1.0))
            }
            "tabs.setZoom" => {
                let tab_id = args["tabId"].as_u64();
                let zoom = args["zoomFactor"]
                    .as_f64()
                    .or_else(|| args["zoom"].as_f64())
                    .or_else(|| args.as_f64())
                    .unwrap_or(1.0);
                emit_host(HostCmd::TabSetZoom { tab_id, zoom, reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(Value::Null)
            }
            "tabs.detectLanguage" => {
                let detected = args["sampleText"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .and_then(|sample| {
                        let det = detect_language(sample);
                        det["languages"]
                            .as_array()
                            .and_then(|arr| arr.first())
                            .and_then(|e| e["language"].as_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    });
                let lang = detected.unwrap_or_else(|| {
                    g.locale
                        .split(['-', '_'])
                        .next()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("en")
                        .to_ascii_lowercase()
                });
                Ok(Value::String(lang))
            }
            "tabs.executeScript" => {
                let details = args.get("details").filter(|v| v.is_object()).unwrap_or(&args);
                let tab_id = json_opt_tab_id(args.get("tabId"))
                    .or_else(|| json_opt_tab_id(details.get("tabId")))
                    .unwrap_or(0);
                ensure_tab_host_access(&g, ext_id, tab_id)?;
                let all_frames = args["allFrames"]
                    .as_bool()
                    .or_else(|| details["allFrames"].as_bool())
                    .unwrap_or(false);
                let frame_id = json_opt_i64(args.get("frameId"))
                    .or_else(|| json_opt_i64(details.get("frameId")));
                let ext = g.exts.get(ext_id).unwrap();
                let mut js = String::new();
                if let Some(f) = args["file"].as_str().or_else(|| details["file"].as_str()) {
                    let Some(bytes) = read_ext_file(&ext.dir, f) else {
                        return Err(format!("file not found: {f}"));
                    };
                    let text = String::from_utf8(bytes)
                        .map_err(|_| format!("invalid utf-8 in file: {f}"))?;
                    js.push_str(&text);
                    js.push('\n');
                }
                if let Some(code) = args["code"].as_str().or_else(|| details["code"].as_str()) {
                    js.push_str(code);
                }
                emit_host(HostCmd::InjectScript {
                    ext_id: ext_id.into(),
                    tab_id,
                    js,
                    world: "ISOLATED".into(),
                    all_frames,
                    frame_ids: frame_id.map(|f| vec![f]),
                    reply_id,
                });
                if reply_id != 0 { return Ok(None); }
                Ok(json!([]))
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
                let urls: Vec<String> = match args.get("url") {
                    Some(Value::String(s)) if !s.trim().is_empty() => vec![resolve_ext_url(ext_id, s)],
                    Some(Value::Array(arr)) => arr
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| resolve_ext_url(ext_id, s))
                        .collect(),
                    _ => Vec::new(),
                };
                let incognito = args["incognito"].as_bool().unwrap_or(false);
                emit_host(HostCmd::WindowCreate { urls, incognito, reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(window_json(&g.tabs, false))
            }
            "scripting.executeScript" => {
                let target = &args["target"];
                let tab_id = json_opt_tab_id(target.get("tabId")).unwrap_or(0);
                ensure_tab_host_access(&g, ext_id, tab_id)?;
                let all_frames = target["allFrames"].as_bool().unwrap_or(false);
                let frame_ids = target["frameIds"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| json_opt_i64(Some(v))).collect());
                let world = args["world"].as_str().unwrap_or("ISOLATED").to_string();
                let call_args = args["args"].as_array().cloned().unwrap_or_default();
                let ext = g.exts.get(ext_id).unwrap();
                let mut js = String::new();
                for f in args["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    let Some(bytes) = read_ext_file(&ext.dir, f) else {
                        return Err(format!("file not found: {f}"));
                    };
                    let text = String::from_utf8(bytes)
                        .map_err(|_| format!("invalid utf-8 in file: {f}"))?;
                    js.push_str(&text);
                    js.push('\n');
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
                    all_frames,
                    frame_ids,
                    reply_id,
                });
                if reply_id != 0 { return Ok(None); }
                Ok(json!([]))
            }
            "scripting.insertCSS" => {
                let target = &args["target"];
                let tab_id = json_opt_tab_id(target.get("tabId")).unwrap_or(0);
                ensure_tab_host_access(&g, ext_id, tab_id)?;
                let locale = g.locale.clone();
                let ext = g.exts.get(ext_id).unwrap();
                let mut css = args["css"].as_str().unwrap_or("").to_string();
                for f in args["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    let Some(bytes) = read_ext_file(&ext.dir, f) else {
                        return Err(format!("file not found: {f}"));
                    };
                    let text = String::from_utf8(bytes)
                        .map_err(|_| format!("invalid utf-8 in file: {f}"))?;
                    css.push_str(&text);
                    css.push('\n');
                }
                if css.contains("__MSG_") {
                    let msgs = locales_to_msgs(&ext.locales, ext_id, &locale);
                    css = localize_text_with_msgs(ext_id, &locale, &msgs, &css);
                }
                let base_key = css_injection_key(args["css"].as_str(), args["files"].as_array().map(Vec::as_slice))
                    .unwrap_or_else(|| "__inject__".to_string());
                let css_key = apply_css_target_prefix(base_key, target);
                emit_host(HostCmd::InjectCss { ext_id: ext_id.into(), tab_id, css, css_key });
                Ok(Value::Null)
            }
            "scripting.removeCSS" => {
                let target = &args["target"];
                let tab_id = json_opt_tab_id(target.get("tabId")).unwrap_or(0);
                let css_key = css_injection_key(args["css"].as_str(), args["files"].as_array().map(Vec::as_slice))
                    .map(|k| apply_css_target_prefix(k, target));
                emit_host(HostCmd::RemoveCss { ext_id: ext_id.into(), tab_id, css_key });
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
                let mut list: Vec<&String> = ext.enabled_rulesets.iter().collect();
                list.sort();
                Ok(serde_json::to_value(list).unwrap_or(json!([])))
            }
            "declarativeNetRequest.updateEnabledRulesets" => {
                let data_dir = g.data_dir.clone();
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
                save_dnr_enabled_rulesets(&data_dir, ext_id, &ext.enabled_rulesets);
                Ok(Value::Null)
            }
            "declarativeNetRequest.updateStaticRules" => {
                let Some(ruleset_id) = args["rulesetId"].as_str().filter(|s| !s.is_empty()) else {
                    return Err("rulesetId required".into());
                };
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                if !ext.dnr_static_sets.iter().any(|(sid, _)| sid == ruleset_id) {
                    return Err(format!("unknown static rulesetId: {ruleset_id}"));
                }
                let set = ext.disabled_rule_ids.entry(ruleset_id.to_string()).or_default();
                if let Some(disable) = args["disableRuleIds"].as_array() {
                    for id in disable.iter().filter_map(|v| json_opt_i64(Some(v))) {
                        set.insert(id);
                    }
                }
                if let Some(enable) = args["enableRuleIds"].as_array() {
                    for id in enable.iter().filter_map(|v| json_opt_i64(Some(v))) {
                        set.remove(&id);
                    }
                }
                if set.is_empty() {
                    ext.disabled_rule_ids.remove(ruleset_id);
                }
                save_dnr_disabled_rules(&data_dir, ext_id, &ext.disabled_rule_ids);
                Ok(Value::Null)
            }
            "declarativeNetRequest.getDisabledRuleIds" => {
                let Some(ruleset_id) = args["rulesetId"].as_str().filter(|s| !s.is_empty()) else {
                    return Err("rulesetId required".into());
                };
                let ext = g.exts.get(ext_id).unwrap();
                if !ext.dnr_static_sets.iter().any(|(sid, _)| sid == ruleset_id) {
                    return Err(format!("unknown static rulesetId: {ruleset_id}"));
                }
                let mut ids: Vec<i64> = ext
                    .disabled_rule_ids
                    .get(ruleset_id)
                    .map(|s| s.iter().copied().collect())
                    .unwrap_or_default();
                ids.sort_unstable();
                Ok(json!(ids))
            }
            "declarativeNetRequest.getAvailableStaticRuleCount" => {
                let enabled_static_count = |ext: &LoadedExt| -> usize {
                    ext.dnr_static_sets
                        .iter()
                        .filter(|(sid, _)| ext.enabled_rulesets.contains(sid))
                        .map(|(_, rules)| rules.len())
                        .sum()
                };
                let global_extra_used: usize = g
                    .exts
                    .values()
                    .filter(|e| e.on)
                    .map(|e| enabled_static_count(e).saturating_sub(DNR_GUARANTEED_MIN_STATIC_RULES))
                    .sum();
                let global_remaining = DNR_GLOBAL_STATIC_RULE_LIMIT.saturating_sub(global_extra_used);
                let ext = g.exts.get(ext_id).unwrap();
                let guaranteed_remaining = DNR_GUARANTEED_MIN_STATIC_RULES.saturating_sub(enabled_static_count(ext));
                Ok(json!(guaranteed_remaining + global_remaining))
            }
            "declarativeNetRequest.setExtensionActionOptions" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                if let Some(display) = args["displayActionCountAsBadgeText"].as_bool() {
                    ext.dnr_display_action_count = display;
                }
                if let Some(tab_update) = args.get("tabUpdate").and_then(Value::as_object) {
                    if let Some(tid) = json_opt_tab_id(tab_update.get("tabId")) {
                        let inc = json_opt_i64(tab_update.get("increment")).unwrap_or(0);
                        let entry = ext.dnr_tab_action_counts.entry(tid).or_insert(0);
                        *entry = entry.saturating_add(inc).max(0);
                    }
                }
                #[cfg(test)]
                if ext.dnr_display_action_count {
                    self.action_dirty.store(true, Ordering::Release);
                }
                emit_host(HostCmd::ActionUpdated);
                Ok(Value::Null)
            }
            "commands.getAll" => {
                let ext = g.exts.get(ext_id).unwrap();
                Ok(Value::Array(
                    ext.commands
                        .iter()
                        .map(|c| {
                            json!({
                                "name": c.name,
                                "description": c.description,
                                "shortcut": c.shortcut,
                            })
                        })
                        .collect(),
                ))
            }
            "declarativeNetRequest.isRegexSupported" => {
                let Some(pattern) = args["regex"].as_str() else {
                    return Ok(Some(json!({ "isSupported": false, "reason": "syntaxError" })));
                };
                let case_sensitive = args["isCaseSensitive"].as_bool().unwrap_or(true);
                let flags = RegexFlags { ignore_case: !case_sensitive, ..Default::default() };
                match JsRegex::compile(pattern, flags) {
                    Ok(_) => Ok(json!({ "isSupported": true })),
                    Err(_) => Ok(json!({ "isSupported": false, "reason": "syntaxError" })),
                }
            }
            "declarativeNetRequest.getMatchedRules" => {
                let want_tab = json_opt_i64(args.get("tabId"));
                let min_ts = args["minTimeStamp"].as_f64();
                let list: Vec<Value> = g
                    .matched_rules
                    .get(ext_id)
                    .map(|entries| {
                        entries
                            .iter()
                            .filter(|entry| {
                                let tab_ok = want_tab.is_none_or(|t| entry["tabId"].as_i64() == Some(t));
                                let ts_ok = min_ts.is_none_or(|m| entry["timeStamp"].as_f64().unwrap_or(0.0) >= m);
                                tab_ok && ts_ok
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(json!({ "rulesMatchedInfo": list }))
            }
            "declarativeNetRequest.testMatchOutcome" => {
                let Some(url) = args["url"].as_str().filter(|s| !s.is_empty()) else {
                    return Err("url required".into());
                };
                let initiator = args["initiator"].as_str();
                let resource_type = args["type"].as_str().unwrap_or("other");
                let tab_id = json_opt_tab_id(args.get("tabId"));
                let method = args["method"].as_str().unwrap_or("get");
                let is_main_frame = resource_type.eq_ignore_ascii_case("main_frame");
                let inner = &mut *g;
                let mut state = DnrEvalState::default();
                if !is_main_frame {
                    if let Some(tid) = tab_id {
                        if let Some(&prio) = inner.allow_all_tabs.get(&(ext_id.to_string(), tid)) {
                            state.best = Some((prio, DnrActionRank::AllowAllRequests, DnrVerdict::Allow, None));
                        }
                    }
                }
                let ext = inner.exts.get(ext_id).unwrap();
                eval_ext_dnr_rules(
                    ext,
                    url,
                    initiator,
                    resource_type,
                    tab_id,
                    method,
                    is_main_frame,
                    &mut state,
                    &mut inner.dnr_regex_cache,
                );
                finalize_dnr_eval(&mut state);
                let mut matched = Vec::new();
                if let Some((_, _, _, Some(meta))) = state.best {
                    matched.push(json!({ "ruleId": meta.rule_id, "rulesetId": meta.ruleset_id }));
                }
                for (_, meta) in state.mh_rules {
                    matched.push(json!({ "ruleId": meta.rule_id, "rulesetId": meta.ruleset_id }));
                }
                Ok(json!({ "matchedRules": matched }))
            }
            "action.setIcon" | "browserAction.setIcon" | "pageAction.setIcon" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let icon = if let Some(p) = args.get("path").filter(|v| !v.is_null()) {
                    json!({ "path": p })
                } else if let Some(d) = args.get("imageData").filter(|v| !v.is_null()) {
                    json!({ "imageData": d })
                } else {
                    Value::Null
                };
                let changed = if let Some(tid) = json_opt_tab_id(args.get("tabId")) {
                    ext.action.tab_icon.insert(tid, icon.clone()).as_ref() != Some(&icon)
                } else {
                    let prev = std::mem::replace(&mut ext.action.icon, icon.clone());
                    prev != icon
                };
                if changed {
                    emit_host(HostCmd::ActionUpdated);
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
                let tid = json_opt_tab_id(args.get("tabId"));
                let val = if let Some(t) = tid.and_then(|id| ext.action.tab_badge_text.get(&id)) {
                    t.clone()
                } else if ext.dnr_display_action_count {
                    if let Some(cnt) = tid
                        .and_then(|id| ext.dnr_tab_action_counts.get(&id).copied())
                        .filter(|&n| n > 0)
                    {
                        cnt.to_string()
                    } else {
                        ext.action.badge_text.clone()
                    }
                } else {
                    ext.action.badge_text.clone()
                };
                Ok(Value::String(val))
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
                emit_host(HostCmd::ActionUpdated);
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
            "action.enable" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                if let Some(tid) = args["tabId"].as_u64().or_else(|| args.as_u64()) {
                    ext.action.tab_enabled.insert(tid, true);
                } else {
                    ext.action.disabled = false;
                }
                emit_host(HostCmd::ActionUpdated);
                Ok(Value::Null)
            }
            "action.disable" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                if let Some(tid) = args["tabId"].as_u64().or_else(|| args.as_u64()) {
                    ext.action.tab_enabled.insert(tid, false);
                } else {
                    ext.action.disabled = true;
                }
                emit_host(HostCmd::ActionUpdated);
                Ok(Value::Null)
            }
            "action.isEnabled" => {
                let ext = g.exts.get(ext_id).unwrap();
                let enabled = args["tabId"]
                    .as_u64()
                    .or_else(|| args.as_u64())
                    .and_then(|id| ext.action.tab_enabled.get(&id).copied())
                    .unwrap_or(!ext.action.disabled);
                Ok(Value::Bool(enabled))
            }
            "action.openPopup" => {
                emit_host(HostCmd::OpenPopup { ext_id: ext_id.into() });
                Ok(Value::Null)
            }
            "action.clicked" => {
                emit_host(HostCmd::ActionClicked { ext_id: ext_id.into() });
                Ok(Value::Null)
            }
            "alarms.create" => {
                let name = args["name"].as_str().unwrap_or("").to_string();
                let info = &args["alarmInfo"];
                let now = now_ms();
                let when = parse_alarm_non_neg(info, "when")?
                    .map(|w| w.clamp(0.0, MAX_ALARM_WHEN_MS) as u64);
                let delay = parse_alarm_non_neg(info, "delayInMinutes")?.map(alarm_mins_to_ms);
                let period = parse_alarm_non_neg(info, "periodInMinutes")?.map(alarm_mins_to_ms);
                let scheduled_ms = when
                    .or_else(|| delay.map(|d| now.saturating_add(d)))
                    .or_else(|| period.map(|p| now.saturating_add(p)))
                    .unwrap_or(now);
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
                let has_o = args["origins"].as_array().into_iter().flatten().filter_map(Value::as_str).all(|o| {
                    ext.permissions.iter().any(|h| origin_pattern_covered(h, o))
                        || ext.optional_granted.iter().any(|h| origin_pattern_covered(h, o))
                });
                Ok(Value::Bool(has_p && has_o))
            }
            "permissions.request" => {
                let mut req_perms: Vec<String> = Vec::new();
                for p in args["permissions"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    if !req_perms.iter().any(|x| x == p) {
                        req_perms.push(p.to_string());
                    }
                }
                let mut req_origins: Vec<String> = Vec::new();
                for o in args["origins"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    if !req_origins.iter().any(|x| x == o) {
                        req_origins.push(o.to_string());
                    }
                }
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                for p in &req_perms {
                    if !manifest_declares_permission(&ext.manifest, p) {
                        return Err(format!("Optional permission not declared in manifest: {p}"));
                    }
                }
                for o in &req_origins {
                    if !manifest_declares_origin(&ext.manifest, o) {
                        return Err(format!("Optional permission not declared in manifest: {o}"));
                    }
                }
                let has_p = req_perms
                    .iter()
                    .all(|p| ext.permissions.iter().any(|h| h == p) || ext.optional_granted.contains(p));
                let has_o = req_origins.iter().all(|o| {
                    ext.permissions.iter().any(|h| origin_pattern_covered(h, o))
                        || ext.optional_granted.iter().any(|h| origin_pattern_covered(h, o))
                });
                if has_p && has_o {
                    return Ok(Some(Value::Bool(true)));
                }
                if reply_id != 0 {
                    emit_host(HostCmd::PermissionsRequest {
                        ext_id: ext_id.into(),
                        ext_name: ext.name.clone(),
                        permissions: req_perms,
                        origins: req_origins,
                        reply_id,
                    });
                    return Ok(None);
                }
                apply_granted_permissions(ext, &data_dir, ext_id, &req_perms, &req_origins, emit_host);
                Ok(Value::Bool(true))
            }
            "permissions.remove" => {
                let data_dir = g.data_dir.clone();
                let ext = g.exts.get_mut(ext_id).unwrap();
                let mut removed_perms = Vec::new();
                let mut removed_origins = Vec::new();
                for p in args["permissions"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    if ext.optional_granted.remove(p) {
                        removed_perms.push(p.to_string());
                    }
                }
                for o in args["origins"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    if ext.optional_granted.remove(o) {
                        removed_origins.push(o.to_string());
                    }
                }
                if !removed_perms.is_empty() || !removed_origins.is_empty() {
                    save_optional_permissions(&data_dir, ext_id, &ext.optional_granted);
                    emit_host(HostCmd::PermissionsChanged {
                        ext_id: ext_id.into(),
                        added: false,
                        permissions: json!({ "permissions": removed_perms, "origins": removed_origins }),
                    });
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
                let id = args["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| format!("menu_{}", ext.context_menus.len()));
                let item = parse_context_menu_item(&id, &args);
                if item.item_type == "radio" && item.checked {
                    for existing in &mut ext.context_menus {
                        if existing.item_type == "radio" && existing.parent_id == item.parent_id {
                            existing.checked = false;
                        }
                    }
                }
                ext.context_menus.retain(|m| m.id != id);
                ext.context_menus.push(item);
                Ok(Value::String(id))
            }
            "contextMenus.update" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let id = args["id"].as_str().unwrap_or("");
                let mut radio_checked_parent: Option<Option<String>> = None;
                if let Some(m) = ext.context_menus.iter_mut().find(|m| m.id == id) {
                    if let Some(props) = args["updateProperties"].as_object() {
                        apply_context_menu_updates(m, props);
                        if m.item_type == "radio" && m.checked {
                            radio_checked_parent = Some(m.parent_id.clone());
                        }
                    }
                }
                if let Some(parent_id) = radio_checked_parent {
                    for existing in &mut ext.context_menus {
                        if existing.id != id && existing.item_type == "radio" && existing.parent_id == parent_id {
                            existing.checked = false;
                        }
                    }
                }
                Ok(Value::Null)
            }
            "contextMenus.remove" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let id = args["menuItemId"].as_str().or_else(|| args.as_str()).unwrap_or("");
                ext.context_menus.retain(|m| m.id != id && m.parent_id.as_deref() != Some(id));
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
            "webNavigation.getFrame" => {
                let tab_id = json_opt_tab_id(args.get("tabId"));
                let frame_id = json_opt_i64(args.get("frameId")).unwrap_or(0);
                let frame = tab_id
                    .and_then(|id| g.tabs.iter().find(|t| t.id == id))
                    .and_then(|t| {
                        if frame_id == 0 {
                            Some(json!({
                                "tabId": t.id,
                                "frameId": 0,
                                "parentFrameId": -1,
                                "url": t.url,
                                "errorOccurred": false,
                            }))
                        } else {
                            g.tab_frames
                                .get(&t.id)
                                .and_then(|fs| fs.iter().find(|f| f.frame_id == frame_id))
                                .map(|f| {
                                    json!({
                                        "tabId": t.id,
                                        "frameId": f.frame_id,
                                        "parentFrameId": f.parent_frame_id,
                                        "url": f.url,
                                        "errorOccurred": false,
                                    })
                                })
                        }
                    });
                Ok(frame.unwrap_or(Value::Null))
            }
            "webNavigation.getAllFrames" => {
                let frames = json_opt_tab_id(args.get("tabId"))
                    .and_then(|id| g.tabs.iter().find(|t| t.id == id))
                    .map(|t| {
                        let mut out = vec![json!({
                            "tabId": t.id,
                            "frameId": 0,
                            "parentFrameId": -1,
                            "url": t.url,
                            "errorOccurred": false,
                        })];
                        if let Some(subs) = g.tab_frames.get(&t.id) {
                            for f in subs {
                                if f.frame_id == 0 {
                                    continue;
                                }
                                out.push(json!({
                                    "tabId": t.id,
                                    "frameId": f.frame_id,
                                    "parentFrameId": f.parent_frame_id,
                                    "url": f.url,
                                    "errorOccurred": false,
                                }));
                            }
                        }
                        Value::Array(out)
                    });
                Ok(frames.unwrap_or(Value::Null))
            }
            "management.getSelf" => Ok(ext_management_info(g.exts.get(ext_id).unwrap())),
            "management.getAll" => {
                let mut items: Vec<&LoadedExt> = g.exts.values().collect();
                items.sort_by(|a, b| a.id.cmp(&b.id));
                Ok(Value::Array(items.into_iter().map(ext_management_info).collect()))
            }
            "sidePanel.setOptions" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                let tab_id = json_opt_tab_id(args.get("tabId"));
                let entry = ext.side_panel_options.entry(tab_id).or_insert_with(|| json!({}));
                if let (Some(dst), Some(src)) = (entry.as_object_mut(), args.as_object()) {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
                Ok(Value::Null)
            }
            "sidePanel.getOptions" => {
                let ext = g.exts.get(ext_id).unwrap();
                let tab_id = json_opt_tab_id(args.get("tabId"));
                let mut merged = ext
                    .side_panel_options
                    .get(&None)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                if let Some(tid) = tab_id {
                    if let Some(tab_opts) = ext.side_panel_options.get(&Some(tid)).and_then(Value::as_object) {
                        for (k, v) in tab_opts {
                            merged.insert(k.clone(), v.clone());
                        }
                    }
                }
                Ok(Value::Object(merged))
            }
            "sidePanel.setPanelBehavior" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                if let (Some(dst), Some(src)) = (ext.side_panel_behavior.as_object_mut(), args.as_object()) {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
                Ok(Value::Null)
            }
            "sidePanel.getPanelBehavior" => Ok(g.exts.get(ext_id).unwrap().side_panel_behavior.clone()),
            "offscreen.createDocument" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                if ext.offscreen_doc.is_some() {
                    return Err("Only a single offscreen document may be created.".into());
                }
                let raw_url = args["url"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("url required")?;
                let url = resolve_ext_url(ext_id, raw_url);
                ext.offscreen_doc = Some(json!({
                    "url": url,
                    "reasons": args.get("reasons").cloned().unwrap_or_else(|| json!([])),
                    "justification": args["justification"].as_str().unwrap_or(""),
                }));
                emit_host(HostCmd::CreateOffscreen { ext_id: ext_id.into(), url, reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(Value::Null)
            }
            "offscreen.closeDocument" => {
                let ext = g.exts.get_mut(ext_id).unwrap();
                if ext.offscreen_doc.take().is_none() {
                    return Err("No current offscreen document.".into());
                }
                emit_host(HostCmd::CloseOffscreen { ext_id: ext_id.into(), reply_id });
                if reply_id != 0 { return Ok(None); }
                Ok(Value::Null)
            }
            "offscreen.hasDocument" => Ok(Value::Bool(g.exts.get(ext_id).unwrap().offscreen_doc.is_some())),
            "i18n.getAcceptLanguages" => {
                let raw = g.locale.trim();
                let primary = if raw.is_empty() {
                    "en".to_string()
                } else {
                    raw.replace('_', "-")
                };
                let mut langs = vec![primary.clone()];
                if let Some(base) = primary.split('-').next().filter(|s| !s.is_empty()) {
                    let base_low = base.to_ascii_lowercase();
                    if !langs.iter().any(|l| l.eq_ignore_ascii_case(&base_low)) {
                        langs.push(base_low);
                    }
                }
                Ok(json!(langs))
            }
            "i18n.detectLanguage" => {
                let text = args["text"].as_str().or_else(|| args.as_str()).unwrap_or("");
                Ok(detect_language(text))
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
                Ok(self.jar.ext_get(url, name).map(with_store_id).unwrap_or(Value::Null))
            }
            "getAll" => {
                let url = args["url"].as_str();
                let domain = args["domain"].as_str();
                let name = args["name"].as_str();
                let path = args["path"].as_str();
                let secure = args["secure"].as_bool();
                let session = args["session"].as_bool();
                let store_id = args["storeId"].as_str();
                Ok(Value::Array(
                    self.jar
                        .ext_get_all_ext(url, domain, name, path, secure, session, store_id)
                        .into_iter()
                        .map(with_store_id)
                        .collect(),
                ))
            }
            "set" => {
                let url = args["url"].as_str().unwrap_or("");
                let name = args["name"].as_str().unwrap_or("");
                self.jar.ext_set(&args);
                let found = self.jar.ext_get(url, name).or_else(|| {
                    let p = args["path"].as_str().filter(|s| !s.is_empty())?;
                    let parsed = ParsedUrl::parse(url)?;
                    let path = if p.starts_with('/') { p.to_string() } else { format!("/{p}") };
                    self.jar.ext_get(&format!("{}{path}", parsed.origin()), name)
                });
                Ok(found.map(with_store_id).unwrap_or(Value::Null))
            }
            "remove" => {
                let url = args["url"].as_str().unwrap_or("");
                let name = args["name"].as_str().unwrap_or("");
                if self.jar.ext_get(url, name).is_none() {
                    return Ok(Value::Null);
                }
                self.jar.ext_remove(url, name);
                Ok(json!({ "url": url, "name": name, "storeId": "0" }))
            }
            _ => Err(format!("501 NOT_IMPLEMENTED: chrome.cookies.{sub}")),
        }
    }
}

#[derive(Clone, Debug)]
struct DnrMatchMeta {
    ext_id: String,
    rule_id: i64,
    ruleset_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum DnrActionRank {
    Redirect = 1,
    UpgradeScheme = 2,
    Block = 3,
    AllowAllRequests = 4,
    Allow = 5,
}

#[derive(Default)]
struct DnrEvalState {
    best: Option<(i64, DnrActionRank, DnrVerdict, Option<DnrMatchMeta>)>,
    best_allow_all: Option<i64>,
    req_ops: Vec<(i64, DnrHeaderOp)>,
    resp_ops: Vec<(i64, DnrHeaderOp)>,
    mh_rules: Vec<(i64, DnrMatchMeta)>,
}

fn update_verdict(
    best: &mut Option<(i64, DnrActionRank, DnrVerdict, Option<DnrMatchMeta>)>,
    prio: i64,
    rank: DnrActionRank,
    verdict: DnrVerdict,
    meta: Option<DnrMatchMeta>,
) {
    // Chrome MV3 equal-priority precedence: Allow > AllowAllRequests > Block > UpgradeScheme > Redirect.
    let replace = match best {
        None => true,
        Some((bp, br, _, bm)) => {
            prio > *bp
                || (prio == *bp
                    && (rank > *br || (rank == *br && bm.is_none() && meta.is_some())))
        }
    };
    if replace {
        *best = Some((prio, rank, verdict, meta));
    }
}

fn cross_ext_category(rank: DnrActionRank) -> u8 {
    match rank {
        DnrActionRank::Block => 3,
        DnrActionRank::UpgradeScheme | DnrActionRank::Redirect => 2,
        DnrActionRank::Allow | DnrActionRank::AllowAllRequests => 1,
    }
}

fn combine_cross_ext_verdict(
    best: &mut Option<(i64, DnrActionRank, DnrVerdict, Option<DnrMatchMeta>)>,
    prio: i64,
    rank: DnrActionRank,
    verdict: DnrVerdict,
    meta: Option<DnrMatchMeta>,
) {
    let replace = match best {
        None => true,
        Some((bp, br, _, bm)) => {
            let cat = cross_ext_category(rank);
            let bcat = cross_ext_category(*br);
            cat > bcat
                || (cat == bcat
                    && (prio > *bp
                        || (prio == *bp
                            && (rank > *br || (rank == *br && bm.is_none() && meta.is_some())))))
        }
    };
    if replace {
        *best = Some((prio, rank, verdict, meta));
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_ext_dnr_rules(
    ext: &LoadedExt,
    url: &str,
    initiator: Option<&str>,
    resource_type: &str,
    tab_id: Option<u64>,
    method: &str,
    is_main_frame: bool,
    state: &mut DnrEvalState,
    regex_cache: &mut DnrRegexCache,
) {
    let static_iter = ext
        .dnr_static_sets
        .iter()
        .filter(|(id, _)| ext.enabled_rulesets.contains(id))
        .flat_map(|(id, rules)| {
            let disabled = ext.disabled_rule_ids.get(id);
            rules
                .iter()
                .filter(move |r| disabled.is_none_or(|set| !set.contains(&r.id)))
                .map(move |r| (id.as_str(), r))
        });
    let dyn_iter = ext.dnr_dynamic.iter().map(|r| ("_dynamic", r));
    let ses_iter = ext.dnr_session.iter().map(|r| ("_session", r));

    for (ruleset_id, rule) in static_iter.chain(dyn_iter).chain(ses_iter) {
        if !dnr_matches(&rule.condition, url, initiator, resource_type, tab_id, method, regex_cache) {
            continue;
        }
        let mk_meta = || DnrMatchMeta {
            ext_id: ext.id.clone(),
            rule_id: rule.id,
            ruleset_id: ruleset_id.to_string(),
        };
        match rule.action.kind.as_str() {
            "modifyHeaders" => {
                for op in &rule.action.request_headers {
                    state.req_ops.push((rule.priority, op.clone()));
                }
                for op in &rule.action.response_headers {
                    state.resp_ops.push((rule.priority, op.clone()));
                }
                if !rule.action.request_headers.is_empty() || !rule.action.response_headers.is_empty() {
                    state.mh_rules.push((rule.priority, mk_meta()));
                }
            }
            "block" => update_verdict(&mut state.best, rule.priority, DnrActionRank::Block, DnrVerdict::Block, Some(mk_meta())),
            "allow" => update_verdict(&mut state.best, rule.priority, DnrActionRank::Allow, DnrVerdict::Allow, Some(mk_meta())),
            "allowAllRequests" => {
                update_verdict(&mut state.best, rule.priority, DnrActionRank::AllowAllRequests, DnrVerdict::Allow, Some(mk_meta()));
                if is_main_frame {
                    state.best_allow_all = Some(match state.best_allow_all {
                        Some(prev) => prev.max(rule.priority),
                        None => rule.priority,
                    });
                }
            }
            "upgradeScheme" => {
                if let Some(rest) = strip_prefix_ascii_ci(url, "http://") {
                    update_verdict(
                        &mut state.best,
                        rule.priority,
                        DnrActionRank::UpgradeScheme,
                        DnrVerdict::Redirect(format!("https://{rest}")),
                        Some(mk_meta()),
                    );
                }
            }
            "redirect" => {
                if let Some(target) = rule
                    .action
                    .redirect
                    .as_ref()
                    .and_then(|r| resolve_dnr_redirect(&ext.id, url, &rule.condition, r, regex_cache))
                    .filter(|t| t != url)
                {
                    update_verdict(&mut state.best, rule.priority, DnrActionRank::Redirect, DnrVerdict::Redirect(target), Some(mk_meta()));
                }
            }
            _ => {}
        }
    }
}

fn finalize_dnr_eval(state: &mut DnrEvalState) {
    match &state.best {
        Some((allow_prio, _, DnrVerdict::Allow, _)) => {
            let min_p = *allow_prio;
            state.req_ops.retain(|(p, _)| *p >= min_p);
            state.resp_ops.retain(|(p, _)| *p >= min_p);
            state.mh_rules.retain(|(p, _)| *p >= min_p);
        }
        Some((_, _, DnrVerdict::Block, _)) => {
            state.mh_rules.clear();
        }
        _ => {}
    }
}

fn push_matched_rule(store: &mut HashMap<String, Vec<Value>>, ext_id: &str, entry: Value) {
    let list = store.entry(ext_id.to_string()).or_default();
    list.push(entry);
    if list.len() > MAX_MATCHED_RULES {
        let excess = list.len() - MAX_MATCHED_RULES;
        list.drain(..excess);
    }
}

fn runtime_context_matches(ctx: &Value, filter: &serde_json::Map<String, Value>) -> bool {
    let list_has_str = |key: &str, field: &str| {
        let Some(arr) = filter.get(key).and_then(Value::as_array) else {
            return true;
        };
        let actual = ctx[field].as_str().unwrap_or("");
        arr.iter().any(|v| v.as_str() == Some(actual))
    };
    let list_has_i64 = |key: &str, field: &str| {
        let Some(arr) = filter.get(key).and_then(Value::as_array) else {
            return true;
        };
        let actual = ctx[field].as_i64().unwrap_or(-1);
        arr.iter().any(|v| v.as_i64() == Some(actual))
    };
    if let Some(inc) = filter.get("incognito").and_then(Value::as_bool) {
        if ctx["incognito"].as_bool() != Some(inc) {
            return false;
        }
    }
    list_has_str("contextTypes", "contextType")
        && list_has_str("contextIds", "contextId")
        && list_has_str("documentOrigins", "documentOrigin")
        && list_has_str("documentUrls", "documentUrl")
        && list_has_i64("tabIds", "tabId")
        && list_has_i64("frameIds", "frameId")
        && list_has_i64("windowIds", "windowId")
}

fn json_opt_tab_id(v: Option<&Value>) -> Option<u64> {
    let v = v?;
    if let Some(i) = v.as_i64() {
        return (i >= 0).then_some(i as u64);
    }
    let f = v.as_f64()?;
    (f >= 0.0 && f.is_finite()).then_some(f as u64)
}

fn json_opt_i64(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    v.as_i64().or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
}

fn parse_alarm_non_neg(info: &Value, key: &str) -> Result<Option<f64>, String> {
    match info.get(key) {
        None => Ok(None),
        Some(v) => match v.as_f64() {
            Some(n) if n.is_finite() && n >= 0.0 => Ok(Some(n)),
            _ => Err(format!("invalid alarmInfo.{key}")),
        },
    }
}

fn alarm_mins_to_ms(mins: f64) -> u64 {
    if !mins.is_finite() || mins < 0.0 {
        return 0;
    }
    (mins * 60_000.0).clamp(0.0, MAX_ALARM_DELAY_MS) as u64
}

fn normalize_context_menu_type(raw: &str) -> String {
    match raw {
        "checkbox" | "radio" | "separator" => raw.to_string(),
        _ => "normal".to_string(),
    }
}

fn parse_str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect()
}

fn parse_parent_id(v: Option<&Value>) -> Option<String> {
    let v = v?;
    if let Some(s) = v.as_str() {
        return (!s.is_empty()).then(|| s.to_string());
    }
    v.as_i64().map(|n| n.to_string())
}

fn parse_context_menu_item(id: &str, args: &Value) -> ContextMenuItem {
    ContextMenuItem {
        id: id.to_string(),
        title: args["title"].as_str().unwrap_or("").to_string(),
        contexts: parse_str_list(args.get("contexts")),
        document_url_patterns: parse_str_list(args.get("documentUrlPatterns")),
        target_url_patterns: parse_str_list(args.get("targetUrlPatterns")),
        parent_id: parse_parent_id(args.get("parentId")),
        item_type: normalize_context_menu_type(args["type"].as_str().unwrap_or("normal")),
        checked: args["checked"].as_bool().unwrap_or(false),
        visible: args["visible"].as_bool().unwrap_or(true),
        enabled: args["enabled"].as_bool().unwrap_or(true),
    }
}

fn apply_context_menu_updates(item: &mut ContextMenuItem, props: &serde_json::Map<String, Value>) {
    if let Some(t) = props.get("title").and_then(Value::as_str) {
        item.title = t.to_string();
    }
    if let Some(v) = props.get("contexts").filter(|v| v.is_array()) {
        item.contexts = parse_str_list(Some(v));
    }
    if let Some(v) = props.get("documentUrlPatterns").filter(|v| v.is_array()) {
        item.document_url_patterns = parse_str_list(Some(v));
    }
    if let Some(v) = props.get("targetUrlPatterns").filter(|v| v.is_array()) {
        item.target_url_patterns = parse_str_list(Some(v));
    }
    if let Some(v) = props.get("parentId") {
        item.parent_id = if v.is_null() { None } else { parse_parent_id(Some(v)) };
    }
    if let Some(t) = props.get("type").and_then(Value::as_str) {
        item.item_type = normalize_context_menu_type(t);
    }
    if let Some(b) = props.get("checked").and_then(Value::as_bool) {
        item.checked = b;
    }
    if let Some(b) = props.get("visible").and_then(Value::as_bool) {
        item.visible = b;
    }
    if let Some(b) = props.get("enabled").and_then(Value::as_bool) {
        item.enabled = b;
    }
}

pub fn format_context_menu_title(title: &str, selection_text: Option<&str>) -> String {
    if !title.contains("%s") {
        return title.to_string();
    }
    let Some(sel) = selection_text else {
        return title.to_string();
    };
    let collapsed = sel.split_whitespace().collect::<Vec<_>>().join(" ");
    let snippet = if collapsed.chars().count() > 32 {
        let mut s: String = collapsed.chars().take(32).collect();
        s.push_str("...");
        s
    } else {
        collapsed
    };
    title.replace("%s", &snippet)
}

fn parse_key_vk(tok: &str) -> Option<u32> {
    let bytes = tok.as_bytes();
    if bytes.len() == 1 {
        let b = bytes[0];
        if b.is_ascii_alphabetic() {
            return Some(b.to_ascii_uppercase() as u32);
        }
        if b.is_ascii_digit() {
            return Some(b as u32);
        }
    }
    if let Some(rest) = tok.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(VK_F1.0 as u32 + (n - 1));
            }
        }
    }
    let vk = match tok {
        "comma" | "," => VK_OEM_COMMA.0,
        "period" | "." => VK_OEM_PERIOD.0,
        "home" => VK_HOME.0,
        "end" => VK_END.0,
        "pageup" => VK_PRIOR.0,
        "pagedown" => VK_NEXT.0,
        "space" => VK_SPACE.0,
        "insert" => VK_INSERT.0,
        "delete" => VK_DELETE.0,
        "up" => VK_UP.0,
        "down" => VK_DOWN.0,
        "left" => VK_LEFT.0,
        "right" => VK_RIGHT.0,
        "tab" => VK_TAB.0,
        "enter" | "return" => VK_RETURN.0,
        "escape" | "esc" => VK_ESCAPE.0,
        "backspace" => VK_BACK.0,
        "medianexttrack" => VK_MEDIA_NEXT_TRACK.0,
        "mediaprevtrack" => VK_MEDIA_PREV_TRACK.0,
        "mediastop" => VK_MEDIA_STOP.0,
        "mediaplaypause" => VK_MEDIA_PLAY_PAUSE.0,
        "minus" | "-" => VK_OEM_MINUS.0,
        "equal" | "=" => VK_OEM_PLUS.0,
        "semicolon" | ";" => VK_OEM_1.0,
        "slash" | "/" => VK_OEM_2.0,
        "backquote" | "`" => VK_OEM_3.0,
        "bracketleft" | "[" => VK_OEM_4.0,
        "backslash" | "\\" => VK_OEM_5.0,
        "bracketright" | "]" => VK_OEM_6.0,
        "quote" | "'" => VK_OEM_7.0,
        _ => return None,
    };
    Some(vk as u32)
}

fn parse_command_shortcut(shortcut: &str) -> (bool, bool, bool, u32) {
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut vk = 0u32;
    for raw_tok in shortcut.split('+') {
        let tok = raw_tok.trim();
        if tok.is_empty() {
            continue;
        }
        match tok.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "command" | "macctrl" => ctrl = true,
            "alt" => alt = true,
            "shift" => shift = true,
            other => {
                if let Some(code) = parse_key_vk(other) {
                    vk = code;
                }
            }
        }
    }
    (ctrl, alt, shift, vk)
}

fn parse_manifest_commands(manifest: &Value) -> Vec<ExtCommand> {
    let Some(obj) = manifest.get("commands").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(obj.len());
    for (name, val) in obj {
        let description = val["description"].as_str().unwrap_or("").to_string();
        let shortcut = if let Some(sk_obj) = val.get("suggested_key").and_then(Value::as_object) {
            sk_obj
                .get("windows")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    sk_obj
                        .get("default")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("")
                .to_string()
        } else {
            val["suggested_key"].as_str().map(str::trim).unwrap_or("").to_string()
        };
        let (ctrl, alt, shift, vk) = if shortcut.is_empty() {
            (false, false, false, 0)
        } else {
            parse_command_shortcut(&shortcut)
        };
        out.push(ExtCommand {
            name: name.clone(),
            description,
            shortcut,
            ctrl,
            alt,
            shift,
            vk,
        });
    }
    out
}

fn record_ext_lifecycle_event(
    versions: &mut HashMap<String, String>,
    id: &str,
    cur_ver: &str,
) -> (String, Option<String>, bool) {
    match versions.get(id) {
        None => {
            versions.insert(id.to_string(), cur_ver.to_string());
            ("install".into(), None, true)
        }
        Some(old) if old != cur_ver => {
            let prev = old.clone();
            versions.insert(id.to_string(), cur_ver.to_string());
            ("update".into(), Some(prev), true)
        }
        Some(_) => ("startup".into(), None, false),
    }
}

fn is_madify_shim_script(rel: &str) -> bool {
    rel.rsplit('/').next().is_some_and(|f| f.eq_ignore_ascii_case("madify-ekstensi.js"))
}

fn is_js_script_type(raw_type: &str) -> (bool, bool) {
    let t = raw_type.trim();
    if t.is_empty() {
        return (true, false);
    }
    if t.eq_ignore_ascii_case("module") {
        return (true, true);
    }
    let mime = t.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let is_js = matches!(
        mime.as_str(),
        "text/javascript"
            | "application/javascript"
            | "application/ecmascript"
            | "text/ecmascript"
            | "application/x-javascript"
            | "text/x-javascript"
            | "text/jscript"
            | "text/livescript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
    );
    (is_js, false)
}

fn resolve_bg_script_src(ext_id: &str, base_dir: &str, raw_src: &str) -> Option<String> {
    let trimmed = raw_src.trim();
    if let Some(rest) = strip_prefix_ascii_ci(trimmed, "chrome-extension://") {
        let (host, path) = rest.split_once('/')?;
        if !host.eq_ignore_ascii_case(ext_id) {
            return None;
        }
        return resolve_rel_path("", path);
    }
    resolve_rel_path(base_dir, trimmed)
}

fn extract_bg_page_entries(
    ext_id: &str,
    dir: &Path,
    html: &str,
    base_dir: &str,
    page_url: &str,
) -> Vec<BgScriptEntry> {
    let doc = crate::web::html::parse_html(html);
    let mut out = Vec::new();
    let mut stack = vec![doc.root];
    while let Some(id) = stack.pop() {
        let Some(node) = doc.nodes.get(id.0) else { continue };
        if let crate::web::dom::NodeKind::Element(el) = &node.kind {
            if el.tag.eq_ignore_ascii_case("script") {
                let (runnable, is_module) = is_js_script_type(el.get_attr("type").unwrap_or(""));
                if runnable {
                    if let Some(src) = el.get_attr("src") {
                        if let Some(rel) = resolve_bg_script_src(ext_id, base_dir, src) {
                            if !is_madify_shim_script(&rel) {
                                if let Some(bytes) = read_ext_file(dir, &rel) {
                                    if let Ok(code) = String::from_utf8(bytes) {
                                        out.push(BgScriptEntry {
                                            code,
                                            url: format!("chrome-extension://{ext_id}/{rel}"),
                                            is_module,
                                        });
                                    }
                                }
                            }
                        }
                    } else {
                        let code = doc.text_content(id);
                        if !code.trim().is_empty() {
                            out.push(BgScriptEntry {
                                code,
                                url: page_url.to_string(),
                                is_module,
                            });
                        }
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

#[cfg(test)]
fn bg_entries_for(ext: &LoadedExt) -> Vec<String> {
    if !ext.service_worker.is_empty() {
        vec![ext.service_worker.clone()]
    } else {
        ext.bg_scripts.clone()
    }
}

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn has_url_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else { return false };
    !scheme.is_empty()
        && scheme.as_bytes()[0].is_ascii_alphabetic()
        && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn resolve_ext_url(ext_id: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("//") || has_url_scheme(trimmed) {
        return trimmed.to_string();
    }
    let clean = trimmed.trim_start_matches('/');
    let clean = clean.strip_prefix("./").unwrap_or(clean);
    format!("chrome-extension://{ext_id}/{clean}")
}

fn with_store_id(mut v: Value) -> Value {
    if let Some(obj) = v.as_object_mut() {
        obj.entry("storeId").or_insert_with(|| Value::String("0".into()));
    }
    v
}

fn has_host_or_active_tab_locked(
    g: &RuntimeInner,
    ext_id: &str,
    url: &str,
    tab_id: Option<u64>,
) -> bool {
    let Some(ext) = g.exts.get(ext_id).filter(|e| e.on) else { return false };
    let is_host_pat = |p: &str| p == "<all_urls>" || p.contains("://");
    if ext
        .permissions
        .iter()
        .chain(ext.optional_granted.iter())
        .any(|p| is_host_pat(p) && match_pattern(p, url))
    {
        return true;
    }
    if let Some(tid) = tab_id {
        if ext.permissions.iter().any(|p| p == "activeTab")
            && g.active_tab_grants.contains(&(ext_id.to_string(), tid))
        {
            return true;
        }
    }
    false
}

fn ensure_tab_host_access(g: &RuntimeInner, ext_id: &str, tab_id: u64) -> Result<(), String> {
    if let Some(tab_url) = g.tabs.iter().find(|t| t.id == tab_id).map(|t| t.url.as_str()) {
        if !tab_url.is_empty() && !has_host_or_active_tab_locked(g, ext_id, tab_url, Some(tab_id)) {
            return Err(format!(
                "Cannot access contents of url \"{tab_url}\". Extension manifest must request permission to access this host."
            ));
        }
    }
    Ok(())
}

fn check_session_access(
    area: &str,
    is_trusted_context: bool,
    ext: &LoadedExt,
) -> Result<(), String> {
    if area == "session"
        && !is_trusted_context
        && ext.storage.session_access_level != "TRUSTED_AND_UNTRUSTED_CONTEXTS"
    {
        return Err("Access to storage.session is not allowed from untrusted contexts".into());
    }
    Ok(())
}

fn apply_css_target_prefix(key: String, target: &Value) -> String {
    if target["allFrames"].as_bool().unwrap_or(false) {
        return format!("__all_frames__:{key}");
    }
    if let Some(ids) = target["frameIds"].as_array() {
        let joined: Vec<String> = ids
            .iter()
            .filter_map(|v| json_opt_i64(Some(v)))
            .map(|id| id.to_string())
            .collect();
        if !joined.is_empty() {
            return format!("__frames__:{}:{key}", joined.join(","));
        }
    }
    key
}

fn css_injection_key(css: Option<&str>, files: Option<&[Value]>) -> Option<String> {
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
        for f in arr
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim_start_matches('/'))
            .filter(|s| !s.is_empty())
        {
            has_input = true;
            feed(&mut h, b"file:");
            feed(&mut h, f.as_bytes());
            feed(&mut h, &[0]);
        }
    }
    has_input.then(|| format!("__inject_{h:016x}__"))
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

fn parse_js_str_lit(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() < 2 {
        return None;
    }
    if s.starts_with('"') && s.ends_with('"') {
        return serde_json::from_str::<String>(s).ok();
    }
    if s.starts_with('\'') && s.ends_with('\'') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else {
                out.push(c);
            }
        }
        return Some(out);
    }
    None
}

fn extract_js_str_literals(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let q = bytes[i];
        if q == b'"' || q == b'\'' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    if let Some(lit) = parse_js_str_lit(&s[start..i]) {
                        out.push(lit);
                    }
                    break;
                }
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

fn unwrap_madify_service_worker(dir: &Path, sw: &str) -> Option<String> {
    if sw != "madify-latar.js" && !sw.ends_with("/madify-latar.js") {
        return None;
    }
    let bytes = read_ext_file(dir, sw)?;
    let code = String::from_utf8(bytes).ok()?;
    let mut raw_target: Option<String> = None;
    for line in code.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("import") {
            if rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '"' || c == '\'') {
                let lit = rest.trim().trim_end_matches(';').trim();
                if let Some(s) = parse_js_str_lit(lit) {
                    if let Some(name) = s.strip_prefix("./") {
                        if !name.is_empty() && !name.ends_with("madify-ekstensi.js") {
                            raw_target = Some(name.to_string());
                            break;
                        }
                    }
                }
            }
        }
        if let Some(pos) = t.find("importScripts(") {
            let after = &t[pos + "importScripts(".len()..];
            let args_part = after.rsplit_once(')').map_or(after, |(a, _)| a);
            for s in extract_js_str_literals(args_part) {
                if let Some(name) = s.strip_prefix("./") {
                    if !name.is_empty() && !name.ends_with("madify-ekstensi.js") {
                        raw_target = Some(name.to_string());
                        break;
                    }
                }
            }
            if raw_target.is_some() {
                break;
            }
        }
    }
    let decoded = percent_decode(&raw_target?);
    let base = sw.rsplit_once('/').map_or("", |(b, _)| b);
    let candidate = if base.is_empty() {
        decoded
    } else {
        format!("{base}/{decoded}")
    };
    if candidate == sw || !is_safe_rel_path(&candidate) {
        return None;
    }
    dir.join(candidate.replace('/', "\\")).is_file().then_some(candidate)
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
                        if rel.rsplit('/').next().is_none_or(|f| !f.eq_ignore_ascii_case("madify-ekstensi.js")) {
                            out.push(rel);
                        }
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

fn load_ext_from_dir(
    id: &str,
    dir: &Path,
    data_dir: &Path,
    locale: &str,
    on: bool,
    storage_db: Option<&OriginKvDb>,
) -> Result<LoadedExt, String> {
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
    let mut manifest_enabled = HashSet::new();
    for res in manifest["declarative_net_request"]["rule_resources"].as_array().into_iter().flatten() {
        let sid = res["id"].as_str().unwrap_or("").to_string();
        let enabled = res["enabled"].as_bool().unwrap_or(false);
        if let Some(p) = res["path"].as_str() {
            if let Some(bytes) = read_ext_file(dir, p) {
                if let Some(rules) = parse_dnr_rules(&bytes) {
                    if enabled && !sid.is_empty() {
                        manifest_enabled.insert(sid.clone());
                    }
                    dnr_static_sets.push((sid, rules));
                }
            }
        }
    }
    let enabled_rulesets = match load_dnr_enabled_rulesets(data_dir, id) {
        Some(saved) => saved
            .into_iter()
            .filter(|sid| dnr_static_sets.iter().any(|(known, _)| known == sid))
            .collect(),
        None => manifest_enabled,
    };
    let disabled_rule_ids: HashMap<String, HashSet<i64>> = load_dnr_disabled_rules(data_dir, id)
        .into_iter()
        .filter(|(sid, _)| dnr_static_sets.iter().any(|(known, _)| known == sid))
        .collect();

    let mut web_accessible = Vec::new();
    if let Some(arr) = manifest["web_accessible_resources"].as_array() {
        let mut mv2_res = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                let clean = s.trim_start_matches('/').to_string();
                if !clean.is_empty() {
                    mv2_res.push(clean);
                }
            } else if item.is_object() {
                let resources: Vec<String> = list_str(&item["resources"])
                    .into_iter()
                    .map(|s| s.trim_start_matches('/').to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let matches = list_str(&item["matches"]);
                let extension_ids = list_str(&item["extension_ids"]);
                if !resources.is_empty() {
                    web_accessible.push(WebAccessibleRule {
                        resources,
                        matches,
                        extension_ids,
                        mv2: false,
                    });
                }
            }
        }
        if !mv2_res.is_empty() {
            web_accessible.push(WebAccessibleRule {
                resources: mv2_res,
                matches: Vec::new(),
                extension_ids: vec!["*".into()],
                mv2: true,
            });
        }
    }

    let options_page = manifest["options_ui"]["page"].as_str().or_else(|| manifest["options_page"].as_str()).unwrap_or("").trim_start_matches('/').to_string();
    let popup_page = manifest["action"]["default_popup"].as_str().unwrap_or("").trim_start_matches('/').to_string();
    let mut service_worker = manifest["background"]["service_worker"].as_str().unwrap_or("").trim_start_matches('/').to_string();
    if let Some(unwrapped) = unwrap_madify_service_worker(dir, &service_worker) {
        service_worker = unwrapped;
        if let Some(bg) = manifest.get_mut("background").and_then(Value::as_object_mut) {
            bg.insert("service_worker".into(), Value::String(service_worker.clone()));
        }
    }
    let service_worker_module = manifest["background"]["type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("module"));
    let mut bg_scripts = Vec::new();
    let mut bg_page = String::new();
    if service_worker.is_empty() {
        for s in list_str(&manifest["background"]["scripts"]) {
            let clean = s.trim_start_matches('/').to_string();
            if !clean.is_empty() {
                bg_scripts.push(clean);
            }
        }
        if bg_scripts.is_empty() {
            if let Some(page) = manifest["background"]["page"].as_str() {
                let page_clean = page.trim_start_matches('/').to_string();
                if !page_clean.is_empty() {
                    bg_page = page_clean.clone();
                    if let Some(bytes) = read_ext_file(dir, &page_clean) {
                        if let Ok(html) = String::from_utf8(bytes) {
                            let base_dir = page_clean.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                            bg_scripts = extract_bg_page_scripts(&html, base_dir);
                        }
                    }
                }
            }
        }
    }
    let commands = parse_manifest_commands(&manifest);
    let mut side_panel_options = HashMap::new();
    if let Some(default_path) = manifest["side_panel"]["default_path"].as_str().filter(|s| !s.is_empty()) {
        side_panel_options.insert(None, json!({ "path": default_path, "enabled": true }));
    }
    let name = manifest["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(id).to_string();

    Ok(LoadedExt {
        id: id.into(),
        dir: dir.to_path_buf(),
        on,
        manifest: manifest.clone(),
        name,
        options_page,
        popup_page: popup_page.clone(),
        service_worker,
        service_worker_module,
        bg_page,
        bg_scripts,
        commands,
        permissions,
        optional_granted: load_optional_permissions(data_dir, id),
        content_scripts,
        dynamic_scripts: load_dynamic_scripts(data_dir, id),
        user_scripts: load_user_scripts(data_dir, id),
        user_script_worlds: load_user_script_worlds(data_dir, id),
        dnr_static_sets,
        enabled_rulesets,
        disabled_rule_ids,
        dnr_dynamic: load_dnr_dynamic(data_dir, id),
        dnr_session: Vec::new(),
        dnr_display_action_count: false,
        dnr_tab_action_counts: HashMap::new(),
        locales,
        storage: load_storage(data_dir, id, storage_db),
        alarms: HashMap::new(),
        action: ActionState {
            popup: popup_page,
            title: manifest["action"]["default_title"].as_str().unwrap_or("").to_string(),
            ..ActionState::default()
        },
        context_menus: Vec::new(),
        notifications: HashMap::new(),
        side_panel_options,
        side_panel_behavior: json!({ "openPanelOnActionClick": false }),
        offscreen_doc: None,
        web_accessible,
        #[cfg(test)]
        web_request_listeners: HashMap::new(),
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

fn load_installed_versions(data_dir: &Path) -> HashMap<String, String> {
    if data_dir.as_os_str().is_empty() {
        return HashMap::new();
    }
    std::fs::read(ext_data_dir(data_dir).join("_installed_versions.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_installed_versions(data_dir: &Path, versions: &HashMap<String, String>) {
    if data_dir.as_os_str().is_empty() {
        return;
    }
    let dir = ext_data_dir(data_dir);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let tmp = dir.join("_installed_versions.tmp");
    let dst = dir.join("_installed_versions.json");
    if let Ok(bytes) = serde_json::to_vec(versions) {
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &dst);
        }
    }
}

fn storage_scope(ext_id: &str, area: &str) -> String {
    let norm = if area == "sync" { "sync" } else { "local" };
    format!("{ext_id}:{norm}")
}

fn load_legacy_storage(data_dir: &Path, id: &str) -> Option<ExtStorage> {
    if data_dir.as_os_str().is_empty() {
        return None;
    }
    let bytes = std::fs::read(ext_data_dir(data_dir).join(format!("{id}.storage.json"))).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn serialize_storage_entries(map: &BTreeMap<String, Value>) -> Vec<(String, String)> {
    map.iter()
        .filter_map(|(k, v)| serde_json::to_string(v).ok().map(|s| (k.clone(), s)))
        .collect()
}

fn load_storage(data_dir: &Path, id: &str, db: Option<&OriginKvDb>) -> ExtStorage {
    if let Some(kv) = db {
        if let Ok(all) = kv.load_all() {
            let local_scope = storage_scope(id, "local");
            let sync_scope = storage_scope(id, "sync");
            let mut local = BTreeMap::new();
            if let Some(entries) = all.get(&local_scope) {
                for (k, raw) in entries {
                    if let Ok(v) = serde_json::from_str::<Value>(raw) {
                        local.insert(k.clone(), v);
                    }
                }
            }
            let mut sync = BTreeMap::new();
            if let Some(entries) = all.get(&sync_scope) {
                for (k, raw) in entries {
                    if let Ok(v) = serde_json::from_str::<Value>(raw) {
                        sync.insert(k.clone(), v);
                    }
                }
            }
            if !local.is_empty() || !sync.is_empty() {
                return ExtStorage {
                    local,
                    sync,
                    ..ExtStorage::default()
                };
            }
            if let Some(legacy) = load_legacy_storage(data_dir, id) {
                let local_pairs = serialize_storage_entries(&legacy.local);
                let sync_pairs = serialize_storage_entries(&legacy.sync);
                let local_ok = kv.set_batch(&local_scope, &local_pairs).is_ok();
                let sync_ok = kv.set_batch(&sync_scope, &sync_pairs).is_ok();
                if local_ok && sync_ok {
                    let _ = std::fs::remove_file(ext_data_dir(data_dir).join(format!("{id}.storage.json")));
                }
                return ExtStorage {
                    local: legacy.local,
                    sync: legacy.sync,
                    ..ExtStorage::default()
                };
            }
            return ExtStorage::default();
        }
    }
    load_legacy_storage(data_dir, id).unwrap_or_default()
}

fn save_storage(data_dir: &Path, id: &str, storage: &ExtStorage) {
    if data_dir.as_os_str().is_empty() {
        return;
    }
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

fn load_dnr_enabled_rulesets(data_dir: &Path, id: &str) -> Option<HashSet<String>> {
    let bytes = std::fs::read(ext_data_dir(data_dir).join(format!("{id}.dnr_enabled_rulesets.json"))).ok()?;
    let list: Vec<String> = serde_json::from_slice(&bytes).ok()?;
    Some(list.into_iter().collect())
}

fn save_dnr_enabled_rulesets(data_dir: &Path, id: &str, rulesets: &HashSet<String>) {
    let dir = ext_data_dir(data_dir);
    let _ = std::fs::create_dir_all(&dir);
    let mut list: Vec<&String> = rulesets.iter().collect();
    list.sort();
    if let Ok(bytes) = serde_json::to_vec(&list) {
        let _ = std::fs::write(dir.join(format!("{id}.dnr_enabled_rulesets.json")), bytes);
    }
}

fn load_dnr_disabled_rules(data_dir: &Path, id: &str) -> HashMap<String, HashSet<i64>> {
    if data_dir.as_os_str().is_empty() {
        return HashMap::new();
    }
    let Ok(bytes) = std::fs::read(ext_data_dir(data_dir).join(format!("{id}.dnr_disabled_rules.json"))) else {
        return HashMap::new();
    };
    let Ok(map) = serde_json::from_slice::<BTreeMap<String, Vec<i64>>>(&bytes) else {
        return HashMap::new();
    };
    map.into_iter()
        .filter(|(_, ids)| !ids.is_empty())
        .map(|(k, ids)| (k, ids.into_iter().collect()))
        .collect()
}

fn save_dnr_disabled_rules(data_dir: &Path, id: &str, disabled: &HashMap<String, HashSet<i64>>) {
    if data_dir.as_os_str().is_empty() {
        return;
    }
    let dir = ext_data_dir(data_dir);
    let _ = std::fs::create_dir_all(&dir);
    let mut ordered: BTreeMap<&String, Vec<i64>> = BTreeMap::new();
    for (k, set) in disabled {
        if !set.is_empty() {
            let mut ids: Vec<i64> = set.iter().copied().collect();
            ids.sort_unstable();
            ordered.insert(k, ids);
        }
    }
    if let Ok(bytes) = serde_json::to_vec(&ordered) {
        let _ = std::fs::write(dir.join(format!("{id}.dnr_disabled_rules.json")), bytes);
    }
}

fn detect_language(text: &str) -> Value {
    let mut ja_kana = 0usize;
    let mut cjk = 0usize;
    let mut ko = 0usize;
    let mut cyr = 0usize;
    let mut uk_marks = 0usize;
    let mut el = 0usize;
    let mut ar = 0usize;
    let mut fa_marks = 0usize;
    let mut he = 0usize;
    let mut hi = 0usize;
    let mut th = 0usize;
    let mut bn = 0usize;
    let mut ta = 0usize;
    let mut latin = 0usize;
    let mut vi_marks = 0usize;
    let mut de_marks = 0usize;
    let mut fr_marks = 0usize;
    let mut es_marks = 0usize;
    let mut pt_marks = 0usize;

    for ch in text.chars() {
        let cp = ch as u32;
        match cp {
            0x3040..=0x309F | 0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => ja_kana += 1,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF => cjk += 1,
            0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => ko += 1,
            0x0400..=0x052F => {
                cyr += 1;
                if matches!(ch, 'є' | 'Є' | 'ї' | 'Ї' | 'ґ' | 'Ґ' | 'і' | 'І') {
                    uk_marks += 1;
                }
            }
            0x0370..=0x03FF | 0x1F00..=0x1FFF => el += 1,
            0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF => {
                ar += 1;
                if matches!(ch, 'پ' | 'چ' | 'ژ' | 'گ' | 'ی' | 'ک') {
                    fa_marks += 1;
                }
            }
            0x0590..=0x05FF => he += 1,
            0x0900..=0x097F => hi += 1,
            0x0E00..=0x0E7F => th += 1,
            0x0980..=0x09FF => bn += 1,
            0x0B80..=0x0BFF => ta += 1,
            _ if ch.is_ascii_alphabetic() || matches!(cp, 0x00C0..=0x024F | 0x1E00..=0x1EFF) => {
                latin += 1;
                if matches!(cp, 0x1EA0..=0x1EF9)
                    || matches!(ch, 'đ' | 'Đ' | 'ă' | 'Ă' | 'ơ' | 'Ơ' | 'ư' | 'Ư')
                {
                    vi_marks += 1;
                }
                if matches!(ch, 'ß' | 'ä' | 'Ä' | 'ö' | 'Ö' | 'ü' | 'Ü') {
                    de_marks += 1;
                }
                if matches!(ch, 'ç' | 'Ç' | 'œ' | 'Œ' | 'è' | 'È' | 'ê' | 'Ê' | 'ë' | 'Ë' | 'à' | 'À' | 'ù' | 'Ù') {
                    fr_marks += 1;
                }
                if matches!(ch, 'ñ' | 'Ñ' | '¡' | '¿') {
                    es_marks += 2;
                }
                if matches!(ch, 'ã' | 'Ã' | 'õ' | 'Õ') {
                    pt_marks += 2;
                }
            }
            _ => {}
        }
    }

    let total = ja_kana + cjk + ko + cyr + el + ar + he + hi + th + bn + ta + latin;
    if total == 0 {
        return json!({ "isReliable": false, "languages": [] });
    }

    let mut scores: Vec<(&'static str, usize)> = Vec::new();
    let (ja_total, zh_total) = if ja_kana > 0 { (ja_kana + cjk, 0) } else { (0, cjk) };
    if ja_total > 0 { scores.push(("ja", ja_total)); }
    if zh_total > 0 { scores.push(("zh", zh_total)); }
    if ko > 0 { scores.push(("ko", ko)); }
    if cyr > 0 { scores.push((if uk_marks > 0 { "uk" } else { "ru" }, cyr)); }
    if el > 0 { scores.push(("el", el)); }
    if ar > 0 { scores.push((if fa_marks > 0 { "fa" } else { "ar" }, ar)); }
    if he > 0 { scores.push(("he", he)); }
    if hi > 0 { scores.push(("hi", hi)); }
    if th > 0 { scores.push(("th", th)); }
    if bn > 0 { scores.push(("bn", bn)); }
    if ta > 0 { scores.push(("ta", ta)); }

    if latin > 0 {
        let mut de_w = de_marks * 2;
        let mut fr_w = fr_marks * 2;
        let mut es_w = es_marks * 2;
        let mut pt_w = pt_marks * 2;
        let mut en_w = 0usize;
        for word in text.split(|c: char| !c.is_alphabetic()) {
            if word.is_empty() {
                continue;
            }
            let w = word.to_lowercase();
            match w.as_str() {
                "the" | "and" | "is" | "are" | "with" | "that" | "this" | "from" | "have" | "for" => en_w += 2,
                "der" | "die" | "das" | "und" | "ist" | "nicht" | "ein" | "eine" | "mit" | "für" => de_w += 2,
                "le" | "les" | "des" | "est" | "dans" | "pour" | "avec" | "une" | "pas" | "vous" | "nous" => fr_w += 2,
                "el" | "los" | "las" | "del" | "pero" | "está" | "como" | "una" | "por" | "para" | "con" => es_w += 2,
                "não" | "dos" | "mais" | "você" | "com" | "uma" => pt_w += 2,
                _ => {}
            }
        }
        let latin_lang = if vi_marks > 0 {
            "vi"
        } else {
            let best = [
                ("en", en_w),
                ("de", de_w),
                ("fr", fr_w),
                ("es", es_w),
                ("pt", pt_w),
            ]
            .into_iter()
            .max_by_key(|(_, s)| *s)
            .unwrap_or(("en", 0));
            if best.1 > 0 { best.0 } else { "en" }
        };
        scores.push((latin_lang, latin));
    }

    scores.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    scores.truncate(3);

    let mut langs: Vec<(&'static str, usize)> = scores
        .iter()
        .map(|&(lang, cnt)| (lang, ((cnt * 100) / total).max(1)))
        .collect();
    let pct_sum: usize = langs.iter().map(|(_, p)| *p).sum();
    if pct_sum > 100 {
        if let Some(first) = langs.first_mut() {
            first.1 = first.1.saturating_sub(pct_sum - 100).max(1);
        }
    } else if pct_sum < 100 && langs.len() == 1 {
        langs[0].1 = 100;
    }

    let top_lang = langs[0].0;
    let top_pct = langs[0].1;
    let non_latin_script = !matches!(top_lang, "en" | "de" | "fr" | "es" | "pt");
    let reliable = top_pct >= 50 && (total >= 4 || (non_latin_script && total >= 2));

    json!({
        "isReliable": reliable,
        "languages": langs
            .into_iter()
            .map(|(language, percentage)| json!({ "language": language, "percentage": percentage }))
            .collect::<Vec<_>>(),
    })
}

fn load_optional_permissions(data_dir: &Path, id: &str) -> HashSet<String> {
    std::fs::read(ext_data_dir(data_dir).join(format!("{id}.permissions.json")))
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

fn save_optional_permissions(data_dir: &Path, id: &str, perms: &HashSet<String>) {
    let dir = ext_data_dir(data_dir);
    let _ = std::fs::create_dir_all(&dir);
    let mut list: Vec<&String> = perms.iter().collect();
    list.sort();
    if let Ok(bytes) = serde_json::to_vec(&list) {
        let _ = std::fs::write(dir.join(format!("{id}.permissions.json")), bytes);
    }
}

fn is_host_pattern(s: &str) -> bool {
    s == "<all_urls>" || s.contains("://")
}

fn origin_pattern_covered(declared: &str, requested: &str) -> bool {
    if declared == requested {
        return true;
    }
    if declared == "<all_urls>" {
        return requested == "<all_urls>"
            || requested.starts_with("*://")
            || requested.starts_with("http://")
            || requested.starts_with("https://")
            || requested.starts_with("file://")
            || requested.starts_with("ftp://");
    }
    if match_pattern(declared, requested) {
        return true;
    }
    let (Some(d_rest), Some(r_rest)) = (declared.strip_prefix("*://"), requested.strip_prefix("*://")) else {
        return false;
    };
    match_pattern(&format!("https://{d_rest}"), &format!("https://{r_rest}"))
}

fn manifest_declares_permission(manifest: &Value, perm: &str) -> bool {
    for key in ["optional_permissions", "permissions"] {
        if manifest[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|d| d == perm)
        {
            return true;
        }
    }
    false
}

fn manifest_declares_origin(manifest: &Value, origin: &str) -> bool {
    if !is_host_pattern(origin) {
        return false;
    }
    for key in ["optional_host_permissions", "host_permissions"] {
        if manifest[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|d| origin_pattern_covered(d, origin))
        {
            return true;
        }
    }
    for key in ["optional_permissions", "permissions"] {
        if manifest[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|d| is_host_pattern(d))
            .any(|d| origin_pattern_covered(d, origin))
        {
            return true;
        }
    }
    false
}

fn apply_granted_permissions(
    ext: &mut LoadedExt,
    data_dir: &Path,
    ext_id: &str,
    permissions: &[String],
    origins: &[String],
    emit_host: &mut dyn FnMut(HostCmd),
) {
    let mut added_perms = Vec::new();
    let mut added_origins = Vec::new();
    for p in permissions {
        if !UNSUPPORTED_APIS.contains(&p.as_str())
            && !ext.permissions.iter().any(|h| h == p)
            && ext.optional_granted.insert(p.clone())
        {
            added_perms.push(p.clone());
        }
    }
    for o in origins {
        if !ext.permissions.iter().any(|h| origin_pattern_covered(h, o))
            && ext.optional_granted.insert(o.clone())
        {
            added_origins.push(o.clone());
        }
    }
    if !added_perms.is_empty() || !added_origins.is_empty() {
        save_optional_permissions(data_dir, ext_id, &ext.optional_granted);
        emit_host(HostCmd::PermissionsChanged {
            ext_id: ext_id.into(),
            added: true,
            permissions: json!({ "permissions": added_perms, "origins": added_origins }),
        });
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
    let mut v = json!({
        "id": t.id, "index": t.index, "windowId": t.window_id,
        "active": t.active, "highlighted": t.active, "selected": t.active,
        "pinned": t.pinned, "url": t.url, "title": t.title,
        "status": if t.loading { "loading" } else { "complete" },
        "audible": t.audible, "mutedInfo": { "muted": t.muted },
        "lastAccessed": now_ms()
    });
    if !t.fav_icon_url.is_empty() {
        v["favIconUrl"] = Value::String(t.fav_icon_url.clone());
    }
    v
}

fn ext_management_info(ext: &LoadedExt) -> Value {
    let mut all: Vec<String> = ext.permissions.clone();
    for p in &ext.optional_granted {
        if !all.contains(p) {
            all.push(p.clone());
        }
    }
    let host_permissions: Vec<String> = all
        .iter()
        .filter(|p| p.contains("://") || *p == "<all_urls>")
        .cloned()
        .collect();
    let permissions: Vec<String> = all
        .into_iter()
        .filter(|p| !p.contains("://") && p != "<all_urls>")
        .collect();
    json!({
        "id": ext.id,
        "name": ext.manifest["name"].as_str().unwrap_or(&ext.id),
        "version": ext.manifest["version"].as_str().unwrap_or(""),
        "description": ext.manifest["description"].as_str().unwrap_or(""),
        "enabled": ext.on,
        "mayDisable": true,
        "installType": "normal",
        "type": "extension",
        "permissions": permissions,
        "hostPermissions": host_permissions,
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

fn dnr_matches(
    cond: &DnrCondition,
    url: &str,
    initiator: Option<&str>,
    resource_type: &str,
    tab_id: Option<u64>,
    method: &str,
    regex_cache: &mut DnrRegexCache,
) -> bool {
    if !cond.resource_types.is_empty() && !cond.resource_types.iter().any(|t| t.eq_ignore_ascii_case(resource_type)) {
        return false;
    }
    if cond.excluded_resource_types.iter().any(|t| t.eq_ignore_ascii_case(resource_type)) {
        return false;
    }
    let eff_tab_id = tab_id.map_or(-1, |t| t as i64);
    if !cond.tab_ids.is_empty() && !cond.tab_ids.contains(&eff_tab_id) {
        return false;
    }
    if cond.excluded_tab_ids.contains(&eff_tab_id) {
        return false;
    }
    if !cond.request_methods.is_empty() && !cond.request_methods.iter().any(|m| m.eq_ignore_ascii_case(method)) {
        return false;
    }
    if cond.excluded_request_methods.iter().any(|m| m.eq_ignore_ascii_case(method)) {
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
        match regex_cache.get_or_compile(rf, cond.case_sensitive) {
            Some(re) => {
                if !re.is_match(url) {
                    return false;
                }
            }
            None => return false,
        }
    }
    true
}

fn expand_dnr_regex_subst(subst: &str, m: &RegexMatch) -> String {
    let mut out = String::with_capacity(subst.len());
    let mut chars = subst.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(d @ '0'..='9') => {
                    let idx = (d as usize) - ('0' as usize);
                    if let Some(Some(cap)) = m.groups.get(idx) {
                        out.push_str(cap);
                    }
                }
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn apply_dnr_query_transform(existing: Option<&str>, qt: &DnrQueryTransform) -> Option<String> {
    let mut pairs: Vec<(String, Option<String>)> = existing
        .unwrap_or("")
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|seg| match seg.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (seg.to_string(), None),
        })
        .collect();
    if !qt.remove_params.is_empty() {
        pairs.retain(|(k, _)| {
            let decoded = percent_decode(k);
            !qt.remove_params.iter().any(|rm| k == rm || decoded == *rm)
        });
    }
    for kv in &qt.add_or_replace_params {
        let mut replaced = false;
        let encoded_val = encode_uri_component(&kv.value);
        for (k, v) in &mut pairs {
            if *k == kv.key || percent_decode(k) == kv.key {
                *v = Some(encoded_val.clone());
                replaced = true;
            }
        }
        if !replaced && !kv.replace_only {
            pairs.push((encode_uri_component(&kv.key), Some(encoded_val)));
        }
    }
    if pairs.is_empty() {
        return None;
    }
    Some(
        pairs
            .into_iter()
            .map(|(k, v)| match v {
                Some(val) => format!("{k}={val}"),
                None => k,
            })
            .collect::<Vec<_>>()
            .join("&"),
    )
}

fn apply_dnr_url_transform(url: &str, tr: &DnrUrlTransform) -> Option<String> {
    let parsed = ParsedUrl::parse(url)?;
    let mut scheme = parsed.scheme;
    let mut host = parsed.host;
    let mut port = parsed.port;
    let mut path = parsed.path;
    let mut query = parsed.query;
    let mut fragment = parsed.fragment;

    if let Some(s) = tr.scheme.as_deref().filter(|s| !s.is_empty()) {
        scheme = s.trim_end_matches(':').to_ascii_lowercase();
    }
    if let Some(h) = tr.host.as_deref().filter(|h| !h.is_empty()) {
        host = h.to_ascii_lowercase();
    }
    if let Some(p) = tr.port.as_deref() {
        if p.is_empty() {
            port = None;
        } else if let Ok(n) = p.parse::<u16>() {
            port = Some(n);
        }
    }
    if let Some(p) = tr.path.as_deref() {
        if p.is_empty() {
            path = "/".to_string();
        } else if p.starts_with('/') {
            path = p.to_string();
        } else {
            path = format!("/{p}");
        }
    }
    if let Some(q) = tr.query.as_deref() {
        let clean = q.strip_prefix('?').unwrap_or(q);
        query = (!clean.is_empty()).then(|| clean.to_string());
    } else if let Some(qt) = tr.query_transform.as_ref() {
        query = apply_dnr_query_transform(query.as_deref(), qt);
    }
    if let Some(f) = tr.fragment.as_deref() {
        let clean = f.strip_prefix('#').unwrap_or(f);
        fragment = (!clean.is_empty()).then(|| clean.to_string());
    }

    let mut out = String::new();
    out.push_str(&scheme);
    out.push_str("://");
    out.push_str(&host);
    if let Some(p) = port {
        let is_default = (scheme == "https" && p == 443) || (scheme == "http" && p == 80);
        if !is_default {
            out.push(':');
            out.push_str(&p.to_string());
        }
    }
    if !path.starts_with('/') && !host.is_empty() {
        out.push('/');
    }
    out.push_str(&path);
    if let Some(q) = query.as_deref() {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = fragment.as_deref() {
        out.push('#');
        out.push_str(f);
    }
    Some(out)
}

fn resolve_dnr_redirect(
    ext_id: &str,
    url: &str,
    cond: &DnrCondition,
    r: &DnrRedirect,
    regex_cache: &mut DnrRegexCache,
) -> Option<String> {
    if let Some(u) = r.url.as_ref() {
        return Some(u.clone());
    }
    if let Some(p) = r.extension_path.as_ref() {
        return Some(format!("chrome-extension://{ext_id}/{}", p.trim_start_matches('/')));
    }
    if let Some(subst) = r.regex_substitution.as_deref() {
        let rf = cond.regex_filter.as_deref()?;
        let re = regex_cache.get_or_compile(rf, cond.case_sensitive)?;
        return re.replace_with(url, false, |m| expand_dnr_regex_subst(subst, m)).ok();
    }
    if let Some(tr) = r.transform.as_ref() {
        return apply_dnr_url_transform(url, tr);
    }
    None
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
        let auth_end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let after = match after[..auth_end].rfind('@') {
            Some(at) => &after[at + 1..],
            None => after,
        };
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
    while fi < fb.len() || (end_anchor && ti < tb.len()) {
        if fi < fb.len() {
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
                continue;
            }
        }
        if let Some((sf, mut st)) = star {
            st += 1;
            if st > tb.len() {
                return false;
            }
            star = Some((sf, st));
            fi = sf;
            ti = st;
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
            r#"{"manifest_version":3,"name":"P2","version":"1.0","permissions":["storage","tabs","scripting"],"host_permissions":["<all_urls>"],"action":{"default_popup":"default.html"}}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[("ext_p2".into(), ext_dir, true, false)]);
        rt.update_tabs(vec![
            TabSnap { id: 1, index: 0, window_id: 1, active: true, pinned: false, url: "https://a.example/x".into(), title: "Alpha Docs".into(), fav_icon_url: String::new(), loading: false, audible: false, muted: true },
            TabSnap { id: 2, index: 1, window_id: 2, active: false, pinned: true, url: "https://b.example/y".into(), title: "Beta Home".into(), fav_icon_url: String::new(), loading: true, audible: true, muted: false },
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
        assert_eq!(matched_end[0].world, "USER_SCRIPT:");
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
            r#"{"manifest_version":3,"name":"Def","version":"1.0","host_permissions":["<all_urls>"],"action":{"default_popup":"p.html"}}"#,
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
        assert_eq!(rm_keys[1], None);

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

    #[test]
    fn inject_remove_css_key_parity_localization_and_missing_exec_file() {
        let tmp = std::env::temp_dir().join(format!("madify-css-parity-{}", std::process::id()));
        let ext_dir = tmp.join("ext_css");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(ext_dir.join("_locales/en")).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"CssExt","version":"1.0","default_locale":"en","permissions":["scripting"]}"#,
        ).unwrap();
        std::fs::write(
            ext_dir.join("_locales/en/messages.json"),
            r##"{"accent":{"message":"#ff0055"}}"##,
        ).unwrap();
        std::fs::write(ext_dir.join("theme.css"), "body { color: __MSG_accent__; }").unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[("ext_css".into(), ext_dir, true, false)]);

        let mut cmds = Vec::new();
        rt.handle_rpc("ext_css", "scripting.insertCSS", json!({"target":{"tabId":7},"files":["theme.css"]}), &mut |c| cmds.push(c)).unwrap();
        rt.handle_rpc("ext_css", "scripting.removeCSS", json!({"target":{"tabId":7},"files":["theme.css"]}), &mut |c| cmds.push(c)).unwrap();
        rt.handle_rpc("ext_css", "scripting.removeCSS", json!({"target":{"tabId":7},"files":["/theme.css"]}), &mut |c| cmds.push(c)).unwrap();
        rt.handle_rpc("ext_css", "scripting.removeCSS", json!({"target":{"tabId":7}}), &mut |c| cmds.push(c)).unwrap();
        rt.handle_rpc("ext_css", "scripting.removeCSS", json!({"target":{"tabId":7},"css":"","files":[]}), &mut |c| cmds.push(c)).unwrap();

        let (inj_css, inj_key) = cmds.iter().find_map(|c| match c {
            HostCmd::InjectCss { tab_id: 7, css, css_key, .. } => Some((css.as_str(), css_key.as_str())),
            _ => None,
        }).unwrap();
        assert!(inj_css.contains("#ff0055"));
        assert!(inj_key.starts_with("__inject_"));

        let rm_keys: Vec<Option<&str>> = cmds.iter().filter_map(|c| match c {
            HostCmd::RemoveCss { tab_id: 7, css_key, .. } => Some(css_key.as_deref()),
            _ => None,
        }).collect();
        assert_eq!(rm_keys, vec![Some(inj_key), Some(inj_key), None, None]);

        let mut err_cmds = Vec::new();
        let err = rt.handle_rpc("ext_css", "scripting.executeScript", json!({"target":{"tabId":7},"files":["missing.js"]}), &mut |c| err_cmds.push(c)).unwrap_err();
        assert_eq!(err, "file not found: missing.js");
        assert!(err_cmds.is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn web_accessible_resources_and_disabled_read_file() {
        let tmp = std::env::temp_dir().join(format!("madify-war-{}", std::process::id()));
        let mv2_dir = tmp.join("ext_mv2");
        let mv3_dir = tmp.join("ext_mv3");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(mv2_dir.join("icons")).unwrap();
        std::fs::create_dir_all(mv3_dir.join("inject")).unwrap();
        std::fs::write(
            mv2_dir.join("manifest.json"),
            r#"{"manifest_version":2,"name":"MV2","version":"1.0","web_accessible_resources":["icons/*.png","/pub.js"]}"#,
        ).unwrap();
        std::fs::write(mv2_dir.join("icons/a.png"), b"png").unwrap();
        std::fs::write(mv2_dir.join("secret.js"), "secret").unwrap();

        std::fs::write(
            mv3_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"MV3","version":"1.0","web_accessible_resources":[
                {"resources":["inject/*.js"],"matches":["https://allowed.example/*"]},
                {"resources":["shared.json"],"extension_ids":["friend_ext"]}
            ]}"#,
        ).unwrap();
        std::fs::write(mv3_dir.join("inject/a.js"), "ok").unwrap();
        std::fs::write(mv3_dir.join("secret.js"), "secret").unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[
            ("ext_mv2".into(), mv2_dir.clone(), true, false),
            ("ext_mv3".into(), mv3_dir.clone(), true, false),
        ]);

        assert!(rt.can_access_resource("ext_mv2", "icons/a.png", Some("https://any.example/p")));
        assert!(rt.can_access_resource("ext_mv2", "pub.js", Some("https://any.example/p")));
        assert!(!rt.can_access_resource("ext_mv2", "secret.js", Some("https://any.example/p")));
        assert!(rt.can_access_resource("ext_mv2", "secret.js", None));
        assert!(rt.can_access_resource("ext_mv2", "secret.js", Some("chrome-extension://ext_mv2/popup.html")));

        assert!(rt.can_access_resource("ext_mv3", "inject/a.js", Some("https://allowed.example/page")));
        assert!(!rt.can_access_resource("ext_mv3", "inject/a.js", Some("https://denied.example/page")));
        assert!(!rt.can_access_resource("ext_mv3", "inject/a.js", Some("chrome-extension://other/bg.js")));
        assert!(rt.can_access_resource("ext_mv3", "shared.json", Some("chrome-extension://friend_ext/bg.js")));
        assert!(!rt.can_access_resource("ext_mv3", "shared.json", Some("chrome-extension://stranger/bg.js")));
        assert!(!rt.can_access_resource("ext_mv3", "shared.json", Some("https://allowed.example/")));
        assert!(rt.can_access_resource("ext_mv3", "secret.js", Some("chrome-extension://ext_mv3/opt.html")));
        assert!(rt.read_file("ext_mv3", "secret.js").is_some());

        rt.sync(&[
            ("ext_mv2".into(), mv2_dir, true, false),
            ("ext_mv3".into(), mv3_dir, false, false),
        ]);
        assert!(rt.read_file("ext_mv3", "secret.js").is_none());
        assert!(!rt.can_access_resource("ext_mv3", "secret.js", None));
        assert!(!rt.can_access_resource("ext_mv3", "inject/a.js", Some("https://allowed.example/page")));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dnr_upgrade_transform_regex_subst_conditions_and_persisted_rulesets() {
        let tmp = std::env::temp_dir().join(format!("madify-dnr-adv-{}", std::process::id()));
        let ext_dir = tmp.join("ext_dnr");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"DNRAdv","version":"1.0","permissions":["declarativeNetRequest"],
                "declarative_net_request":{"rule_resources":[
                    {"id":"r_on","enabled":true,"path":"r_on.json"},
                    {"id":"r_off","enabled":false,"path":"r_off.json"}
                ]}}"#,
        ).unwrap();
        std::fs::write(
            ext_dir.join("r_on.json"),
            r##"[
                {"id":1,"action":{"type":"upgradeScheme"},"condition":{"urlFilter":"||plain.example^"}},
                {"id":2,"action":{"type":"redirect","redirect":{"transform":{
                    "scheme":"https","host":"clean.example","port":"","path":"/v2/search",
                    "queryTransform":{"removeParams":["utm"],"addOrReplaceParams":[{"key":"lang","value":"vi"},{"key":"p","value":"2"},{"key":"skip","value":"1","replaceOnly":true}]},
                    "fragment":"#top"
                }}},"condition":{"urlFilter":"||dirty.example^"}},
                {"id":3,"action":{"type":"redirect","redirect":{"regexSubstitution":"https://new.example/\\2/\\1"}},"condition":{"regexFilter":"^https://old\\.example/(foo|bar)/(\\d+)"}},
                {"id":4,"action":{"type":"block"},"condition":{"urlFilter":"||tabonly.example^","tabIds":[10],"excludedTabIds":[11],"requestMethods":["post"],"excludedRequestMethods":["get"]}}
            ]"##,
        ).unwrap();
        std::fs::write(
            ext_dir.join("r_off.json"),
            r#"[{"id":100,"action":{"type":"block"},"condition":{"urlFilter":"||offrule.example^"}}]"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[("ext_dnr".into(), ext_dir.clone(), true, false)]);

        assert_eq!(
            rt.evaluate_dnr("http://plain.example/a?x=1", None, "main_frame").verdict,
            DnrVerdict::Redirect("https://plain.example/a?x=1".into())
        );
        assert_eq!(
            rt.evaluate_dnr("https://plain.example/a?x=1", None, "main_frame").verdict,
            DnrVerdict::None
        );
        assert_eq!(
            rt.evaluate_dnr("http://dirty.example:8080/old?q=rust&utm=ad&lang=en#old", None, "main_frame").verdict,
            DnrVerdict::Redirect("https://clean.example/v2/search?q=rust&lang=vi&p=2#top".into())
        );
        assert_eq!(
            rt.evaluate_dnr("https://old.example/foo/42?keep=1", None, "main_frame").verdict,
            DnrVerdict::Redirect("https://new.example/42/foo?keep=1".into())
        );
        assert_eq!(
            rt.evaluate_dnr_ext("https://tabonly.example/api", None, "xmlhttprequest", Some(10), "POST").verdict,
            DnrVerdict::Block
        );
        assert_eq!(
            rt.evaluate_dnr_ext("https://tabonly.example/api", None, "xmlhttprequest", Some(10), "GET").verdict,
            DnrVerdict::None
        );
        assert_eq!(
            rt.evaluate_dnr_ext("https://tabonly.example/api", None, "xmlhttprequest", Some(12), "POST").verdict,
            DnrVerdict::None
        );

        let ok_re = rt.handle_rpc("ext_dnr", "declarativeNetRequest.isRegexSupported", json!({"regex":"^https://a\\.b/(\\d+)$"}), &mut |_| {}).unwrap();
        assert_eq!(ok_re["isSupported"], true);
        let bad_re = rt.handle_rpc("ext_dnr", "declarativeNetRequest.isRegexSupported", json!({"regex":"[unclosed"}), &mut |_| {}).unwrap();
        assert_eq!(bad_re["isSupported"], false);
        assert_eq!(bad_re["reason"], "syntaxError");

        assert_eq!(rt.evaluate_dnr("https://offrule.example/x", None, "script").verdict, DnrVerdict::None);
        rt.handle_rpc("ext_dnr", "declarativeNetRequest.updateEnabledRulesets", json!({"disableRulesetIds":["r_on"],"enableRulesetIds":["r_off"]}), &mut |_| {}).unwrap();

        let rt2 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt2.sync(&[("ext_dnr".into(), ext_dir.clone(), true, false)]);
        assert_eq!(rt2.handle_rpc("ext_dnr", "declarativeNetRequest.getEnabledRulesets", json!({}), &mut |_| {}).unwrap(), json!(["r_off"]));
        assert_eq!(rt2.evaluate_dnr("https://offrule.example/x", None, "script").verdict, DnrVerdict::Block);
        assert_eq!(rt2.evaluate_dnr("http://plain.example/a", None, "main_frame").verdict, DnrVerdict::None);

        rt2.handle_rpc("ext_dnr", "declarativeNetRequest.updateEnabledRulesets", json!({"disableRulesetIds":["r_off"]}), &mut |_| {}).unwrap();
        let rt3 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt3.sync(&[("ext_dnr".into(), ext_dir, true, false)]);
        assert_eq!(rt3.handle_rpc("ext_dnr", "declarativeNetRequest.getEnabledRulesets", json!({}), &mut |_| {}).unwrap(), json!([]));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn user_script_world_id_and_sorted_script_order() {
        let tmp = std::env::temp_dir().join(format!("madify-us-wid-{}", std::process::id()));
        let ext_a = tmp.join("ext_a");
        let ext_b = tmp.join("ext_b");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_a).unwrap();
        std::fs::create_dir_all(&ext_b).unwrap();
        std::fs::write(ext_a.join("manifest.json"), r#"{"manifest_version":3,"name":"A","version":"1.0"}"#).unwrap();
        std::fs::write(
            ext_b.join("manifest.json"),
            r#"{"manifest_version":3,"name":"B","version":"1.0","content_scripts":[{"matches":["https://example.com/*"],"js":["b.js"],"run_at":"document_end"}]}"#,
        ).unwrap();
        std::fs::write(ext_b.join("b.js"), "window.b = 1;").unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[
            ("ext_b".into(), ext_b, true, false),
            ("ext_a".into(), ext_a, true, false),
        ]);
        rt.handle_rpc(
            "ext_a",
            "userScripts.register",
            json!([
                {"id":"d","matches":["https://example.com/*"],"runAt":"document_end","js":[{"code":"def();"}]},
                {"id":"c","matches":["https://example.com/*"],"runAt":"document_end","worldId":"custom","js":[{"code":"cus();"}]}
            ]),
            &mut |_| {},
        ).unwrap();

        let matched = rt.scripts_for_url("https://example.com/p", "document_end");
        assert_eq!(matched.len(), 3);
        assert_eq!(matched[0].ext_id, "ext_a");
        assert_eq!(matched[0].world, "USER_SCRIPT:");
        assert_eq!(matched[0].js, vec!["def();"]);
        assert_eq!(matched[1].ext_id, "ext_a");
        assert_eq!(matched[1].world, "USER_SCRIPT:custom");
        assert_eq!(matched[1].js, vec!["cus();"]);
        assert_eq!(matched[2].ext_id, "ext_b");
        assert_eq!(matched[2].world, "ISOLATED");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mv3_madify_latar_unwrap_and_mv2_bg_page_skips_ekstensi_shim() {
        let tmp = std::env::temp_dir().join(format!("madify-unwrap-{}", std::process::id()));
        let ext_classic = tmp.join("ext_classic");
        let ext_mod = tmp.join("ext_mod");
        let ext_miss = tmp.join("ext_miss");
        let ext_mv2 = tmp.join("ext_mv2");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(ext_classic.join("js")).unwrap();
        std::fs::create_dir_all(&ext_mod).unwrap();
        std::fs::create_dir_all(&ext_miss).unwrap();
        std::fs::create_dir_all(ext_mv2.join("bg/sub")).unwrap();

        std::fs::write(
            ext_classic.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Classic","version":"1.0","background":{"service_worker":"js/madify-latar.js"}}"#,
        ).unwrap();
        std::fs::write(ext_classic.join("js/madify-latar.js"), "importScripts(\"/madify-ekstensi.js\", \"./real.js\");\n").unwrap();
        std::fs::write(ext_classic.join("js/real.js"), "console.log('ok');").unwrap();

        std::fs::write(
            ext_mod.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Mod","version":"1.0","background":{"service_worker":"madify-latar.js","type":"module"}}"#,
        ).unwrap();
        std::fs::write(ext_mod.join("madify-latar.js"), "import \"/madify-ekstensi.js\";\nimport \"./my%20sw%231.js\";\n").unwrap();
        std::fs::write(ext_mod.join("my sw#1.js"), "export {};").unwrap();

        std::fs::write(
            ext_miss.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Miss","version":"1.0","background":{"service_worker":"madify-latar.js"}}"#,
        ).unwrap();
        std::fs::write(ext_miss.join("madify-latar.js"), "importScripts(\"/madify-ekstensi.js\", \"./ghost.js\");\n").unwrap();

        std::fs::write(
            ext_mv2.join("manifest.json"),
            r#"{"manifest_version":2,"name":"MV2","version":"1.0","background":{"page":"bg/index.html"}}"#,
        ).unwrap();
        std::fs::write(
            ext_mv2.join("bg/index.html"),
            r#"<!doctype html><html><head><script src="/madify-ekstensi.js"></script><script src="sub/main.js"></script></head></html>"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        let (_, _, failed) = rt.sync(&[
            ("ext_classic".into(), ext_classic, true, false),
            ("ext_mod".into(), ext_mod, true, false),
            ("ext_miss".into(), ext_miss, true, false),
            ("ext_mv2".into(), ext_mv2, true, false),
        ]);
        assert!(failed.is_empty());
        assert_eq!(rt.bg_entry_scripts("ext_classic"), vec!["js/real.js"]);
        assert_eq!(rt.meta("ext_classic").unwrap().manifest["background"]["service_worker"], "js/real.js");
        assert_eq!(rt.bg_entry_scripts("ext_mod"), vec!["my sw#1.js"]);
        assert_eq!(rt.meta("ext_mod").unwrap().manifest["background"]["service_worker"], "my sw#1.js");
        assert_eq!(rt.bg_entry_scripts("ext_miss"), vec!["madify-latar.js"]);
        assert_eq!(rt.bg_entry_scripts("ext_mv2"), vec!["bg/sub/main.js"]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn web_request_listener_registry_matching_and_removal() {
        let tmp = std::env::temp_dir().join(format!("madify-wr-{}", std::process::id()));
        let ext_a = tmp.join("ext_a");
        let ext_b = tmp.join("ext_b");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_a).unwrap();
        std::fs::create_dir_all(&ext_b).unwrap();
        std::fs::write(ext_a.join("manifest.json"), r#"{"manifest_version":3,"name":"A","version":"1.0"}"#).unwrap();
        std::fs::write(ext_b.join("manifest.json"), r#"{"manifest_version":3,"name":"B","version":"1.0"}"#).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[
            ("ext_b".into(), ext_b.clone(), true, false),
            ("ext_a".into(), ext_a.clone(), true, false),
        ]);
        assert!(!rt.has_web_request_listeners("onBeforeRequest"));

        rt.add_web_request_listener("ext_b", "onBeforeRequest", vec!["https://api.example/*".into()], vec!["xmlhttprequest".into()], Some(5));
        rt.add_web_request_listener("ext_a", "onBeforeRequest", vec!["<all_urls>".into()], vec![], None);
        rt.add_web_request_listener("ext_a", "onBeforeRequest", vec!["https://api.example/*".into()], vec![], None);
        assert!(rt.has_web_request_listeners("onBeforeRequest"));

        assert_eq!(rt.matching_web_request_exts("onBeforeRequest", "https://api.example/v1", "xmlhttprequest", Some(5)), vec!["ext_a", "ext_b"]);
        assert_eq!(rt.matching_web_request_exts("onBeforeRequest", "https://api.example/v1", "script", Some(5)), vec!["ext_a"]);
        assert_eq!(rt.matching_web_request_exts("onBeforeRequest", "https://api.example/v1", "xmlhttprequest", Some(9)), vec!["ext_a"]);

        rt.sync(&[
            ("ext_b".into(), ext_b, true, false),
            ("ext_a".into(), ext_a, false, false),
        ]);
        assert_eq!(rt.matching_web_request_exts("onBeforeRequest", "https://api.example/v1", "xmlhttprequest", Some(5)), vec!["ext_b"]);

        rt.remove_web_request_listeners("ext_b", "onBeforeRequest");
        assert!(!rt.has_web_request_listeners("onBeforeRequest"));
        assert!(rt.matching_web_request_exts("onBeforeRequest", "https://api.example/v1", "xmlhttprequest", Some(5)).is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn new_action_runtime_tabs_windows_permissions_and_cookies_rpcs() {
        let tmp = std::env::temp_dir().join(format!("madify-rpcs-w1c-{}", std::process::id()));
        let ext_dir = tmp.join("ext_w1c");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"W1C","version":"1.0","optional_permissions":["bookmarks"],"optional_host_permissions":["https://*.example.com/*"],"action":{"default_title":"DefTitle"}}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "vi-VN", CookieJar::new(None));
        rt.sync(&[("ext_w1c".into(), ext_dir.clone(), true, false)]);
        rt.update_tabs(vec![TabSnap { id: 3, index: 0, window_id: 1, active: true, url: "https://ex.com/".into(), ..TabSnap::default() }]);
        assert_eq!(rt.tab_json_by_id(3).unwrap()["id"], 3);
        assert!(rt.tab_json_by_id(999).is_none());

        let mut cmds = Vec::new();
        assert_eq!(rt.title_for("ext_w1c", None).as_deref(), Some("DefTitle"));
        rt.handle_rpc("ext_w1c", "action.setTitle", json!({"tabId":3,"title":"TabTitle"}), &mut |c| cmds.push(c)).unwrap();
        assert_eq!(rt.title_for("ext_w1c", Some(3)).as_deref(), Some("TabTitle"));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::ActionUpdated)));

        assert_eq!(rt.handle_rpc("ext_w1c", "action.isEnabled", json!({}), &mut |_| {}).unwrap(), json!(true));
        rt.handle_rpc("ext_w1c", "action.disable", json!({"tabId":3}), &mut |_| {}).unwrap();
        assert_eq!(rt.handle_rpc("ext_w1c", "action.isEnabled", json!({"tabId":3}), &mut |_| {}).unwrap(), json!(false));
        assert_eq!(rt.handle_rpc("ext_w1c", "action.isEnabled", json!({}), &mut |_| {}).unwrap(), json!(true));
        rt.handle_rpc("ext_w1c", "action.disable", json!({}), &mut |_| {}).unwrap();
        assert_eq!(rt.handle_rpc("ext_w1c", "action.isEnabled", json!({}), &mut |_| {}).unwrap(), json!(false));
        rt.handle_rpc("ext_w1c", "action.enable", json!({"tabId":3}), &mut |_| {}).unwrap();
        assert_eq!(rt.handle_rpc("ext_w1c", "action.isEnabled", json!({"tabId":3}), &mut |_| {}).unwrap(), json!(true));
        rt.clear_tab_action_state(3);
        assert_eq!(rt.handle_rpc("ext_w1c", "action.isEnabled", json!({"tabId":3}), &mut |_| {}).unwrap(), json!(false));
        rt.handle_rpc("ext_w1c", "action.openPopup", json!({}), &mut |c| cmds.push(c)).unwrap();
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::OpenPopup { ext_id } if ext_id == "ext_w1c")));

        let plat = rt.handle_rpc("ext_w1c", "runtime.getPlatformInfo", json!({}), &mut |_| {}).unwrap();
        assert_eq!(plat, json!({"os":"win","arch":"x86-64","nacl_arch":"x86-64"}));
        rt.handle_rpc("ext_w1c", "runtime.reload", json!({}), &mut |c| cmds.push(c)).unwrap();
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::ReloadExt { ext_id } if ext_id == "ext_w1c")));

        rt.handle_rpc("ext_w1c", "tabs.create", json!({"url":"options.html"}), &mut |c| cmds.push(c)).unwrap();
        rt.handle_rpc("ext_w1c", "tabs.update", json!({"tabId":3,"url":"./panel.html"}), &mut |c| cmds.push(c)).unwrap();
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::TabCreate { url, .. } if url == "chrome-extension://ext_w1c/options.html")));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::TabUpdate { url: Some(u), .. } if u == "chrome-extension://ext_w1c/panel.html")));

        assert_eq!(rt.handle_rpc_with_reply("ext_w1c", "windows.create", json!({"url":["options.html","https://ex.com/"],"incognito":true}), None, 21, &mut |c| cmds.push(c)).unwrap(), None);
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::WindowCreate { urls, incognito: true, reply_id: 21 } if urls == &vec!["chrome-extension://ext_w1c/options.html".to_string(), "https://ex.com/".to_string()])));

        assert_eq!(rt.handle_rpc_with_reply("ext_w1c", "tabs.duplicate", json!({"tabId":3}), None, 22, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc_with_reply("ext_w1c", "tabs.move", json!({"tabId":3,"index":2}), None, 23, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc_with_reply("ext_w1c", "tabs.discard", json!({"tabId":3}), None, 24, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc_with_reply("ext_w1c", "tabs.getZoom", json!({"tabId":3}), None, 25, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc_with_reply("ext_w1c", "tabs.setZoom", json!({"tabId":3,"zoomFactor":1.5}), None, 26, &mut |c| cmds.push(c)).unwrap(), None);
        assert_eq!(rt.handle_rpc("ext_w1c", "tabs.detectLanguage", json!({}), &mut |_| {}).unwrap(), "vi");
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::TabDuplicate { tab_id: 3, reply_id: 22 })));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::TabMove { tab_id: 3, index: 2, reply_id: 23 })));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::TabDiscard { tab_id: Some(3), reply_id: 24 })));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::TabGetZoom { tab_id: Some(3), reply_id: 25 })));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::TabSetZoom { tab_id: Some(3), zoom, reply_id: 26 } if (*zoom - 1.5).abs() < 1e-9)));

        rt.handle_rpc("ext_w1c", "permissions.request", json!({"permissions":["bookmarks"],"origins":["https://*.example.com/*"]}), &mut |c| cmds.push(c)).unwrap();
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::PermissionsChanged { ext_id, added: true, .. } if ext_id == "ext_w1c")));
        assert_eq!(rt.handle_rpc("ext_w1c", "permissions.contains", json!({"permissions":["bookmarks"],"origins":["https://app.example.com/page"]}), &mut |_| {}).unwrap(), json!(true));
        let rt2 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt2.sync(&[("ext_w1c".into(), ext_dir, true, false)]);
        assert_eq!(rt2.handle_rpc("ext_w1c", "permissions.contains", json!({"permissions":["bookmarks"],"origins":["https://app.example.com/page"]}), &mut |_| {}).unwrap(), json!(true));
        let mut rm_cmds = Vec::new();
        rt2.handle_rpc("ext_w1c", "permissions.remove", json!({"origins":["https://*.example.com/*"]}), &mut |c| rm_cmds.push(c)).unwrap();
        assert!(rm_cmds.iter().any(|c| matches!(c, HostCmd::PermissionsChanged { added: false, .. })));
        assert_eq!(rt2.handle_rpc("ext_w1c", "permissions.contains", json!({"origins":["https://app.example.com/page"]}), &mut |_| {}).unwrap(), json!(false));

        let c_set = rt.handle_rpc("ext_w1c", "cookies.set", json!({"url":"https://example.com","name":"sid","value":"v1"}), &mut |_| {}).unwrap();
        assert_eq!(c_set["name"], "sid");
        assert_eq!(c_set["value"], "v1");
        assert_eq!(c_set["domain"], "example.com");
        assert_eq!(c_set["storeId"], "0");
        let c_rm = rt.handle_rpc("ext_w1c", "cookies.remove", json!({"url":"https://example.com","name":"sid"}), &mut |_| {}).unwrap();
        assert_eq!(c_rm, json!({"url":"https://example.com","name":"sid","storeId":"0"}));
        let c_rm2 = rt.handle_rpc("ext_w1c", "cookies.remove", json!({"url":"https://example.com","name":"sid"}), &mut |_| {}).unwrap();
        assert_eq!(c_rm2, Value::Null);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn manifest_commands_parsing_get_all_and_match_command() {
        let tmp = std::env::temp_dir().join(format!("madify-cmd-ext-{}", std::process::id()));
        let ext_a = tmp.join("ext_a");
        let ext_b = tmp.join("ext_b");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_a).unwrap();
        std::fs::create_dir_all(&ext_b).unwrap();
        std::fs::write(
            ext_a.join("manifest.json"),
            r#"{"manifest_version":3,"name":"CmdA","version":"1.0","commands":{
                "toggle-panel":{"suggested_key":{"default":"Ctrl+Shift+Y","windows":"Alt+Shift+U"},"description":"Toggle panel"},
                "media-next":{"suggested_key":{"default":"MediaNextTrack"},"description":"Next track"},
                "no-key":{"description":"Unbound command"},
                "fn-key":{"suggested_key":{"default":"Ctrl+F12"},"description":"Open tools"},
                "nav-key":{"suggested_key":{"default":"Command+Alt+PageUp"},"description":"Jump up"}
            }}"#,
        ).unwrap();
        std::fs::write(
            ext_b.join("manifest.json"),
            r#"{"manifest_version":3,"name":"CmdB","version":"1.0","commands":{
                "shared-key":{"suggested_key":{"default":"Alt+Shift+U"},"description":"Shared shortcut"},
                "punct-key":{"suggested_key":{"default":"Ctrl+Comma"},"description":"Comma key"},
                "arrow-key":{"suggested_key":{"default":"Alt+Up"},"description":"Arrow up"}
            }}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[
            ("ext_b".into(), ext_b.clone(), true, false),
            ("ext_a".into(), ext_a.clone(), true, false),
        ]);

        let all_a = rt.handle_rpc("ext_a", "commands.getAll", json!({}), &mut |_| {}).unwrap();
        let arr_a = all_a.as_array().unwrap();
        assert_eq!(arr_a.len(), 5);
        let toggle = arr_a.iter().find(|c| c["name"] == "toggle-panel").unwrap();
        assert_eq!(toggle["description"], "Toggle panel");
        assert_eq!(toggle["shortcut"], "Alt+Shift+U");
        let no_key = arr_a.iter().find(|c| c["name"] == "no-key").unwrap();
        assert_eq!(no_key["shortcut"], "");

        assert_eq!(
            rt.match_command(false, true, true, b'U' as u32),
            vec![("ext_a".into(), "toggle-panel".into()), ("ext_b".into(), "shared-key".into())]
        );
        assert!(rt.match_command(true, false, true, b'Y' as u32).is_empty());
        assert_eq!(
            rt.match_command(false, false, false, VK_MEDIA_NEXT_TRACK.0 as u32),
            vec![("ext_a".into(), "media-next".into())]
        );
        assert_eq!(
            rt.match_command(true, false, false, VK_F1.0 as u32 + 11),
            vec![("ext_a".into(), "fn-key".into())]
        );
        assert_eq!(
            rt.match_command(true, true, false, VK_PRIOR.0 as u32),
            vec![("ext_a".into(), "nav-key".into())]
        );
        assert_eq!(
            rt.match_command(true, false, false, VK_OEM_COMMA.0 as u32),
            vec![("ext_b".into(), "punct-key".into())]
        );
        assert_eq!(
            rt.match_command(false, true, false, VK_UP.0 as u32),
            vec![("ext_b".into(), "arrow-key".into())]
        );
        assert!(rt.match_command(false, false, false, 0).is_empty());

        rt.sync(&[
            ("ext_b".into(), ext_b, true, false),
            ("ext_a".into(), ext_a, false, false),
        ]);
        assert_eq!(
            rt.match_command(false, true, true, b'U' as u32),
            vec![("ext_b".into(), "shared-key".into())]
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn persisted_on_installed_startup_and_update_events() {
        let tmp = std::env::temp_dir().join(format!("madify-ver-ext-{}", std::process::id()));
        let ext_dir = tmp.join("ext_v");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Ver","version":"1.0.0"}"#,
        ).unwrap();

        let rt1 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        let ev1 = rt1.sync_with_events(vec![("ext_v".into(), ext_dir.clone(), true, false)]);
        assert_eq!(ev1, vec![("ext_v".into(), "install".into(), None)]);
        assert!(tmp.join("ekstensi_data/_installed_versions.json").is_file());

        let ev_repeat = rt1.sync_with_events(vec![("ext_v".into(), ext_dir.clone(), true, false)]);
        assert!(ev_repeat.is_empty());

        let rel_same = rt1.reload_ext_with_event("ext_v".into(), &ext_dir, true, false);
        assert_eq!(rel_same, Some(("startup".into(), None)));
        assert_eq!(rt1.reload_ext_with_event("ext_v".into(), &ext_dir, false, false), None);

        let rt2 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        let ev2 = rt2.sync_with_events(vec![("ext_v".into(), ext_dir.clone(), true, false)]);
        assert_eq!(ev2, vec![("ext_v".into(), "startup".into(), None)]);

        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Ver","version":"2.0.0"}"#,
        ).unwrap();
        let rel_upd = rt2.reload_ext_with_event("ext_v".into(), &ext_dir, true, false);
        assert_eq!(rel_upd, Some(("update".into(), Some("1.0.0".into()))));

        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Ver","version":"2.1.0"}"#,
        ).unwrap();
        let rt3 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        let ev3 = rt3.sync_with_events(vec![("ext_v".into(), ext_dir.clone(), true, false)]);
        assert_eq!(ev3, vec![("ext_v".into(), "update".into(), Some("2.0.0".into()))]);

        let ev_gone = rt3.sync_with_events(vec![("ext_v".into(), ext_dir.clone(), false, true)]);
        assert!(ev_gone.is_empty());
        let rt4 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        let ev_reinstall = rt4.sync_with_events(vec![("ext_v".into(), ext_dir.clone(), true, false)]);
        assert_eq!(ev_reinstall, vec![("ext_v".into(), "install".into(), None)]);

        let rt_empty = ExtRuntime::new(PathBuf::new(), "en", CookieJar::new(None));
        let ev_mem = rt_empty.sync_with_events(vec![("ext_v".into(), ext_dir, true, false)]);
        assert_eq!(ev_mem, vec![("ext_v".into(), "install".into(), None)]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn bg_load_spec_mv2_page_inline_external_module_and_mv3_sw() {
        let tmp = std::env::temp_dir().join(format!("madify-bgspec-{}", std::process::id()));
        let ext_page = tmp.join("ext_page");
        let ext_scripts = tmp.join("ext_scripts");
        let ext_sw = tmp.join("ext_sw");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(ext_page.join("bg/js")).unwrap();
        std::fs::create_dir_all(&ext_scripts).unwrap();
        std::fs::create_dir_all(&ext_sw).unwrap();

        std::fs::write(
            ext_page.join("manifest.json"),
            r#"{"manifest_version":2,"name":"BgPage","version":"1.0","background":{"page":"bg/background.html"}}"#,
        ).unwrap();
        let bg_html = r#"<!doctype html><html><head>
            <script src="/madify-ekstensi.js"></script>
            <script src="js/first.js?v=1"></script>
            <script>window.seq = ['inline1'];</script>
            <script type="module" src="./js/mod.mjs"></script>
            <script type="module">import './x.mjs';</script>
            <script type="application/json">{"skip":true}</script>
            <script src="https://cdn.example/remote.js"></script>
            <script src="chrome-extension://ext_page/bg/js/abs.js"></script>
        </head><body></body></html>"#;
        std::fs::write(ext_page.join("bg/background.html"), bg_html).unwrap();
        std::fs::write(ext_page.join("bg/js/first.js"), "var a = 1;").unwrap();
        std::fs::write(ext_page.join("bg/js/mod.mjs"), "export const m = 2;").unwrap();
        std::fs::write(ext_page.join("bg/js/abs.js"), "var z = 9;").unwrap();

        std::fs::write(
            ext_scripts.join("manifest.json"),
            r#"{"manifest_version":2,"name":"BgScripts","version":"1.0","background":{"scripts":["/madify-ekstensi.js","a.js","b.js"]}}"#,
        ).unwrap();
        std::fs::write(ext_scripts.join("a.js"), "var s1 = 1;").unwrap();
        std::fs::write(ext_scripts.join("b.js"), "var s2 = 2;").unwrap();

        std::fs::write(
            ext_sw.join("manifest.json"),
            r#"{"manifest_version":3,"name":"BgSw","version":"1.0","background":{"service_worker":"madify-latar.js","type":"module"}}"#,
        ).unwrap();
        std::fs::write(ext_sw.join("madify-latar.js"), "import \"/madify-ekstensi.js\";\nimport \"./real_sw.js\";\n").unwrap();
        std::fs::write(ext_sw.join("real_sw.js"), "export const sw = true;").unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[
            ("ext_page".into(), ext_page, true, false),
            ("ext_scripts".into(), ext_scripts, true, false),
            ("ext_sw".into(), ext_sw, true, false),
        ]);

        let spec_page = rt.bg_load_spec("ext_page").unwrap();
        assert!(!spec_page.is_sw);
        let (html_out, page_url) = spec_page.page_html.unwrap();
        assert_eq!(html_out, bg_html);
        assert_eq!(page_url, "chrome-extension://ext_page/bg/background.html");
        assert_eq!(spec_page.entries.len(), 5);
        assert_eq!(spec_page.entries[0].url, "chrome-extension://ext_page/bg/js/first.js");
        assert_eq!(spec_page.entries[0].code, "var a = 1;");
        assert!(!spec_page.entries[0].is_module);
        assert_eq!(spec_page.entries[1].url, "chrome-extension://ext_page/bg/background.html");
        assert_eq!(spec_page.entries[1].code, "window.seq = ['inline1'];");
        assert!(!spec_page.entries[1].is_module);
        assert_eq!(spec_page.entries[2].url, "chrome-extension://ext_page/bg/js/mod.mjs");
        assert_eq!(spec_page.entries[2].code, "export const m = 2;");
        assert!(spec_page.entries[2].is_module);
        assert_eq!(spec_page.entries[3].url, "chrome-extension://ext_page/bg/background.html");
        assert_eq!(spec_page.entries[3].code, "import './x.mjs';");
        assert!(spec_page.entries[3].is_module);
        assert_eq!(spec_page.entries[4].url, "chrome-extension://ext_page/bg/js/abs.js");
        assert_eq!(spec_page.entries[4].code, "var z = 9;");
        assert!(!spec_page.entries[4].is_module);

        let spec_scripts = rt.bg_load_spec("ext_scripts").unwrap();
        assert!(!spec_scripts.is_sw);
        assert!(spec_scripts.page_html.is_none());
        assert_eq!(spec_scripts.entries.len(), 2);
        assert_eq!(spec_scripts.entries[0].url, "chrome-extension://ext_scripts/a.js");
        assert_eq!(spec_scripts.entries[1].url, "chrome-extension://ext_scripts/b.js");

        let spec_sw = rt.bg_load_spec("ext_sw").unwrap();
        assert!(spec_sw.is_sw);
        assert!(spec_sw.page_html.is_none());
        assert_eq!(spec_sw.entries.len(), 1);
        assert_eq!(spec_sw.entries[0].url, "chrome-extension://ext_sw/real_sw.js");
        assert_eq!(spec_sw.entries[0].code, "export const sw = true;");
        assert!(spec_sw.entries[0].is_module);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dnr_allow_all_requests_modify_headers_suppression_matched_rules_and_test_outcome() {
        let tmp = std::env::temp_dir().join(format!("madify-dnr-p3-{}", std::process::id()));
        let ext_a = tmp.join("ext_a");
        let ext_b = tmp.join("ext_b");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_a).unwrap();
        std::fs::create_dir_all(&ext_b).unwrap();
        std::fs::write(
            ext_a.join("manifest.json"),
            r#"{"manifest_version":3,"name":"DnrA","version":"1.0","permissions":["declarativeNetRequest"],
                "declarative_net_request":{"rule_resources":[{"id":"static1","enabled":true,"path":"rules.json"}]}}"#,
        ).unwrap();
        std::fs::write(
            ext_a.join("rules.json"),
            r#"[
                {"id":1,"priority":5,"action":{"type":"allowAllRequests"},"condition":{"urlFilter":"||trusted.example^","resourceTypes":["main_frame"]}},
                {"id":2,"priority":5,"action":{"type":"block"},"condition":{"urlFilter":"||ads.example^","resourceTypes":["script"]}},
                {"id":3,"priority":10,"action":{"type":"block"},"condition":{"urlFilter":"||malware.example^","resourceTypes":["script"]}},
                {"id":4,"priority":5,"action":{"type":"allow"},"condition":{"urlFilter":"||api.example^"}},
                {"id":5,"priority":2,"action":{"type":"modifyHeaders","requestHeaders":[{"header":"X-Low","operation":"set","value":"0"}]},"condition":{"urlFilter":"||api.example^"}},
                {"id":6,"priority":5,"action":{"type":"modifyHeaders","requestHeaders":[{"header":"X-Eq","operation":"set","value":"1"}]},"condition":{"urlFilter":"||api.example^"}},
                {"id":7,"priority":8,"action":{"type":"modifyHeaders","responseHeaders":[{"header":"X-High","operation":"set","value":"2"}]},"condition":{"urlFilter":"||api.example^"}}
            ]"#,
        ).unwrap();
        std::fs::write(
            ext_b.join("manifest.json"),
            r#"{"manifest_version":3,"name":"DnrB","version":"1.0","permissions":["declarativeNetRequest"]}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[
            ("ext_a".into(), ext_a, true, false),
            ("ext_b".into(), ext_b, true, false),
        ]);

        assert_eq!(
            rt.evaluate_dnr_ext("https://trusted.example/", None, "main_frame", Some(7), "GET").verdict,
            DnrVerdict::Allow
        );
        assert_eq!(
            rt.evaluate_dnr_ext("https://ads.example/a.js", Some("https://trusted.example/"), "script", Some(7), "GET").verdict,
            DnrVerdict::Allow
        );
        assert_eq!(
            rt.evaluate_dnr_ext("https://malware.example/m.js", Some("https://trusted.example/"), "script", Some(7), "GET").verdict,
            DnrVerdict::Block
        );
        assert_eq!(
            rt.evaluate_dnr_ext("https://ads.example/a.js", Some("https://other.example/"), "script", Some(8), "GET").verdict,
            DnrVerdict::Block
        );

        rt.clear_tab_dnr_state(7);
        assert_eq!(
            rt.evaluate_dnr_ext("https://ads.example/a.js", Some("https://trusted.example/"), "script", Some(7), "GET").verdict,
            DnrVerdict::Block
        );

        let mh = rt.evaluate_dnr_ext("https://api.example/v1", None, "xmlhttprequest", Some(9), "GET");
        assert_eq!(mh.verdict, DnrVerdict::Allow);
        let req_names: Vec<&str> = mh.req_headers.iter().map(|h| h.header.as_str()).collect();
        let resp_names: Vec<&str> = mh.resp_headers.iter().map(|h| h.header.as_str()).collect();
        assert_eq!(req_names, vec!["X-Eq"]);
        assert_eq!(resp_names, vec!["X-High"]);

        let matched_tab7 = rt
            .handle_rpc("ext_a", "declarativeNetRequest.getMatchedRules", json!({"tabId": 7}), &mut |_| {})
            .unwrap();
        let tab7_info = matched_tab7["rulesMatchedInfo"].as_array().unwrap();
        assert!(tab7_info.iter().any(|m| m["rule"]["ruleId"] == 1 && m["rule"]["rulesetId"] == "static1" && m["tabId"] == 7));
        assert!(tab7_info.iter().any(|m| m["rule"]["ruleId"] == 3 && m["tabId"] == 7));
        assert!(tab7_info.iter().all(|m| m["tabId"] == 7));

        let matched_future = rt
            .handle_rpc("ext_a", "declarativeNetRequest.getMatchedRules", json!({"minTimeStamp": (now_ms() + 60_000) as f64}), &mut |_| {})
            .unwrap();
        assert!(matched_future["rulesMatchedInfo"].as_array().unwrap().is_empty());

        let matched_b = rt
            .handle_rpc("ext_b", "declarativeNetRequest.getMatchedRules", json!({}), &mut |_| {})
            .unwrap();
        assert!(matched_b["rulesMatchedInfo"].as_array().unwrap().is_empty());

        let outcome = rt
            .handle_rpc(
                "ext_a",
                "declarativeNetRequest.testMatchOutcome",
                json!({"url":"https://api.example/v1","type":"xmlhttprequest","tabId":9,"method":"GET"}),
                &mut |_| {},
            )
            .unwrap();
        let out_ids: Vec<i64> = outcome["matchedRules"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["ruleId"].as_i64())
            .collect();
        assert_eq!(out_ids, vec![4, 6, 7]);
        let outcome_b = rt
            .handle_rpc(
                "ext_b",
                "declarativeNetRequest.testMatchOutcome",
                json!({"url":"https://api.example/v1","type":"xmlhttprequest"}),
                &mut |_| {},
            )
            .unwrap();
        assert!(outcome_b["matchedRules"].as_array().unwrap().is_empty());

        for _ in 0..220 {
            let _ = rt.evaluate_dnr_ext("https://ads.example/a.js", None, "script", Some(8), "GET");
        }
        let capped = rt
            .handle_rpc("ext_a", "declarativeNetRequest.getMatchedRules", json!({}), &mut |_| {})
            .unwrap();
        assert_eq!(capped["rulesMatchedInfo"].as_array().unwrap().len(), 200);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn web_request_v2_per_listener_isolation_and_blocking() {
        let tmp = std::env::temp_dir().join(format!("madify-wr-v2-{}", std::process::id()));
        let ext_a = tmp.join("ext_a");
        let ext_b = tmp.join("ext_b");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_a).unwrap();
        std::fs::create_dir_all(&ext_b).unwrap();
        std::fs::write(ext_a.join("manifest.json"), r#"{"manifest_version":2,"name":"A","version":"1.0"}"#).unwrap();
        std::fs::write(ext_b.join("manifest.json"), r#"{"manifest_version":2,"name":"B","version":"1.0"}"#).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[
            ("ext_b".into(), ext_b.clone(), true, false),
            ("ext_a".into(), ext_a.clone(), true, false),
        ]);
        assert!(!rt.has_web_request_listeners("onBeforeRequest"));
        assert!(!rt.has_blocking_web_request_listeners("onBeforeRequest"));

        let l1 = rt.add_web_request_listener_id(
            "ext_a",
            "onBeforeRequest",
            vec!["https://api.example/*".into()],
            vec!["xmlhttprequest".into()],
            Some(5),
            false,
        );
        let l2 = rt.add_web_request_listener_id(
            "ext_a",
            "onBeforeRequest",
            vec!["<all_urls>".into()],
            vec![],
            Some(-1),
            true,
        );
        let l3 = rt.add_web_request_listener_id(
            "ext_b",
            "onBeforeRequest",
            vec!["https://api.example/*".into()],
            vec![],
            None,
            true,
        );
        assert_eq!((l1, l2, l3), (1, 2, 3));
        assert!(rt.has_web_request_listeners("onBeforeRequest"));
        assert!(rt.has_blocking_web_request_listeners("onBeforeRequest"));

        assert_eq!(
            rt.matching_web_request_listeners("onBeforeRequest", "https://api.example/v1", "xmlhttprequest", Some(5)),
            vec![
                ("ext_a".into(), 1, false),
                ("ext_a".into(), 2, true),
                ("ext_b".into(), 3, true),
            ]
        );
        assert_eq!(
            rt.matching_web_request_listeners("onBeforeRequest", "https://api.example/v1", "script", Some(9)),
            vec![("ext_a".into(), 2, true), ("ext_b".into(), 3, true)]
        );

        rt.remove_web_request_listener_by_id(l2);
        assert_eq!(
            rt.matching_web_request_listeners("onBeforeRequest", "https://api.example/v1", "xmlhttprequest", Some(5)),
            vec![("ext_a".into(), 1, false), ("ext_b".into(), 3, true)]
        );
        assert!(rt.has_blocking_web_request_listeners("onBeforeRequest"));

        rt.remove_web_request_listeners_for_ext("ext_b");
        assert!(!rt.has_blocking_web_request_listeners("onBeforeRequest"));
        assert!(rt.has_web_request_listeners("onBeforeRequest"));
        assert_eq!(
            rt.matching_web_request_listeners("onBeforeRequest", "https://api.example/v1", "xmlhttprequest", Some(5)),
            vec![("ext_a".into(), 1, false)]
        );

        rt.remove_web_request_listener_by_id(l1);
        assert!(!rt.has_web_request_listeners("onBeforeRequest"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn host_permissions_context_menus_ext_and_capture_visible_tab_window_id() {
        let tmp = std::env::temp_dir().join(format!("madify-host-ctx-{}", std::process::id()));
        let ext_mv3 = tmp.join("ext_mv3");
        let ext_mv2 = tmp.join("ext_mv2");
        let ext_all = tmp.join("ext_all");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_mv3).unwrap();
        std::fs::create_dir_all(&ext_mv2).unwrap();
        std::fs::create_dir_all(&ext_all).unwrap();

        std::fs::write(
            ext_mv3.join("manifest.json"),
            r#"{"manifest_version":3,"name":"H3","version":"1.0","permissions":["storage","contextMenus"],"host_permissions":["https://api.example.com/*"],"optional_host_permissions":["*://dyn.example/*"]}"#,
        ).unwrap();
        std::fs::write(
            ext_mv2.join("manifest.json"),
            r#"{"manifest_version":2,"name":"H2","version":"1.0","permissions":["tabs","https://*.docs.example/*"]}"#,
        ).unwrap();
        std::fs::write(
            ext_all.join("manifest.json"),
            r#"{"manifest_version":3,"name":"All","version":"1.0","host_permissions":["<all_urls>"]}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[
            ("ext_mv3".into(), ext_mv3.clone(), true, false),
            ("ext_mv2".into(), ext_mv2, true, false),
            ("ext_all".into(), ext_all, true, false),
        ]);

        assert!(rt.has_host_permission("ext_mv3", "https://api.example.com/v1"));
        assert!(!rt.has_host_permission("ext_mv3", "https://other.example.com/v1"));
        assert!(rt.has_host_permission("ext_mv2", "https://sub.docs.example/guide"));
        assert!(!rt.has_host_permission("ext_mv2", "http://sub.docs.example/guide"));
        assert!(rt.has_host_permission("ext_all", "https://anything.example/x"));
        assert!(!rt.has_host_permission("ext_all", "chrome://settings"));

        rt.handle_rpc("ext_mv3", "permissions.request", json!({"origins":["*://dyn.example/*"]}), &mut |_| {}).unwrap();
        assert!(rt.has_host_permission("ext_mv3", "http://dyn.example/a"));
        rt.handle_rpc("ext_mv3", "permissions.remove", json!({"origins":["*://dyn.example/*"]}), &mut |_| {}).unwrap();
        assert!(!rt.has_host_permission("ext_mv3", "http://dyn.example/a"));

        rt.handle_rpc("ext_mv3", "contextMenus.create", json!({"id":"ed","title":"Insert Emoji","contexts":["editable"]}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_mv3", "contextMenus.create", json!({"id":"vid","title":"Save Video","contexts":["video"],"targetUrlPatterns":["https://media.example/*.mp4"]}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_mv3", "contextMenus.create", json!({"id":"aud","title":"Save Audio","contexts":["audio"]}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_mv3", "contextMenus.create", json!({"id":"sel","title":"Lookup '%s'","contexts":["selection"],"type":"checkbox","checked":true}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_mv3", "contextMenus.create", json!({"id":"r1","title":"Opt 1","contexts":["page"],"type":"radio","checked":true}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_mv3", "contextMenus.create", json!({"id":"r2","title":"Opt 2","contexts":["page"],"type":"radio","checked":true}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_mv3", "contextMenus.create", json!({"id":"parent","title":"Parent","contexts":["all"]}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_mv3", "contextMenus.create", json!({"id":"child","title":"Child","parentId":"parent","contexts":["all"]}), &mut |_| {}).unwrap();

        assert_eq!(rt.context_menu_item("ext_mv3", "r1").unwrap()["checked"], false);
        assert_eq!(rt.context_menu_item("ext_mv3", "r2").unwrap()["checked"], true);
        assert_eq!(rt.context_menu_item("ext_mv3", "sel").unwrap()["type"], "checkbox");
        assert_eq!(rt.context_menu_item("ext_mv3", "child").unwrap()["parentId"], "parent");

        let ed_ids: Vec<String> = rt
            .context_menus_for_ext("https://site.example/", false, None, None, None, true)
            .into_iter()
            .map(|(_, id, _)| id)
            .collect();
        assert_eq!(ed_ids, vec!["ed", "parent", "child"]);

        let vid_ok: Vec<String> = rt
            .context_menus_for_ext("https://site.example/", false, None, Some("https://media.example/clip.mp4"), Some("video"), false)
            .into_iter()
            .map(|(_, id, _)| id)
            .collect();
        assert_eq!(vid_ok, vec!["vid", "parent", "child"]);

        let vid_miss: Vec<String> = rt
            .context_menus_for_ext("https://site.example/", false, None, Some("https://other.example/clip.mp4"), Some("video"), false)
            .into_iter()
            .map(|(_, id, _)| id)
            .collect();
        assert_eq!(vid_miss, vec!["parent", "child"]);

        let aud_ok: Vec<String> = rt
            .context_menus_for_ext("https://site.example/", false, None, Some("https://media.example/a.mp3"), Some("audio"), false)
            .into_iter()
            .map(|(_, id, _)| id)
            .collect();
        assert_eq!(aud_ok, vec!["aud", "parent", "child"]);

        assert_eq!(format_context_menu_title("Lookup '%s'", Some("hello   world")), "Lookup 'hello world'");
        assert_eq!(
            format_context_menu_title("Lookup '%s'", Some("1234567890123456789012345678901234567890")),
            "Lookup '12345678901234567890123456789012...'"
        );
        assert_eq!(format_context_menu_title("Lookup '%s'", None), "Lookup '%s'");

        let mut cmds = Vec::new();
        assert_eq!(
            rt.handle_rpc_with_reply("ext_mv3", "tabs.captureVisibleTab", json!({"windowId": 1, "options": {"format": "jpeg"}}), None, 91, &mut |c| cmds.push(c)).unwrap(),
            None
        );
        assert_eq!(
            rt.handle_rpc_with_reply("ext_mv3", "tabs.captureVisibleTab", json!({"windowId": -2}), None, 92, &mut |c| cmds.push(c)).unwrap(),
            None
        );
        assert_eq!(
            rt.handle_rpc_with_reply("ext_mv3", "tabs.captureVisibleTab", json!({"tabId": 42, "format": "png"}), None, 93, &mut |c| cmds.push(c)).unwrap(),
            None
        );
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::CaptureVisibleTab { tab_id: None, format, reply_id: 91 } if format == "jpeg")));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::CaptureVisibleTab { tab_id: None, format, reply_id: 92 } if format == "png")));
        assert!(cmds.iter().any(|c| matches!(c, HostCmd::CaptureVisibleTab { tab_id: Some(42), format, reply_id: 93 } if format == "png")));

        rt.sync(&[("ext_mv3".into(), ext_mv3, false, false)]);
        assert!(!rt.has_host_permission("ext_mv3", "https://api.example.com/v1"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pass4_wave1c_dnr_backtrack_storage_noop_cookies_webnav_mgmt_sidepanel_offscreen() {
        assert!(dnr_url_filter_matches("||ads.example.com/*.js|", "https://ads.example.com/a.js/b.js", false));
        assert!(!dnr_url_filter_matches("||ads.example.com/*.js|", "https://ads.example.com/a.js/b.css", false));
        assert!(dnr_url_filter_matches("*foo|", "https://x.com/foo/bar/foo", false));
        assert!(!dnr_url_filter_matches("*foo|", "https://x.com/foo/bar/baz", false));
        assert!(dnr_url_filter_matches("|https://example.com/*|", "https://example.com/abc", false));
        assert!(!dnr_url_filter_matches("|https://example.com/*|", "https://other.com/abc", false));
        assert!(dnr_url_filter_matches("||example.com/", "https://user:pass@sub.example.com/a", false));
        assert!(dnr_url_filter_matches("||example.com/", "https://user:pass@example.com/a", false));
        assert!(!dnr_url_filter_matches("||user:pass", "https://user:pass@example.com/a", false));

        let tmp = std::env::temp_dir().join(format!("madify-p4-w1c-{}", std::process::id()));
        let ext_a = tmp.join("ext_a");
        let ext_b = tmp.join("ext_b");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_a).unwrap();
        std::fs::create_dir_all(&ext_b).unwrap();

        std::fs::write(
            ext_a.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Alpha Ext","version":"2.1.0","description":"Alpha desc","permissions":["storage","cookies","management","sidePanel","offscreen"],"host_permissions":["https://api.example.com/*"],"side_panel":{"default_path":"default.html"}}"#,
        ).unwrap();
        std::fs::write(
            ext_b.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Beta Ext","version":"0.5","permissions":["tabs"]}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[
            ("ext_a".into(), ext_a, true, false),
            ("ext_b".into(), ext_b, false, false),
        ]);

        let mut cmds = Vec::new();
        rt.handle_rpc("ext_a", "storage.set", json!({"area":"local","items":{"k":"v1","n":42}}), &mut |c| cmds.push(c)).unwrap();
        assert_eq!(cmds.len(), 1);
        cmds.clear();
        rt.handle_rpc("ext_a", "storage.set", json!({"area":"local","items":{"k":"v1","n":42}}), &mut |c| cmds.push(c)).unwrap();
        assert!(cmds.is_empty());
        rt.handle_rpc("ext_a", "storage.set", json!({"area":"local","items":{"k":"v1","n":43}}), &mut |c| cmds.push(c)).unwrap();
        assert_eq!(cmds.len(), 1);
        if let HostCmd::StorageChanged { changes, .. } = &cmds[0] {
            assert!(changes.get("k").is_none());
            assert_eq!(changes["n"]["oldValue"], 42);
            assert_eq!(changes["n"]["newValue"], 43);
        } else {
            panic!("expected StorageChanged");
        }

        rt.handle_rpc("ext_a", "cookies.set", json!({"url":"https://app.example/sub","name":"sec","value":"1","path":"/sub","secure":true}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_a", "cookies.set", json!({"url":"http://app.example/pub","name":"pub","value":"2","path":"/pub","secure":false,"expirationDate":4_000_000_000u64}), &mut |_| {}).unwrap();
        let sec_only = rt.handle_rpc("ext_a", "cookies.getAll", json!({"domain":"app.example","path":"/sub","secure":true,"session":true,"storeId":"0"}), &mut |_| {}).unwrap();
        assert_eq!(sec_only.as_array().unwrap().len(), 1);
        assert_eq!(sec_only[0]["name"], "sec");
        let wrong_store = rt.handle_rpc("ext_a", "cookies.getAll", json!({"domain":"app.example","storeId":"99"}), &mut |_| {}).unwrap();
        assert!(wrong_store.as_array().unwrap().is_empty());

        let tab_with_icon = TabSnap {
            id: 10,
            index: 0,
            window_id: 1,
            active: true,
            url: "https://nav.example/page".into(),
            title: "Nav Page".into(),
            fav_icon_url: "https://nav.example/favicon.ico".into(),
            ..TabSnap::default()
        };
        let tab_no_icon = TabSnap {
            id: 11,
            index: 1,
            window_id: 1,
            url: "https://plain.example/".into(),
            ..TabSnap::default()
        };
        assert_eq!(tab_to_json(&tab_with_icon)["favIconUrl"], "https://nav.example/favicon.ico");
        assert!(tab_to_json(&tab_no_icon).get("favIconUrl").is_none());
        rt.update_tabs(vec![tab_with_icon, tab_no_icon]);

        let f0 = rt.handle_rpc("ext_a", "webNavigation.getFrame", json!({"tabId":10,"frameId":0}), &mut |_| {}).unwrap();
        assert_eq!(f0, json!({"tabId":10,"frameId":0,"parentFrameId":-1,"url":"https://nav.example/page","errorOccurred":false}));
        assert_eq!(rt.handle_rpc("ext_a", "webNavigation.getFrame", json!({"tabId":10,"frameId":1}), &mut |_| {}).unwrap(), Value::Null);
        assert_eq!(rt.handle_rpc("ext_a", "webNavigation.getFrame", json!({"tabId":999,"frameId":0}), &mut |_| {}).unwrap(), Value::Null);
        let all_f = rt.handle_rpc("ext_a", "webNavigation.getAllFrames", json!({"tabId":10}), &mut |_| {}).unwrap();
        assert_eq!(all_f, json!([{"tabId":10,"frameId":0,"parentFrameId":-1,"url":"https://nav.example/page","errorOccurred":false}]));
        assert_eq!(rt.handle_rpc("ext_a", "webNavigation.getAllFrames", json!({"tabId":999}), &mut |_| {}).unwrap(), Value::Null);

        let self_info = rt.handle_rpc("ext_a", "management.getSelf", json!({}), &mut |_| {}).unwrap();
        assert_eq!(self_info["id"], "ext_a");
        assert_eq!(self_info["name"], "Alpha Ext");
        assert_eq!(self_info["version"], "2.1.0");
        assert_eq!(self_info["description"], "Alpha desc");
        assert_eq!(self_info["enabled"], true);
        assert_eq!(self_info["mayDisable"], true);
        assert_eq!(self_info["installType"], "normal");
        assert_eq!(self_info["type"], "extension");
        assert_eq!(self_info["hostPermissions"], json!(["https://api.example.com/*"]));
        assert!(self_info["permissions"].as_array().unwrap().iter().any(|p| p == "management"));
        let all_info = rt.handle_rpc("ext_a", "management.getAll", json!({}), &mut |_| {}).unwrap();
        assert_eq!(all_info.as_array().unwrap().len(), 2);
        assert_eq!(all_info[0]["id"], "ext_a");
        assert_eq!(all_info[1]["id"], "ext_b");
        assert_eq!(all_info[1]["enabled"], false);

        assert_eq!(rt.handle_rpc("ext_a", "sidePanel.getOptions", json!({}), &mut |_| {}).unwrap()["path"], "default.html");
        rt.handle_rpc("ext_a", "sidePanel.setOptions", json!({"path":"global.html","enabled":true}), &mut |_| {}).unwrap();
        rt.handle_rpc("ext_a", "sidePanel.setOptions", json!({"tabId":10,"path":"tab10.html"}), &mut |_| {}).unwrap();
        let sp_tab = rt.handle_rpc("ext_a", "sidePanel.getOptions", json!({"tabId":10}), &mut |_| {}).unwrap();
        assert_eq!(sp_tab["path"], "tab10.html");
        assert_eq!(sp_tab["enabled"], true);
        assert_eq!(rt.handle_rpc("ext_a", "sidePanel.getOptions", json!({}), &mut |_| {}).unwrap()["path"], "global.html");
        assert_eq!(rt.handle_rpc("ext_a", "sidePanel.getPanelBehavior", json!({}), &mut |_| {}).unwrap()["openPanelOnActionClick"], false);
        rt.handle_rpc("ext_a", "sidePanel.setPanelBehavior", json!({"openPanelOnActionClick":true}), &mut |_| {}).unwrap();
        assert_eq!(rt.handle_rpc("ext_a", "sidePanel.getPanelBehavior", json!({}), &mut |_| {}).unwrap()["openPanelOnActionClick"], true);

        assert_eq!(rt.handle_rpc("ext_a", "offscreen.hasDocument", json!({}), &mut |_| {}).unwrap(), false);
        assert!(rt.handle_rpc("ext_a", "offscreen.closeDocument", json!({}), &mut |_| {}).is_err());
        rt.handle_rpc("ext_a", "offscreen.createDocument", json!({"url":"offscreen.html","reasons":["CLIPBOARD"],"justification":"read"}), &mut |_| {}).unwrap();
        assert_eq!(rt.handle_rpc("ext_a", "offscreen.hasDocument", json!({}), &mut |_| {}).unwrap(), true);
        assert!(rt.handle_rpc("ext_a", "offscreen.createDocument", json!({"url":"second.html","reasons":["CLIPBOARD"],"justification":"dup"}), &mut |_| {}).is_err());
        rt.handle_rpc("ext_a", "offscreen.closeDocument", json!({}), &mut |_| {}).unwrap();
        assert_eq!(rt.handle_rpc("ext_a", "offscreen.hasDocument", json!({}), &mut |_| {}).unwrap(), false);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pass5_wave1c_alarm_clamp_bg_action_offscreen_frames_reqbody_and_i18n() {
        let tmp = std::env::temp_dir().join(format!("madify-p5-w1c-{}", std::process::id()));
        let ext_sw = tmp.join("ext_sw");
        let ext_bg_page = tmp.join("ext_bg_page");
        let ext_bg_scripts = tmp.join("ext_bg_scripts");
        let ext_opts = tmp.join("ext_opts");
        let ext_disabled = tmp.join("ext_disabled");
        let _ = std::fs::remove_dir_all(&tmp);
        for d in [&ext_sw, &ext_bg_page, &ext_bg_scripts, &ext_opts, &ext_disabled] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            ext_sw.join("manifest.json"),
            r#"{"manifest_version":3,"name":"SW","version":"1.0","action":{},"background":{"service_worker":"sw.js"},"permissions":["alarms","offscreen","scripting","webNavigation","webRequest"],"host_permissions":["<all_urls>"]}"#,
        ).unwrap();
        std::fs::write(ext_sw.join("sw.js"), "console.log(1);").unwrap();
        std::fs::write(ext_sw.join("inject.js"), "window.__mv2 = true;").unwrap();
        std::fs::write(
            ext_bg_page.join("manifest.json"),
            r#"{"manifest_version":2,"name":"BgPage","version":"1.0","browser_action":{},"background":{"page":"bg.html"}}"#,
        ).unwrap();
        std::fs::write(ext_bg_page.join("bg.html"), "<script>1</script>").unwrap();
        std::fs::write(
            ext_bg_scripts.join("manifest.json"),
            r#"{"manifest_version":2,"name":"BgScripts","version":"1.0","page_action":{},"background":{"scripts":["bg.js"]}}"#,
        ).unwrap();
        std::fs::write(ext_bg_scripts.join("bg.js"), "1;").unwrap();
        std::fs::write(
            ext_opts.join("manifest.json"),
            r#"{"manifest_version":3,"name":"OptsOnly","version":"1.0","options_page":"options.html"}"#,
        ).unwrap();
        std::fs::write(
            ext_disabled.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Dis","version":"1.0","action":{},"background":{"service_worker":"sw.js"}}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "vi-VN", CookieJar::new(None));
        rt.sync(&[
            ("ext_sw".into(), ext_sw, true, false),
            ("ext_bg_page".into(), ext_bg_page, true, false),
            ("ext_bg_scripts".into(), ext_bg_scripts, true, false),
            ("ext_opts".into(), ext_opts, true, false),
            ("ext_disabled".into(), ext_disabled, false, false),
        ]);

        let before = now_ms();
        rt.handle_rpc("ext_sw", "alarms.create", json!({"name":"huge_d","alarmInfo":{"delayInMinutes":1e300}}), &mut |_| {}).unwrap();
        let huge_d = rt.handle_rpc("ext_sw", "alarms.get", json!({"name":"huge_d"}), &mut |_| {}).unwrap();
        let sched_d = huge_d["scheduledTime"].as_u64().unwrap();
        assert!(sched_d >= before.saturating_add(MAX_ALARM_DELAY_MS as u64));
        assert!(sched_d <= now_ms().saturating_add(MAX_ALARM_DELAY_MS as u64));

        rt.handle_rpc("ext_sw", "alarms.create", json!({"name":"huge_p","alarmInfo":{"periodInMinutes":f64::MAX}}), &mut |_| {}).unwrap();
        let huge_p = rt.handle_rpc("ext_sw", "alarms.get", json!({"name":"huge_p"}), &mut |_| {}).unwrap();
        assert!(huge_p["scheduledTime"].as_u64().unwrap() >= before.saturating_add(MAX_ALARM_DELAY_MS as u64));
        assert_eq!(huge_p["periodInMinutes"].as_f64().unwrap(), MAX_ALARM_DELAY_MS / 60_000.0);

        rt.handle_rpc("ext_sw", "alarms.create", json!({"name":"huge_w","alarmInfo":{"when":1e300}}), &mut |_| {}).unwrap();
        let huge_w = rt.handle_rpc("ext_sw", "alarms.get", json!({"name":"huge_w"}), &mut |_| {}).unwrap();
        assert_eq!(huge_w["scheduledTime"].as_u64().unwrap(), MAX_ALARM_WHEN_MS as u64);

        assert!(rt.handle_rpc("ext_sw", "alarms.create", json!({"name":"neg_d","alarmInfo":{"delayInMinutes":-1.0}}), &mut |_| {}).is_err());
        assert!(rt.handle_rpc("ext_sw", "alarms.create", json!({"name":"neg_p","alarmInfo":{"periodInMinutes":-0.5}}), &mut |_| {}).is_err());
        assert!(rt.handle_rpc("ext_sw", "alarms.create", json!({"name":"neg_w","alarmInfo":{"when":-10.0}}), &mut |_| {}).is_err());
        assert!(rt.handle_rpc("ext_sw", "alarms.create", json!({"name":"nan_d","alarmInfo":{"delayInMinutes":null}}), &mut |_| {}).is_err());
        assert!(rt.handle_rpc("ext_sw", "alarms.create", json!({"name":"nan_p","alarmInfo":{"periodInMinutes":null}}), &mut |_| {}).is_err());
        assert!(rt.handle_rpc("ext_sw", "alarms.create", json!({"name":"nan_w","alarmInfo":{"when":null}}), &mut |_| {}).is_err());

        {
            let mut g = rt.inner.lock().unwrap();
            g.last_alarm_check = Instant::now() - Duration::from_secs(1);
            g.exts.get_mut("ext_sw").unwrap().alarms.insert(
                "sat_tick".into(),
                AlarmInfo { name: "sat_tick".into(), scheduled_ms: 0, period_ms: Some(u64::MAX) },
            );
        }
        let fired = rt.tick_alarms();
        assert!(fired.iter().any(|(id, v)| id == "ext_sw" && v["name"] == "sat_tick"));
        let after_tick = rt.handle_rpc("ext_sw", "alarms.get", json!({"name":"sat_tick"}), &mut |_| {}).unwrap();
        assert_eq!(after_tick["scheduledTime"].as_u64().unwrap(), u64::MAX);

        assert!(rt.has_bg_action("ext_sw"));
        assert!(rt.has_bg_action("ext_bg_page"));
        assert!(rt.has_bg_action("ext_bg_scripts"));
        assert!(!rt.has_bg_action("ext_opts"));
        assert!(!rt.has_bg_action("ext_disabled"));
        assert!(!rt.has_bg_action("ext_unknown"));

        let mut cmds = Vec::new();
        rt.handle_rpc("ext_sw", "offscreen.createDocument", json!({"url":"offscreen.html","reasons":["DOM_PARSER"],"justification":"parse"}), &mut |c| cmds.push(c)).unwrap();
        assert_eq!(cmds.len(), 1);
        assert!(matches!(&cmds[0], HostCmd::CreateOffscreen { ext_id, url, reply_id: 0 } if ext_id == "ext_sw" && url == "chrome-extension://ext_sw/offscreen.html"));
        cmds.clear();
        assert!(rt.handle_rpc("ext_sw", "offscreen.createDocument", json!({"url":"dup.html"}), &mut |c| cmds.push(c)).is_err());
        assert!(cmds.is_empty());
        rt.handle_rpc("ext_sw", "offscreen.closeDocument", json!({}), &mut |c| cmds.push(c)).unwrap();
        assert_eq!(cmds.len(), 1);
        assert!(matches!(&cmds[0], HostCmd::CloseOffscreen { ext_id, reply_id: 0 } if ext_id == "ext_sw"));
        cmds.clear();
        assert!(rt.handle_rpc("ext_sw", "offscreen.closeDocument", json!({}), &mut |c| cmds.push(c)).is_err());
        assert!(cmds.is_empty());

        let t10 = TabSnap { id: 10, index: 0, window_id: 1, active: true, url: "https://main.example/index".into(), ..TabSnap::default() };
        let t11 = TabSnap { id: 11, index: 1, window_id: 1, url: "https://other.example/".into(), ..TabSnap::default() };
        rt.update_tabs(vec![t10.clone(), t11]);
        rt.set_tab_frames(10, vec![
            FrameSnap { frame_id: 2, parent_frame_id: 0, url: "https://sub.example/a".into() },
            FrameSnap { frame_id: 3, parent_frame_id: 2, url: "https://nested.example/b".into() },
        ]);
        rt.set_tab_frames(11, vec![
            FrameSnap { frame_id: 5, parent_frame_id: 0, url: "https://other-sub.example/".into() },
        ]);

        let f0 = rt.handle_rpc("ext_sw", "webNavigation.getFrame", json!({"tabId":10,"frameId":0}), &mut |_| {}).unwrap();
        assert_eq!(f0, json!({"tabId":10,"frameId":0,"parentFrameId":-1,"url":"https://main.example/index","errorOccurred":false}));
        let f2 = rt.handle_rpc("ext_sw", "webNavigation.getFrame", json!({"tabId":10,"frameId":2}), &mut |_| {}).unwrap();
        assert_eq!(f2, json!({"tabId":10,"frameId":2,"parentFrameId":0,"url":"https://sub.example/a","errorOccurred":false}));
        let f3 = rt.handle_rpc("ext_sw", "webNavigation.getFrame", json!({"tabId":10,"frameId":3}), &mut |_| {}).unwrap();
        assert_eq!(f3, json!({"tabId":10,"frameId":3,"parentFrameId":2,"url":"https://nested.example/b","errorOccurred":false}));
        assert_eq!(rt.handle_rpc("ext_sw", "webNavigation.getFrame", json!({"tabId":10,"frameId":99}), &mut |_| {}).unwrap(), Value::Null);

        let all_f = rt.handle_rpc("ext_sw", "webNavigation.getAllFrames", json!({"tabId":10}), &mut |_| {}).unwrap();
        assert_eq!(all_f.as_array().unwrap().len(), 3);
        assert_eq!(all_f[0]["frameId"], 0);
        assert_eq!(all_f[1]["frameId"], 2);
        assert_eq!(all_f[2]["frameId"], 3);

        rt.remove_tab_frames(10);
        assert_eq!(rt.handle_rpc("ext_sw", "webNavigation.getFrame", json!({"tabId":10,"frameId":2}), &mut |_| {}).unwrap(), Value::Null);
        assert_eq!(rt.handle_rpc("ext_sw", "webNavigation.getAllFrames", json!({"tabId":10}), &mut |_| {}).unwrap().as_array().unwrap().len(), 1);

        rt.set_tab_frames(10, vec![FrameSnap { frame_id: 2, parent_frame_id: 0, url: "https://sub.example/a".into() }]);
        rt.update_tabs(vec![t10]);
        assert!(!rt.inner.lock().unwrap().tab_frames.contains_key(&11));
        assert!(rt.inner.lock().unwrap().tab_frames.contains_key(&10));

        cmds.clear();
        rt.handle_rpc(
            "ext_sw",
            "scripting.executeScript",
            json!({"target":{"tabId":10,"allFrames":true,"frameIds":[0, 2]},"func":"() => 42"}),
            &mut |c| cmds.push(c),
        ).unwrap();
        assert!(matches!(&cmds[0], HostCmd::InjectScript { tab_id: 10, all_frames: true, frame_ids: Some(ids), .. } if ids == &[0, 2]));

        cmds.clear();
        rt.handle_rpc(
            "ext_sw",
            "scripting.executeScript",
            json!({"target":{"tabId":10},"func":"() => 1"}),
            &mut |c| cmds.push(c),
        ).unwrap();
        assert!(matches!(&cmds[0], HostCmd::InjectScript { tab_id: 10, all_frames: false, frame_ids: None, .. }));

        cmds.clear();
        rt.handle_rpc(
            "ext_sw",
            "tabs.executeScript",
            json!({"tabId":10,"code":"1 + 1","allFrames":true}),
            &mut |c| cmds.push(c),
        ).unwrap();
        assert!(matches!(&cmds[0], HostCmd::InjectScript { tab_id: 10, js, world, all_frames: true, frame_ids: None, .. } if js == "1 + 1" && world == "ISOLATED"));

        cmds.clear();
        rt.handle_rpc(
            "ext_sw",
            "tabs.executeScript",
            json!({"tabId":10,"file":"inject.js"}),
            &mut |c| cmds.push(c),
        ).unwrap();
        assert!(matches!(&cmds[0], HostCmd::InjectScript { tab_id: 10, js, all_frames: false, frame_ids: None, .. } if js.contains("window.__mv2 = true;")));
        cmds.clear();
        assert!(rt.handle_rpc("ext_sw", "tabs.executeScript", json!({"tabId":10,"file":"missing.js"}), &mut |c| cmds.push(c)).is_err());
        assert!(cmds.is_empty());

        let _l_default = rt.add_web_request_listener_id("ext_sw", "onBeforeRequest", vec!["<all_urls>".into()], vec![], None, false);
        assert!(!rt.wants_web_request_body("onBeforeRequest"));
        let l_body = rt.add_web_request_listener_id_ext("ext_sw", "onBeforeRequest", vec!["<all_urls>".into()], vec![], None, true, true);
        assert!(rt.wants_web_request_body("onBeforeRequest"));
        assert!(!rt.wants_web_request_body("onCompleted"));
        let _l_dis = rt.add_web_request_listener_id_ext("ext_disabled", "onHeadersReceived", vec!["<all_urls>".into()], vec![], None, false, true);
        assert!(!rt.wants_web_request_body("onHeadersReceived"));
        rt.remove_web_request_listener_by_id(l_body);
        assert!(!rt.wants_web_request_body("onBeforeRequest"));

        assert_eq!(rt.handle_rpc("ext_sw", "i18n.getAcceptLanguages", json!({}), &mut |_| {}).unwrap(), json!(["vi-VN", "vi"]));
        rt.set_locale("en-US");
        assert_eq!(rt.handle_rpc("ext_sw", "i18n.getAcceptLanguages", json!({}), &mut |_| {}).unwrap(), json!(["en-US", "en"]));
        rt.set_locale("en");
        assert_eq!(rt.handle_rpc("ext_sw", "i18n.getAcceptLanguages", json!({}), &mut |_| {}).unwrap(), json!(["en"]));
        rt.set_locale("pt_BR");
        assert_eq!(rt.handle_rpc("ext_sw", "i18n.getAcceptLanguages", json!({}), &mut |_| {}).unwrap(), json!(["pt-BR", "pt"]));
        rt.set_locale("");
        assert_eq!(rt.handle_rpc("ext_sw", "i18n.getAcceptLanguages", json!({}), &mut |_| {}).unwrap(), json!(["en"]));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pass6_wave1c_offscreen_deferred_disable_mv2_frame_and_bg_action() {
        let tmp = std::env::temp_dir().join(format!("madify-p6-w1c-{}", std::process::id()));
        let ext_action = tmp.join("ext_action");
        let ext_bg_opts = tmp.join("ext_bg_opts");
        let ext_action_only = tmp.join("ext_action_only");
        let _ = std::fs::remove_dir_all(&tmp);
        for d in [&ext_action, &ext_bg_opts, &ext_action_only] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            ext_action.join("manifest.json"),
            r#"{"manifest_version":3,"name":"WithAction","version":"1.0","action":{},"background":{"service_worker":"sw.js"},"permissions":["offscreen"]}"#,
        ).unwrap();
        std::fs::write(ext_action.join("sw.js"), "1;").unwrap();
        std::fs::write(
            ext_bg_opts.join("manifest.json"),
            r#"{"manifest_version":3,"name":"BgOptsNoAction","version":"1.0","options_page":"options.html","background":{"service_worker":"sw.js"}}"#,
        ).unwrap();
        std::fs::write(ext_bg_opts.join("sw.js"), "1;").unwrap();
        std::fs::write(
            ext_action_only.join("manifest.json"),
            r#"{"manifest_version":3,"name":"ActionNoBg","version":"1.0","action":{}}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en-US", CookieJar::new(None));
        rt.sync_with_events(vec![
            ("ext_action".into(), ext_action.clone(), true, false),
            ("ext_bg_opts".into(), ext_bg_opts.clone(), true, false),
            ("ext_action_only".into(), ext_action_only.clone(), true, false),
        ]);

        assert!(rt.has_bg_action("ext_action"));
        assert!(!rt.has_bg_action("ext_bg_opts"));
        assert!(!rt.has_bg_action("ext_action_only"));

        let mut cmds = Vec::new();
        let create_deferred = rt
            .handle_rpc_with_reply(
                "ext_action",
                "offscreen.createDocument",
                json!({"url":"offscreen.html","reasons":["DOM_PARSER"],"justification":"parse"}),
                None,
                41,
                &mut |c| cmds.push(c),
            )
            .unwrap();
        assert_eq!(create_deferred, None);
        assert_eq!(cmds.len(), 1);
        assert!(matches!(
            &cmds[0],
            HostCmd::CreateOffscreen { ext_id, url, reply_id: 41 }
            if ext_id == "ext_action" && url == "chrome-extension://ext_action/offscreen.html"
        ));
        assert_eq!(rt.handle_rpc("ext_action", "offscreen.hasDocument", json!({}), &mut |_| {}).unwrap(), true);

        rt.clear_offscreen_doc("ext_action");
        assert_eq!(rt.handle_rpc("ext_action", "offscreen.hasDocument", json!({}), &mut |_| {}).unwrap(), false);

        cmds.clear();
        let create_sync = rt
            .handle_rpc_with_reply(
                "ext_action",
                "offscreen.createDocument",
                json!({"url":"offscreen.html"}),
                None,
                0,
                &mut |c| cmds.push(c),
            )
            .unwrap();
        assert_eq!(create_sync, Some(Value::Null));
        assert!(matches!(&cmds[0], HostCmd::CreateOffscreen { ext_id, reply_id: 0, .. } if ext_id == "ext_action"));

        cmds.clear();
        let close_deferred = rt
            .handle_rpc_with_reply("ext_action", "offscreen.closeDocument", json!({}), None, 42, &mut |c| cmds.push(c))
            .unwrap();
        assert_eq!(close_deferred, None);
        assert_eq!(cmds.len(), 1);
        assert!(matches!(&cmds[0], HostCmd::CloseOffscreen { ext_id, reply_id: 42 } if ext_id == "ext_action"));
        assert_eq!(rt.handle_rpc("ext_action", "offscreen.hasDocument", json!({}), &mut |_| {}).unwrap(), false);

        rt.handle_rpc("ext_action", "offscreen.createDocument", json!({"url":"offscreen.html"}), &mut |_| {}).unwrap();
        assert_eq!(rt.handle_rpc("ext_action", "offscreen.hasDocument", json!({}), &mut |_| {}).unwrap(), true);
        rt.sync_with_events(vec![("ext_action".into(), ext_action.clone(), false, false)]);
        rt.sync_with_events(vec![("ext_action".into(), ext_action.clone(), true, false)]);
        assert_eq!(rt.handle_rpc("ext_action", "offscreen.hasDocument", json!({}), &mut |_| {}).unwrap(), false);

        rt.handle_rpc("ext_action", "offscreen.createDocument", json!({"url":"offscreen.html"}), &mut |_| {}).unwrap();
        assert_eq!(rt.handle_rpc("ext_action", "offscreen.hasDocument", json!({}), &mut |_| {}).unwrap(), true);
        rt.sync(&[("ext_action".into(), ext_action.clone(), false, false)]);
        rt.sync(&[("ext_action".into(), ext_action, true, false)]);
        assert_eq!(rt.handle_rpc("ext_action", "offscreen.hasDocument", json!({}), &mut |_| {}).unwrap(), false);

        rt.handle_rpc("ext_action", "offscreen.createDocument", json!({"url":"offscreen.html"}), &mut |_| {}).unwrap();
        cmds.clear();
        let close_sync = rt
            .handle_rpc_with_reply("ext_action", "offscreen.closeDocument", json!({}), None, 0, &mut |c| cmds.push(c))
            .unwrap();
        assert_eq!(close_sync, Some(Value::Null));
        assert!(matches!(&cmds[0], HostCmd::CloseOffscreen { ext_id, reply_id: 0 } if ext_id == "ext_action"));

        cmds.clear();
        rt.handle_rpc(
            "ext_action",
            "tabs.executeScript",
            json!({"tabId":10,"frameId":5,"code":"1 + 2"}),
            &mut |c| cmds.push(c),
        ).unwrap();
        assert!(matches!(
            &cmds[0],
            HostCmd::InjectScript { tab_id: 10, js, frame_ids: Some(ids), .. }
            if js == "1 + 2" && ids == &[5]
        ));

        cmds.clear();
        rt.handle_rpc(
            "ext_action",
            "tabs.executeScript",
            json!({"tabId":10,"details":{"frameId":7,"code":"3 + 4"}}),
            &mut |c| cmds.push(c),
        ).unwrap();
        assert!(matches!(
            &cmds[0],
            HostCmd::InjectScript { tab_id: 10, js, frame_ids: Some(ids), .. }
            if js == "3 + 4" && ids == &[7]
        ));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pass8_scripts_for_url_in_frame_filters_all_frames() {
        let tmp = std::env::temp_dir().join(format!("madify-p8-allframes-{}", std::process::id()));
        let ext_dir = tmp.join("ext_af");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();

        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{
                "manifest_version": 3,
                "name": "AllFrames",
                "version": "1.0",
                "permissions": ["scripting", "userScripts"],
                "content_scripts": [
                    {
                        "matches": ["https://frame.test/*"],
                        "run_at": "document_start",
                        "all_frames": true,
                        "css": ["af.css"],
                        "js": ["af_start.js"]
                    },
                    {
                        "matches": ["https://frame.test/*"],
                        "run_at": "document_start",
                        "css": ["top.css"],
                        "js": ["top_start.js"]
                    }
                ]
            }"#,
        )
        .unwrap();
        std::fs::write(ext_dir.join("af.css"), ".af { display: none; }").unwrap();
        std::fs::write(ext_dir.join("top.css"), ".top { display: none; }").unwrap();
        std::fs::write(ext_dir.join("af_start.js"), "globalThis.afStart = 1;").unwrap();
        std::fs::write(ext_dir.join("top_start.js"), "globalThis.topStart = 1;").unwrap();
        std::fs::write(ext_dir.join("dyn_af.js"), "globalThis.dynAf = 1;").unwrap();
        std::fs::write(ext_dir.join("dyn_top.js"), "globalThis.dynTop = 1;").unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
        rt.sync(&[("ext_af".into(), ext_dir, true, false)]);

        rt.handle_rpc(
            "ext_af",
            "scripting.registerContentScripts",
            json!([
                {
                    "id": "dyn_af",
                    "matches": ["https://frame.test/*"],
                    "runAt": "document_end",
                    "allFrames": true,
                    "world": "MAIN",
                    "js": ["dyn_af.js"]
                },
                {
                    "id": "dyn_top",
                    "matches": ["https://frame.test/*"],
                    "runAt": "document_end",
                    "allFrames": false,
                    "world": "ISOLATED",
                    "js": ["dyn_top.js"]
                }
            ]),
            &mut |_| {},
        )
        .unwrap();

        rt.handle_rpc(
            "ext_af",
            "userScripts.register",
            json!([
                {
                    "id": "us_af",
                    "matches": ["https://frame.test/*"],
                    "runAt": "document_idle",
                    "allFrames": true,
                    "world": "USER_SCRIPT",
                    "worldId": "u_af",
                    "js": [{"code": "globalThis.usAf = 1;"}]
                },
                {
                    "id": "us_top",
                    "matches": ["https://frame.test/*"],
                    "runAt": "document_idle",
                    "allFrames": false,
                    "world": "USER_SCRIPT",
                    "worldId": "u_top",
                    "js": [{"code": "globalThis.usTop = 1;"}]
                }
            ]),
            &mut |_| {},
        )
        .unwrap();

        let top_start = rt.scripts_for_url("https://frame.test/p", "document_start");
        assert_eq!(top_start.len(), 1);
        assert_eq!(top_start[0].css.len(), 2);
        assert_eq!(top_start[0].js.len(), 2);

        let sub_start = rt.scripts_for_url_in_frame("https://frame.test/p", "document_start", true);
        assert_eq!(sub_start.len(), 1);
        assert_eq!(sub_start[0].world, "ISOLATED");
        assert_eq!(sub_start[0].css, vec![".af { display: none; }"]);
        assert_eq!(sub_start[0].js, vec!["globalThis.afStart = 1;"]);

        let top_end = rt.scripts_for_url("https://frame.test/p", "document_end");
        assert_eq!(top_end.len(), 2);

        let sub_end = rt.scripts_for_url_in_frame("https://frame.test/p", "document_end", true);
        assert_eq!(sub_end.len(), 1);
        assert_eq!(sub_end[0].world, "MAIN");
        assert_eq!(sub_end[0].js, vec!["globalThis.dynAf = 1;"]);

        let top_idle = rt.scripts_for_url("https://frame.test/p", "document_idle");
        assert_eq!(top_idle.len(), 2);

        let sub_idle = rt.scripts_for_url_in_frame("https://frame.test/p", "document_idle", true);
        assert_eq!(sub_idle.len(), 1);
        assert_eq!(sub_idle[0].world, "USER_SCRIPT:u_af");
        assert_eq!(sub_idle[0].js, vec!["globalThis.usAf = 1;"]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn phase4a_ext_storage_sqlite_wal_persistence_and_permissions_request_prompt() {
        let tmp = std::env::temp_dir().join(format!("madify-p4a-ext-{}", std::process::id()));
        let ext_dir = tmp.join("ext_p4a");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{
                "manifest_version": 3,
                "name": "Phase4A Ext",
                "version": "1.0",
                "permissions": ["storage"],
                "optional_permissions": ["bookmarks", "downloads"],
                "optional_host_permissions": ["https://*.example.com/*"]
            }"#,
        )
        .unwrap();

        let data_dir = ext_data_dir(&tmp);
        std::fs::create_dir_all(&data_dir).unwrap();
        let legacy_path = data_dir.join("ext_p4a.storage.json");
        std::fs::write(
            &legacy_path,
            r#"{"local":{"legacy":"from_json"},"sync":{"s1":10}}"#,
        )
        .unwrap();

        {
            let rt1 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
            rt1.sync(&[("ext_p4a".into(), ext_dir.clone(), true, false)]);
            assert!(data_dir.join("ext_storage.sqlite").is_file());
            assert!(!legacy_path.exists());
            assert_eq!(
                rt1.handle_rpc("ext_p4a", "storage.get", json!({"area":"local","keys":["legacy"]}), &mut |_| {}).unwrap(),
                json!({"legacy": "from_json"})
            );
            assert_eq!(
                rt1.handle_rpc("ext_p4a", "storage.get", json!({"area":"sync","keys":["s1"]}), &mut |_| {}).unwrap(),
                json!({"s1": 10})
            );

            rt1.handle_rpc(
                "ext_p4a",
                "storage.set",
                json!({"area":"local","items":{"a":1,"b":{"nested":true}}}),
                &mut |_| {},
            )
            .unwrap();
            rt1.handle_rpc(
                "ext_p4a",
                "storage.set",
                json!({"area":"sync","items":{"s2":"ok"}}),
                &mut |_| {},
            )
            .unwrap();
            rt1.handle_rpc(
                "ext_p4a",
                "storage.remove",
                json!({"area":"local","keys":["a"]}),
                &mut |_| {},
            )
            .unwrap();
        }

        {
            let rt2 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
            rt2.sync(&[("ext_p4a".into(), ext_dir.clone(), true, false)]);
            assert_eq!(
                rt2.handle_rpc("ext_p4a", "storage.get", json!({"area":"local","keys":null}), &mut |_| {}).unwrap(),
                json!({"legacy": "from_json", "b": {"nested": true}})
            );
            assert_eq!(
                rt2.handle_rpc("ext_p4a", "storage.get", json!({"area":"sync","keys":null}), &mut |_| {}).unwrap(),
                json!({"s1": 10, "s2": "ok"})
            );

            let kv = OriginKvDb::open(&data_dir.join("ext_storage.sqlite")).unwrap();
            let rows = kv.load_all().unwrap();
            assert_eq!(rows.get("ext_p4a:local").and_then(|m| m.get("legacy")).map(String::as_str), Some("\"from_json\""));
            assert!(rows.get("ext_p4a:local").and_then(|m| m.get("a")).is_none());
            assert_eq!(rows.get("ext_p4a:sync").and_then(|m| m.get("s2")).map(String::as_str), Some("\"ok\""));

            rt2.handle_rpc("ext_p4a", "storage.clear", json!({"area":"local"}), &mut |_| {}).unwrap();
        }

        {
            let rt3 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
            rt3.sync(&[("ext_p4a".into(), ext_dir.clone(), true, false)]);
            assert_eq!(
                rt3.handle_rpc("ext_p4a", "storage.get", json!({"area":"local","keys":null}), &mut |_| {}).unwrap(),
                json!({})
            );
            assert_eq!(
                rt3.handle_rpc("ext_p4a", "storage.get", json!({"area":"sync","keys":null}), &mut |_| {}).unwrap(),
                json!({"s1": 10, "s2": "ok"})
            );

            let mut cmds = Vec::new();
            let err_p = rt3
                .handle_rpc_with_reply(
                    "ext_p4a",
                    "permissions.request",
                    json!({"permissions":["history"]}),
                    None,
                    101,
                    &mut |c| cmds.push(c),
                )
                .unwrap_err();
            assert!(err_p.contains("Optional permission not declared in manifest"));
            assert!(cmds.is_empty());

            let err_o = rt3
                .handle_rpc_with_reply(
                    "ext_p4a",
                    "permissions.request",
                    json!({"origins":["https://evil.test/*"]}),
                    None,
                    102,
                    &mut |c| cmds.push(c),
                )
                .unwrap_err();
            assert!(err_o.contains("Optional permission not declared in manifest"));
            assert!(cmds.is_empty());

            let already = rt3
                .handle_rpc_with_reply(
                    "ext_p4a",
                    "permissions.request",
                    json!({"permissions":["storage"]}),
                    None,
                    103,
                    &mut |c| cmds.push(c),
                )
                .unwrap();
            assert_eq!(already, Some(json!(true)));
            assert!(cmds.is_empty());

            let pending = rt3
                .handle_rpc_with_reply(
                    "ext_p4a",
                    "permissions.request",
                    json!({"permissions":["bookmarks"],"origins":["https://api.example.com/*"]}),
                    None,
                    104,
                    &mut |c| cmds.push(c),
                )
                .unwrap();
            assert_eq!(pending, None);
            assert_eq!(cmds.len(), 1);
            assert!(matches!(
                &cmds[0],
                HostCmd::PermissionsRequest { ext_id, ext_name, permissions, origins, reply_id: 104 }
                if ext_id == "ext_p4a"
                    && ext_name == "Phase4A Ext"
                    && permissions == &vec!["bookmarks".to_string()]
                    && origins == &vec!["https://api.example.com/*".to_string()]
            ));
            assert_eq!(
                rt3.handle_rpc("ext_p4a", "permissions.contains", json!({"permissions":["bookmarks"],"origins":["https://api.example.com/v1"]}), &mut |_| {}).unwrap(),
                json!(false)
            );

            let mut deny_cmds = Vec::new();
            assert!(!rt3.commit_permissions_request(
                "ext_p4a",
                &["bookmarks".into()],
                &["https://api.example.com/*".into()],
                false,
                &mut deny_cmds,
            ));
            assert!(deny_cmds.is_empty());
            assert_eq!(
                rt3.handle_rpc("ext_p4a", "permissions.contains", json!({"permissions":["bookmarks"]}), &mut |_| {}).unwrap(),
                json!(false)
            );

            let mut grant_cmds = Vec::new();
            assert!(rt3.commit_permissions_request(
                "ext_p4a",
                &["bookmarks".into()],
                &["https://api.example.com/*".into()],
                true,
                &mut grant_cmds,
            ));
            assert!(grant_cmds.iter().any(|c| matches!(
                c,
                HostCmd::PermissionsChanged { ext_id, added: true, .. } if ext_id == "ext_p4a"
            )));
            assert_eq!(
                rt3.handle_rpc("ext_p4a", "permissions.contains", json!({"permissions":["bookmarks"],"origins":["https://api.example.com/v1"]}), &mut |_| {}).unwrap(),
                json!(true)
            );

            cmds.clear();
            let re_req = rt3
                .handle_rpc_with_reply(
                    "ext_p4a",
                    "permissions.request",
                    json!({"permissions":["bookmarks"],"origins":["https://api.example.com/*"]}),
                    None,
                    105,
                    &mut |c| cmds.push(c),
                )
                .unwrap();
            assert_eq!(re_req, Some(json!(true)));
            assert!(cmds.is_empty());
        }

        {
            let rt4 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
            rt4.sync(&[("ext_p4a".into(), ext_dir, true, false)]);
            assert_eq!(
                rt4.handle_rpc("ext_p4a", "permissions.contains", json!({"permissions":["bookmarks"],"origins":["https://api.example.com/v1"]}), &mut |_| {}).unwrap(),
                json!(true)
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn phase8_dnr_per_ext_isolation_precedence_regex_cache_and_mv3_rpcs() {
        let tmp = std::env::temp_dir().join(format!("madify-phase8-dnr-{}", std::process::id()));
        let ext_a = tmp.join("ext_a");
        let ext_b = tmp.join("ext_b");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&ext_a).unwrap();
        std::fs::create_dir_all(&ext_b).unwrap();

        // Ext A: high-priority allow & allowAllRequests + equal-priority precedence tests + regex rule.
        std::fs::write(
            ext_a.join("manifest.json"),
            r#"{"manifest_version":3,"name":"ExtA","version":"1.0","permissions":["declarativeNetRequest","storage"],
                "declarative_net_request":{"rule_resources":[{"id":"rs_a","enabled":true,"path":"rules_a.json"}]}}"#,
        )
        .unwrap();
        std::fs::write(
            ext_a.join("rules_a.json"),
            r#"[
                {"id":1,"priority":100,"action":{"type":"allowAllRequests"},"condition":{"urlFilter":"||allow-tab.test^","resourceTypes":["main_frame"]}},
                {"id":2,"priority":100,"action":{"type":"allow"},"condition":{"urlFilter":"||tracker.test^","resourceTypes":["script"]}},
                {"id":3,"priority":10,"action":{"type":"block"},"condition":{"urlFilter":"||only-a-blocks.test^","resourceTypes":["script"]}},
                {"id":10,"priority":5,"action":{"type":"redirect","redirect":{"url":"https://redir.test/a"}},"condition":{"urlFilter":"||tie-block-redir.test^"}},
                {"id":11,"priority":5,"action":{"type":"block"},"condition":{"urlFilter":"||tie-block-redir.test^"}},
                {"id":12,"priority":5,"action":{"type":"redirect","redirect":{"url":"https://redir.test/b"}},"condition":{"urlFilter":"||tie-upgrade-redir.test^"}},
                {"id":13,"priority":5,"action":{"type":"upgradeScheme"},"condition":{"urlFilter":"||tie-upgrade-redir.test^"}},
                {"id":14,"priority":5,"action":{"type":"upgradeScheme"},"condition":{"urlFilter":"||tie-block-upgrade.test^"}},
                {"id":15,"priority":5,"action":{"type":"block"},"condition":{"urlFilter":"||tie-block-upgrade.test^"}},
                {"id":16,"priority":5,"action":{"type":"block"},"condition":{"urlFilter":"||tie-allow-block.test^"}},
                {"id":17,"priority":5,"action":{"type":"allow"},"condition":{"urlFilter":"||tie-allow-block.test^"}},
                {"id":18,"priority":5,"action":{"type":"allowAllRequests"},"condition":{"urlFilter":"||tie-allow-allreq.test^","resourceTypes":["main_frame"]}},
                {"id":19,"priority":5,"action":{"type":"allow"},"condition":{"urlFilter":"||tie-allow-allreq.test^","resourceTypes":["main_frame"]}},
                {"id":20,"priority":1,"action":{"type":"redirect","redirect":{"regexSubstitution":"https://clean.test/\\1"}},"condition":{"regexFilter":"^https://dirty\\.test/item/(\\d+)$"}}
            ]"#,
        )
        .unwrap();

        // Ext B: low-priority block & redirect rules + static rule for updateStaticRules.
        std::fs::write(
            ext_b.join("manifest.json"),
            r#"{"manifest_version":3,"name":"ExtB","version":"1.0","permissions":["declarativeNetRequest"],
                "declarative_net_request":{"rule_resources":[{"id":"rs_b","enabled":true,"path":"rules_b.json"}]}}"#,
        )
        .unwrap();
        std::fs::write(
            ext_b.join("rules_b.json"),
            r#"[
                {"id":1,"priority":1,"action":{"type":"block"},"condition":{"urlFilter":"||tracker.test^","resourceTypes":["script"]}},
                {"id":2,"priority":1,"action":{"type":"block"},"condition":{"urlFilter":"||sub-blocked-by-b.test^","resourceTypes":["script"]}},
                {"id":3,"priority":1,"action":{"type":"redirect","redirect":{"url":"https://safe.test/ok.js"}},"condition":{"urlFilter":"||redir-by-b.test^","resourceTypes":["script"]}}
            ]"#,
        )
        .unwrap();

        {
            let rt = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
            rt.sync(&[
                ("ext_a".into(), ext_a.clone(), true, false),
                ("ext_b".into(), ext_b.clone(), true, false),
            ]);

            // 1. Per-extension DNR isolation: Ext A's prio-100 `allow` MUST NOT suppress Ext B's prio-1 `block`.
            assert_eq!(
                rt.evaluate_dnr_ext("https://tracker.test/t.js", None, "script", Some(1), "GET").verdict,
                DnrVerdict::Block
            );

            // Ext A's prio-100 `allowAllRequests` on main_frame allows Ext A's own prio-10 block,
            // but MUST NOT suppress Ext B's prio-1 block or redirect on the same tab!
            assert_eq!(
                rt.evaluate_dnr_ext("https://allow-tab.test/", None, "main_frame", Some(2), "GET").verdict,
                DnrVerdict::Allow
            );
            assert_eq!(
                rt.evaluate_dnr_ext("https://only-a-blocks.test/a.js", Some("https://allow-tab.test/"), "script", Some(2), "GET").verdict,
                DnrVerdict::Allow
            );
            assert_eq!(
                rt.evaluate_dnr_ext("https://sub-blocked-by-b.test/b.js", Some("https://allow-tab.test/"), "script", Some(2), "GET").verdict,
                DnrVerdict::Block
            );
            assert_eq!(
                rt.evaluate_dnr_ext("https://redir-by-b.test/r.js", Some("https://allow-tab.test/"), "script", Some(2), "GET").verdict,
                DnrVerdict::Redirect("https://safe.test/ok.js".into())
            );

            // 2. Equal-priority MV3 precedence: Allow > AllowAllRequests > Block > UpgradeScheme > Redirect.
            assert_eq!(
                rt.evaluate_dnr_ext("https://tie-block-redir.test/x", None, "script", Some(3), "GET").verdict,
                DnrVerdict::Block
            );
            assert_eq!(
                rt.evaluate_dnr_ext("http://tie-upgrade-redir.test/x", None, "script", Some(3), "GET").verdict,
                DnrVerdict::Redirect("https://tie-upgrade-redir.test/x".into())
            );
            assert_eq!(
                rt.evaluate_dnr_ext("http://tie-block-upgrade.test/x", None, "script", Some(3), "GET").verdict,
                DnrVerdict::Block
            );
            assert_eq!(
                rt.evaluate_dnr_ext("https://tie-allow-block.test/x", None, "script", Some(3), "GET").verdict,
                DnrVerdict::Allow
            );
            // Equal-priority Allow > AllowAllRequests on main_frame => tab does NOT gain allowAllRequests.
            assert_eq!(
                rt.evaluate_dnr_ext("https://tie-allow-allreq.test/", None, "main_frame", Some(4), "GET").verdict,
                DnrVerdict::Allow
            );
            assert_eq!(
                rt.evaluate_dnr_ext("https://only-a-blocks.test/a.js", Some("https://tie-allow-allreq.test/"), "script", Some(4), "GET").verdict,
                DnrVerdict::Block
            );

            // 3. Compiled regexFilter cache reused across repeated requests.
            for id in [101, 202, 303] {
                let d = rt.evaluate_dnr_ext(
                    &format!("https://dirty.test/item/{id}"),
                    None,
                    "script",
                    Some(5),
                    "GET",
                );
                assert_eq!(d.verdict, DnrVerdict::Redirect(format!("https://clean.test/{id}")));
            }
            assert_eq!(rt.inner.lock().unwrap().dnr_regex_cache.len(), 1);

            // 4. uBOL DNR RPCs: updateStaticRules, getDisabledRuleIds, getAvailableStaticRuleCount, setExtensionActionOptions.
            assert_eq!(
                rt.handle_rpc("ext_b", "declarativeNetRequest.getDisabledRuleIds", json!({"rulesetId":"rs_b"}), &mut |_| {}).unwrap(),
                json!([])
            );
            rt.handle_rpc(
                "ext_b",
                "declarativeNetRequest.updateStaticRules",
                json!({"rulesetId":"rs_b","disableRuleIds":[1, 2]}),
                &mut |_| {},
            )
            .unwrap();
            assert_eq!(
                rt.handle_rpc("ext_b", "declarativeNetRequest.getDisabledRuleIds", json!({"rulesetId":"rs_b"}), &mut |_| {}).unwrap(),
                json!([1, 2])
            );
            // With Ext B rule 1 disabled, Ext A's allow on tracker.test now wins cleanly.
            assert_eq!(
                rt.evaluate_dnr_ext("https://tracker.test/t.js", None, "script", Some(6), "GET").verdict,
                DnrVerdict::Allow
            );
            // Re-enable rule 1 (also verifying enableRuleIds wins if an ID appears in both lists).
            rt.handle_rpc(
                "ext_b",
                "declarativeNetRequest.updateStaticRules",
                json!({"rulesetId":"rs_b","disableRuleIds":[1],"enableRuleIds":[1]}),
                &mut |_| {},
            )
            .unwrap();
            assert_eq!(
                rt.handle_rpc("ext_b", "declarativeNetRequest.getDisabledRuleIds", json!({"rulesetId":"rs_b"}), &mut |_| {}).unwrap(),
                json!([2])
            );
            assert_eq!(
                rt.evaluate_dnr_ext("https://tracker.test/t.js", None, "script", Some(6), "GET").verdict,
                DnrVerdict::Block
            );

            let avail = rt
                .handle_rpc("ext_b", "declarativeNetRequest.getAvailableStaticRuleCount", json!({}), &mut |_| {})
                .unwrap();
            assert_eq!(avail, json!(330_000 - 3));

            let mut cmds = Vec::new();
            rt.handle_rpc(
                "ext_b",
                "declarativeNetRequest.setExtensionActionOptions",
                json!({"displayActionCountAsBadgeText": true, "tabUpdate": {"tabId": 6, "increment": 2}}),
                &mut |c| cmds.push(c),
            )
            .unwrap();
            assert!(cmds.iter().any(|c| matches!(c, HostCmd::ActionUpdated)));
            // Tab 6 already had 1 block match on tracker.test + 2 increment = "3".
            assert_eq!(
                rt.handle_rpc("ext_b", "action.getBadgeText", json!({"tabId": 6}), &mut |_| {}).unwrap(),
                json!("3")
            );
            assert_eq!(
                rt.badge_for("ext_b", Some(6)).map(|(t, _, _)| t).as_deref(),
                Some("3")
            );

            // 5. action/browserAction/pageAction setIcon RPCs.
            cmds.clear();
            rt.handle_rpc("ext_a", "action.setIcon", json!({"path": "icons/a16.png"}), &mut |c| cmds.push(c)).unwrap();
            rt.handle_rpc("ext_a", "browserAction.setIcon", json!({"path": {"16": "icons/t16.png"}, "tabId": 6}), &mut |c| cmds.push(c)).unwrap();
            rt.handle_rpc("ext_a", "pageAction.setIcon", json!({"imageData": {"width": 16, "height": 16}, "tabId": 7}), &mut |c| cmds.push(c)).unwrap();
            assert_eq!(cmds.len(), 3);
            assert_eq!(rt.icon_for("ext_a", None), Some(json!({"path": "icons/a16.png"})));
            assert_eq!(rt.icon_for("ext_a", Some(6)), Some(json!({"path": {"16": "icons/t16.png"}})));
            assert_eq!(rt.icon_for("ext_a", Some(7)), Some(json!({"imageData": {"width": 16, "height": 16}})));
            rt.clear_tab_action_state(6);
            assert_eq!(rt.icon_for("ext_a", Some(6)), Some(json!({"path": "icons/a16.png"})));

            // 6. storage.session.setAccessLevel & storage.managed.get / getBytesInUse.
            rt.handle_rpc(
                "ext_a",
                "storage.session.setAccessLevel",
                json!({"accessLevel": "TRUSTED_AND_UNTRUSTED_CONTEXTS"}),
                &mut |_| {},
            )
            .unwrap();
            assert!(rt
                .handle_rpc("ext_a", "storage.session.setAccessLevel", json!({"accessLevel": "BOGUS"}), &mut |_| {})
                .is_err());
            assert_eq!(
                rt.handle_rpc("ext_a", "storage.managed.get", json!({}), &mut |_| {}).unwrap(),
                json!({})
            );
            assert_eq!(
                rt.handle_rpc("ext_a", "storage.managed.get", json!({"keys": {"policyKey": "fallback"}}), &mut |_| {}).unwrap(),
                json!({"policyKey": "fallback"})
            );
            assert_eq!(
                rt.handle_rpc("ext_a", "storage.managed.getBytesInUse", json!({}), &mut |_| {}).unwrap(),
                json!(0)
            );
            assert_eq!(
                rt.handle_rpc("ext_a", "storage.get", json!({"area": "managed"}), &mut |_| {}).unwrap(),
                json!({})
            );
            assert_eq!(
                rt.handle_rpc("ext_a", "storage.getBytesInUse", json!({"area": "managed"}), &mut |_| {}).unwrap(),
                json!(0)
            );
            assert!(rt
                .handle_rpc("ext_a", "storage.set", json!({"area": "managed", "items": {"k": 1}}), &mut |_| {})
                .is_err());

            // 7. i18n.detectLanguage across Unicode scripts & Latin diacritics.
            let ja = rt.handle_rpc("ext_a", "i18n.detectLanguage", json!({"text": "こんにちは世界"}), &mut |_| {}).unwrap();
            assert_eq!(ja["isReliable"], json!(true));
            assert_eq!(ja["languages"][0]["language"], json!("ja"));
            assert_eq!(ja["languages"][0]["percentage"], json!(100));

            let vi = rt.handle_rpc("ext_a", "i18n.detectLanguage", json!({"text": "Xin chào tiếng Việt"}), &mut |_| {}).unwrap();
            assert_eq!(vi["isReliable"], json!(true));
            assert_eq!(vi["languages"][0]["language"], json!("vi"));

            let ko = rt.handle_rpc("ext_a", "i18n.detectLanguage", json!({"text": "안녕하세요"}), &mut |_| {}).unwrap();
            assert_eq!(ko["isReliable"], json!(true));
            assert_eq!(ko["languages"][0]["language"], json!("ko"));

            let ru = rt.handle_rpc("ext_a", "i18n.detectLanguage", json!({"text": "Привет мир"}), &mut |_| {}).unwrap();
            assert_eq!(ru["isReliable"], json!(true));
            assert_eq!(ru["languages"][0]["language"], json!("ru"));

            let empty = rt.handle_rpc("ext_a", "i18n.detectLanguage", json!({"text": "12345 !@#"}), &mut |_| {}).unwrap();
            assert_eq!(empty["isReliable"], json!(false));
            assert_eq!(empty["languages"], json!([]));
        }

        // Verify disabled static rule IDs persist across ExtRuntime reload.
        {
            let rt2 = ExtRuntime::new(tmp.clone(), "en", CookieJar::new(None));
            rt2.sync(&[("ext_b".into(), ext_b, true, false)]);
            assert_eq!(
                rt2.handle_rpc("ext_b", "declarativeNetRequest.getDisabledRuleIds", json!({"rulesetId":"rs_b"}), &mut |_| {}).unwrap(),
                json!([2])
            );
            assert_eq!(
                rt2.evaluate_dnr_ext("https://sub-blocked-by-b.test/b.js", None, "script", Some(1), "GET").verdict,
                DnrVerdict::None
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn phase10_wave1d_css_targets_session_access_host_perm_action_and_external_sender() {
        let tmp = std::env::temp_dir().join(format!("madify-p10-w1d-{}", std::process::id()));
        let ext_a = tmp.join("ext_a");
        let ext_b = tmp.join("ext_b");
        let ext_wild = tmp.join("ext_wild");
        let _ = std::fs::remove_dir_all(&tmp);
        for d in [&ext_a, &ext_b, &ext_wild] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            ext_a.join("manifest.json"),
            r#"{"manifest_version":3,"name":"ExtA","version":"1.0","permissions":["scripting","activeTab","storage"],"host_permissions":["https://allowed.test/*"],"externally_connectable":{"ids":["ext_b"]},"action":{"default_icon":"icon.png"}}"#,
        ).unwrap();
        std::fs::write(ext_a.join("style.css"), "body{color:red}").unwrap();
        std::fs::write(
            ext_b.join("manifest.json"),
            r#"{"manifest_version":3,"name":"ExtB","version":"1.0","permissions":["declarativeNetRequest"],"declarative_net_request":{"rule_resources":[{"id":"rs1","enabled":true,"path":"rules.json"}]}}"#,
        ).unwrap();
        std::fs::write(
            ext_b.join("rules.json"),
            r#"[{"id":1,"priority":1,"action":{"type":"block"},"condition":{"urlFilter":"blocked.test"}}]"#,
        ).unwrap();
        std::fs::write(
            ext_wild.join("manifest.json"),
            r#"{"manifest_version":3,"name":"ExtWild","version":"1.0","externally_connectable":{"ids":["*"]}}"#,
        ).unwrap();

        let rt = ExtRuntime::new(tmp.clone(), "en-US", CookieJar::new(None));
        let dirty_hits = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let dirty_cb = Arc::clone(&dirty_hits);
        rt.set_action_dirty_callback(Some(Arc::new(move || {
            dirty_cb.fetch_add(1, Ordering::Release);
        })));
        rt.sync(&[
            ("ext_a".into(), ext_a, true, false),
            ("ext_b".into(), ext_b, true, false),
            ("ext_wild".into(), ext_wild, true, false),
        ]);
        rt.update_tabs(vec![
            TabSnap { id: 1, index: 0, window_id: 1, active: true, url: "https://allowed.test/p".into(), ..TabSnap::default() },
            TabSnap { id: 2, index: 1, window_id: 1, url: "https://denied.test/p".into(), ..TabSnap::default() },
        ]);

        // Host permission + activeTab grant enforcement.
        assert!(rt.has_host_permission("ext_a", "https://allowed.test/p"));
        assert!(!rt.has_host_permission("ext_a", "https://denied.test/p"));
        assert!(!rt.has_host_or_active_tab("ext_a", "https://denied.test/p", Some(2)));
        assert!(rt.handle_rpc("ext_a", "scripting.executeScript", json!({"target":{"tabId":2},"func":"() => 1"}), &mut |_| {}).is_err());
        assert!(rt.handle_rpc("ext_a", "scripting.insertCSS", json!({"target":{"tabId":2},"css":"a{}"}), &mut |_| {}).is_err());
        assert!(rt.handle_rpc("ext_a", "tabs.executeScript", json!({"tabId":2,"code":"1"}), &mut |_| {}).is_err());
        rt.grant_active_tab("ext_a", 2);
        assert!(rt.has_host_or_active_tab("ext_a", "https://denied.test/p", Some(2)));
        assert!(rt.handle_rpc("ext_a", "scripting.executeScript", json!({"target":{"tabId":2},"func":"() => 1"}), &mut |_| {}).is_ok());

        // insertCSS / removeCSS allFrames, frameIds, and missing file error.
        let mut cmds = Vec::new();
        rt.handle_rpc("ext_a", "scripting.insertCSS", json!({"target":{"tabId":1,"allFrames":true},"files":["style.css"]}), &mut |c| cmds.push(c)).unwrap();
        rt.handle_rpc("ext_a", "scripting.insertCSS", json!({"target":{"tabId":1,"frameIds":[3, 9]},"css":"p{margin:0}"}), &mut |c| cmds.push(c)).unwrap();
        rt.handle_rpc("ext_a", "scripting.removeCSS", json!({"target":{"tabId":1,"frameIds":[3, 9]},"css":"p{margin:0}"}), &mut |c| cmds.push(c)).unwrap();
        let inj_keys: Vec<&str> = cmds.iter().filter_map(|c| match c {
            HostCmd::InjectCss { css_key, .. } => Some(css_key.as_str()),
            _ => None,
        }).collect();
        assert_eq!(inj_keys.len(), 2);
        assert!(inj_keys[0].starts_with("__all_frames__:__inject_"));
        assert!(inj_keys[1].starts_with("__frames__:3,9:__inject_"));
        let rm_key = cmds.iter().find_map(|c| match c {
            HostCmd::RemoveCss { css_key, .. } => css_key.as_deref(),
            _ => None,
        }).unwrap();
        assert_eq!(rm_key, inj_keys[1]);
        assert_eq!(
            rt.handle_rpc("ext_a", "scripting.insertCSS", json!({"target":{"tabId":1},"files":["nope.css"]}), &mut |_| {}).unwrap_err(),
            "file not found: nope.css"
        );

        // storage.session access level enforcement for untrusted contexts.
        rt.handle_rpc_with_reply_ctx("ext_a", "storage.set", json!({"area":"session","items":{"tok":"abc"}}), None, 0, true, &mut |_| {}).unwrap();
        assert!(rt.handle_rpc_with_reply_ctx("ext_a", "storage.get", json!({"area":"session","keys":"tok"}), Some(1), 0, false, &mut |_| {}).is_err());
        assert!(rt.handle_rpc_with_reply_ctx("ext_a", "storage.getBytesInUse", json!({"area":"session"}), Some(1), 0, false, &mut |_| {}).is_err());
        assert!(rt.handle_rpc_with_reply_ctx("ext_a", "storage.set", json!({"area":"session","items":{"x":1}}), Some(1), 0, false, &mut |_| {}).is_err());
        assert!(rt.handle_rpc_with_reply_ctx("ext_a", "storage.remove", json!({"area":"session","keys":"tok"}), Some(1), 0, false, &mut |_| {}).is_err());
        assert!(rt.handle_rpc_with_reply_ctx("ext_a", "storage.clear", json!({"area":"session"}), Some(1), 0, false, &mut |_| {}).is_err());
        assert!(rt.handle_rpc_with_reply_ctx("ext_a", "storage.session.setAccessLevel", json!({"accessLevel":"TRUSTED_AND_UNTRUSTED_CONTEXTS"}), Some(1), 0, false, &mut |_| {}).is_err());
        rt.handle_rpc_with_reply_ctx("ext_a", "storage.session.setAccessLevel", json!({"accessLevel":"TRUSTED_AND_UNTRUSTED_CONTEXTS"}), None, 0, true, &mut |_| {}).unwrap();
        assert_eq!(
            rt.handle_rpc_with_reply_ctx("ext_a", "storage.get", json!({"area":"session","keys":"tok"}), Some(1), 0, false, &mut |_| {}).unwrap(),
            Some(json!({"tok":"abc"}))
        );

        // ext_action_enabled, icon_for, and DNR badge dirty hook.
        assert!(rt.ext_action_enabled("ext_a", Some(1)));
        rt.handle_rpc("ext_a", "action.disable", json!({"tabId":1}), &mut |_| {}).unwrap();
        assert!(!rt.ext_action_enabled("ext_a", Some(1)));
        assert!(rt.ext_action_enabled("ext_a", Some(2)));
        rt.handle_rpc("ext_a", "action.disable", json!({}), &mut |_| {}).unwrap();
        assert!(!rt.ext_action_enabled("ext_a", Some(2)));
        rt.handle_rpc("ext_a", "action.enable", json!({"tabId":1}), &mut |_| {}).unwrap();
        assert!(rt.ext_action_enabled("ext_a", Some(1)));
        assert!(!rt.ext_action_enabled("ext_a", None));
        assert!(rt.icon_for("ext_a", Some(1)).is_some());

        rt.handle_rpc("ext_b", "declarativeNetRequest.setExtensionActionOptions", json!({"displayActionCountAsBadgeText":true}), &mut |_| {}).unwrap();
        assert!(rt.take_action_dirty());
        let before_hits = dirty_hits.load(Ordering::Acquire);
        let d = rt.evaluate_dnr_ext("https://blocked.test/ad.js", None, "script", Some(1), "GET");
        assert_eq!(d.verdict, DnrVerdict::Block);
        assert!(dirty_hits.load(Ordering::Acquire) > before_hits);
        assert!(rt.take_action_dirty());

        // Cross-extension externally_connectable check.
        assert!(rt.allows_external_sender("ext_a", "ext_b"));
        assert!(!rt.allows_external_sender("ext_a", "ext_wild"));
        assert!(rt.allows_external_sender("ext_wild", "ext_a"));
        assert!(!rt.allows_external_sender("ext_b", "ext_a"));
        assert!(!rt.allows_external_sender("missing", "ext_a"));

        // tabs.detectLanguage with sampleText and locale fallback.
        assert_eq!(
            rt.handle_rpc("ext_a", "tabs.detectLanguage", json!({"sampleText":"こんにちは世界"}), &mut |_| {}).unwrap(),
            json!("ja")
        );
        assert_eq!(
            rt.handle_rpc("ext_a", "tabs.detectLanguage", json!({}), &mut |_| {}).unwrap(),
            json!("en")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
