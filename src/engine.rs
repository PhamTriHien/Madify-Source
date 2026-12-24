use crate::app::{key_to_cmd, main_hwnd_raw, post, post_cross, CrossEv, Ev, ExtEv, WM_ENGINE};
use crate::gfx::{Canvas, Image, Surface};
use crate::web::css::{self, CssSheet, CursorKind, FontFaceRule};
use crate::web::dom::{Document, NodeId};
use crate::web::ext_runtime::{ExtRuntime, HostCmd};
use crate::web::html;
use crate::web::js::{extract_module_imports, JsEngine, JsVal, OutExtMsg, PromiseHandle, RuntimeMsgResult};
use crate::web::layout::{self, extract_selected_text, find_text_matches, hit_test, max_content_width, LayoutBox, RectF};
use crate::web::net::{self, CookieJar, HttpRequest, HttpResponse, ERR_BLOCKED, ERR_DNS, ERR_TIMEOUT, ERR_TLS};
use crate::web::paint::{render_page, FindOverlay, FontCache, GdiMetrics, QuickTip};
use crate::web::url::{encode_form_component, ParsedUrl};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Instant;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, DeleteDC, EndPaint, GetDeviceCaps, InvalidateRect, StretchBlt, HDC, HORZRES,
    PAINTSTRUCT, SRCCOPY, VERTRES,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2};
use windows::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Controls::Dialogs::{
    PrintDlgW, PD_NOSELECTION, PD_NOPAGENUMS, PD_RETURNDC, PD_USEDEVMODECOPIESANDCOLLATE,
    PRINTDLGW,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VIRTUAL_KEY, VK_0, VK_BACK, VK_C, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F3,
    VK_NEXT, VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_SHIFT, VK_SPACE, VK_UP, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, KillTimer, LoadCursorW,
    MoveWindow, PostMessageW, SetCursor, SetTimer, ShowWindow, IDC_ARROW, IDC_HAND, IDC_IBEAM,
    IDC_NO, SW_HIDE, SW_SHOW, WINDOW_EX_STYLE, WM_CHAR, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SIZE,
    WM_SYSKEYDOWN, WM_XBUTTONUP, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};

pub use crate::web::net::DlOp;

pub const TIMER_LOOP_ID: usize = 6;
const DEFAULT_UA: &str = concat!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Madify/", env!("CARGO_PKG_VERSION"));

thread_local! {
    pub static ADBLOCK: Cell<bool> = const { Cell::new(true) };
    pub static LOOK: Cell<(bool, u32)> = const { Cell::new((true, 0)) };
    static TR_CFG: RefCell<(String, bool)> = const { RefCell::new((String::new(), false)) };
    static DNS_ON: RefCell<String> = const { RefCell::new(String::new()) };
    pub static BLOCK_COUNT: Cell<u64> = const { Cell::new(0) };
    static ACTIVE_ENV: RefCell<Option<Env>> = const { RefCell::new(None) };
    static PAGES: RefCell<HashMap<isize, Rc<RefCell<PageState>>>> = RefCell::new(HashMap::new());
}

static GLOBAL_BLOCK_COUNT: AtomicU64 = AtomicU64::new(0);
static GLOBAL_ADBLOCK: AtomicBool = AtomicBool::new(true);

pub const POP_ID: u64 = u64::MAX;
pub const DL_HELD: &str = "Ditahan pemeriksaan keamanan";

pub fn set_translate_cfg(lang: &str, quick: bool) {
    TR_CFG.with(|c| *c.borrow_mut() = (lang.into(), quick));
    ACTIVE_ENV.with(|e| {
        if let Some(env) = e.borrow().as_ref() {
            env.ext.set_locale(lang);
        }
    });
}

pub fn dns_active() -> String {
    DNS_ON.with(|d| d.borrow().clone())
}

pub fn why_failed(code: i32) -> Option<(&'static str, &'static str)> {
    match code {
        ERR_DNS | 404 => Some(("Alamat ini tidak ditemukan", "Periksa ejaannya, koneksi internet, atau pilihan DNS")),
        ERR_TIMEOUT | 408 | 504 => Some(("Situs ini terlalu lama menjawab", "Coba lagi sebentar lagi")),
        ERR_TLS => Some(("Koneksi ke situs ini tidak aman", "Sertifikatnya bermasalah, jadi Madify tidak membukanya")),
        ERR_BLOCKED => Some(("Situs ini diblokir", "Diblokir oleh pemblokir iklan atau ekstensi")),
        500..=599 | 4 => Some(("Situs ini tidak bisa dihubungi", "Periksa koneksi internet, lalu coba lagi")),
        _ => None,
    }
}

#[repr(C)]
struct DocInfoW {
    cb_size: i32,
    doc_name: *const u16,
    output: *const u16,
    datatype: *const u16,
    fw_type: u32,
}

#[link(name = "gdi32")]
extern "system" {
    fn StartDocW(hdc: HDC, lpdi: *const DocInfoW) -> i32;
    fn StartPage(hdc: HDC) -> i32;
    fn EndPage(hdc: HDC) -> i32;
    fn EndDoc(hdc: HDC) -> i32;
}

pub struct EngineEnv {
    pub ext: Arc<ExtRuntime>,
    pub jar: Arc<CookieJar>,
    pub private_jar: Arc<CookieJar>,
    bg_engines: RefCell<HashMap<String, JsEngine>>,
    pending_async_replies: RefCell<HashMap<u64, (Option<u64>, bool, String, PromiseHandle)>>,
    next_reply_id: Cell<u64>,
    port_owners: RefCell<HashMap<u64, (String, Option<u64>, bool)>>,
    net_rx: RefCell<mpsc::Receiver<NetEvent>>,
    net_tx: mpsc::Sender<NetEvent>,
}

pub type Env = Rc<EngineEnv>;

#[derive(Clone)]
enum JsTarget {
    Page(u64),
    ContentScript(u64, String),
    Background(String),
}

enum NetEvent {
    PageLoaded { tab_id: u64, seq: u64, url: String, result: Result<HttpResponse, net::NetErr> },
    CssLoaded { tab_id: u64, seq: u64, base_url: String, css: String },
    FontLoaded { tab_id: u64, seq: u64, family: String, bold: bool, italic: bool, bytes: Vec<u8> },
    ImgLoaded { tab_id: u64, seq: u64, src: String, bytes: Vec<u8> },
    ScriptLoaded { tab_id: u64, seq: u64, url: String, code: String, is_module: bool },
    ModuleDepLoaded { tab_id: u64, seq: u64, url: String, code: Result<String, String> },
    JsFetchDone { target: JsTarget, seq: u64, fetch_id: u64, result: Result<HttpResponse, net::NetErr> },
    SubresourceMedia { tab_id: u64, seq: u64, resp: HttpResponse },
    FaviconLoaded { tab_id: u64, bytes: Vec<u8> },
}

#[derive(Default)]
struct ModuleGraph {
    entries: Vec<String>,
    sources: HashMap<String, String>,
    requested: HashSet<String>,
    failed: HashSet<String>,
    namespaces: HashMap<String, JsVal>,
    dyn_waiters: HashMap<String, Vec<crate::web::js::PromiseHandle>>,
}

impl ModuleGraph {
    fn register_source(&mut self, url: String, code: String) -> Vec<String> {
        let mut to_fetch = Vec::new();
        if let Ok(imports) = extract_module_imports(&code) {
            let base = ParsedUrl::parse(&url);
            for spec in imports {
                let resolved = base.as_ref().and_then(|b| b.resolve(&spec)).map(|u| u.raw).unwrap_or(spec);
                if !self.sources.contains_key(&resolved) && self.requested.insert(resolved.clone()) {
                    to_fetch.push(resolved);
                }
            }
        }
        self.sources.insert(url, code);
        to_fetch
    }

    fn eval_ready(&mut self, js: &mut JsEngine) {
        let entries = self.entries.clone();
        let mut visiting = HashSet::new();
        for e in entries {
            self.eval_one(&e, js, &mut visiting);
        }
        let waiters: Vec<String> = self.dyn_waiters.keys().cloned().collect();
        for url in waiters {
            if self.eval_one(&url, js, &mut visiting) {
                if let (Some(list), Some(ns)) = (self.dyn_waiters.remove(&url), self.namespaces.get(&url).cloned()) {
                    for p in list { js.resolve_module_import(p, Ok(ns.clone())); }
                }
            } else if self.failed.contains(&url) {
                if let Some(list) = self.dyn_waiters.remove(&url) {
                    for p in list { js.resolve_module_import(p, Err("module load failed".into())); }
                }
            }
        }
    }

    fn eval_one(&mut self, url: &str, js: &mut JsEngine, visiting: &mut HashSet<String>) -> bool {
        if self.namespaces.contains_key(url) { return true; }
        if self.failed.contains(url) { return false; }
        if visiting.contains(url) { return true; }
        let Some(code) = self.sources.get(url).cloned() else { return false };
        visiting.insert(url.to_string());
        let deps_ok = if let Ok(imports) = extract_module_imports(&code) {
            let base = ParsedUrl::parse(url);
            let mut all_ok = true;
            for spec in imports {
                let resolved = base.as_ref().and_then(|b| b.resolve(&spec)).map(|u| u.raw).unwrap_or(spec);
                if !self.eval_one(&resolved, js, visiting) { all_ok = false; }
            }
            all_ok
        } else { true };
        visiting.remove(url);
        if !deps_ok { return false; }
        if let Ok(ns) = js.eval_module(url, &code, &self.namespaces) {
            self.namespaces.insert(url.to_string(), ns);
            true
        } else {
            self.failed.insert(url.to_string());
            false
        }
    }
}

fn wake_engine() {
    let raw = main_hwnd_raw();
    if raw != 0 {
        let _ = unsafe { PostMessageW(Some(HWND(raw as _)), WM_ENGINE, WPARAM(0), LPARAM(0)) };
    }
}

fn sync_adblock_flag() {
    GLOBAL_ADBLOCK.store(ADBLOCK.get(), Ordering::Relaxed);
    BLOCK_COUNT.set(GLOBAL_BLOCK_COUNT.load(Ordering::Relaxed));
}

pub fn sync_adblock() {
    sync_adblock_flag();
    PAGES.with(|map| {
        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
        for p in pages {
            if let Ok(mut st) = p.try_borrow_mut() {
                if !st.url.is_empty() && !st.suspended {
                    st.apply_adclean_sheet();
                    st.relayout();
                }
            }
        }
    });
}

fn is_domain_match(host: &str, domain: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == domain || h.ends_with(&format!(".{domain}"))
}

fn is_youtube_host(host: &str) -> bool {
    is_domain_match(host, "youtube.com") || is_domain_match(host, "youtube-nocookie.com")
}

fn is_spotify_host(host: &str) -> bool {
    is_domain_match(host, "spotify.com")
}

fn is_spotify_ad_url(url: &str) -> bool {
    let path = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest.split_once('/').map_or("", |(_, p)| p));
    let low = path.to_ascii_lowercase();
    let trimmed = low.split(['?', '#']).next().unwrap_or(&low);
    for seg in ["ads", "ad-logic", "gabo-receiver-service", "slots"] {
        if let Some(idx) = trimmed.find(seg) {
            let before_ok = idx == 0 || trimmed.as_bytes()[idx - 1] == b'/';
            let after_idx = idx + seg.len();
            let after_ok = after_idx == trimmed.len()
                || !trimmed.as_bytes()[after_idx].is_ascii_alphanumeric()
                    && trimmed.as_bytes()[after_idx] != b'_';
            if before_ok && after_ok {
                return true;
            }
        }
    }
    false
}

fn adclean_css(host: &str) -> String {
    let mut css = String::from(
        "ins.adsbygoogle,.adsbygoogle,[data-ad-client],[data-ad-slot],[id^=\"google_ads_\"],[id^=\"div-gpt-ad\"],[id^=\"gpt-\"],iframe[src*=\"googlesyndication\"],iframe[src*=\"doubleclick\"],iframe[src*=\"adservice\"],iframe[src*=\"/ads/\"],.ad-banner,.ad-container,.ad-wrapper,.ad-slot,.adslot,.advertisement,[class*=\"sponsored-\"]{display:none!important}",
    );
    if is_youtube_host(host) {
        css.push_str(
            " .video-ads,.ytp-ad-module,.ytp-ad-overlay-container,.ytp-ad-image-overlay,.ytp-ad-player-overlay,.ytp-ad-player-overlay-layout,ytd-ad-slot-renderer,ytd-in-feed-ad-layout-renderer,ytd-banner-promo-renderer,ytd-promoted-sparkles-web-renderer,ytd-display-ad-renderer,ytd-companion-slot-renderer,#masthead-ad,#player-ads,ytmusic-mealbar-promo-renderer,ytd-ad-inline-playback-meta-block{display:none!important}",
        );
    }
    if is_spotify_host(host) {
        css.push_str(
            " [data-testid=\"ad-slot-container\"],[data-testid=\"hpto-container\"],.ad-container,[aria-label=\"Advertisement\"]{display:none!important}",
        );
    }
    css
}

fn adclean_js(host: &str) -> Option<&'static str> {
    if is_youtube_host(host) {
        Some(
            r#"(()=>{
const scrub=o=>{if(!o||typeof o!=="object")return o;delete o.adPlacements;delete o.adSlots;delete o.playerAds;delete o.adBreakHeartbeatParams;if(o.playerResponse)scrub(o.playerResponse);return o;};
const jp=JSON.parse;
JSON.parse=(t,r)=>{const v=jp(t,r);if(v&&typeof v==="object"&&(v.adPlacements||v.adSlots||v.playerAds||v.playerResponse))scrub(v);return v;};
})();"#,
        )
    } else if is_spotify_host(host) {
        Some(
            r#"(()=>{
const AD=/\/(ads|ad-logic|gabo-receiver-service|slots)\b/i;
const origFetch=fetch;
fetch=(u,opts)=>{const s=typeof u==="string"?u:(u&&u.url)||"";if(AD.test(s))return Promise.resolve({ok:true,status:200,statusText:"OK",text:()=>Promise.resolve("{}"),json:()=>Promise.resolve({})});return origFetch(u,opts);};
})();"#,
        )
    } else {
        None
    }
}

const STORE_BAD_PHRASES: &[&str] = &[
    "switch to chrome",
    "get chrome",
    "choose chrome",
    "download chrome",
    "install chrome",
    "available on chrome",
    "to add this extension",
    "chuyển sang chrome",
    "tải chrome",
    "cài đặt chrome",
    "beralih ke chrome",
    "unduh chrome",
    "cambiar a chrome",
    "descargar chrome",
    "切换到 chrome",
    "下载 chrome",
];

const STORE_BANNER_PREFIXES: &[&str] = &[
    "switch to chrome",
    "chuyển sang chrome",
    "beralih ke chrome",
    "cambiar a chrome",
    "切换到 chrome",
    "切换到chrome",
];

fn is_chrome_web_store(url: &str) -> bool {
    url.starts_with("https://chromewebstore.google.com/")
        || url.starts_with("https://chrome.google.com/webstore/")
}

fn is_store_bad(text: &str) -> bool {
    let low = text.to_lowercase();
    STORE_BAD_PHRASES.iter().any(|p| low.contains(p))
}

fn hide_elem(doc: &mut Document, id: NodeId) -> bool {
    let cur = doc.get_attr(id, "style").unwrap_or("").to_string();
    if cur.to_ascii_lowercase().contains("display:none!important") {
        return false;
    }
    let next = if cur.trim().is_empty() {
        "display:none!important".to_string()
    } else {
        format!("{};display:none!important", cur.trim_end_matches(';'))
    };
    doc.set_attr(id, "style", &next);
    true
}

fn scrub_chrome_web_store(doc: &mut Document) -> bool {
    let mut changed = false;
    let dialogs = doc.query_selector_all(doc.root, "[role=\"dialog\"],[role=\"alertdialog\"]");
    for id in dialogs {
        if is_store_bad(&doc.text_content(id)) {
            doc.remove_node(id);
            changed = true;
        }
    }
    let controls = doc.query_selector_all(doc.root, "a,button,[role=\"button\"]");
    for id in controls {
        let txt = doc.text_content(id);
        let t = txt.trim();
        let aria = doc.get_attr(id, "aria-label").unwrap_or("").trim();
        let label = if !t.is_empty() { t } else { aria };
        if !label.is_empty() && label.chars().count() < 40 && is_store_bad(label) {
            changed |= hide_elem(doc, id);
        }
    }
    let alerts = doc.query_selector_all(doc.root, "div[role=\"alert\"],section,div");
    for id in alerts {
        let txt = doc.text_content(id);
        let t = txt.trim();
        if !t.is_empty() && t.chars().count() < 90 {
            let low = t.to_lowercase();
            if STORE_BANNER_PREFIXES.iter().any(|p| low.starts_with(p)) {
                changed |= hide_elem(doc, id);
            }
        }
    }
    changed
}

fn closest_store_install_button(doc: &Document, mut id: NodeId) -> bool {
    loop {
        if let Some(e) = doc.elem(id) {
            let is_btn = e.tag == "button"
                || e.get_attr("role").is_some_and(|r| r.eq_ignore_ascii_case("button"));
            if is_btn {
                let txt = doc.text_content(id).to_lowercase();
                let aria = e.get_attr("aria-label").unwrap_or("").to_lowercase();
                return txt.contains("chrome") || aria.contains("chrome");
            }
        }
        let Some(p) = doc.parent_of(id) else { return false };
        id = p;
    }
}

fn classify_and_post_media(tab_id: u64, resp: &HttpResponse, referer: &str, jar: &CookieJar) {
    let ct = resp.content_type.to_ascii_lowercase();
    let cd = resp.content_disposition.to_ascii_lowercase();
    let cl_s = resp.content_length.map(|n| n.to_string()).unwrap_or_default();
    let base_for_media = ParsedUrl::parse(&resp.final_url);
    let origin_s = base_for_media.as_ref().map(ParsedUrl::origin).unwrap_or_default();
    let cookie_s = base_for_media.as_ref().map(|u| jar.header_for(u)).unwrap_or_default();
    if let Some(item) = crate::media::classify_response(
        &resp.final_url,
        resp.status as i32,
        &ct,
        &cl_s,
        &resp.content_range,
        &cd,
        referer,
        &origin_s,
        DEFAULT_UA,
        &cookie_s,
    ) {
        post(Ev::MediaFound(tab_id, item));
    }
}

pub fn create_env(dir: &Path, dns: &str, _grab: &str, _lean: bool) -> windows::core::Result<()> {
    DNS_ON.with(|d| *d.borrow_mut() = dns.into());
    let _ = net::configure_doh(dns);
    sync_adblock_flag();
    let cookie_file = dir.join("cookies.json");
    let jar = CookieJar::new(Some(cookie_file));
    let private_jar = CookieJar::new(None);
    let ext = ExtRuntime::new(dir.to_path_buf(), crate::lang::code(), jar.clone());
    let (net_tx, net_rx) = mpsc::channel();
    let env = Rc::new(EngineEnv {
        ext,
        jar,
        private_jar,
        bg_engines: RefCell::new(HashMap::new()),
        pending_async_replies: RefCell::new(HashMap::new()),
        next_reply_id: Cell::new(1),
        port_owners: RefCell::new(HashMap::new()),
        net_rx: RefCell::new(net_rx),
        net_tx,
    });
    ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
    post(Ev::EnvReady(Ok(env)));
    Ok(())
}

pub struct ViewHandle {
    pub hwnd: HWND,
    state: Rc<RefCell<PageState>>,
}

impl ViewHandle {
    pub fn close(&self) {
        PAGES.with(|p| { p.borrow_mut().remove(&(self.hwnd.0 as isize)); });
        let (env, tab_id) = {
            let st = self.state.borrow();
            (st.env.clone(), st.tab_id)
        };
        env.ext.clear_tab_action_state(tab_id);
        unsafe { let _ = DestroyWindow(self.hwnd); }
        rearm_loop_timer(&env);
    }
}

enum PendingScript {
    Inline(String),
    External(String),
}

struct PageState {
    tab_id: u64,
    hwnd: HWND,
    env: Env,
    jar: Arc<CookieJar>,
    doc: Rc<RefCell<Document>>,
    sheets: Vec<(Option<String>, CssSheet)>,
    layout: Option<LayoutBox>,
    total_w: f32,
    total_h: f32,
    images: HashMap<String, Rc<Image>>,
    js: JsEngine,
    ext_worlds: HashMap<String, JsEngine>,
    requested_fonts: HashSet<String>,
    modules: ModuleGraph,
    pending_scripts: VecDeque<PendingScript>,
    waiting_script: Option<String>,
    defer_scripts: Vec<String>,
    base_url_override: Option<String>,
    last_dom_ver: u64,
    history: Vec<String>,
    hist_idx: usize,
    url: String,
    nav_seq: u64,
    scroll_x: f32,
    scroll_y: f32,
    sb_drag: bool,
    sb_drag_off: f32,
    zoom: f32,
    dark: bool,
    vw: i32,
    vh: i32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    cursor: CursorKind,
    drag_start: Option<f32>,
    selection: Option<(f32, f32)>,
    last_mouse: (i32, i32),
    find_open: bool,
    find_query: String,
    find_matches: Vec<RectF>,
    find_idx: usize,
    quick_on: bool,
    quick_rid: u64,
    quick_pos: (i32, i32),
    quick_tip: Option<(i32, i32, String)>,
    fonts: FontCache,
    tr_orig: HashMap<NodeId, String>,
    tr_nav_seq: u64,
    tr_node_ids: Vec<NodeId>,
    tr_active: bool,
    reader_orig_html: Option<String>,
    reader_orig_sheets: Option<Vec<(Option<String>, CssSheet)>>,
    suspended: bool,
}

impl PageState {
    fn update_find_matches(&mut self) {
        if self.find_query.trim().is_empty() {
            self.find_matches.clear();
            self.find_idx = 0;
        } else if let Some(root) = self.layout.as_ref() {
            self.find_matches = find_text_matches(root, &self.find_query);
            if self.find_matches.is_empty() {
                self.find_idx = 0;
            } else {
                self.find_idx %= self.find_matches.len();
                self.scroll_to_active_match();
            }
        }
        unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
    }

    fn scroll_to_active_match(&mut self) {
        let Some(m) = self.find_matches.get(self.find_idx).copied() else { return };
        let vh = self.vh.max(1) as f32;
        let vw = self.vw.max(1) as f32;
        let max_sy = (self.total_h - vh).max(0.0);
        let max_sx = (self.total_w - vw).max(0.0);
        if m.y < self.scroll_y + 40.0 || m.y + m.h > self.scroll_y + vh - 24.0 {
            self.scroll_y = (m.y - vh * 0.35).clamp(0.0, max_sy);
        }
        if m.x < self.scroll_x || m.x + m.w > self.scroll_x + vw {
            self.scroll_x = (m.x - 40.0).clamp(0.0, max_sx);
        }
    }

    fn relayout(&mut self) {
        let z = self.zoom.max(0.25);
        let eff_vw = (self.vw.max(1) as f32) / z;
        let eff_vh = (self.vh.max(1) as f32) / z;
        let plain_sheets: Vec<CssSheet> = self.sheets.iter().map(|(_, s)| s.clone()).collect();
        let doc_ref = self.doc.borrow();
        let styles = css::compute_styles(
            &doc_ref,
            &plain_sheets,
            self.dark,
            eff_vw,
            eff_vh,
            self.hovered,
            self.focused,
        );
        let img_sizes: HashMap<String, (u32, u32)> = self
            .images
            .iter()
            .map(|(k, img)| {
                let (w, h) = img.size();
                (k.clone(), (w.max(1) as u32, h.max(1) as u32))
            })
            .collect();
        let metrics = GdiMetrics::new(&self.fonts.webfonts);
        let (root, total_h) = layout::build_layout(
            &doc_ref,
            &styles,
            self.vw.max(1) as f32,
            self.vh.max(1) as f32,
            self.zoom,
            self.focused,
            &metrics,
            &img_sizes,
        );
        self.last_dom_ver = doc_ref.mutation_ver;
        drop(doc_ref);
        self.total_w = max_content_width(&root);
        if self.find_open && !self.find_query.trim().is_empty() {
            self.find_matches = find_text_matches(&root, &self.find_query);
            if !self.find_matches.is_empty() {
                self.find_idx %= self.find_matches.len();
            } else {
                self.find_idx = 0;
            }
        } else {
            self.find_matches.clear();
        }
        self.layout = Some(root);
        self.total_h = total_h;
        let max_sx = (self.total_w - self.vw.max(1) as f32).max(0.0);
        let max_sy = (self.total_h - self.vh.max(1) as f32).max(0.0);
        self.scroll_x = self.scroll_x.clamp(0.0, max_sx);
        self.scroll_y = self.scroll_y.clamp(0.0, max_sy);
        unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
    }

    fn flush_js_all(&mut self) {
        let seq = self.nav_seq;
        let tab_id = self.tab_id;
        let env = self.env.clone();
        let jar = self.jar.clone();
        let initiator = self.url.clone();

        self.js.flush_mutations();
        let (cmds, fetches, page_msgs, dyn_imps, nav) = drain_engine_outputs(&mut self.js);
        for cmd in cmds { post_cross(CrossEv::ExtRpc(cmd)); }
        for req in fetches { spawn_js_fetch(&env, &jar, JsTarget::Page(tab_id), seq, &initiator, req); }
        for (spec, prom) in dyn_imps {
            let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
            let resolved = ParsedUrl::parse(base_str).and_then(|b| b.resolve(&spec)).map(|u| u.raw).unwrap_or(spec);
            self.modules.dyn_waiters.entry(resolved.clone()).or_default().push(prom);
            if !self.modules.sources.contains_key(&resolved) && self.modules.requested.insert(resolved.clone()) {
                self.spawn_module_fetch(seq, resolved);
            }
        }
        { let s = &mut *self; s.modules.eval_ready(&mut s.js); }

        let mut world_msgs = Vec::new();
        let world_ids: Vec<String> = self.ext_worlds.keys().cloned().collect();
        for eid in world_ids {
            if let Some(w) = self.ext_worlds.get_mut(&eid) {
                w.flush_mutations();
                let (wcmds, wfetches, wmsgs, _, _) = drain_engine_outputs(w);
                for cmd in wcmds { post_cross(CrossEv::ExtRpc(cmd)); }
                for req in wfetches { spawn_js_fetch(&env, &jar, JsTarget::ContentScript(tab_id, eid.clone()), seq, &initiator, req); }
                world_msgs.extend(wmsgs);
            }
        }
        if !page_msgs.is_empty() {
            route_ext_messages(&env, page_msgs, Some(tab_id), Some(&mut self.js), Some(&mut self.ext_worlds));
        }
        if !world_msgs.is_empty() {
            route_ext_messages(&env, world_msgs, Some(tab_id), None, Some(&mut self.ext_worlds));
        }

        if let Some(next_url) = nav {
            let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
            if let Some(base) = ParsedUrl::parse(base_str) {
                if let Some(resolved) = base.resolve(&next_url) {
                    self.navigate(&resolved.raw, true);
                }
            }
        }
    }

    fn emit_media_dom(&self) {
        let Some(base) = ParsedUrl::parse(&self.url) else { return };
        if let Some(json) = self.doc.borrow().extract_media_dom_json(&base, DEFAULT_UA) {
            post(Ev::MediaDom(self.tab_id, json));
        }
    }

    fn queue_sheet_fonts(&mut self, seq: u64, sheet: &CssSheet) {
        let base_str = sheet.base_url.as_deref().unwrap_or(&self.url);
        let Some(base) = ParsedUrl::parse(base_str) else { return };
        for ff in &sheet.font_faces {
            if let Some(url) = pick_font_url(ff, &base) {
                if self.requested_fonts.insert(url.clone()) {
                    let tx = self.env.net_tx.clone();
                    let jar = self.jar.clone();
                    let ext = self.env.ext.clone();
                    let tab_id = self.tab_id;
                    let initiator = self.url.clone();
                    let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
                    let family = ff.family.clone();
                    let bold = ff.weight_bold;
                    let italic = ff.italic;
                    std::thread::spawn(move || {
                        if let Ok(resp) = net::fetch(
                            &HttpRequest::get(&url),
                            &jar,
                            &ext,
                            adblock,
                            Some(&initiator),
                            "font",
                            &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); },
                        ) {
                            if resp.status < 400 && !resp.body.is_empty() {
                                let _ = tx.send(NetEvent::FontLoaded { tab_id, seq, family, bold, italic, bytes: resp.body });
                                wake_engine();
                            }
                        }
                    });
                }
            }
        }
    }

    fn apply_adclean_sheet(&mut self) {
        self.sheets.retain(|(owner, _)| owner.as_deref() != Some("__madify_adclean"));
        if ADBLOCK.get() {
            let host = ParsedUrl::parse(&self.url).map(|u| u.host).unwrap_or_default();
            let sheet = css::parse_css(&adclean_css(&host));
            self.sheets.push((Some("__madify_adclean".into()), sheet));
        }
    }

    fn queue_doc_images(&self, seq: u64) {
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let Some(base) = ParsedUrl::parse(base_str) else { return };
        let img_srcs: Vec<(String, String)> = {
            let doc = self.doc.borrow();
            let mut list = Vec::new();
            for id in doc.iter_elements(doc.root) {
                if doc.elem(id).is_some_and(|e| e.tag == "img") {
                    if let Some(src) = doc.get_attr(id, "src").filter(|s| !s.is_empty()) {
                        if let Some(resolved) = base.resolve(src) {
                            list.push((src.to_string(), resolved.raw));
                        }
                    }
                }
            }
            list
        };
        for (raw_src, full_url) in img_srcs.into_iter().take(24) {
            self.spawn_subresource(seq, full_url, "image", raw_src);
        }
    }

    fn pump_scripts(&mut self) -> bool {
        let seq = self.nav_seq;
        while self.waiting_script.is_none() {
            let Some(next) = self.pending_scripts.pop_front() else {
                if !self.defer_scripts.is_empty() {
                    let deferred = std::mem::take(&mut self.defer_scripts);
                    for u in deferred {
                        self.pending_scripts.push_back(PendingScript::External(u));
                    }
                    continue;
                }
                return true;
            };
            match next {
                PendingScript::Inline(code) => {
                    let _ = self.js.eval(&code);
                }
                PendingScript::External(url) => {
                    self.waiting_script = Some(url.clone());
                    self.spawn_subresource(seq, url, "script", String::new());
                    return false;
                }
            }
        }
        false
    }

    fn navigate(&mut self, raw_url: &str, push_hist: bool) {
        sync_adblock_flag();
        self.nav_seq += 1;
        let seq = self.nav_seq;
        self.url = raw_url.to_string();
        self.base_url_override = None;
        self.pending_scripts.clear();
        self.waiting_script = None;
        self.defer_scripts.clear();
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
        self.sb_drag = false;
        self.selection = None;
        self.focused = None;
        self.quick_tip = None;
        self.find_matches.clear();
        self.tr_orig.clear();
        self.tr_node_ids.clear();
        self.tr_nav_seq = 0;
        self.tr_active = false;
        self.reader_orig_html = None;
        self.reader_orig_sheets = None;
        if push_hist {
            self.history.truncate(self.hist_idx + 1);
            self.history.push(raw_url.to_string());
            self.hist_idx = self.history.len() - 1;
        }
        post(Ev::Loading(self.tab_id));
        post(Ev::Nav(self.tab_id, self.hist_idx > 0, self.hist_idx + 1 < self.history.len()));

        if let Some(cid) = crate::crx::download_id(raw_url, "") {
            post(Ev::InstallCrx(cid));
            return;
        }
        broadcast_bg_event(
            &self.env,
            "webNavigation.onBeforeNavigate",
            vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0 })],
        );

        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = self.env.ext.clone();
        let tab_id = self.tab_id;
        let url_owned = raw_url.to_string();
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        std::thread::spawn(move || {
            let res = net::fetch(
                &HttpRequest::get(&url_owned),
                &jar,
                &ext,
                adblock,
                None,
                "main_frame",
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); },
            );
            let _ = tx.send(NetEvent::PageLoaded { tab_id, seq, url: url_owned, result: res });
            wake_engine();
        });
    }

    fn run_content_phase(&mut self, phase: &str) {
        let matched = self.env.ext.scripts_for_url(&self.url, phase);
        for ms in matched {
            for c in ms.css {
                let sheet = css::parse_css_with_base(&c, Some(format!("chrome-extension://{}/", ms.ext_id)));
                self.queue_sheet_fonts(self.nav_seq, &sheet);
                self.sheets.push((Some(ms.ext_id.clone()), sheet));
            }
            if ms.js.is_empty() { continue; }
            if ms.world.eq_ignore_ascii_case("MAIN") {
                for j in ms.js { let _ = self.js.eval(&j); }
            } else {
                let doc_rc = self.doc.clone();
                let url = self.url.clone();
                let ext = self.env.ext.clone();
                let jar = self.jar.clone();
                let w = self.ext_worlds.entry(ms.ext_id.clone()).or_insert_with(|| {
                    let mut eng = JsEngine::new(Some(doc_rc), &url, Some(ext), Some(&ms.ext_id));
                    eng.set_cookie_jar(jar);
                    eng
                });
                for j in ms.js { let _ = w.eval(&j); }
            }
        }
    }

    fn spawn_module_fetch(&self, seq: u64, url: String) {
        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = self.env.ext.clone();
        let tab_id = self.tab_id;
        let initiator = self.url.clone();
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        std::thread::spawn(move || {
            let res = net::fetch(
                &HttpRequest::get(&url),
                &jar,
                &ext,
                adblock,
                Some(&initiator),
                "script",
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); },
            )
            .map(|r| if r.status < 400 { Ok(r.text()) } else { Err(format!("HTTP {}", r.status)) })
            .unwrap_or_else(|e| Err(format!("net error {}", e.code)));
            let _ = tx.send(NetEvent::ModuleDepLoaded { tab_id, seq, url, code: res });
            wake_engine();
        });
    }

    fn on_page_loaded(&mut self, seq: u64, _req_url: String, result: Result<HttpResponse, net::NetErr>) {
        sync_adblock_flag();
        if seq != self.nav_seq { return; }
        let resp = match result {
            Ok(r) => r,
            Err(e) => { post(Ev::Loaded(self.tab_id, false, e.code)); return; }
        };

        let ct = resp.content_type.to_ascii_lowercase();
        let cd = resp.content_disposition.to_ascii_lowercase();
        classify_and_post_media(self.tab_id, &resp, &self.url, &self.jar);
        if cd.contains("attachment")
            || (!ct.is_empty()
                && !ct.contains("html")
                && !ct.contains("xml")
                && !ct.contains("text/")
                && !ct.contains("javascript")
                && !ct.contains("json"))
        {
            let suggested = net::parse_cd_name(&resp.content_disposition);
            start_download(self.tab_id, &resp.final_url, suggested.as_deref(), Some(self.jar.clone()), Some(self.url.clone()));
            post(Ev::Loaded(self.tab_id, true, 0));
            return;
        }

        self.url = resp.final_url.clone();
        if let Some(last) = self.history.get_mut(self.hist_idx) { *last = resp.final_url.clone(); }
        self.env.ext.clear_tab_action_state(self.tab_id);
        post(Ev::Source(self.tab_id, resp.final_url.clone(), true));
        broadcast_bg_event(
            &self.env,
            "webNavigation.onCommitted",
            vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0 })],
        );

        let doc = html::parse_html(&resp.text());
        let title = doc.title();
        if !title.is_empty() { post(Ev::Title(self.tab_id, title)); }

        let page_base = ParsedUrl::parse(&resp.final_url);
        let eff_base = doc
            .base_href()
            .and_then(|bh| page_base.as_ref().and_then(|pb| pb.resolve(&bh)))
            .or_else(|| page_base.clone());
        self.base_url_override = eff_base.as_ref().map(|b| b.raw.clone());
        let base_str = self.base_url_override.clone().unwrap_or_else(|| resp.final_url.clone());
        let inline_sheets: Vec<CssSheet> = doc
            .inline_styles()
            .into_iter()
            .map(|s| css::parse_css_with_base(&s, Some(base_str.clone())))
            .collect();
        let ext_css = eff_base.as_ref().map(|b| doc.stylesheet_urls(b)).unwrap_or_default();
        let favs = eff_base.as_ref().map(|b| doc.favicon_urls(b)).unwrap_or_default();
        let scripts = eff_base.as_ref().map(|b| doc.scripts(b)).unwrap_or_default();

        let doc_rc = Rc::new(RefCell::new(doc));
        self.doc = doc_rc.clone();
        self.images.clear();
        self.fonts.clear_all();
        self.requested_fonts.clear();
        self.ext_worlds.clear();
        self.modules = ModuleGraph::default();
        self.pending_scripts.clear();
        self.waiting_script = None;
        self.defer_scripts.clear();
        self.sheets = inline_sheets.into_iter().map(|s| (None, s)).collect();
        self.apply_adclean_sheet();

        let ext_id_opt = page_base.as_ref().filter(|b| b.scheme == "chrome-extension").map(|b| b.host.clone());
        let mut js = JsEngine::new(Some(doc_rc), &self.url, Some(self.env.ext.clone()), ext_id_opt.as_deref());
        js.set_cookie_jar(self.jar.clone());
        if ADBLOCK.get() {
            if let Some(code) = page_base.as_ref().and_then(|b| adclean_js(&b.host)) {
                let _ = js.eval(code);
            }
        }
        self.js = js;

        for (_, sh) in self.sheets.clone() {
            self.queue_sheet_fonts(seq, &sh);
        }

        self.run_content_phase("document_start");
        self.run_content_phase("document_end");
        post(Ev::Dom(self.tab_id));
        broadcast_bg_event(
            &self.env,
            "webNavigation.onDOMContentLoaded",
            vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0 })],
        );

        let mut mod_idx = 0usize;
        for tag in scripts {
            if tag.is_module {
                if let Some(remote_url) = tag.src {
                    self.modules.entries.push(remote_url.clone());
                    if self.modules.requested.insert(remote_url.clone()) {
                        self.spawn_module_fetch(seq, remote_url);
                    }
                } else {
                    mod_idx += 1;
                    let mod_url = format!("{}#inline-module-{mod_idx}", self.url);
                    self.modules.entries.push(mod_url.clone());
                    let deps = self.modules.register_source(mod_url, tag.code);
                    for dep in deps { self.spawn_module_fetch(seq, dep); }
                }
            } else if let Some(remote_url) = tag.src {
                if tag.is_async {
                    self.spawn_subresource(seq, remote_url, "script", String::new());
                } else if tag.is_defer {
                    self.defer_scripts.push(remote_url);
                } else {
                    self.pending_scripts.push_back(PendingScript::External(remote_url));
                }
            } else {
                self.pending_scripts.push_back(PendingScript::Inline(tag.code));
            }
        }
        let scripts_done = self.pump_scripts();
        self.modules.eval_ready(&mut self.js);
        if scripts_done {
            self.run_content_phase("document_idle");
        }
        self.flush_js_all();
        if is_chrome_web_store(&self.url) {
            scrub_chrome_web_store(&mut self.doc.borrow_mut());
        }
        self.emit_media_dom();

        let new_title = self.doc.borrow().title();
        if !new_title.is_empty() { post(Ev::Title(self.tab_id, new_title)); }

        self.relayout();
        post(Ev::Loaded(self.tab_id, true, 0));
        broadcast_bg_event(
            &self.env,
            "webNavigation.onCompleted",
            vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0 })],
        );

        for css_url in ext_css.into_iter().take(12) {
            self.spawn_subresource(seq, css_url, "stylesheet", String::new());
        }
        self.queue_doc_images(seq);
        if let Some(fav_url) = favs.into_iter().next().or_else(|| page_base.map(|b| format!("{}/favicon.ico", b.origin()))) {
            self.spawn_subresource(seq, fav_url, "favicon", String::new());
        }
    }

    fn spawn_subresource(&self, seq: u64, url: String, kind: &'static str, orig_key: String) {
        sync_adblock_flag();
        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = self.env.ext.clone();
        let tab_id = self.tab_id;
        let initiator = self.url.clone();
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        std::thread::spawn(move || {
            let res = net::fetch(
                &HttpRequest::get(&url),
                &jar,
                &ext,
                adblock,
                Some(&initiator),
                kind,
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); },
            );
            let Ok(resp) = res else {
                if kind == "script" {
                    let _ = tx.send(NetEvent::ScriptLoaded { tab_id, seq, url, code: String::new(), is_module: false });
                    wake_engine();
                }
                return;
            };
            if resp.status >= 400 {
                if kind == "script" {
                    let _ = tx.send(NetEvent::ScriptLoaded { tab_id, seq, url, code: String::new(), is_module: false });
                    wake_engine();
                }
                return;
            }
            let ct = resp.content_type.to_ascii_lowercase();
            if ct.starts_with("video/") || ct.starts_with("audio/") || ct.contains("mpegurl") {
                let _ = tx.send(NetEvent::SubresourceMedia { tab_id, seq, resp });
                wake_engine();
                return;
            }
            let ev = match kind {
                "stylesheet" => { let u = resp.final_url.clone(); NetEvent::CssLoaded { tab_id, seq, base_url: u, css: resp.text() } }
                "image" => NetEvent::ImgLoaded { tab_id, seq, src: orig_key, bytes: resp.body },
                "script" => NetEvent::ScriptLoaded { tab_id, seq, url, code: resp.text(), is_module: false },
                "favicon" => NetEvent::FaviconLoaded { tab_id, bytes: resp.body },
                _ => return,
            };
            let _ = tx.send(ev);
            wake_engine();
        });
    }

    fn submit_form(&mut self, form: NodeId, btn: Option<NodeId>) {
        sync_adblock_flag();
        let (method, action) = {
            let d = self.doc.borrow();
            let m = d.get_attr(form, "method").unwrap_or("get").to_ascii_uppercase();
            let a = d.get_attr(form, "action").unwrap_or("").to_string();
            (m, a)
        };
        let fields = self.doc.borrow().collect_form_data(form, btn);
        let encoded = fields
            .iter()
            .map(|(k, v)| format!("{}={}", encode_form_component(k), encode_form_component(v)))
            .collect::<Vec<_>>()
            .join("&");
        let Some(base) = ParsedUrl::parse(&self.url) else { return };
        let target = if action.is_empty() { base } else { let Some(r) = base.resolve(&action) else { return }; r };
        if method == "POST" {
            self.nav_seq += 1;
            let seq = self.nav_seq;
            self.url = target.raw.clone();
            self.base_url_override = None;
            self.pending_scripts.clear();
            self.waiting_script = None;
            self.defer_scripts.clear();
            self.scroll_y = 0.0;
            self.selection = None;
            self.focused = None;
            self.tr_orig.clear();
            self.tr_node_ids.clear();
            self.tr_nav_seq = 0;
            self.tr_active = false;
            self.reader_orig_html = None;
            self.reader_orig_sheets = None;
            self.history.truncate(self.hist_idx + 1);
            self.history.push(target.raw.clone());
            self.hist_idx = self.history.len() - 1;
            post(Ev::Loading(self.tab_id));
            post(Ev::Nav(self.tab_id, self.hist_idx > 0, self.hist_idx + 1 < self.history.len()));
            broadcast_bg_event(
                &self.env,
                "webNavigation.onBeforeNavigate",
                vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0 })],
            );
            let tx = self.env.net_tx.clone();
            let jar = self.jar.clone();
            let ext = self.env.ext.clone();
            let tab_id = self.tab_id;
            let url_owned = target.raw;
            let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
            std::thread::spawn(move || {
                let req = HttpRequest {
                    method: "POST".into(),
                    url: url_owned.clone(),
                    body: Some(encoded.into_bytes()),
                    headers: vec![("Content-Type".into(), "application/x-www-form-urlencoded".into())],
                    redirect: net::RedirectMode::Follow,
                    credentials: net::CredentialsMode::Include,
                };
                let res = net::fetch(&req, &jar, &ext, adblock, None, "main_frame", &|| {
                    GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed);
                });
                let _ = tx.send(NetEvent::PageLoaded { tab_id, seq, url: url_owned, result: res });
                wake_engine();
            });
        } else {
            let next = if encoded.is_empty() {
                target.raw
            } else {
                let base_no_q = target.raw.split('?').next().unwrap_or(&target.raw);
                format!("{base_no_q}?{encoded}")
            };
            self.navigate(&next, true);
        }
    }
}

fn pick_font_url(ff: &FontFaceRule, base: &ParsedUrl) -> Option<String> {
    let mut fallback = None;
    for (raw, fmt) in &ff.src_urls {
        let low_fmt = fmt.as_deref().unwrap_or("").to_ascii_lowercase();
        let low_u = raw.to_ascii_lowercase();
        if low_fmt.contains("woff2") || low_u.ends_with(".woff2") || low_u.starts_with("data:font/woff2") {
            continue;
        }
        let ok = low_fmt.contains("truetype")
            || low_fmt.contains("opentype")
            || low_fmt.contains("woff")
            || low_u.ends_with(".ttf")
            || low_u.ends_with(".otf")
            || low_u.ends_with(".woff")
            || low_u.starts_with("data:font/");
        if let Some(resolved) = base.resolve(raw) {
            if ok { return Some(resolved.raw); }
            if fallback.is_none() { fallback = Some(resolved.raw); }
        }
    }
    fallback
}

fn drain_engine_outputs(
    js: &mut JsEngine,
) -> (
    Vec<HostCmd>,
    Vec<crate::web::js::PendingFetch>,
    Vec<OutExtMsg>,
    Vec<(String, crate::web::js::PromiseHandle)>,
    Option<String>,
) {
    let cmds = std::mem::take(&mut js.ctx.host_cmds);
    let fetches = std::mem::take(&mut js.ctx.pending_fetches);
    let msgs = std::mem::take(&mut js.ctx.out_ext_msgs);
    let dyn_imps = std::mem::take(&mut js.ctx.pending_mod_imports);
    let nav = js.ctx.nav_request.take();
    (cmds, fetches, msgs, dyn_imps, nav)
}

fn spawn_js_fetch(
    env: &Env,
    jar: &Arc<CookieJar>,
    target: JsTarget,
    seq: u64,
    initiator: &str,
    req: crate::web::js::PendingFetch,
) {
    sync_adblock_flag();
    let tx = env.net_tx.clone();
    let jar_c = jar.clone();
    let ext = env.ext.clone();
    let init = initiator.to_string();
    let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
    std::thread::spawn(move || {
        if adblock
            && ParsedUrl::parse(&init).is_some_and(|u| is_spotify_host(&u.host))
            && is_spotify_ad_url(&req.url)
        {
            GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed);
            let _ = tx.send(NetEvent::JsFetchDone {
                target,
                seq,
                fetch_id: req.fetch_id,
                result: Err(net::NetErr { code: ERR_BLOCKED }),
            });
            wake_engine();
            return;
        }
        let hreq = HttpRequest {
            method: req.method,
            url: req.url,
            body: req.body,
            headers: req.headers,
            redirect: req.redirect,
            credentials: req.credentials,
        };
        let result = net::fetch(&hreq, &jar_c, &ext, adblock, Some(&init), "xmlhttprequest", &|| {
            GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed);
        });
        let _ = tx.send(NetEvent::JsFetchDone { target, seq, fetch_id: req.fetch_id, result });
        wake_engine();
    });
}

fn route_ext_messages(
    env: &Env,
    msgs: Vec<OutExtMsg>,
    from_tab: Option<u64>,
    mut caller_js: Option<&mut JsEngine>,
    mut caller_worlds: Option<&mut HashMap<String, JsEngine>>,
) {
    let from_page_js = caller_js.is_some();
    for m in msgs {
        match m {
            OutExtMsg::RuntimeSend { ext_id, message, reply } => {
                let sender = from_tab.map_or_else(|| json!({ "id": ext_id }), |tid| json!({ "id": ext_id, "tab": { "id": tid } }));
                let rid = env.next_reply_id.get();
                env.next_reply_id.set(rid.wrapping_add(1));
                let (msg_res, bg_cmds, bg_fetches, bg_msgs) = {
                    if let Ok(mut bm) = env.bg_engines.try_borrow_mut() {
                        if let Some(bg) = bm.get_mut(&ext_id) {
                            let r = bg.dispatch_runtime_message(&message, &sender, rid);
                            let (c, f, mm, _, _) = drain_engine_outputs(bg);
                            (r, c, f, mm)
                        } else {
                            (RuntimeMsgResult::NoReply, Vec::new(), Vec::new(), Vec::new())
                        }
                    } else {
                        (RuntimeMsgResult::NoReply, Vec::new(), Vec::new(), Vec::new())
                    }
                };
                for cmd in bg_cmds { post_cross(CrossEv::ExtRpc(cmd)); }
                for req in bg_fetches { spawn_js_fetch(env, &env.jar, JsTarget::Background(ext_id.clone()), 0, &format!("chrome-extension://{ext_id}/"), req); }
                if !bg_msgs.is_empty() {
                    route_ext_messages(env, bg_msgs, None, None, None);
                }
                let res_val = match msg_res {
                    RuntimeMsgResult::Immediate(v) => v,
                    RuntimeMsgResult::Deferred => {
                        env.pending_async_replies
                            .borrow_mut()
                            .insert(rid, (from_tab, from_page_js, ext_id.clone(), reply));
                        continue;
                    }
                    RuntimeMsgResult::NoReply => Value::Null,
                };
                let res = Ok(res_val);
                if let Some(js) = caller_js.as_deref_mut() {
                    js.resolve_ext_reply(reply, res);
                    continue;
                }
                if let Some(ws) = caller_worlds.as_deref_mut() {
                    if let Some(w) = ws.get_mut(&ext_id) {
                        w.resolve_ext_reply(reply, res);
                        continue;
                    }
                }
                if let Ok(mut bm) = env.bg_engines.try_borrow_mut() {
                    if let Some(bg) = bm.get_mut(&ext_id) {
                        bg.resolve_ext_reply(reply, res);
                    }
                }
            }
            OutExtMsg::TabSend { ext_id, tab_id, message, reply } => {
                let sender = json!({ "id": ext_id });
                let rid = env.next_reply_id.get();
                env.next_reply_id.set(rid.wrapping_add(1));
                let mut msg_res = RuntimeMsgResult::NoReply;
                if from_tab == Some(tab_id) {
                    if let Some(ws) = caller_worlds.as_deref_mut() {
                        if let Some(w) = ws.get_mut(&ext_id) {
                            msg_res = w.dispatch_runtime_message(&message, &sender, rid);
                        }
                    }
                } else {
                    PAGES.with(|map| {
                        for p in map.borrow().values() {
                            if let Ok(mut st) = p.try_borrow_mut() {
                                if st.tab_id == tab_id {
                                    if let Some(w) = st.ext_worlds.get_mut(&ext_id) {
                                        msg_res = w.dispatch_runtime_message(&message, &sender, rid);
                                    }
                                    st.flush_js_all();
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        st.relayout();
                                    }
                                    break;
                                }
                            }
                        }
                    });
                }
                match msg_res {
                    RuntimeMsgResult::Deferred => {
                        env.pending_async_replies
                            .borrow_mut()
                            .insert(rid, (None, false, ext_id, reply));
                    }
                    RuntimeMsgResult::Immediate(v) => {
                        if let Ok(mut bm) = env.bg_engines.try_borrow_mut() {
                            if let Some(bg) = bm.get_mut(&ext_id) {
                                bg.resolve_ext_reply(reply, Ok(v));
                            }
                        }
                    }
                    RuntimeMsgResult::NoReply => {
                        if let Ok(mut bm) = env.bg_engines.try_borrow_mut() {
                            if let Some(bg) = bm.get_mut(&ext_id) {
                                bg.resolve_ext_reply(reply, Ok(Value::Null));
                            }
                        }
                    }
                }
            }
            OutExtMsg::AsyncReply { reply_id, value } => {
                let Some((target_tab, is_page_js, ext_id, reply)) = env.pending_async_replies.borrow_mut().remove(&reply_id) else {
                    continue;
                };
                if target_tab == from_tab && target_tab.is_some() {
                    if is_page_js {
                        if let Some(js) = caller_js.as_deref_mut() {
                            js.resolve_ext_reply(reply, Ok(value));
                            continue;
                        }
                    } else if let Some(ws) = caller_worlds.as_deref_mut() {
                        if let Some(w) = ws.get_mut(&ext_id) {
                            w.resolve_ext_reply(reply, Ok(value));
                            continue;
                        }
                    }
                }
                if let Some(tid) = target_tab {
                    PAGES.with(|map| {
                        for p in map.borrow().values() {
                            if let Ok(mut st) = p.try_borrow_mut() {
                                if st.tab_id == tid {
                                    if is_page_js {
                                        st.js.resolve_ext_reply(reply, Ok(value));
                                    } else if let Some(w) = st.ext_worlds.get_mut(&ext_id) {
                                        w.resolve_ext_reply(reply, Ok(value));
                                    }
                                    st.flush_js_all();
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        st.relayout();
                                    }
                                    break;
                                }
                            }
                        }
                    });
                } else if let Ok(mut bm) = env.bg_engines.try_borrow_mut() {
                    if let Some(bg) = bm.get_mut(&ext_id) {
                        bg.resolve_ext_reply(reply, Ok(value));
                    }
                }
            }
            OutExtMsg::PortConnect { ext_id, port_id, name } => {
                env.port_owners.borrow_mut().insert(port_id, (ext_id.clone(), from_tab, from_page_js));
                let sender = from_tab.map_or_else(|| json!({ "id": ext_id }), |tid| json!({ "id": ext_id, "tab": { "id": tid } }));
                let (bg_cmds, bg_fetches, bg_msgs) = {
                    if let Ok(mut bm) = env.bg_engines.try_borrow_mut() {
                        if let Some(bg) = bm.get_mut(&ext_id) {
                            bg.dispatch_port_connect(&ext_id, port_id, &name, &sender);
                            drain_engine_outputs(bg)
                        } else {
                            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), None)
                        }
                    } else {
                        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), None)
                    }
                }.into_tuple_3();
                for cmd in bg_cmds { post_cross(CrossEv::ExtRpc(cmd)); }
                for req in bg_fetches { spawn_js_fetch(env, &env.jar, JsTarget::Background(ext_id.clone()), 0, &format!("chrome-extension://{ext_id}/"), req); }
                if !bg_msgs.is_empty() {
                    route_ext_messages(env, bg_msgs, None, None, None);
                }
            }
            OutExtMsg::PortMessage { ext_id, port_id, message, from_bg } => {
                if from_bg {
                    let owner = env.port_owners.borrow().get(&port_id).cloned();
                    if let Some((oid, Some(tid), is_page_js)) = owner {
                        if Some(tid) == from_tab {
                            if is_page_js {
                                if let Some(js) = caller_js.as_deref_mut() {
                                    js.dispatch_port_message(port_id, &message);
                                }
                            } else if let Some(ws) = caller_worlds.as_deref_mut() {
                                if let Some(w) = ws.get_mut(&oid) {
                                    w.dispatch_port_message(port_id, &message);
                                }
                            }
                        } else {
                            PAGES.with(|map| {
                                for p in map.borrow().values() {
                                    if let Ok(mut st) = p.try_borrow_mut() {
                                        if st.tab_id == tid {
                                            if is_page_js {
                                                st.js.dispatch_port_message(port_id, &message);
                                            } else if let Some(w) = st.ext_worlds.get_mut(&oid) {
                                                w.dispatch_port_message(port_id, &message);
                                            }
                                            st.flush_js_all();
                                            if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                                st.relayout();
                                            }
                                            break;
                                        }
                                    }
                                }
                            });
                        }
                    }
                } else {
                    let (bg_cmds, bg_fetches, bg_msgs) = {
                        if let Ok(mut bm) = env.bg_engines.try_borrow_mut() {
                            if let Some(bg) = bm.get_mut(&ext_id) {
                                bg.dispatch_port_message(port_id, &message);
                                let (c, f, mm, _, _) = drain_engine_outputs(bg);
                                (c, f, mm)
                            } else {
                                (Vec::new(), Vec::new(), Vec::new())
                            }
                        } else {
                            (Vec::new(), Vec::new(), Vec::new())
                        }
                    };
                    for cmd in bg_cmds { post_cross(CrossEv::ExtRpc(cmd)); }
                    for req in bg_fetches { spawn_js_fetch(env, &env.jar, JsTarget::Background(ext_id.clone()), 0, &format!("chrome-extension://{ext_id}/"), req); }
                    if !bg_msgs.is_empty() {
                        route_ext_messages(env, bg_msgs, None, None, None);
                    }
                }
            }
            OutExtMsg::PortDisconnect { ext_id, port_id, from_bg } => {
                let owner = env.port_owners.borrow_mut().remove(&port_id);
                if from_bg {
                    if let Some((oid, Some(tid), is_page_js)) = owner {
                        if Some(tid) == from_tab {
                            if is_page_js {
                                if let Some(js) = caller_js.as_deref_mut() {
                                    js.dispatch_port_disconnect(port_id);
                                }
                            } else if let Some(ws) = caller_worlds.as_deref_mut() {
                                if let Some(w) = ws.get_mut(&oid) {
                                    w.dispatch_port_disconnect(port_id);
                                }
                            }
                        } else {
                            PAGES.with(|map| {
                                for p in map.borrow().values() {
                                    if let Ok(mut st) = p.try_borrow_mut() {
                                        if st.tab_id == tid {
                                            if is_page_js {
                                                st.js.dispatch_port_disconnect(port_id);
                                            } else if let Some(w) = st.ext_worlds.get_mut(&oid) {
                                                w.dispatch_port_disconnect(port_id);
                                            }
                                            break;
                                        }
                                    }
                                }
                            });
                        }
                    }
                } else if let Ok(mut bm) = env.bg_engines.try_borrow_mut() {
                    if let Some(bg) = bm.get_mut(&ext_id) {
                        bg.dispatch_port_disconnect(port_id);
                    }
                }
            }
        }
    }
}

trait Tuple3Ext<A, B, C> {
    fn into_tuple_3(self) -> (A, B, C);
}
impl<A, B, C, D, E> Tuple3Ext<A, B, C> for (A, B, C, D, E) {
    fn into_tuple_3(self) -> (A, B, C) { (self.0, self.1, self.2) }
}

pub fn broadcast_storage_changed(ext_id: &str, area: &str, changes: &Value) {
    let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) else { return };
    let args = vec![changes.clone(), Value::String(area.to_string())];
    let (cmds, fetches, msgs) = {
        let Ok(mut bm) = env.bg_engines.try_borrow_mut() else { return };
        if let Some(bg) = bm.get_mut(ext_id) {
            bg.dispatch_ext_event("storage.onChanged", args.clone());
            let (c, f, m, _, _) = drain_engine_outputs(bg);
            (c, f, m)
        } else { (Vec::new(), Vec::new(), Vec::new()) }
    };
    for cmd in cmds { post_cross(CrossEv::ExtRpc(cmd)); }
    for req in fetches { spawn_js_fetch(&env, &env.jar, JsTarget::Background(ext_id.into()), 0, &format!("chrome-extension://{ext_id}/"), req); }
    route_ext_messages(&env, msgs, None, None, None);
    let ext_prefix = format!("chrome-extension://{ext_id}/");
    PAGES.with(|map| {
        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
        for p in pages {
            if let Ok(mut st) = p.try_borrow_mut() {
                if st.url.starts_with(&ext_prefix) {
                    st.js.dispatch_ext_event("storage.onChanged", args.clone());
                }
                if let Some(w) = st.ext_worlds.get_mut(ext_id) {
                    w.dispatch_ext_event("storage.onChanged", args.clone());
                }
                st.flush_js_all();
                if st.doc.borrow().mutation_ver != st.last_dom_ver { st.relayout(); }
            }
        }
    });
    rearm_loop_timer(&env);
}

fn broadcast_bg_event(env: &Env, event: &str, args: Vec<Value>) {
    let bg_ids: Vec<String> = match env.bg_engines.try_borrow() {
        Ok(bm) => bm.keys().cloned().collect(),
        Err(_) => return,
    };
    if bg_ids.is_empty() { return; }
    for eid in bg_ids {
        let (cmds, fetches, msgs) = {
            let Ok(mut bm) = env.bg_engines.try_borrow_mut() else { continue };
            if let Some(bg) = bm.get_mut(&eid) {
                bg.dispatch_ext_event(event, args.clone());
                let (c, f, m, _, _) = drain_engine_outputs(bg);
                (c, f, m)
            } else { (Vec::new(), Vec::new(), Vec::new()) }
        };
        for cmd in cmds { post_cross(CrossEv::ExtRpc(cmd)); }
        for req in fetches { spawn_js_fetch(env, &env.jar, JsTarget::Background(eid.clone()), 0, &format!("chrome-extension://{eid}/"), req); }
        route_ext_messages(env, msgs, None, None, None);
    }
    rearm_loop_timer(env);
}

pub fn sync_tabs_and_events(env: &Env, next: Vec<crate::web::ext_runtime::TabSnap>) {
    let prev = env.ext.tabs_snapshot();
    env.ext.update_tabs(next.clone());
    for t in &next {
        if !prev.iter().any(|p| p.id == t.id) {
            broadcast_bg_event(env, "tabs.onCreated", vec![crate::web::ext_runtime::tab_to_json(t)]);
        }
    }
    for old in &prev {
        if !next.iter().any(|t| t.id == old.id) {
            broadcast_bg_event(
                env,
                "tabs.onRemoved",
                vec![json!(old.id), json!({ "windowId": old.window_id, "isWindowClosing": false })],
            );
        }
    }
    let prev_active = prev.iter().find(|t| t.active).map(|t| t.id);
    if let Some(act) = next.iter().find(|t| t.active) {
        if prev_active != Some(act.id) {
            broadcast_bg_event(
                env,
                "tabs.onActivated",
                vec![json!({ "tabId": act.id, "windowId": act.window_id })],
            );
        }
    }
    for t in &next {
        if let Some(old) = prev.iter().find(|p| p.id == t.id) {
            let mut change = serde_json::Map::new();
            if old.url != t.url { change.insert("url".into(), json!(t.url)); }
            if old.title != t.title { change.insert("title".into(), json!(t.title)); }
            if old.loading != t.loading { change.insert("status".into(), json!(if t.loading { "loading" } else { "complete" })); }
            if !change.is_empty() {
                broadcast_bg_event(
                    env,
                    "tabs.onUpdated",
                    vec![json!(t.id), Value::Object(change), crate::web::ext_runtime::tab_to_json(t)],
                );
            }
        }
    }
}

pub fn dispatch_action_click(ext_id: &str, tab_id: u64) {
    let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) else { return };
    let tab_obj = env.ext.tab_json_by_id(tab_id);
    let (cmds, fetches, msgs) = {
        let Ok(mut bm) = env.bg_engines.try_borrow_mut() else { return };
        if let Some(bg) = bm.get_mut(ext_id) {
            bg.dispatch_ext_event("action.onClicked", vec![tab_obj]);
            let (c, f, m, _, _) = drain_engine_outputs(bg);
            (c, f, m)
        } else { (Vec::new(), Vec::new(), Vec::new()) }
    };
    for cmd in cmds { post_cross(CrossEv::ExtRpc(cmd)); }
    for req in fetches { spawn_js_fetch(&env, &env.jar, JsTarget::Background(ext_id.into()), 0, &format!("chrome-extension://{ext_id}/"), req); }
    route_ext_messages(&env, msgs, None, None, None);
    rearm_loop_timer(&env);
}

fn start_bg_worker(
    env: &Env,
    id: &str,
    sw_path: &str,
    fire_installed: bool,
) -> (JsEngine, Vec<HostCmd>, Vec<crate::web::js::PendingFetch>, Vec<OutExtMsg>) {
    let sw_url = format!("chrome-extension://{id}/{sw_path}");
    let mut eng = JsEngine::new(None, &sw_url, Some(env.ext.clone()), Some(id));
    eng.set_cookie_jar(env.jar.clone());
    if let Some((bytes, _)) = env.ext.read_file(id, sw_path) {
        if let Ok(code) = String::from_utf8(bytes) {
            if env.ext.service_worker_is_module(id) {
                let mut mg = ModuleGraph::default();
                mg.entries.push(sw_url.clone());
                let mut queue = mg.register_source(sw_url, code);
                while let Some(dep_url) = queue.pop() {
                    if let Some(p) = ParsedUrl::parse(&dep_url).filter(|u| u.scheme == "chrome-extension") {
                        let rel = p.path.trim_start_matches('/');
                        if let Some((db, _)) = env.ext.read_file(&p.host, rel) {
                            if let Ok(ds) = String::from_utf8(db) {
                                queue.extend(mg.register_source(dep_url, ds));
                            }
                        }
                    }
                }
                mg.eval_ready(&mut eng);
            } else {
                let _ = eng.eval(&code);
            }
        }
    }
    if fire_installed {
        eng.dispatch_ext_event("runtime.onInstalled", vec![json!({ "reason": "install" })]);
    } else {
        eng.dispatch_ext_event("runtime.onStartup", Vec::new());
    }
    let (cmds, fetches, msgs, _, _) = drain_engine_outputs(&mut eng);
    (eng, cmds, fetches, msgs)
}

pub fn ext_badge(ext_id: &str, tab_id: Option<u64>) -> Option<(String, u32)> {
    ACTIVE_ENV.with(|e| e.borrow().as_ref().and_then(|env| env.ext.badge_for(ext_id, tab_id)))
}

pub fn ext_popup(ext_id: &str, tab_id: Option<u64>) -> Option<String> {
    ACTIVE_ENV.with(|e| e.borrow().as_ref().and_then(|env| env.ext.popup_for(ext_id, tab_id)))
}

pub fn shutdown() {
    let raw = main_hwnd_raw();
    if raw != 0 {
        unsafe { let _ = KillTimer(Some(HWND(raw as _)), TIMER_LOOP_ID); }
    }
    PAGES.with(|m| m.borrow_mut().clear());
    ACTIVE_ENV.with(|e| *e.borrow_mut() = None);
}

fn rearm_loop_timer(env: &Env) {
    let raw = main_hwnd_raw();
    if raw == 0 { return; }
    let hwnd = Some(HWND(raw as _));
    let mut earliest = env.ext.next_alarm_deadline();
    for bg in env.bg_engines.borrow().values() {
        if let Some(d) = bg.next_timer_deadline() {
            earliest = Some(earliest.map_or(d, |cur| cur.min(d)));
        }
    }
    PAGES.with(|map| {
        for p in map.borrow().values() {
            if let Ok(st) = p.try_borrow() {
                if st.suspended { continue; }
                if let Some(d) = st.js.next_timer_deadline() {
                    earliest = Some(earliest.map_or(d, |cur| cur.min(d)));
                }
                for w in st.ext_worlds.values() {
                    if let Some(d) = w.next_timer_deadline() {
                        earliest = Some(earliest.map_or(d, |cur| cur.min(d)));
                    }
                }
            }
        }
    });
    unsafe {
        if let Some(due) = earliest {
            let ms = due.saturating_duration_since(Instant::now()).as_millis().clamp(1, 60_000) as u32;
            SetTimer(hwnd, TIMER_LOOP_ID, ms, None);
        } else {
            let _ = KillTimer(hwnd, TIMER_LOOP_ID);
        }
    }
}

pub fn tick_engine() {
    sync_adblock_flag();
    let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) else { return };
    let events: Vec<NetEvent> = {
        let rx = env.net_rx.borrow();
        let mut list = Vec::new();
        while let Ok(ev) = rx.try_recv() { list.push(ev); }
        list
    };
    if !events.is_empty() {
        let pages: Vec<Rc<RefCell<PageState>>> = PAGES.with(|map| map.borrow().values().cloned().collect());
        for ev in events {
            match ev {
                NetEvent::PageLoaded { tab_id, seq, url, result } => {
                    if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                        p.borrow_mut().on_page_loaded(seq, url, result);
                    }
                }
                NetEvent::CssLoaded { tab_id, seq, base_url, css } => {
                    if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                        let mut st = p.borrow_mut();
                        if st.nav_seq == seq {
                            let sheet = css::parse_css_with_base(&css, Some(base_url));
                            st.queue_sheet_fonts(seq, &sheet);
                            st.sheets.push((None, sheet));
                            st.relayout();
                        }
                    }
                }
                NetEvent::FontLoaded { tab_id, seq, family, bold, italic, bytes } => {
                    if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                        let mut st = p.borrow_mut();
                        if st.nav_seq == seq && st.fonts.webfonts.register(&family, bold, italic, &bytes).is_ok() {
                            st.fonts.clear_hfonts();
                            st.relayout();
                        }
                    }
                }
                NetEvent::ImgLoaded { tab_id, seq, src, bytes } => {
                    if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if st.nav_seq == seq {
                                if let Some(img) = Image::from_bytes(&bytes) {
                                    st.images.insert(src, Rc::new(img));
                                    st.relayout();
                                }
                            }
                        }
                    }
                }
                NetEvent::ScriptLoaded { tab_id, seq, url, code, is_module } => {
                    if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if st.nav_seq == seq {
                                if is_module {
                                    let deps = st.modules.register_source(url, code);
                                    for dep in deps { st.spawn_module_fetch(seq, dep); }
                                    let s = &mut *st;
                                    s.modules.eval_ready(&mut s.js);
                                } else {
                                    if !code.is_empty() {
                                        let _ = st.js.eval(&code);
                                    }
                                    if st.waiting_script.as_deref() == Some(url.as_str()) {
                                        st.waiting_script = None;
                                        if st.pump_scripts() {
                                            st.run_content_phase("document_idle");
                                        }
                                    }
                                }
                                st.flush_js_all();
                                if is_chrome_web_store(&st.url) {
                                    scrub_chrome_web_store(&mut st.doc.borrow_mut());
                                }
                                st.emit_media_dom();
                                st.relayout();
                            }
                        }
                    }
                }
                NetEvent::ModuleDepLoaded { tab_id, seq, url, code } => {
                    if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                        let mut st = p.borrow_mut();
                        if st.nav_seq == seq {
                            match code {
                                Ok(src) => {
                                    let deps = st.modules.register_source(url, src);
                                    for dep in deps { st.spawn_module_fetch(seq, dep); }
                                }
                                Err(_) => { st.modules.failed.insert(url); }
                            }
                            let s = &mut *st;
                            s.modules.eval_ready(&mut s.js);
                            st.flush_js_all();
                            if st.doc.borrow().mutation_ver != st.last_dom_ver { st.relayout(); }
                        }
                    }
                }
                NetEvent::JsFetchDone { target, seq, fetch_id, result } => match target {
                    JsTarget::Page(tab_id) => {
                        if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                            let mut st = p.borrow_mut();
                            if st.nav_seq == seq {
                                if let Ok(ref resp) = result {
                                    classify_and_post_media(tab_id, resp, &st.url, &st.jar);
                                }
                                st.js.resolve_fetch(fetch_id, result);
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    if is_chrome_web_store(&st.url) {
                                        scrub_chrome_web_store(&mut st.doc.borrow_mut());
                                    }
                                    st.emit_media_dom();
                                    st.relayout();
                                }
                            }
                        }
                    }
                    JsTarget::ContentScript(tab_id, eid) => {
                        if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                            let mut st = p.borrow_mut();
                            if st.nav_seq == seq {
                                if let Ok(ref resp) = result {
                                    classify_and_post_media(tab_id, resp, &st.url, &st.jar);
                                }
                                if let Some(w) = st.ext_worlds.get_mut(&eid) { w.resolve_fetch(fetch_id, result); }
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    if is_chrome_web_store(&st.url) {
                                        scrub_chrome_web_store(&mut st.doc.borrow_mut());
                                    }
                                    st.emit_media_dom();
                                    st.relayout();
                                }
                            }
                        }
                    }
                    JsTarget::Background(eid) => {
                        let (cmds, fetches, msgs) = {
                            let mut bm = env.bg_engines.borrow_mut();
                            if let Some(bg) = bm.get_mut(&eid) {
                                bg.resolve_fetch(fetch_id, result);
                                let (c, f, m, _, _) = drain_engine_outputs(bg);
                                (c, f, m)
                            } else { (Vec::new(), Vec::new(), Vec::new()) }
                        };
                        for cmd in cmds { post_cross(CrossEv::ExtRpc(cmd)); }
                        for req in fetches { spawn_js_fetch(&env, &env.jar, JsTarget::Background(eid.clone()), 0, &format!("chrome-extension://{eid}/"), req); }
                        route_ext_messages(&env, msgs, None, None, None);
                    }
                },
                NetEvent::SubresourceMedia { tab_id, seq, resp } => {
                    if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                        let st = p.borrow();
                        if st.nav_seq == seq {
                            classify_and_post_media(tab_id, &resp, &st.url, &st.jar);
                        }
                    }
                }
                NetEvent::FaviconLoaded { tab_id, bytes } => {
                    let img = Image::from_bytes(&bytes);
                    post(Ev::Favicon(tab_id, img, bytes));
                }
            }
        }
    }

    let now = Instant::now();
    let pages: Vec<Rc<RefCell<PageState>>> = PAGES.with(|map| map.borrow().values().cloned().collect());
    for p in pages {
        let mut st = p.borrow_mut();
        if st.suspended { continue; }
        let mut ticked = st.js.tick_timers(now);
        for w in st.ext_worlds.values_mut() {
            if w.tick_timers(now) { ticked = true; }
        }
        if ticked {
            st.flush_js_all();
            if st.doc.borrow().mutation_ver != st.last_dom_ver { st.relayout(); }
        }
    }

    let bg_ids: Vec<String> = env.bg_engines.borrow().keys().cloned().collect();
    for eid in bg_ids {
        let (cmds, fetches, msgs) = {
            let mut bm = env.bg_engines.borrow_mut();
            if let Some(bg) = bm.get_mut(&eid) {
                if bg.tick_timers(now) {
                    let (c, f, m, _, _) = drain_engine_outputs(bg);
                    (c, f, m)
                } else { (Vec::new(), Vec::new(), Vec::new()) }
            } else { (Vec::new(), Vec::new(), Vec::new()) }
        };
        for cmd in cmds { post_cross(CrossEv::ExtRpc(cmd)); }
        for req in fetches { spawn_js_fetch(&env, &env.jar, JsTarget::Background(eid.clone()), 0, &format!("chrome-extension://{eid}/"), req); }
        route_ext_messages(&env, msgs, None, None, None);
    }

    for (eid, alarm) in env.ext.tick_alarms() {
        let (cmds, fetches, msgs) = {
            let mut bm = env.bg_engines.borrow_mut();
            if let Some(bg) = bm.get_mut(&eid) {
                bg.dispatch_ext_event("alarms.onAlarm", vec![alarm]);
                let (c, f, m, _, _) = drain_engine_outputs(bg);
                (c, f, m)
            } else { (Vec::new(), Vec::new(), Vec::new()) }
        };
        for cmd in cmds { post_cross(CrossEv::ExtRpc(cmd)); }
        for req in fetches { spawn_js_fetch(&env, &env.jar, JsTarget::Background(eid.clone()), 0, &format!("chrome-extension://{eid}/"), req); }
        route_ext_messages(&env, msgs, None, None, None);
    }

    rearm_loop_timer(&env);
}

pub fn create_view(env: &Env, parent: HWND, id: u64, private: bool) -> windows::core::Result<()> {
    let inst = unsafe { GetModuleHandleW(None)? };
    let child = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            crate::ENGINEWIN,
            PCWSTR::null(),
            WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            0, 0, 1, 1,
            Some(parent),
            None,
            Some(inst.into()),
            None,
        )?
    };
    let jar = if private { env.private_jar.clone() } else { env.jar.clone() };
    let doc = Rc::new(RefCell::new(Document::new()));
    let mut js = JsEngine::new(Some(doc.clone()), "about:blank", Some(env.ext.clone()), None);
    js.set_cookie_jar(jar.clone());
    let state = Rc::new(RefCell::new(PageState {
        tab_id: id,
        hwnd: child,
        env: env.clone(),
        jar,
        doc,
        sheets: Vec::new(),
        layout: None,
        total_w: 0.0,
        total_h: 0.0,
        images: HashMap::new(),
        js,
        ext_worlds: HashMap::new(),
        requested_fonts: HashSet::new(),
        modules: ModuleGraph::default(),
        pending_scripts: VecDeque::new(),
        waiting_script: None,
        defer_scripts: Vec::new(),
        base_url_override: None,
        last_dom_ver: 0,
        history: Vec::new(),
        hist_idx: 0,
        url: String::new(),
        nav_seq: 0,
        scroll_x: 0.0,
        scroll_y: 0.0,
        sb_drag: false,
        sb_drag_off: 0.0,
        zoom: 1.0,
        dark: LOOK.get().0,
        vw: 1,
        vh: 1,
        hovered: None,
        focused: None,
        cursor: CursorKind::Default,
        drag_start: None,
        selection: None,
        last_mouse: (0, 0),
        find_open: false,
        find_query: String::new(),
        find_matches: Vec::new(),
        find_idx: 0,
        quick_on: TR_CFG.with(|c| c.borrow().1),
        quick_rid: 0,
        quick_pos: (0, 0),
        quick_tip: None,
        fonts: FontCache::default(),
        tr_orig: HashMap::new(),
        tr_nav_seq: 0,
        tr_node_ids: Vec::new(),
        tr_active: false,
        reader_orig_html: None,
        reader_orig_sheets: None,
        suspended: false,
    }));
    PAGES.with(|m| { m.borrow_mut().insert(child.0 as isize, state); });
    post(Ev::ViewReady(id, Ok(ViewHandle { hwnd: child, state: PAGES.with(|m| m.borrow()[&(child.0 as isize)].clone()) })));
    Ok(())
}

pub struct View {
    handle: ViewHandle,
    env: Env,
    pub suspended: bool,
}

impl Drop for View {
    fn drop(&mut self) { self.handle.close(); }
}

impl View {
    pub fn new(ctl: ViewHandle, env: &Env, _id: u64) -> windows::core::Result<Self> {
        Ok(Self { handle: ctl, env: env.clone(), suspended: false })
    }

    pub fn post_msg(&self, json_str: &str) {
        let Ok(v) = serde_json::from_str::<Value>(json_str) else { return };
        if v["__madify_tr"] == true {
            let mut st = self.handle.state.borrow_mut();
            let tab_id = st.tab_id;
            if v["kind"] == "quick" {
                if v["rid"].as_u64() == Some(st.quick_rid) {
                    if let Some(txt) = v["res"]["text"].as_str().filter(|s| !s.is_empty()) {
                        let phon = v["res"]["phonetic"].as_str().unwrap_or("");
                        let tip = if phon.is_empty() { txt.to_string() } else { format!("{txt} ({phon})") };
                        st.quick_tip = Some((st.quick_pos.0, st.quick_pos.1, tip));
                        unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
                    }
                }
                return;
            }
            if st.nav_seq != st.tr_nav_seq || v["rid"].as_u64().is_some_and(|r| r != st.tr_nav_seq) {
                return;
            }
            if let Some(arr) = v["items"].as_array() {
                let ids = std::mem::take(&mut st.tr_node_ids);
                let mut replacements = Vec::new();
                let mut orig_entries = Vec::new();
                {
                    let d = st.doc.borrow();
                    for (id, txt) in ids.iter().zip(arr.iter()) {
                        if let Some(repl) = txt.as_str() {
                            if let Some(crate::web::dom::NodeKind::Text(orig)) = d.nodes.get(id.0).map(|n| &n.kind) {
                                orig_entries.push((*id, orig.clone()));
                                replacements.push((*id, repl.to_string()));
                            }
                        }
                    }
                }
                for (id, orig) in orig_entries {
                    st.tr_orig.entry(id).or_insert(orig);
                }
                {
                    let mut d = st.doc.borrow_mut();
                    for (id, repl) in replacements {
                        if let Some(crate::web::dom::NodeKind::Text(node_txt)) = d.nodes.get_mut(id.0).map(|n| &mut n.kind) {
                            *node_txt = repl;
                        }
                    }
                    d.mutation_ver = d.mutation_ver.wrapping_add(1);
                }
                st.tr_active = true;
                st.relayout();
                post(Ev::TrReq(tab_id, json!({ "__madify_tr": true, "kind": "state", "on": true, "busy": false }).to_string()));
            } else if v["err"].is_string() {
                let was_on = st.tr_active;
                post(Ev::TrReq(tab_id, json!({ "__madify_tr": true, "kind": "state", "on": was_on, "busy": false }).to_string()));
            }
        }
    }

    pub fn eval_ext_js(&self, ext_id: &str, js: &str, world: &str) {
        let mut st = self.handle.state.borrow_mut();
        if world.eq_ignore_ascii_case("MAIN") {
            let _ = st.js.eval(js);
        } else {
            let doc_rc = st.doc.clone();
            let url = st.url.clone();
            let ext = st.env.ext.clone();
            let jar = st.jar.clone();
            let w = st.ext_worlds.entry(ext_id.to_string()).or_insert_with(|| {
                let mut eng = JsEngine::new(Some(doc_rc), &url, Some(ext), Some(ext_id));
                eng.set_cookie_jar(jar);
                eng
            });
            let _ = w.eval(js);
        }
        st.flush_js_all();
        st.relayout();
        let env = st.env.clone();
        drop(st);
        rearm_loop_timer(&env);
    }

    pub fn inject_ext_css(&self, ext_id: &str, css_src: &str) {
        let mut st = self.handle.state.borrow_mut();
        let sheet = css::parse_css_with_base(css_src, Some(format!("chrome-extension://{ext_id}/")));
        let seq = st.nav_seq;
        st.queue_sheet_fonts(seq, &sheet);
        st.sheets.push((Some(ext_id.to_string()), sheet));
        st.relayout();
    }

    pub fn remove_ext_css(&self, ext_id: &str) {
        let mut st = self.handle.state.borrow_mut();
        st.sheets.retain(|(owner, _)| owner.as_deref() != Some(ext_id));
        st.relayout();
    }

    pub fn translate_page(&self, target: &str) {
        let tl = crate::translate::valid_target(target).to_string();
        let (tab_id, nav_seq, texts) = {
            let mut st = self.handle.state.borrow_mut();
            let nodes = st.doc.borrow().collect_text_nodes();
            if nodes.is_empty() { return; }
            st.tr_nav_seq = st.nav_seq;
            st.tr_node_ids = nodes.iter().map(|(id, _)| *id).collect();
            let texts: Vec<String> = nodes.into_iter().map(|(_, t)| t).collect();
            (st.tab_id, st.nav_seq, texts)
        };
        post(Ev::TrReq(tab_id, json!({ "__madify_tr": true, "kind": "state", "on": false, "busy": true }).to_string()));
        let req = json!({ "__madify_tr": true, "kind": "batch", "rid": nav_seq, "tl": tl, "texts": texts }).to_string();
        post_cross(CrossEv::TrReq(tab_id, req));
    }

    pub fn translate_restore(&self) {
        let mut st = self.handle.state.borrow_mut();
        if st.tr_orig.is_empty() { return; }
        let tab_id = st.tab_id;
        let orig = std::mem::take(&mut st.tr_orig);
        st.tr_node_ids.clear();
        let mut d = st.doc.borrow_mut();
        for (id, text) in orig {
            if let Some(crate::web::dom::NodeKind::Text(t)) = d.nodes.get_mut(id.0).map(|n| &mut n.kind) { *t = text; }
        }
        d.mutation_ver = d.mutation_ver.wrapping_add(1);
        drop(d);
        st.tr_active = false;
        st.relayout();
        post(Ev::TrReq(tab_id, json!({ "__madify_tr": true, "kind": "state", "on": false, "busy": false }).to_string()));
    }

    pub fn translate_cfg(&self) {
        let mut st = self.handle.state.borrow_mut();
        st.quick_on = TR_CFG.with(|c| c.borrow().1);
        if !st.quick_on {
            st.quick_tip = None;
            unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
        }
    }

    pub fn find_toggle(&self) {
        let mut st = self.handle.state.borrow_mut();
        st.find_open = !st.find_open;
        if st.find_open {
            st.focused = None;
            st.update_find_matches();
        } else {
            st.find_matches.clear();
            st.find_idx = 0;
            unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
        }
    }

    pub fn scheme(&self) {
        let mut st = self.handle.state.borrow_mut();
        st.dark = LOOK.get().0;
        st.relayout();
    }

    pub fn paper(&self, _rgb: u32) {}
    pub fn process(&self) -> u32 { 0 }
    pub fn source(&self) -> String { self.handle.state.borrow().url.clone() }

    pub fn cookies_for(&self, url: &str, done: impl FnOnce(String) + 'static) {
        let hdr = ParsedUrl::parse(url).map(|u| self.handle.state.borrow().jar.header_for(&u)).unwrap_or_default();
        done(hdr);
    }

    pub fn go(&self, url: &str) -> bool {
        if ParsedUrl::parse(url).is_none() { return false; }
        self.handle.state.borrow_mut().navigate(url, true);
        true
    }

    pub fn back(&self) {
        let mut st = self.handle.state.borrow_mut();
        if st.hist_idx > 0 { st.hist_idx -= 1; let u = st.history[st.hist_idx].clone(); st.navigate(&u, false); }
    }

    pub fn forward(&self) {
        let mut st = self.handle.state.borrow_mut();
        if st.hist_idx + 1 < st.history.len() { st.hist_idx += 1; let u = st.history[st.hist_idx].clone(); st.navigate(&u, false); }
    }

    pub fn reload(&self) {
        let mut st = self.handle.state.borrow_mut();
        let u = st.url.clone();
        if !u.is_empty() { st.navigate(&u, false); }
    }

    pub fn stop(&self) { self.handle.state.borrow_mut().nav_seq += 1; }

    pub fn bounds(&self, r: RECT) {
        let w = (r.right - r.left).max(1);
        let h = (r.bottom - r.top).max(1);
        unsafe { let _ = MoveWindow(self.handle.hwnd, r.left, r.top, w, h, true); }
        let mut st = self.handle.state.borrow_mut();
        if st.vw != w || st.vh != h { st.vw = w; st.vh = h; st.relayout(); }
    }

    pub fn moved(&self) {}
    pub fn focus(&self) { unsafe { let _ = SetFocus(Some(self.handle.hwnd)); } }

    pub fn show(&mut self, on: bool) {
        if on && self.suspended {
            self.suspended = false;
            {
                let mut st = self.handle.state.borrow_mut();
                st.suspended = false;
                if st.images.is_empty() && !st.url.is_empty() {
                    let seq = st.nav_seq;
                    st.queue_doc_images(seq);
                }
                if !st.url.is_empty() {
                    st.relayout();
                }
            }
            rearm_loop_timer(&self.env);
        }
        unsafe {
            let _ = ShowWindow(self.handle.hwnd, if on { SW_SHOW } else { SW_HIDE });
            if on { let _ = InvalidateRect(Some(self.handle.hwnd), None, false); }
        }
    }

    pub fn suspend(&mut self) {
        self.suspended = true;
        {
            let mut st = self.handle.state.borrow_mut();
            st.suspended = true;
            st.layout = None;
            st.images.clear();
            st.images.shrink_to_fit();
            st.fonts.clear_hfonts();
            st.js.ctx.logs.clear();
            for w in st.ext_worlds.values_mut() {
                w.ctx.logs.clear();
            }
        }
        rearm_loop_timer(&self.env);
    }

    pub fn tidy(&self) {
        let mut st = self.handle.state.borrow_mut();
        st.js.ctx.logs.clear();
        for w in st.ext_worlds.values_mut() {
            w.ctx.logs.clear();
        }
        let active_srcs: HashSet<String> = {
            let doc = st.doc.borrow();
            doc.iter_elements(doc.root)
                .into_iter()
                .filter(|&id| doc.elem(id).is_some_and(|e| e.tag == "img"))
                .filter_map(|id| doc.get_attr(id, "src").map(String::from))
                .collect()
        };
        st.images.retain(|k, _| active_srcs.contains(k));
        st.images.shrink_to_fit();
        if st.fonts.hfont_count() > 32 {
            st.fonts.clear_hfonts();
        }
    }
    pub fn mute(&self, _on: bool) {}
    pub fn downloads(&self) {
        post(Ev::Cmd(crate::app::Cmd::Downloads));
    }
    pub fn clear_data(&self) { self.handle.state.borrow().jar.clear(); }
    pub fn print(&self) {
        unsafe {
            let mut pd = PRINTDLGW::default();
            pd.lStructSize = size_of::<PRINTDLGW>() as u32;
            pd.hwndOwner = HWND(main_hwnd_raw() as _);
            pd.Flags = PD_RETURNDC | PD_NOSELECTION | PD_NOPAGENUMS | PD_USEDEVMODECOPIESANDCOLLATE;
            if !PrintDlgW(&mut pd).as_bool() || pd.hDC.is_invalid() {
                return;
            }
            let pdc = pd.hDC;
            let title_str = {
                let st = self.handle.state.borrow();
                let t = st.doc.borrow().title();
                if t.is_empty() { st.url.clone() } else { t }
            };
            let title_w: Vec<u16> = title_str.encode_utf16().chain(std::iter::once(0)).collect();
            let di = DocInfoW {
                cb_size: size_of::<DocInfoW>() as i32,
                doc_name: title_w.as_ptr(),
                output: std::ptr::null(),
                datatype: std::ptr::null(),
                fw_type: 0,
            };
            if StartDocW(pdc, &di) > 0 {
                let mut st = self.handle.state.borrow_mut();
                let (vw, vh) = (st.vw.max(1), st.vh.max(1));
                let pw = GetDeviceCaps(Some(pdc), HORZRES).max(1);
                let ph = GetDeviceCaps(Some(pdc), VERTRES).max(1);
                let scale = (pw as f32 / vw as f32).min(ph as f32 / vh as f32);
                let dst_w = (vw as f32 * scale).round() as i32;
                let dst_h = (vh as f32 * scale).round() as i32;
                let total_h = st.total_h.max(vh as f32);
                let pages = ((total_h / vh as f32).ceil() as i32).clamp(1, 50);
                if let Some(root) = st.layout.clone() {
                    let imgs = st.images.clone();
                    let tw = st.total_w;
                    let th = st.total_h;
                    for p in 0..pages {
                        if StartPage(pdc) <= 0 { break; }
                        let sy = (p * vh) as f32;
                        let surf = Surface::new(pdc, vw, vh);
                        let canvas = Canvas::new(surf.dc);
                        render_page(&canvas, &root, &imgs, vw, vh, 0.0, sy, tw, th, None, &[], None, None, &mut st.fonts);
                        let _ = StretchBlt(pdc, 0, 0, dst_w, dst_h, Some(surf.dc), 0, 0, vw, vh, SRCCOPY);
                        let _ = EndPage(pdc);
                    }
                }
                let _ = EndDoc(pdc);
            }
            let _ = DeleteDC(pdc);
        }
    }

    pub fn sync_exts(&self, want: Vec<(String, PathBuf, bool, bool)>) {
        let (bg, added) = self.env.ext.sync(&want);
        for (id, _dir, on, gone) in &want {
            if *gone { post(Ev::Ext(ExtEv::Gone(id.clone()))); }
            else if added.contains(id) { post(Ev::Ext(ExtEv::Added(id.clone(), Ok(*on)))); }
        }
        let mut pending_side_effects = Vec::new();
        {
            let mut bg_map = self.env.bg_engines.borrow_mut();
            bg_map.retain(|id, _| bg.iter().any(|(bid, _)| bid == id));
            for (id, sw_path) in bg {
                if !bg_map.contains_key(&id) {
                    let (eng, cmds, fetches, msgs) = start_bg_worker(&self.env, &id, &sw_path, added.contains(&id));
                    pending_side_effects.push((id.clone(), cmds, fetches, msgs));
                    bg_map.insert(id, eng);
                }
            }
        }
        for (id, cmds, fetches, msgs) in pending_side_effects {
            for cmd in cmds { post_cross(CrossEv::ExtRpc(cmd)); }
            for req in fetches { spawn_js_fetch(&self.env, &self.env.jar, JsTarget::Background(id.clone()), 0, &format!("chrome-extension://{id}/"), req); }
            route_ext_messages(&self.env, msgs, None, None, None);
        }
        rearm_loop_timer(&self.env);
    }

    pub fn reload_ext(&self, id: String, dir: &Path, on: bool, quiet: bool) {
        match self.env.ext.reload_one(&id, dir, on) {
            Ok(sw_opt) => {
                self.env.bg_engines.borrow_mut().remove(&id);
                PAGES.with(|map| {
                    for p in map.borrow().values() {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            st.ext_worlds.remove(&id);
                        }
                    }
                });
                if let Some(sw_path) = sw_opt.filter(|p| on && !p.is_empty()) {
                    let (eng, cmds, fetches, msgs) = start_bg_worker(&self.env, &id, &sw_path, false);
                    self.env.bg_engines.borrow_mut().insert(id.clone(), eng);
                    for cmd in cmds { post_cross(CrossEv::ExtRpc(cmd)); }
                    for req in fetches { spawn_js_fetch(&self.env, &self.env.jar, JsTarget::Background(id.clone()), 0, &format!("chrome-extension://{id}/"), req); }
                    route_ext_messages(&self.env, msgs, None, None, None);
                }
                rearm_loop_timer(&self.env);
                if !quiet { post(Ev::Ext(ExtEv::Reloaded(id, Ok(())))); }
            }
            Err(_) => { post(Ev::Ext(ExtEv::Reloaded(id, Err(windows::core::Error::from(E_FAIL))))); }
        }
    }

    pub fn arm_scripts(&self, _names: &[String]) {}

    pub fn measure(&self, _wait: u32) {
        let st = self.handle.state.borrow();
        let dpi = unsafe { GetDpiForWindow(self.handle.hwnd) }.max(96) as i32;
        let w = st.layout.as_ref().map_or(360, |b| b.rect.w.ceil() as i32) * 96 / dpi;
        let h = (st.total_h.ceil() as i32) * 96 / dpi;
        post(Ev::Ext(ExtEv::Size(w.clamp(240, 800), h.clamp(80, 600))));
    }

    pub fn pip(&self, id: u64) { post(Ev::Pip(id, false, false)); }

    pub fn reader(&self, dark: bool) {
        let mut st = self.handle.state.borrow_mut();
        st.tr_orig.clear();
        st.tr_node_ids.clear();
        st.tr_active = false;
        st.focused = None;
        st.hovered = None;
        st.selection = None;
        if let Some(orig) = st.reader_orig_html.take() {
            let doc_rc = Rc::new(RefCell::new(html::parse_html(&orig)));
            st.sheets = st
                .reader_orig_sheets
                .take()
                .unwrap_or_else(|| doc_rc.borrow().inline_styles().into_iter().map(|s| (None, css::parse_css(&s))).collect());
            st.doc = doc_rc.clone();
            st.js.ctx.doc = Some(doc_rc.clone());
            for w in st.ext_worlds.values_mut() { w.ctx.doc = Some(doc_rc.clone()); }
            st.relayout();
            return;
        }
        let orig_html = st.doc.borrow().outer_html(st.doc.borrow().root);
        let reader_html = st.doc.borrow().extract_reader_html(dark);
        if let Some(reader_html) = reader_html {
            let doc_rc = Rc::new(RefCell::new(html::parse_html(&reader_html)));
            st.reader_orig_sheets = Some(std::mem::take(&mut st.sheets));
            st.sheets = doc_rc.borrow().inline_styles().into_iter().map(|s| (None, css::parse_css(&s))).collect();
            st.doc = doc_rc.clone();
            st.js.ctx.doc = Some(doc_rc.clone());
            for w in st.ext_worlds.values_mut() { w.ctx.doc = Some(doc_rc.clone()); }
            st.reader_orig_html = Some(orig_html);
            st.scroll_y = 0.0;
            st.relayout();
        }
    }

    pub fn zoom_now(&self) -> f64 { self.handle.state.borrow().zoom as f64 }

    pub fn zoom(&self, step: f64) {
        let mut st = self.handle.state.borrow_mut();
        st.zoom = if step == 0.0 { 1.0 } else { (st.zoom + step as f32).clamp(0.4, 3.0) };
        st.relayout();
    }
}

pub fn dl_read(op: &DlOp) -> DlRead {
    let (path, got, total, state, why) = op.snapshot();
    let end = match state {
        net::DL_STATE_DONE => Some(DlEnd::Done),
        net::DL_STATE_PAUSED => Some(DlEnd::Paused),
        net::DL_STATE_STOPPED => Some(DlEnd::Stopped(why)),
        _ => None,
    };
    DlRead { path, got, total, end }
}

pub fn dl_url(op: &DlOp) -> String { op.url() }
pub fn dl_can_resume(op: &DlOp) -> bool { op.can_resume() }

pub fn start_download(
    tab_id: u64,
    url: &str,
    suggested: Option<&str>,
    jar: Option<Arc<CookieJar>>,
    referer: Option<String>,
) {
    let op = DlOp::start(url, suggested, jar, referer);
    post(Ev::Download(tab_id, 1));
    post(Ev::DlNew(tab_id, op));
}

pub enum DlEnd { Done, Paused, Stopped(&'static str) }
pub struct DlRead { pub path: PathBuf, pub got: i64, pub total: i64, pub end: Option<DlEnd> }

pub unsafe extern "system" fn engine_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let key = hwnd.0 as isize;
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let state = PAGES.with(|m| m.borrow().get(&key).cloned());
            if let Some(st_rc) = state {
                let mut st = st_rc.borrow_mut();
                let (w, h) = (st.vw.max(1), st.vh.max(1));
                let surf = Surface::new(dc, w, h);
                let canvas = Canvas::new(surf.dc);
                if let Some(root) = st.layout.clone() {
                    let imgs = st.images.clone();
                    let (sx, sy, tw, th, sel) = (st.scroll_x, st.scroll_y, st.total_w, st.total_h, st.selection);
                    let fmatches: Vec<(RectF, bool)> = st
                        .find_matches
                        .iter()
                        .enumerate()
                        .map(|(i, &r)| (r, i == st.find_idx))
                        .collect();
                    let s = &mut *st;
                    let fbar = s.find_open.then(|| FindOverlay {
                        query: &s.find_query,
                        active_idx: s.find_idx,
                        total: s.find_matches.len(),
                    });
                    let qtip = s.quick_tip.as_ref().map(|(qx, qy, qt)| QuickTip { x: *qx, y: *qy, text: qt });
                    render_page(&canvas, &root, &imgs, w, h, sx, sy, tw, th, sel, &fmatches, fbar.as_ref(), qtip.as_ref(), &mut s.fonts);
                } else {
                    canvas.fill(&RECT { left: 0, top: 0, right: w, bottom: h }, 0xffffff);
                }
                surf.copy_to(dc, 0, 0);
            }
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        WM_SIZE => {
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                if let Ok(mut st) = st_rc.try_borrow_mut() {
                    let nw = (r.right - r.left).max(1);
                    let nh = (r.bottom - r.top).max(1);
                    if nw != st.vw || nh != st.vh {
                        st.vw = nw;
                        st.vh = nh;
                        if !st.suspended {
                            st.relayout();
                        }
                    }
                }
            }
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            let mut t = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut t);
            let x = lp.0 as i16 as f32;
            let y = (lp.0 >> 16) as i16 as f32;
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let mut st = st_rc.borrow_mut();
                st.last_mouse = (x as i32, y as i32);
                let py = y + st.scroll_y;
                if st.sb_drag {
                    let vh = st.vh.max(1) as f32;
                    let thumb_h = (vh * vh / st.total_h.max(vh)).max(24.0);
                    let track = (vh - thumb_h).max(1.0);
                    let frac = ((y - st.sb_drag_off) / track).clamp(0.0, 1.0);
                    st.scroll_y = frac * (st.total_h - vh).max(0.0);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                } else if let Some(start) = st.drag_start {
                    st.selection = Some((start, py));
                    let _ = InvalidateRect(Some(hwnd), None, false);
                } else if let Some(root) = st.layout.as_ref() {
                    let hit = hit_test(root, x, y, st.scroll_x, st.scroll_y, st.vh.max(1) as f32);
                    let next_cur = hit.as_ref().map_or(CursorKind::Default, |h| h.cursor);
                    let next_hov = hit.as_ref().map(|h| h.node);
                    st.cursor = next_cur;
                    if next_hov != st.hovered {
                        st.hovered = next_hov;
                        st.relayout();
                    }
                    let cid = match next_cur {
                        CursorKind::Pointer => IDC_HAND,
                        CursorKind::Text => IDC_IBEAM,
                        CursorKind::NotAllowed => IDC_NO,
                        CursorKind::Default => IDC_ARROW,
                    };
                    if let Ok(cur) = LoadCursorW(None, cid) { SetCursor(Some(cur)); }
                }
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let mut st = st_rc.borrow_mut();
                if st.hovered.take().is_some() { st.relayout(); }
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let _ = SetFocus(Some(hwnd));
            SetCapture(hwnd);
            let x = lp.0 as i16 as f32;
            let y = (lp.0 >> 16) as i16 as f32;
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let mut st = st_rc.borrow_mut();
                st.quick_tip = None;
                let py = y + st.scroll_y;
                st.selection = None;
                if x >= (st.vw - 12).max(0) as f32 && st.total_h > st.vh as f32 + 1.0 {
                    let vh = st.vh.max(1) as f32;
                    let thumb_h = (vh * vh / st.total_h.max(vh)).max(24.0);
                    let max_sy = (st.total_h - vh).max(1.0);
                    let thumb_y = (st.scroll_y / max_sy) * (vh - thumb_h);
                    st.sb_drag = true;
                    st.sb_drag_off = if y >= thumb_y && y <= thumb_y + thumb_h { y - thumb_y } else { thumb_h * 0.5 };
                    return LRESULT(0);
                }
                let hit = st.layout.as_ref().and_then(|r| hit_test(r, x, y, st.scroll_x, st.scroll_y, st.vh.max(1) as f32));
                if let Some(h) = hit {
                    if let Some(ext_id) = crate::crx::store_id(&st.url) {
                        if closest_store_install_button(&st.doc.borrow(), h.node) {
                            let _ = ReleaseCapture();
                            post(Ev::InstallCrx(ext_id.to_string()));
                            return LRESULT(0);
                        }
                    }
                    if h.is_input {
                        st.focused = Some(h.node);
                        st.relayout();
                    } else if h.is_select {
                        {
                            let mut d = st.doc.borrow_mut();
                            let opts: Vec<(NodeId, String)> = d
                                .iter_elements(h.node)
                                .into_iter()
                                .filter(|&oid| d.elem(oid).is_some_and(|e| e.tag == "option"))
                                .map(|oid| {
                                    let val = d
                                        .get_attr(oid, "value")
                                        .map(String::from)
                                        .unwrap_or_else(|| d.text_content(oid).trim().to_string());
                                    (oid, val)
                                })
                                .collect();
                            if !opts.is_empty() {
                                let cur_idx = opts
                                    .iter()
                                    .position(|(oid, val)| {
                                        d.get_attr(*oid, "selected").is_some()
                                            || d.elem(h.node).is_some_and(|se| !se.value.is_empty() && se.value == *val)
                                    })
                                    .unwrap_or(0);
                                let next_idx = (cur_idx + 1) % opts.len();
                                let next_val = opts[next_idx].1.clone();
                                for (i, (oid, _)) in opts.iter().enumerate() {
                                    if i == next_idx {
                                        d.set_attr(*oid, "selected", "");
                                    } else {
                                        d.remove_attr(*oid, "selected");
                                    }
                                }
                                if let Some(se) = d.elem_mut(h.node) {
                                    se.value = next_val;
                                }
                            }
                        }
                        st.js.dispatch_event(h.node, "change");
                        st.js.dispatch_event(h.node, "input");
                        st.flush_js_all();
                        st.relayout();
                    } else if h.is_checkbox {
                        {
                            let mut d = st.doc.borrow_mut();
                            let input_type = d.get_attr(h.node, "type").unwrap_or("").to_ascii_lowercase();
                            if input_type == "radio" {
                                let name = d.get_attr(h.node, "name").unwrap_or("").to_string();
                                if !name.is_empty() {
                                    let scope = d.closest_tag(h.node, "form").unwrap_or(d.root);
                                    let peers: Vec<NodeId> = d
                                        .iter_elements(scope)
                                        .into_iter()
                                        .filter(|&id| {
                                            d.elem(id).is_some_and(|e| {
                                                e.tag == "input"
                                                    && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                                                    && e.get_attr("name") == Some(name.as_str())
                                            })
                                        })
                                        .collect();
                                    for pid in peers {
                                        if let Some(e) = d.elem_mut(pid) { e.checked = pid == h.node; }
                                    }
                                } else if let Some(e) = d.elem_mut(h.node) {
                                    e.checked = true;
                                }
                            } else if let Some(e) = d.elem_mut(h.node) {
                                e.checked = !e.checked;
                            }
                        }
                        st.js.dispatch_event(h.node, "change");
                        st.flush_js_all();
                        st.relayout();
                    } else if h.is_button {
                        st.js.dispatch_event(h.node, "click");
                        let prevented = st.js.was_prevented();
                        st.flush_js_all();
                        let (btn_type, form) = {
                            let d = st.doc.borrow();
                            let bt = d.get_attr(h.node, "type").unwrap_or("").to_ascii_lowercase();
                            let f = if prevented { None } else { d.closest_tag(h.node, "form") };
                            (bt, f)
                        };
                        if btn_type == "button" {
                            st.relayout();
                        } else if btn_type == "reset" {
                            if let Some(form) = form {
                                let mut d = st.doc.borrow_mut();
                                let fields: Vec<NodeId> = d.iter_elements(form);
                                for fid in fields {
                                    if let Some(e) = d.elem_mut(fid) {
                                        if e.tag == "input" || e.tag == "textarea" {
                                            let init_val = e.get_attr("value").unwrap_or("").to_string();
                                            let init_chk = e.get_attr("checked").is_some();
                                            e.value = init_val;
                                            e.checked = init_chk;
                                        }
                                    }
                                }
                            }
                            st.relayout();
                        } else if let Some(form) = form {
                            st.submit_form(form, Some(h.node));
                        } else {
                            st.relayout();
                        }
                    } else if let Some(href) = h.link_href {
                        let base_str = st.base_url_override.as_deref().unwrap_or(&st.url);
                        let base = ParsedUrl::parse(base_str);
                        let mut prevented = false;
                        if let Some(ln) = h.link_node {
                            st.js.dispatch_event(ln, "click");
                            prevented = st.js.was_prevented();
                            st.flush_js_all();
                        }
                        if !prevented {
                            if let Some(resolved) = base.and_then(|b| b.resolve(&href)) {
                                let target_blank = h
                                    .link_node
                                    .and_then(|ln| st.doc.borrow().get_attr(ln, "target").map(String::from))
                                    .is_some_and(|t| t == "_blank");
                                if target_blank { post(Ev::OpenTab(st.tab_id, resolved.raw)); }
                                else { st.navigate(&resolved.raw, true); }
                            }
                        } else {
                            st.relayout();
                        }
                    } else {
                        st.drag_start = Some(py);
                        st.focused = None;
                        st.js.dispatch_event(h.node, "click");
                        st.flush_js_all();
                        st.relayout();
                    }
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let mut st = st_rc.borrow_mut();
                st.sb_drag = false;
                st.drag_start = None;
                if let Some((a, b)) = st.selection {
                    if (a - b).abs() < 6.0 {
                        st.selection = None;
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    } else if st.quick_on {
                        if let Some(root) = st.layout.as_ref() {
                            let txt = extract_selected_text(root, a, b);
                            let t = txt.trim();
                            let n = t.chars().count();
                            if (2..=240).contains(&n) {
                                st.quick_rid = st.quick_rid.wrapping_add(1);
                                let rid = st.quick_rid;
                                let tab_id = st.tab_id;
                                st.quick_pos = st.last_mouse;
                                let tl = TR_CFG.with(|c| crate::translate::valid_target(&c.borrow().0).to_string());
                                let req = json!({ "__madify_tr": true, "kind": "quick", "rid": rid, "tl": tl, "text": t, "auto": true }).to_string();
                                post_cross(CrossEv::TrReq(tab_id, req));
                            }
                        }
                    }
                }
            }
            return LRESULT(0);
        }
        WM_MBUTTONUP => {
            let x = lp.0 as i16 as f32;
            let y = (lp.0 >> 16) as i16 as f32;
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let st = st_rc.borrow();
                if let Some(href) = st.layout.as_ref().and_then(|r| hit_test(r, x, y, st.scroll_x, st.scroll_y, st.vh.max(1) as f32)).and_then(|h| h.link_href) {
                    if let Some(resolved) = ParsedUrl::parse(&st.url).and_then(|b| b.resolve(&href)) {
                        post(Ev::OpenTab(st.tab_id, resolved.raw));
                    }
                }
            }
            return LRESULT(0);
        }
        WM_XBUTTONUP => {
            let btn = (wp.0 >> 16) as u16;
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let mut st = st_rc.borrow_mut();
                if btn == 1 && st.hist_idx > 0 {
                    st.hist_idx -= 1;
                    let u = st.history[st.hist_idx].clone();
                    st.navigate(&u, false);
                } else if btn == 2 && st.hist_idx + 1 < st.history.len() {
                    st.hist_idx += 1;
                    let u = st.history[st.hist_idx].clone();
                    st.navigate(&u, false);
                }
            }
            return LRESULT(1);
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as i16 as f32;
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let mut st = st_rc.borrow_mut();
                st.quick_tip = None;
                if GetKeyState(VK_CONTROL.0 as i32) < 0 {
                    let step = if delta > 0.0 { 0.1f32 } else { -0.1f32 };
                    st.zoom = (st.zoom + step).clamp(0.4, 3.0);
                    st.relayout();
                } else if GetKeyState(VK_SHIFT.0 as i32) < 0 {
                    let max_sx = (st.total_w - st.vw.max(1) as f32).max(0.0);
                    st.scroll_x = (st.scroll_x - delta * 0.65).clamp(0.0, max_sx);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                } else {
                    let max_scroll = (st.total_h - st.vh.max(1) as f32).max(0.0);
                    st.scroll_y = (st.scroll_y - delta * 0.65).clamp(0.0, max_scroll);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            return LRESULT(0);
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u16;
            if let Some(cmd) = key_to_cmd(vk) { post(Ev::Cmd(cmd)); return LRESULT(0); }
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let mut st = st_rc.borrow_mut();
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                if VIRTUAL_KEY(vk) == VK_ESCAPE {
                    if st.find_open {
                        st.find_open = false;
                        st.find_matches.clear();
                        st.find_idx = 0;
                        let _ = InvalidateRect(Some(hwnd), None, false);
                        return LRESULT(0);
                    }
                    if st.quick_tip.take().is_some() {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                        return LRESULT(0);
                    }
                }
                if VIRTUAL_KEY(vk) == VK_F3 && !st.find_query.trim().is_empty() {
                    st.find_open = true;
                    if st.find_matches.is_empty() {
                        st.update_find_matches();
                    } else if shift {
                        st.find_idx = (st.find_idx + st.find_matches.len() - 1) % st.find_matches.len();
                        st.scroll_to_active_match();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    } else {
                        st.find_idx = (st.find_idx + 1) % st.find_matches.len();
                        st.scroll_to_active_match();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return LRESULT(0);
                }
                if st.find_open {
                    match VIRTUAL_KEY(vk) {
                        VK_BACK => {
                            st.find_query.pop();
                            st.update_find_matches();
                            return LRESULT(0);
                        }
                        VK_RETURN => {
                            if !st.find_matches.is_empty() {
                                st.find_idx = if shift {
                                    (st.find_idx + st.find_matches.len() - 1) % st.find_matches.len()
                                } else {
                                    (st.find_idx + 1) % st.find_matches.len()
                                };
                                st.scroll_to_active_match();
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }
                if ctrl && matches!(VIRTUAL_KEY(vk), VK_OEM_PLUS | VK_OEM_MINUS | VK_0) {
                    st.zoom = match VIRTUAL_KEY(vk) {
                        VK_OEM_PLUS => (st.zoom + 0.1).clamp(0.4, 3.0),
                        VK_OEM_MINUS => (st.zoom - 0.1).clamp(0.4, 3.0),
                        _ => 1.0,
                    };
                    st.relayout();
                    return LRESULT(0);
                }
                if ctrl && VIRTUAL_KEY(vk) == VK_C {
                    if let (Some((y1, y2)), Some(root)) = (st.selection, st.layout.as_ref()) {
                        crate::clip_set_text(hwnd, &extract_selected_text(root, y1, y2));
                    }
                    return LRESULT(0);
                }
                if ctrl && VIRTUAL_KEY(vk) == VK_V {
                    if let Some(fid) = st.focused {
                        let pasted = crate::clip_text(hwnd);
                        if let Some(e) = st.doc.borrow_mut().elem_mut(fid) { e.value.push_str(&pasted); }
                        st.js.dispatch_event(fid, "input");
                        st.flush_js_all();
                        st.relayout();
                    }
                    return LRESULT(0);
                }
                match VIRTUAL_KEY(vk) {
                    VK_BACK => {
                        if let Some(fid) = st.focused {
                            if let Some(e) = st.doc.borrow_mut().elem_mut(fid) { e.value.pop(); }
                            st.js.dispatch_event(fid, "input");
                            st.flush_js_all();
                            st.relayout();
                        }
                    }
                    VK_RETURN => {
                        if let Some(fid) = st.focused {
                            let is_ta = st.doc.borrow().elem(fid).is_some_and(|e| e.tag == "textarea");
                            if is_ta {
                                if let Some(e) = st.doc.borrow_mut().elem_mut(fid) { e.value.push('\n'); }
                                st.js.dispatch_event(fid, "input");
                                st.flush_js_all();
                                st.relayout();
                            } else {
                                let form = st.doc.borrow().closest_tag(fid, "form");
                                if let Some(form) = form { st.submit_form(form, None); }
                            }
                        }
                    }
                    VK_DOWN if st.focused.is_none() => {
                        let max_s = (st.total_h - st.vh.max(1) as f32).max(0.0);
                        st.scroll_y = (st.scroll_y + 48.0).clamp(0.0, max_s);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    VK_UP if st.focused.is_none() => {
                        st.scroll_y = (st.scroll_y - 48.0).max(0.0);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    VK_NEXT | VK_SPACE if st.focused.is_none() => {
                        let max_s = (st.total_h - st.vh.max(1) as f32).max(0.0);
                        st.scroll_y = (st.scroll_y + st.vh as f32 * 0.85).clamp(0.0, max_s);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    VK_PRIOR if st.focused.is_none() => {
                        st.scroll_y = (st.scroll_y - st.vh as f32 * 0.85).max(0.0);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    _ => {
                        if msg == WM_SYSKEYDOWN {
                            return DefWindowProcW(hwnd, msg, wp, lp);
                        }
                    }
                }
            }
            return LRESULT(0);
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wp.0 as u32) {
                if !ch.is_control() {
                    if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                        let mut st = st_rc.borrow_mut();
                        if st.find_open {
                            st.find_query.push(ch);
                            st.update_find_matches();
                        } else if let Some(fid) = st.focused {
                            if let Some(e) = st.doc.borrow_mut().elem_mut(fid) { e.value.push(ch); }
                            st.js.dispatch_event(fid, "input");
                            st.flush_js_all();
                            st.relayout();
                        }
                    }
                }
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

pub fn version() -> &'static str { "Madify Engine 0.2.0 (Rust)" }
pub fn running(_dir: &Path) -> bool { false }

pub fn wait_exit(pid: u32, ms: u32) {
    if pid == 0 { return; }
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, ms);
            let _ = CloseHandle(h);
        }
    }
}

fn private_bytes(pid: u32) -> Option<u64> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut m = PROCESS_MEMORY_COUNTERS_EX2::default();
        let n = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        m.cb = n;
        let ok = GetProcessMemoryInfo(h, &mut m as *mut _ as *mut _, n);
        let _ = CloseHandle(h);
        ok.ok()?;
        Some(m.PrivateWorkingSetSize as u64)
    }
}

pub fn memory_report(_env: Option<&Env>) -> Vec<(String, u64)> {
    vec![("Madify Engine (Rust)".to_string(), private_bytes(std::process::id()).unwrap_or(0))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adclean_hides_ad_elements_and_scrubs_youtube_spotify_js() {
        let doc = html::parse_html(
            r#"<html><body><ins class="adsbygoogle">ad</ins><div id="masthead-ad">yt</div><div data-testid="ad-slot-container">sp</div><main>ok</main></body></html>"#,
        );
        let yt_sheet = css::parse_css(&adclean_css("www.youtube.com"));
        let styles = css::compute_styles(&doc, &[yt_sheet], false, 800.0, 600.0, None, None);
        let mast = doc.get_element_by_id("masthead-ad").unwrap();
        assert_eq!(styles[mast.0].display, css::Display::None);
        let ins = doc.query_selector(doc.root, "ins.adsbygoogle").unwrap();
        assert_eq!(styles[ins.0].display, css::Display::None);

        let sp_sheet = css::parse_css(&adclean_css("open.spotify.com"));
        let sp_styles = css::compute_styles(&doc, &[sp_sheet], false, 800.0, 600.0, None, None);
        let sp_ad = doc.query_selector(doc.root, "[data-testid=\"ad-slot-container\"]").unwrap();
        assert_eq!(sp_styles[sp_ad.0].display, css::Display::None);

        let mut yt_js = JsEngine::new(None, "https://www.youtube.com/watch?v=1", None, None);
        yt_js.eval(adclean_js("www.youtube.com").unwrap()).unwrap();
        let clean = yt_js
            .eval(r#"const p = JSON.parse('{"adPlacements":[1],"adSlots":[2],"playerAds":[3],"playerResponse":{"adPlacements":[4],"ok":1}}'); p.adPlacements || p.playerResponse.adPlacements ? "bad" : ("" + p.playerResponse.ok);"#)
            .unwrap();
        assert_eq!(clean.to_str_val(), "1");

        assert!(is_spotify_ad_url("https://spclient.wg.spotify.com/ad-logic/v1/x"));
        assert!(is_spotify_ad_url("https://open.spotify.com/ads?foo=1"));
        assert!(!is_spotify_ad_url("https://open.spotify.com/track/123"));
        assert!(!is_spotify_ad_url("https://open.spotify.com/addons/info"));
        let mut sp_js = JsEngine::new(None, "https://open.spotify.com/", None, None);
        sp_js.eval(adclean_js("open.spotify.com").unwrap()).unwrap();
        sp_js
            .eval(
                r#"
                let spOut = "";
                fetch("https://spclient.wg.spotify.com/ad-logic/v1/test").then(r => r.text()).then(t => { spOut = t; });
                "#,
            )
            .unwrap();
        assert_eq!(sp_js.eval("spOut").unwrap().to_str_val(), "{}");
    }

    #[test]
    fn storefix_scrubs_promo_and_detects_install_button() {
        let mut doc = html::parse_html(
            r#"<html><body>
            <div role="dialog">Switch to Chrome to continue</div>
            <div role="alert">Chuyển sang Chrome ngay</div>
            <a id="promo" href="/get">Download Chrome</a>
            <button id="add"><span>Add to Chrome</span></button>
            <button id="other">Share</button>
            </body></html>"#,
        );
        assert!(is_chrome_web_store("https://chromewebstore.google.com/detail/demo/abcdefghijklmnopabcdefghijklmnop"));
        assert!(scrub_chrome_web_store(&mut doc));
        assert!(doc.query_selector(doc.root, "[role=\"dialog\"]").is_none());
        let alert = doc.query_selector(doc.root, "[role=\"alert\"]").unwrap();
        assert!(doc.get_attr(alert, "style").unwrap_or("").contains("display:none!important"));
        let promo = doc.get_element_by_id("promo").unwrap();
        assert!(doc.get_attr(promo, "style").unwrap_or("").contains("display:none!important"));

        let add_span = doc.query_selector(doc.root, "#add > span").unwrap();
        let other = doc.get_element_by_id("other").unwrap();
        assert!(closest_store_install_button(&doc, add_span));
        assert!(!closest_store_install_button(&doc, other));
    }
}
