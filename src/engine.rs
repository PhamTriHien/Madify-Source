use crate::app::{key_to_cmd, main_hwnd_raw, post, post_cross, CrossEv, Ev, ExtEv, WM_ENGINE};
use crate::gfx::{Canvas, Image, Surface};
use crate::web::css::{self, BackgroundImage, CssSheet, CursorKind, FontFaceRule};
use crate::web::dom::{Document, NodeId};
use crate::web::ext_runtime::{ExtRuntime, HostCmd};
use crate::web::html;
use crate::web::js::{
    extract_module_imports, JsEngine, JsVal, LayoutBridge, MediaStateSnapshot, OriginStorage,
    OutAction, OutExtMsg, OutMediaCmd, OutWsCmd, PromiseHandle, RuntimeMsgResult,
};
use crate::web::layout::{
    self, collect_media_boxes, extract_selected_text, find_scrollable_at, find_text_matches,
    hit_test, max_content_width, sticky_delta, BoxKind, LayoutBox, RectF,
};
use crate::web::net::{
    self, CookieJar, HttpRequest, HttpResponse, WsEvent, WsOut, DEFAULT_UA, ERR_BLOCKED, ERR_DNS,
    ERR_TIMEOUT, ERR_TLS,
};
use crate::web::os_d2d;
use crate::web::os_media;
use crate::web::paint::{
    render_inspector_overlay, render_page_ext, FindOverlay, FontCache, InspectorOverlay, QuickTip,
};
use crate::web::url::{b64_decode, b64_encode, encode_form_component, percent_decode, percent_decode_bytes, ParsedUrl};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, DeleteDC, EndPaint, GetCurrentObject, GetDC, GetDIBits, GetDeviceCaps,
    InvalidateRect, ReleaseDC, ScreenToClient, StretchBlt, BITMAPINFO, BITMAPINFOHEADER,
    DIB_RGB_COLORS, HBITMAP, HDC, HORZRES, OBJ_BITMAP, PAINTSTRUCT, SRCCOPY, VERTRES,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_ContainerFormatPng,
    GUID_WICPixelFormat32bppBGRA,
    IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{
    CoCreateInstance, IStream, CLSCTX_INPROC_SERVER, STREAM_SEEK_SET,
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
    TRACKMOUSEEVENT, VIRTUAL_KEY, VK_A, VK_BACK, VK_C, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END,
    VK_ESCAPE, VK_F3, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetClientRect, GetCursorPos, KillTimer, LoadCursorW, MoveWindow, PostMessageW, SetCursor,
    SetTimer, ShowWindow, TrackPopupMenu, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDC_NO, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, SW_HIDE, SW_SHOW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WINDOW_EX_STYLE, WM_CHAR, WM_CONTEXTMENU, WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_TIMER, WM_XBUTTONUP, WS_CHILD,
    WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};

pub use crate::web::net::DlOp;

pub const TIMER_LOOP_ID: usize = 6;
const TIMER_MEASURE_BASE: usize = 100;
const TIMER_MEASURE_SLOTS: usize = 16;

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
}

pub fn set_ui_locale(code: &str) {
    ACTIVE_ENV.with(|e| {
        if let Some(env) = e.borrow().as_ref() {
            env.ext.set_locale(code);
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
    pub local_storage: Arc<OriginStorage>,
    bg_engines: RefCell<HashMap<String, JsEngine>>,
    bg_ws_txs: RefCell<HashMap<(String, u64), mpsc::Sender<WsOut>>>,
    pending_async_replies: RefCell<HashMap<u64, (Option<u64>, bool, (String, String), PromiseHandle)>>,
    host_rpc_waiters: RefCell<HashMap<u64, JsTarget>>,
    next_reply_id: Cell<u64>,
    port_owners: RefCell<HashMap<u64, ((String, String), Option<u64>, bool)>>,
    net_rx: RefCell<mpsc::Receiver<NetEvent>>,
    net_tx: mpsc::Sender<NetEvent>,
}

pub type Env = Rc<EngineEnv>;

#[derive(Clone)]
enum JsTarget {
    Page(u64),
    ContentScript(u64, (String, String)),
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
    FaviconLoaded { tab_id: u64, bytes: Vec<u8>, ct: String },
    WsEvent { target: JsTarget, seq: u64, ws_id: u64, ev: WsEvent },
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
    let on = ADBLOCK.get();
    GLOBAL_ADBLOCK.store(on, Ordering::Relaxed);
    net::set_adblock(on);
    BLOCK_COUNT.set(GLOBAL_BLOCK_COUNT.load(Ordering::Relaxed) + net::blocked_total());
}

pub fn sync_adblock() {
    sync_adblock_flag();
    let on = ADBLOCK.get();
    ACTIVE_ENV.with(|e| {
        if let Some(env) = e.borrow().as_ref() {
            if let Ok(mut bm) = env.bg_engines.try_borrow_mut() {
                for bg in bm.values_mut() {
                    bg.set_adblock(on);
                }
            }
        }
    });
    PAGES.with(|map| {
        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
        for p in pages {
            if let Ok(mut st) = p.try_borrow_mut() {
                st.js.set_adblock(on);
                for w in st.ext_worlds.values_mut() {
                    w.set_adblock(on);
                }
                if !st.url.is_empty() && !st.suspended {
                    st.apply_adclean_sheet();
                    st.relayout();
                }
            }
        }
    });
}

fn fnv1a_bytes(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &b in *part {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

fn inline_styles_hash(styles: &[String]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for s in styles {
        for &b in s.as_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn inject_css_key(css_src: &str) -> String {
    if css_src.is_empty() {
        "__inject__".to_string()
    } else {
        let h = fnv1a_bytes(&[b"css:", css_src.as_bytes(), &[0]]);
        format!("__inject_{h:016x}__")
    }
}

fn world_key_for_script(world: &str) -> String {
    if let Some(wid) = world.strip_prefix("USER_SCRIPT:") {
        format!("USER_SCRIPT:{wid}")
    } else if world.eq_ignore_ascii_case("USER_SCRIPT") {
        "USER_SCRIPT:".to_string()
    } else {
        "ISOLATED".to_string()
    }
}

fn decode_data_url(url: &str) -> Option<(Vec<u8>, String)> {
    let s = url.trim();
    if s.len() < 5 || !s[..5].eq_ignore_ascii_case("data:") {
        return None;
    }
    let rest = &s[5..];
    let (meta, payload) = rest.split_once(',')?;
    let mut is_b64 = false;
    let mut mime = String::new();
    for (i, part) in meta.split(';').enumerate() {
        let p = part.trim();
        if i == 0 && !p.is_empty() && !p.eq_ignore_ascii_case("base64") {
            mime = p.to_ascii_lowercase();
        } else if p.eq_ignore_ascii_case("base64") {
            is_b64 = true;
        }
    }
    if mime.is_empty() {
        mime = "application/octet-stream".into();
    }
    let bytes = if is_b64 {
        b64_decode(payload)?
    } else {
        percent_decode_bytes(payload)
    };
    Some((bytes, mime))
}

fn mime_to_ext_hint(mime: &str) -> &'static str {
    let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match base.as_str() {
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/ogg" => "ogv",
        "video/quicktime" => "mov",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "audio/aac" => "aac",
        "audio/mp4" => "m4a",
        "audio/webm" => "weba",
        _ => "bin",
    }
}

fn is_control_disabled(doc: &Document, id: NodeId) -> bool {
    doc.get_attr(id, "disabled").is_some()
}

fn is_control_readonly(doc: &Document, id: NodeId) -> bool {
    doc.get_attr(id, "readonly").is_some()
}

fn control_maxlength(doc: &Document, id: NodeId) -> Option<usize> {
    doc.get_attr(id, "maxlength").and_then(|v| v.trim().parse::<usize>().ok())
}

fn is_focusable_element(doc: &Document, id: NodeId) -> bool {
    let Some(e) = doc.elem(id) else { return false };
    if e.get_attr("disabled").is_some() {
        return false;
    }
    match e.tag.as_str() {
        "input" => !e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
        "textarea" | "select" | "button" => true,
        "a" => e.get_attr("href").is_some(),
        _ => e.get_attr("tabindex").and_then(|t| t.trim().parse::<i32>().ok()).is_some_and(|n| n >= 0),
    }
}

fn encode_bgra_image(w: i32, h: i32, bgra: &[u8], jpeg: bool) -> Option<Vec<u8>> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let stride = (w as usize).checked_mul(4)?;
    let expected = stride.checked_mul(h as usize)?;
    if bgra.len() < expected {
        return None;
    }
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream: IStream = CreateStreamOnHGlobal(Default::default(), true).ok()?;
        let container = if jpeg { &GUID_ContainerFormatJpeg } else { &GUID_ContainerFormatPng };
        let enc = wic.CreateEncoder(container, std::ptr::null()).ok()?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache).ok()?;
        let mut frame_opt = None;
        enc.CreateNewFrame(&mut frame_opt, std::ptr::null_mut()).ok()?;
        let frame = frame_opt?;
        frame.Initialize(None).ok()?;
        frame.SetSize(w as u32, h as u32).ok()?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt).ok()?;
        frame.WritePixels(h as u32, stride as u32, &bgra[..expected]).ok()?;
        frame.Commit().ok()?;
        enc.Commit().ok()?;
        stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut got = 0u32;
            let hr = stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut got));
            if hr.is_err() || got == 0 || out.len() > 16 * 1024 * 1024 {
                break;
            }
            out.extend_from_slice(&buf[..got as usize]);
        }
        (!out.is_empty()).then_some(out)
    }
}

fn sender_json(ext_id: &str, from_tab: Option<u64>) -> Value {
    match from_tab {
        Some(tid) if tid != POP_ID => json!({ "id": ext_id, "tab": { "id": tid } }),
        _ => json!({ "id": ext_id }),
    }
}

fn register_host_rpc_waiters(env: &Env, target: &JsTarget, cmds: &[HostCmd]) {
    let mut waiters = env.host_rpc_waiters.borrow_mut();
    for cmd in cmds {
        let rid = match cmd {
            HostCmd::TabCreate { reply_id, .. }
            | HostCmd::TabUpdate { reply_id, .. }
            | HostCmd::Download { reply_id, .. }
            | HostCmd::InjectScript { reply_id, .. }
            | HostCmd::BookmarkCreate { reply_id, .. }
            | HostCmd::BookmarkRemove { reply_id, .. }
            | HostCmd::CaptureVisibleTab { reply_id, .. } => *reply_id,
            _ => 0,
        };
        if rid != 0 {
            waiters.insert(rid, target.clone());
        }
    }
}

fn cleanup_tab_ext_state(env: &Env, tab_id: u64) {
    let dead_ports: Vec<(u64, String)> = {
        let mut po = env.port_owners.borrow_mut();
        let ids: Vec<(u64, String)> = po
            .iter()
            .filter_map(|(&pid, ((eid, _), tid, _))| (*tid == Some(tab_id)).then(|| (pid, eid.clone())))
            .collect();
        for (pid, _) in &ids {
            po.remove(pid);
        }
        ids
    };
    for (pid, eid) in dead_ports {
        let _ = with_bg(env, &eid, |bg| bg.dispatch_port_disconnect(pid));
    }
    env.pending_async_replies.borrow_mut().retain(|_, (tid, _, _, _)| *tid != Some(tab_id));
    env.host_rpc_waiters.borrow_mut().retain(|_, t| !matches!(t, JsTarget::Page(tid) | JsTarget::ContentScript(tid, _) if *tid == tab_id));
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
let _ytpr=window.ytInitialPlayerResponse;
if(_ytpr)scrub(_ytpr);
try{Object.defineProperty(window,"ytInitialPlayerResponse",{configurable:true,get(){return _ytpr;},set(v){_ytpr=scrub(v);}});}catch(_){}
setInterval(()=>{
try{
const btn=document.querySelector(".ytp-ad-skip-button,.ytp-ad-skip-button-modern,.ytp-skip-ad-button");
if(btn)btn.click();
const cls=document.querySelector(".ytp-ad-overlay-close-button");
if(cls)cls.click();
if(document.querySelector(".ad-showing")){
const v=document.querySelector("video");
if(v){v.muted=true;if(v.duration>0&&isFinite(v.duration))v.currentTime=v.duration;}
}
}catch(_){}
},250);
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
    if tab_id == POP_ID {
        return;
    }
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

pub fn create_env(dir: &Path, dns: &str, _grab: &str, _lean: bool, private: bool) -> windows::core::Result<()> {
    DNS_ON.with(|d| *d.borrow_mut() = dns.into());
    let _ = net::configure_doh(dns);
    sync_adblock_flag();
    let cookie_file = if private { None } else { Some(dir.join("cookies.json")) };
    let ls_file = if private { None } else { Some(dir.join("local_storage.json")) };
    let jar = CookieJar::new(cookie_file);
    let local_storage = OriginStorage::new(ls_file);
    let ext = ExtRuntime::new(dir.to_path_buf(), crate::lang::code(), jar.clone());
    let (net_tx, net_rx) = mpsc::channel();
    let env = Rc::new(EngineEnv {
        ext,
        jar,
        local_storage,
        bg_engines: RefCell::new(HashMap::new()),
        bg_ws_txs: RefCell::new(HashMap::new()),
        pending_async_replies: RefCell::new(HashMap::new()),
        host_rpc_waiters: RefCell::new(HashMap::new()),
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
        let (env, tab_id, is_private, jar, ls, had_audio, had_fs) = {
            let mut st = self.state.borrow_mut();
            st.shutdown_media();
            st.ws_txs.clear();
            let ha = st.last_audio_playing;
            st.last_audio_playing = false;
            let hf = st.fullscreen_node.take().is_some();
            (st.env.clone(), st.tab_id, st.private, st.jar.clone(), st.local_storage.clone(), ha, hf)
        };
        cleanup_tab_ext_state(&env, tab_id);
        if had_audio { post(Ev::Audio(tab_id, false)); }
        if had_fs { post(Ev::PageFullscreen(tab_id, false)); }
        if is_private {
            jar.clear();
            ls.clear();
        }
        env.ext.clear_tab_action_state(tab_id);
        unsafe { let _ = DestroyWindow(self.hwnd); }
        rearm_loop_timer(&env);
    }
}

enum PendingScript {
    Inline(String),
    External(String),
}

struct ReaderOverlay {
    doc: Document,
    sheets: Vec<CssSheet>,
    layout: LayoutBox,
    total_w: f32,
    total_h: f32,
    scroll_y: f32,
    paper_rgb: u32,
}

struct QuickTipData {
    x: i32,
    y: i32,
    text: String,
    src_lang: String,
    dst_lang: String,
    phonetic: String,
    dict: Vec<(String, Vec<String>)>,
    error: bool,
}

const TR_BATCH_MAX: usize = 32;
const MAX_DOC_IMAGES: usize = 96;

struct PageState {
    tab_id: u64,
    hwnd: HWND,
    env: Env,
    private: bool,
    tab_visible: bool,
    paper_rgb: u32,
    jar: Arc<CookieJar>,
    local_storage: Arc<OriginStorage>,
    layout_bridge: Rc<RefCell<LayoutBridge>>,
    media_states: Rc<RefCell<HashMap<NodeId, MediaStateSnapshot>>>,
    media_players: HashMap<NodeId, os_media::MediaPlayer>,
    autoplay_started: HashSet<NodeId>,
    last_audio_playing: bool,
    tab_muted: bool,
    pip_node: Option<NodeId>,
    fullscreen_node: Option<NodeId>,
    box_scrolls: HashMap<NodeId, (f32, f32)>,
    ws_txs: HashMap<u64, mpsc::Sender<WsOut>>,
    doc: Rc<RefCell<Document>>,
    sheets: Vec<(Option<(String, String)>, CssSheet)>,
    layout: Option<LayoutBox>,
    total_w: f32,
    total_h: f32,
    images: HashMap<String, Rc<Image>>,
    requested_images: HashSet<String>,
    requested_css: HashSet<String>,
    seen_inline_style_hash: u64,
    seen_scripts: HashSet<NodeId>,
    last_title: String,
    in_observer_flush: bool,
    js: JsEngine,
    ext_worlds: HashMap<(String, String), JsEngine>,
    requested_fonts: HashSet<String>,
    modules: ModuleGraph,
    pending_scripts: VecDeque<PendingScript>,
    waiting_script: Option<String>,
    defer_scripts: Vec<String>,
    base_url_override: Option<String>,
    last_dom_ver: u64,
    doc_seq: u64,
    pending_nav: Option<(u64, String, bool, String)>,
    pending_replace: bool,
    meta_refresh: Option<(Instant, String)>,
    history: Vec<(String, u64)>,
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
    active: Option<NodeId>,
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
    quick_tip: Option<QuickTipData>,
    fonts: FontCache,
    tr_orig: HashMap<NodeId, String>,
    tr_title_orig: Option<String>,
    tr_tl: String,
    tr_gen: u64,
    tr_node_ids: Vec<NodeId>,
    tr_batch_texts: Vec<String>,
    tr_batch_is_title: bool,
    tr_queue: VecDeque<(Vec<NodeId>, Vec<String>, bool)>,
    tr_cache: HashMap<(String, String), String>,
    tr_active: bool,
    inspector_open: bool,
    inspector_repl: String,
    net_log: VecDeque<(u16, String, usize)>,
    reader_overlay: Option<ReaderOverlay>,
    next_measure_slot: usize,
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
        self.on_root_scroll_changed();
    }

    fn on_root_scroll_changed(&mut self) {
        self.sync_bridge_scroll();
        self.sync_media_bounds();
        self.js.dispatch_window_event("scroll");
        self.flush_observers_and_outputs();
        rearm_loop_timer(&self.env);
    }

    fn record_net_log(&mut self, status: u16, url: &str, bytes: usize) {
        if self.net_log.len() >= 64 {
            self.net_log.pop_front();
        }
        self.net_log.push_back((status, url.to_string(), bytes));
    }

    fn flush_observers_and_outputs(&mut self) {
        if self.in_observer_flush { return; }
        self.in_observer_flush = true;
        self.js.flush_observers();
        let mutated = self.doc.borrow().mutation_ver != self.last_dom_ver;
        if mutated || !self.js.ctx.pending_fetches.is_empty() || !self.js.ctx.out_actions.is_empty() || !self.js.ctx.out_ws_cmds.is_empty() || self.js.ctx.canvas_dirty {
            self.flush_js_all();
            let seq = self.nav_seq;
            self.queue_doc_images(seq);
            rearm_loop_timer(&self.env);
        }
        self.in_observer_flush = false;
    }

    fn sync_dynamic_inline_styles(&mut self) {
        let styles = self.doc.borrow().inline_styles();
        let h = inline_styles_hash(&styles);
        if h != self.seen_inline_style_hash {
            self.seen_inline_style_hash = h;
            let base_str = self.base_url_override.clone().unwrap_or_else(|| self.url.clone());
            self.sheets.retain(|(owner, _)| !matches!(owner, Some((o, k)) if o == "__page__" && k == "__dyn_inline__"));
            for s in styles {
                let sh = css::parse_css_with_base(&s, Some(base_str.clone()));
                self.queue_sheet_imports(self.nav_seq, &sh);
                self.queue_sheet_fonts(self.nav_seq, &sh);
                self.sheets.push((Some(("__page__".into(), "__dyn_inline__".into())), sh));
            }
        }
    }

    fn sync_dynamic_dom_resources(&mut self) {
        let seq = self.nav_seq;
        self.sync_dynamic_inline_styles();
        let base_str = self.base_url_override.clone().unwrap_or_else(|| self.url.clone());
        let base = ParsedUrl::parse(&base_str);
        let (title, css_urls, new_scripts) = {
            let d = self.doc.borrow();
            let t = d.title();
            let css = base.as_ref().map(|b| d.stylesheet_urls(b)).unwrap_or_default();
            let mut scripts = Vec::new();
            for id in d.iter_elements(d.root) {
                let Some(e) = d.elem(id) else { continue };
                if e.tag != "script" || self.seen_scripts.contains(&id) {
                    continue;
                }
                let kind = e.get_attr("type").unwrap_or("").trim().to_ascii_lowercase();
                if !kind.is_empty() && kind != "module" && !matches!(kind.as_str(), "text/javascript" | "application/javascript") {
                    continue;
                }
                if let Some(src) = e.get_attr("src").filter(|s| !s.is_empty()) {
                    let full = base.as_ref().and_then(|b| b.resolve(src)).map(|u| u.raw).unwrap_or_else(|| src.to_string());
                    scripts.push((id, Some(full), String::new(), kind == "module"));
                } else {
                    let code = d.text_content(id);
                    if !code.trim().is_empty() {
                        scripts.push((id, None, code, kind == "module"));
                    }
                }
            }
            (t, css, scripts)
        };
        if !title.is_empty() && title != self.last_title {
            self.last_title = title.clone();
            post(Ev::Title(self.tab_id, title));
        }
        for css_url in css_urls {
            if self.requested_css.insert(css_url.clone()) {
                self.spawn_subresource(seq, css_url, "stylesheet", String::new());
            }
        }
        self.queue_doc_images(seq);
        for (id, src_opt, code, is_module) in new_scripts {
            self.seen_scripts.insert(id);
            if let Some(remote_url) = src_opt {
                if is_module {
                    self.modules.entries.push(remote_url.clone());
                    if self.modules.requested.insert(remote_url.clone()) {
                        self.spawn_module_fetch(seq, remote_url);
                    }
                } else {
                    self.spawn_subresource(seq, remote_url, "script", String::new());
                }
            } else if is_module {
                let mod_url = format!("{}#dyn-module-{}", self.url, id.0);
                self.modules.entries.push(mod_url.clone());
                let deps = self.modules.register_source(mod_url, code);
                for dep in deps { self.spawn_module_fetch(seq, dep); }
                let s = &mut *self;
                s.modules.eval_ready(&mut s.js);
            } else {
                let _ = self.js.eval(&code);
            }
        }
        self.start_autoplay_media();
    }

    fn queue_sheet_imports(&mut self, seq: u64, sheet: &CssSheet) {
        if sheet.imports.is_empty() { return; }
        let base_str = sheet.base_url.as_deref().unwrap_or(&self.url);
        let Some(base) = ParsedUrl::parse(base_str) else { return };
        for imp in &sheet.imports {
            if let Some(resolved) = base.resolve(imp) {
                if self.requested_css.insert(resolved.raw.clone()) {
                    self.spawn_subresource(seq, resolved.raw, "stylesheet", String::new());
                }
            }
        }
    }

    fn enqueue_translate_nodes(&mut self, nodes: Vec<(NodeId, String)>, tl: &str) {
        let mut uncached_ids = Vec::new();
        let mut uncached_texts = Vec::new();
        let mut cached_replacements = Vec::new();
        for (id, orig) in nodes {
            if let Some(hit) = self.tr_cache.get(&(tl.to_string(), orig.clone())) {
                cached_replacements.push((id, orig, hit.clone()));
            } else {
                uncached_ids.push(id);
                uncached_texts.push(orig);
            }
        }
        if !cached_replacements.is_empty() {
            for (id, orig, _) in &cached_replacements {
                self.tr_orig.entry(*id).or_insert_with(|| orig.clone());
            }
            {
                let mut d = self.doc.borrow_mut();
                for (id, _, repl) in cached_replacements {
                    if let Some(crate::web::dom::NodeKind::Text(t)) = d.nodes.get_mut(id.0).map(|n| &mut n.kind) {
                        *t = repl;
                    }
                }
                d.mutation_ver = d.mutation_ver.wrapping_add(1);
            }
            self.tr_active = true;
            self.relayout();
        }
        if uncached_texts.is_empty() {
            self.dispatch_next_tr_batch();
            return;
        }
        let mut uniq_texts: Vec<String> = Vec::new();
        let mut uniq_pos: HashMap<String, usize> = HashMap::new();
        for t in &uncached_texts {
            if !uniq_pos.contains_key(t) {
                uniq_pos.insert(t.clone(), uniq_texts.len());
                uniq_texts.push(t.clone());
            }
        }
        let mut chunk_start = 0usize;
        while chunk_start < uniq_texts.len() {
            let chunk_end = (chunk_start + TR_BATCH_MAX).min(uniq_texts.len());
            let batch_uniq: Vec<String> = uniq_texts[chunk_start..chunk_end].to_vec();
            let batch_set: HashSet<&str> = batch_uniq.iter().map(String::as_str).collect();
            self.tr_queue.push_back((
                uncached_ids
                    .iter()
                    .zip(uncached_texts.iter())
                    .filter(|(_, t)| batch_set.contains(t.as_str()))
                    .map(|(id, _)| *id)
                    .collect(),
                batch_uniq,
                false,
            ));
            chunk_start = chunk_end;
        }
        self.dispatch_next_tr_batch();
    }

    fn dispatch_next_tr_batch(&mut self) {
        if !self.tr_node_ids.is_empty() || self.tr_batch_is_title {
            return;
        }
        let Some((ids, texts, is_title)) = self.tr_queue.pop_front() else {
            let tab_id = self.tab_id;
            let on = self.tr_active;
            post(Ev::TrReq(tab_id, json!({ "__madify_tr": true, "kind": "state", "on": on, "busy": false }).to_string()));
            return;
        };
        let rid = self.tr_gen;
        let tl = self.tr_tl.clone();
        self.tr_node_ids = ids;
        self.tr_batch_texts = texts.clone();
        self.tr_batch_is_title = is_title;
        let req = json!({ "__madify_tr": true, "kind": "batch", "rid": rid, "tl": tl, "texts": texts }).to_string();
        post_cross(CrossEv::TrReq(self.tab_id, req));
    }

    fn maybe_translate_dynamic_nodes(&mut self) {
        if !self.tr_active || self.tr_tl.is_empty() || !self.tr_queue.is_empty() {
            return;
        }
        let fresh: Vec<(NodeId, String)> = self
            .doc
            .borrow()
            .collect_text_nodes()
            .into_iter()
            .filter(|(id, _)| !self.tr_orig.contains_key(id))
            .collect();
        if !fresh.is_empty() {
            let tl = self.tr_tl.clone();
            self.enqueue_translate_nodes(fresh, &tl);
        }
    }

    fn start_autoplay_media(&mut self) {
        let auto_nodes: Vec<NodeId> = {
            let d = self.doc.borrow();
            d.iter_elements(d.root)
                .into_iter()
                .filter(|&id| {
                    d.elem(id).is_some_and(|e| {
                        (e.tag == "video" || e.tag == "audio") && e.get_attr("autoplay").is_some()
                    })
                })
                .collect()
        };
        for nid in auto_nodes {
            if self.autoplay_started.insert(nid) {
                self.start_or_toggle_media(nid, None, false);
            }
        }
    }

    fn shutdown_media(&mut self) {
        for (_, mut p) in self.media_players.drain() {
            p.shutdown();
        }
        self.media_states.borrow_mut().clear();
        self.pip_node = None;
    }

    fn reset_page_transient_state(&mut self) {
        self.shutdown_media();
        self.ws_txs.clear();
        self.box_scrolls.clear();
        if self.last_audio_playing {
            self.last_audio_playing = false;
            post(Ev::Audio(self.tab_id, false));
        }
        if self.fullscreen_node.take().is_some() {
            post(Ev::PageFullscreen(self.tab_id, false));
        }
    }

    fn sync_bridge_scroll(&self) {
        let mut lb = self.layout_bridge.borrow_mut();
        lb.scroll_x = self.scroll_x;
        lb.scroll_y = self.scroll_y;
        lb.vw = self.vw.max(1) as f32;
        lb.vh = self.vh.max(1) as f32;
        lb.total_w = self.total_w;
        lb.total_h = self.total_h;
        lb.dark = self.dark;
        lb.dpr = unsafe { GetDpiForWindow(self.hwnd) }.max(96) as f32 / 96.0;
    }

    fn sync_media_bounds(&self) {
        let Some(root) = self.layout.as_ref() else { return };
        if self.media_players.is_empty() { return; }
        let mut boxes = Vec::new();
        collect_media_boxes(root, &mut boxes);
        let vw = self.vw.max(1) as f32;
        let vh = self.vh.max(1) as f32;
        let insp_h = if self.inspector_open { 220 } else { 0 };
        let doc = self.doc.borrow();
        for (node, _src, is_video, rect, isx, isy) in boxes {
            if !is_video { continue; }
            if let Some(player) = self.media_players.get(&node) {
                if player.is_pip() { continue; }
                let has_controls = doc.elem(node).is_some_and(|e| e.get_attr("controls").is_some());
                let sw = rect.w.round().max(1.0) as i32;
                let bh = rect.h.round().max(1.0) as i32;
                let bar_h = if has_controls && bh >= 36 && sw >= 80 { 34.min(bh / 2).max(24) } else { 0 };
                let sx = (rect.x - self.scroll_x - isx).round() as i32;
                let sy = (rect.y - self.scroll_y - isy).round() as i32;
                let sh = (bh - bar_h).max(1);
                let visible = self.tab_visible
                    && !self.suspended
                    && self.reader_overlay.is_none()
                    && sx + sw > 0
                    && sy + sh > 0
                    && (sx as f32) < vw
                    && (sy as f32) < (vh - insp_h as f32);
                player.sync_bounds(sx, sy, sw, sh, visible);
            }
        }
    }

    fn paint_media_map(&self) -> HashMap<NodeId, (bool, f64, f64, bool)> {
        self.media_states
            .borrow()
            .iter()
            .map(|(&nid, s)| (nid, (!s.paused && !s.ended, s.current_time, s.duration, s.muted)))
            .collect()
    }

    fn toggle_pip_node(&mut self, preferred: Option<NodeId>) -> (bool, bool) {
        if let Some(active) = self.pip_node {
            if preferred.is_none() || preferred == Some(active) {
                if let Some(p) = self.media_players.get_mut(&active) {
                    p.exit_pip();
                }
                self.pip_node = None;
                self.sync_media_bounds();
                return (false, true);
            }
        }
        let target = preferred
            .filter(|n| self.media_players.contains_key(n))
            .or_else(|| {
                let d = self.doc.borrow();
                let mut candidates: Vec<(bool, u64, NodeId)> = self
                    .media_players
                    .iter()
                    .filter(|(nid, _)| d.elem(**nid).is_some_and(|e| e.tag == "video"))
                    .map(|(&nid, mp)| {
                        let (nw, nh) = mp.native_size();
                        (mp.is_playing(), (nw as u64) * (nh as u64), nid)
                    })
                    .collect();
                candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
                candidates.first().map(|c| c.2)
            });
        if let Some(nid) = target {
            if let Some(prev) = self.pip_node.take() {
                if let Some(p) = self.media_players.get_mut(&prev) { p.exit_pip(); }
            }
            if let Some(p) = self.media_players.get_mut(&nid) {
                if p.enter_pip() {
                    self.pip_node = Some(nid);
                    return (true, false);
                }
            }
        }
        (false, false)
    }

    fn start_or_toggle_media(&mut self, node: NodeId, src_override: Option<&str>, toggle: bool) {
        if let Some(player) = self.media_players.get(&node) {
            if toggle {
                if player.is_playing() {
                    player.pause();
                    if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.paused = true; }
                    self.js.dispatch_media_event(node, "pause");
                } else {
                    player.play();
                    if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.paused = false; }
                    self.js.dispatch_media_event(node, "play");
                }
                self.update_audio_indicator();
                rearm_loop_timer(&self.env);
                unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
                return;
            }
            if src_override.is_none() {
                player.play();
                if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.paused = false; }
                self.js.dispatch_media_event(node, "play");
                self.update_audio_indicator();
                rearm_loop_timer(&self.env);
                unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
                return;
            }
        }
        let info = if let Some(s) = src_override.filter(|s| !s.is_empty()) {
            let is_video = self.doc.borrow().elem(node).is_some_and(|e| e.tag == "video");
            Some((s.to_string(), is_video))
        } else {
            resolve_media_url(&self.doc.borrow(), node)
        };
        let Some((raw_src, is_video)) = info else { return };
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let url = ParsedUrl::parse(base_str)
            .and_then(|b| b.resolve(&raw_src))
            .map(|u| u.raw)
            .unwrap_or(raw_src);
        let cookie_s = ParsedUrl::parse(&url).map(|u| self.jar.header_for(&u)).unwrap_or_default();
        if let Some(item) = crate::media::classify_response(
            &url,
            200,
            if is_video { "video/mp4" } else { "audio/mpeg" },
            "",
            "",
            "",
            &self.url,
            &ParsedUrl::parse(&self.url).map(|u| u.origin()).unwrap_or_default(),
            DEFAULT_UA,
            &cookie_s,
        ) {
            post(Ev::MediaFound(self.tab_id, item));
        }
        let (attr_muted, prev_state) = {
            let am = self.doc.borrow().get_attr(node, "muted").is_some();
            let ps = self.media_states.borrow().get(&node).cloned();
            (am, ps)
        };
        let init_muted = prev_state.as_ref().map_or(attr_muted, |s| s.muted || attr_muted);
        let init_vol = prev_state
            .as_ref()
            .map(|s| s.volume)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
        let init_rate = prev_state
            .as_ref()
            .map(|s| s.playback_rate)
            .filter(|r| r.is_finite() && *r > 0.0)
            .unwrap_or(1.0);
        if let Some(mut old) = self.media_players.remove(&node) {
            old.shutdown();
        }
        let player_opt = if url.starts_with("blob:") {
            self.js
                .resolve_blob_url(&url)
                .and_then(|(bytes, mime)| os_media::MediaPlayer::open_bytes(self.hwnd, &bytes, mime_to_ext_hint(&mime), is_video, true))
        } else if url.len() >= 5 && url[..5].eq_ignore_ascii_case("data:") {
            decode_data_url(&url)
                .and_then(|(bytes, mime)| os_media::MediaPlayer::open_bytes(self.hwnd, &bytes, mime_to_ext_hint(&mime), is_video, true))
        } else {
            os_media::MediaPlayer::open(self.hwnd, &url, is_video, true).ok()
        };
        if let Some(player) = player_opt {
            player.set_mute(init_muted || self.tab_muted);
            player.set_volume(init_vol);
            player.set_rate(init_rate);
            let dur = player.duration_secs();
            let (nw, nh) = player.native_size();
            self.media_players.insert(node, player);
            self.media_states.borrow_mut().insert(node, MediaStateSnapshot {
                current_time: 0.0,
                duration: dur,
                paused: false,
                ended: false,
                muted: init_muted,
                volume: init_vol,
                playback_rate: init_rate,
                video_width: nw,
                video_height: nh,
            });
            self.sync_media_bounds();
            self.emit_media_dom();
            self.update_audio_indicator();
            self.js.dispatch_media_event(node, "play");
            rearm_loop_timer(&self.env);
            unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
        }
    }

    fn update_audio_indicator(&mut self) {
        let any_playing = !self.tab_muted && self.media_players.values().any(|mp| mp.is_playing() && !mp.has_error());
        if any_playing != self.last_audio_playing {
            self.last_audio_playing = any_playing;
            post(Ev::Audio(self.tab_id, any_playing));
        }
    }

    fn relayout(&mut self) {
        self.sync_dynamic_inline_styles();
        let z = self.zoom.max(0.25);
        let eff_vw = (self.vw.max(1) as f32) / z;
        let eff_vh = (self.vh.max(1) as f32) / z;
        let plain_sheets: Vec<CssSheet> = self.sheets.iter().map(|(_, s)| s.clone()).collect();
        let doc_ref = self.doc.borrow();
        let layout_ver = doc_ref.mutation_ver;
        let styles = css::compute_styles_ext(
            &doc_ref,
            &plain_sheets,
            self.dark,
            eff_vw,
            eff_vh,
            self.hovered,
            self.focused,
            self.active,
        );
        let pseudos = css::compute_pseudo_styles_ext(
            &doc_ref,
            &plain_sheets,
            self.dark,
            eff_vw,
            eff_vh,
            self.hovered,
            self.focused,
            self.active,
            &styles,
        );
        let img_sizes: HashMap<String, (u32, u32)> = self
            .images
            .iter()
            .map(|(k, img)| {
                let (w, h) = img.size();
                (k.clone(), (w.max(1) as u32, h.max(1) as u32))
            })
            .collect();
        let (root, total_h) = {
            let metrics = self.fonts.metrics();
            layout::build_layout_ext(
                &doc_ref,
                &styles,
                self.vw.max(1) as f32,
                self.vh.max(1) as f32,
                self.zoom,
                self.focused,
                &metrics,
                &img_sizes,
                &self.box_scrolls,
                Some(&pseudos),
            )
        };
        drop(doc_ref);
        let mut bg_urls = Vec::new();
        for st in &styles {
            if let BackgroundImage::Url(ref u) = st.background_image {
                if !u.is_empty() { bg_urls.push(u.clone()); }
            }
        }
        self.total_w = max_content_width(&root);
        let mut rects = HashMap::new();
        collect_node_rects(&root, &mut rects);
        {
            let mut lb = self.layout_bridge.borrow_mut();
            lb.styles = styles;
            lb.node_rects = rects;
            lb.focused_node = self.focused;
        }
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
        self.sync_bridge_scroll();
        self.sync_media_bounds();
        self.queue_bg_image_urls(self.nav_seq, &bg_urls);
        self.flush_observers_and_outputs();
        self.last_dom_ver = layout_ver;
        if let Some(mut ov) = self.reader_overlay.take() {
            let r_eff_vw = (self.vw.max(1) as f32) / z;
            let r_eff_vh = (self.vh.max(1) as f32) / z;
            let r_styles = css::compute_styles(&ov.doc, &ov.sheets, self.dark, r_eff_vw, r_eff_vh, None, None);
            let empty_imgs = HashMap::new();
            let (r_root, r_h) = {
                let r_metrics = self.fonts.metrics();
                layout::build_layout(
                    &ov.doc,
                    &r_styles,
                    self.vw.max(1) as f32,
                    self.vh.max(1) as f32,
                    self.zoom,
                    None,
                    &r_metrics,
                    &empty_imgs,
                )
            };
            ov.total_w = max_content_width(&r_root);
            ov.total_h = r_h;
            ov.scroll_y = ov.scroll_y.clamp(0.0, (r_h - self.vh.max(1) as f32).max(0.0));
            ov.layout = r_root;
            self.reader_overlay = Some(ov);
        }
        unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
    }

    fn flush_js_all(&mut self) {
        let seq = self.nav_seq;
        let tab_id = self.tab_id;
        let env = self.env.clone();
        let jar = self.jar.clone();
        let use_ext = !self.private;
        let initiator = self.url.clone();

        let pending_scroll = self.layout_bridge.borrow_mut().pending_scroll.take();
        if let Some((sx, sy)) = pending_scroll {
            let max_sx = (self.total_w - self.vw.max(1) as f32).max(0.0);
            let max_sy = (self.total_h - self.vh.max(1) as f32).max(0.0);
            self.scroll_x = sx.clamp(0.0, max_sx);
            self.scroll_y = sy.clamp(0.0, max_sy);
            self.on_root_scroll_changed();
            unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
        }

        self.js.flush_mutations();
        if self.doc.borrow().mutation_ver != self.last_dom_ver {
            self.sync_dynamic_dom_resources();
        }
        if self.js.take_canvas_dirty() && self.doc.borrow().mutation_ver == self.last_dom_ver {
            unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
        }
        let out = drain_engine_outputs(&mut self.js);
        register_host_rpc_waiters(&env, &JsTarget::Page(tab_id), &out.cmds);
        for cmd in out.cmds { post_cross(CrossEv::ExtRpc(cmd)); }
        for req in out.fetches { spawn_js_fetch(&env, &jar, use_ext, JsTarget::Page(tab_id), seq, &initiator, req); }
        dispatch_ws_cmds(&env, &jar, &mut self.ws_txs, JsTarget::Page(tab_id), seq, out.ws_cmds);
        for mcmd in out.media_cmds {
            match mcmd {
                OutMediaCmd::Play(node, src) => {
                    self.start_or_toggle_media(node, (!src.is_empty()).then_some(src.as_str()), false);
                }
                OutMediaCmd::Pause(node) => {
                    if let Some(p) = self.media_players.get(&node) {
                        p.pause();
                        if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.paused = true; }
                        self.js.dispatch_media_event(node, "pause");
                        self.update_audio_indicator();
                        rearm_loop_timer(&self.env);
                        unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
                    }
                }
                OutMediaCmd::Seek(node, t) => {
                    if let Some(p) = self.media_players.get(&node) {
                        p.seek(t);
                        if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.current_time = t; }
                        self.js.dispatch_media_event(node, "timeupdate");
                        unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
                    }
                }
                OutMediaCmd::SetMute(node, m) => {
                    if let Some(p) = self.media_players.get(&node) { p.set_mute(m || self.tab_muted); }
                    if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.muted = m; }
                    self.update_audio_indicator();
                    unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
                }
                OutMediaCmd::SetVolume(node, v) => {
                    if let Some(p) = self.media_players.get(&node) { p.set_volume(v); }
                    if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.volume = v.clamp(0.0, 1.0); }
                }
                OutMediaCmd::SetRate(node, r) => {
                    if let Some(p) = self.media_players.get(&node) { p.set_rate(r); }
                    if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.playback_rate = r; }
                }
                OutMediaCmd::Reload(node, src) => {
                    if let Some(mut old) = self.media_players.remove(&node) {
                        old.shutdown();
                    }
                    self.start_or_toggle_media(node, (!src.is_empty()).then_some(src.as_str()), false);
                }
                OutMediaCmd::RequestFullscreen(node) => {
                    self.fullscreen_node = Some(node);
                    post(Ev::PageFullscreen(tab_id, true));
                }
                OutMediaCmd::ExitFullscreen => {
                    if self.fullscreen_node.take().is_some() {
                        post(Ev::PageFullscreen(tab_id, false));
                    }
                }
                OutMediaCmd::RequestPip(node) => {
                    let (on, off) = self.toggle_pip_node(Some(node));
                    post(Ev::Pip(tab_id, on, off));
                }
            }
        }
        for (spec, prom) in out.dyn_imps {
            let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
            let resolved = ParsedUrl::parse(base_str).and_then(|b| b.resolve(&spec)).map(|u| u.raw).unwrap_or(spec);
            self.modules.dyn_waiters.entry(resolved.clone()).or_default().push(prom);
            if !self.modules.sources.contains_key(&resolved) && self.modules.requested.insert(resolved.clone()) {
                self.spawn_module_fetch(seq, resolved);
            }
        }
        { let s = &mut *self; s.modules.eval_ready(&mut s.js); }

        let mut world_msgs: Vec<(String, Vec<OutExtMsg>)> = Vec::new();
        let world_keys: Vec<(String, String)> = self.ext_worlds.keys().cloned().collect();
        for wk in world_keys {
            if let Some(w) = self.ext_worlds.get_mut(&wk) {
                w.flush_mutations();
                let wo = drain_engine_outputs(w);
                register_host_rpc_waiters(&env, &JsTarget::ContentScript(tab_id, wk.clone()), &wo.cmds);
                for cmd in wo.cmds { post_cross(CrossEv::ExtRpc(cmd)); }
                for req in wo.fetches { spawn_js_fetch(&env, &jar, true, JsTarget::ContentScript(tab_id, wk.clone()), seq, &initiator, req); }
                dispatch_ws_cmds(&env, &jar, &mut self.ws_txs, JsTarget::ContentScript(tab_id, wk.clone()), seq, wo.ws_cmds);
                if !wo.msgs.is_empty() {
                    world_msgs.push((wk.1, wo.msgs));
                }
            }
        }
        let had_msgs = !out.msgs.is_empty() || !world_msgs.is_empty();
        if !out.msgs.is_empty() {
            route_ext_messages(&env, out.msgs, Some(tab_id), None, Some(&mut self.js), Some(&mut self.ext_worlds));
        }
        for (world_key, msgs) in world_msgs {
            route_ext_messages(&env, msgs, Some(tab_id), Some(&world_key), Some(&mut self.js), Some(&mut self.ext_worlds));
        }
        let mut actions = out.actions;
        let mut nav_req = out.nav;
        if had_msgs {
            let follow = drain_engine_outputs(&mut self.js);
            register_host_rpc_waiters(&env, &JsTarget::Page(tab_id), &follow.cmds);
            for cmd in follow.cmds { post_cross(CrossEv::ExtRpc(cmd)); }
            for req in follow.fetches { spawn_js_fetch(&env, &jar, use_ext, JsTarget::Page(tab_id), seq, &initiator, req); }
            dispatch_ws_cmds(&env, &jar, &mut self.ws_txs, JsTarget::Page(tab_id), seq, follow.ws_cmds);
            actions.extend(follow.actions);
            if nav_req.is_none() { nav_req = follow.nav; }
            let wk_list: Vec<(String, String)> = self.ext_worlds.keys().cloned().collect();
            for wk in wk_list {
                if let Some(w) = self.ext_worlds.get_mut(&wk) {
                    let wf = drain_engine_outputs(w);
                    register_host_rpc_waiters(&env, &JsTarget::ContentScript(tab_id, wk.clone()), &wf.cmds);
                    for cmd in wf.cmds { post_cross(CrossEv::ExtRpc(cmd)); }
                    for req in wf.fetches { spawn_js_fetch(&env, &jar, true, JsTarget::ContentScript(tab_id, wk.clone()), seq, &initiator, req); }
                    dispatch_ws_cmds(&env, &jar, &mut self.ws_txs, JsTarget::ContentScript(tab_id, wk.clone()), seq, wf.ws_cmds);
                }
            }
        }

        for act in actions {
            let base_str = self.base_url_override.as_deref().unwrap_or(&self.url).to_string();
            let base = ParsedUrl::parse(&base_str);
            match act {
                OutAction::HistoryPush(u) => {
                    let resolved = base.as_ref().and_then(|b| b.resolve(&u)).map(|r| r.raw).unwrap_or(u);
                    self.url = resolved.clone();
                    self.js.set_url(&resolved);
                    self.history.truncate(self.hist_idx + 1);
                    self.history.push((resolved.clone(), self.doc_seq));
                    self.hist_idx = self.history.len() - 1;
                    post(Ev::Source(tab_id, resolved, false));
                    post(Ev::Nav(tab_id, self.hist_idx > 0, self.hist_idx + 1 < self.history.len()));
                }
                OutAction::HistoryReplace(u) => {
                    let resolved = base.as_ref().and_then(|b| b.resolve(&u)).map(|r| r.raw).unwrap_or(u);
                    self.url = resolved.clone();
                    self.js.set_url(&resolved);
                    if let Some(slot) = self.history.get_mut(self.hist_idx) { *slot = (resolved.clone(), self.doc_seq); }
                    post(Ev::Source(tab_id, resolved, false));
                }
                OutAction::HistoryGo(delta) => {
                    if !self.history.is_empty() {
                        let next_idx = (self.hist_idx as isize + delta as isize).clamp(0, self.history.len() as isize - 1) as usize;
                        if next_idx != self.hist_idx {
                            self.navigate_history_index(next_idx);
                            return;
                        }
                    }
                }
                OutAction::Navigate { url, replace } => {
                    let resolved = base.as_ref().and_then(|b| b.resolve(&url)).map(|r| r.raw).unwrap_or(url);
                    self.navigate_opt(&resolved, !replace, replace);
                    return;
                }
                OutAction::Reload => {
                    let u = self.url.clone();
                    if !u.is_empty() {
                        self.start_http_nav(&u, false, false);
                        return;
                    }
                }
                OutAction::HashChange(u) => {
                    let resolved = base.as_ref().and_then(|b| b.resolve(&u)).map(|r| r.raw).unwrap_or(u);
                    self.handle_hash_nav(&resolved, true, false);
                }
                OutAction::Focus(opt) => {
                    if self.focused != opt {
                        self.focused = opt;
                        self.layout_bridge.borrow_mut().focused_node = opt;
                    }
                }
                OutAction::ScrollIntoView(nid) => {
                    let rect_opt = self.layout_bridge.borrow().node_rects.get(&nid).copied();
                    if let Some(r) = rect_opt {
                        let vh = self.vh.max(1) as f32;
                        let max_sy = (self.total_h - vh).max(0.0);
                        if r.y < self.scroll_y || r.y + r.h > self.scroll_y + vh {
                            self.scroll_y = r.y.clamp(0.0, max_sy);
                            self.on_root_scroll_changed();
                            unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
                        }
                    }
                }
                OutAction::SubmitForm(form) => {
                    self.submit_form(form, None);
                    return;
                }
                OutAction::OpenTab(u) => {
                    let resolved = base.as_ref().and_then(|b| b.resolve(&u)).map(|r| r.raw).unwrap_or(u);
                    post(Ev::OpenTab(tab_id, resolved));
                }
                OutAction::CloseTab => {
                    post(Ev::CloseTab(tab_id));
                }
            }
        }

        if let Some(next_url) = nav_req {
            let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
            if let Some(base) = ParsedUrl::parse(base_str) {
                if let Some(resolved) = base.resolve(&next_url) {
                    self.navigate_opt(&resolved.raw, true, false);
                }
            }
        }
    }

    fn emit_media_dom(&self) {
        if self.tab_id == POP_ID { return; }
        let Some(base) = ParsedUrl::parse(&self.url) else { return };
        let states: HashMap<NodeId, (f64, bool, u32, u32)> = self
            .media_states
            .borrow()
            .iter()
            .map(|(&nid, s)| (nid, (s.duration, !s.paused && !s.ended, s.video_width, s.video_height)))
            .collect();
        if let Some(json) = self.doc.borrow().extract_media_dom_json_with_states(&base, DEFAULT_UA, Some(&states)) {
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
                    let ext = if self.private { None } else { Some(self.env.ext.clone()) };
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
                            ext.as_deref(),
                            adblock,
                            Some(&initiator),
                            "font",
                            &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); wake_engine(); },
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
        self.sheets.retain(|(owner, _)| !matches!(owner, Some((o, k)) if o == "__madify__" && k == "__adclean__"));
        if ADBLOCK.get() {
            let host = ParsedUrl::parse(&self.url).map(|u| u.host).unwrap_or_default();
            let sheet = css::parse_css(&adclean_css(&host));
            self.sheets.push((Some(("__madify__".into(), "__adclean__".into())), sheet));
        }
    }

    fn queue_bg_image_urls(&mut self, seq: u64, urls: &[String]) {
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let Some(base) = ParsedUrl::parse(base_str) else { return };
        for raw in urls {
            if self.requested_images.len() >= MAX_DOC_IMAGES { break; }
            if let Some(resolved) = base.resolve(raw) {
                if self.requested_images.insert(raw.clone()) {
                    self.spawn_subresource(seq, resolved.raw, "image", raw.clone());
                }
            }
        }
    }

    fn queue_doc_images(&mut self, seq: u64) {
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let Some(base) = ParsedUrl::parse(base_str) else { return };
        let img_srcs: Vec<(String, String)> = {
            let doc = self.doc.borrow();
            let mut list = Vec::new();
            for id in doc.iter_elements(doc.root) {
                let Some(e) = doc.elem(id) else { continue };
                if e.tag == "img" {
                    if let Some(src) = e.get_attr("src").filter(|s| !s.is_empty()) {
                        if let Some(resolved) = base.resolve(src) {
                            list.push((src.to_string(), resolved.raw));
                        }
                    }
                } else if e.tag == "video" {
                    if let Some(poster) = e.get_attr("poster").filter(|s| !s.is_empty()) {
                        if let Some(resolved) = base.resolve(poster) {
                            list.push((poster.to_string(), resolved.raw));
                        }
                    }
                }
            }
            list
        };
        for (raw_src, full_url) in img_srcs {
            if self.requested_images.len() >= MAX_DOC_IMAGES { break; }
            if self.requested_images.insert(raw_src.clone()) {
                if full_url.starts_with("blob:") {
                    if let Some((bytes, _)) = self.js.resolve_blob_url(&full_url) {
                        if let Some(img) = Image::from_bytes(&bytes) {
                            self.images.insert(raw_src, Rc::new(img));
                            unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
                        }
                    }
                } else {
                    self.spawn_subresource(seq, full_url, "image", raw_src);
                }
            }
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

    fn scroll_to_hash(&mut self, url: &str) {
        let Some((_, frag)) = url.split_once('#') else { return };
        if frag.is_empty() { return; }
        let target = self.doc.borrow().find_anchor(frag);
        let Some(nid) = target else { return };
        let rect_opt = self.layout_bridge.borrow().node_rects.get(&nid).copied();
        if let Some(r) = rect_opt {
            let vh = self.vh.max(1) as f32;
            let max_sy = (self.total_h - vh).max(0.0);
            self.scroll_y = r.y.clamp(0.0, max_sy);
            self.on_root_scroll_changed();
            unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
        }
    }

    fn handle_hash_nav(&mut self, raw_url: &str, push_hist: bool, replace: bool) {
        self.url = raw_url.to_string();
        self.js.set_url(raw_url);
        if push_hist {
            if self.history.get(self.hist_idx).is_none_or(|(u, _)| u != raw_url) {
                self.history.truncate(self.hist_idx + 1);
                self.history.push((raw_url.to_string(), self.doc_seq));
                self.hist_idx = self.history.len() - 1;
            }
        } else if replace {
            if let Some(slot) = self.history.get_mut(self.hist_idx) {
                *slot = (raw_url.to_string(), self.doc_seq);
            }
        }
        post(Ev::Source(self.tab_id, raw_url.to_string(), false));
        post(Ev::Nav(self.tab_id, self.hist_idx > 0, self.hist_idx + 1 < self.history.len()));
        self.scroll_to_hash(raw_url);
        self.js.dispatch_window_event("hashchange");
        self.flush_js_all();
        rearm_loop_timer(&self.env);
    }

    fn navigate_history_index(&mut self, next_idx: usize) {
        let Some((target_url, target_doc_seq)) = self.history.get(next_idx).cloned() else { return };
        self.hist_idx = next_idx;
        if target_doc_seq == self.doc_seq && self.doc_seq != 0 {
            self.url = target_url.clone();
            self.js.set_url(&target_url);
            post(Ev::Source(self.tab_id, target_url.clone(), false));
            post(Ev::Nav(self.tab_id, self.hist_idx > 0, self.hist_idx + 1 < self.history.len()));
            self.scroll_to_hash(&target_url);
            self.js.dispatch_window_event("popstate");
            self.flush_js_all();
            if self.doc.borrow().mutation_ver != self.last_dom_ver {
                self.relayout();
            }
            rearm_loop_timer(&self.env);
        } else {
            self.start_http_nav(&target_url, false, false);
        }
    }

    fn finish_document_ready(&mut self) {
        self.run_content_phase("document_end");
        post(Ev::Dom(self.tab_id));
        if self.tab_id != POP_ID && !self.private {
            broadcast_bg_event(
                &self.env,
                "webNavigation.onDOMContentLoaded",
                vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0 })],
            );
        }
        self.js.set_ready_state("interactive");
        self.js.dispatch_window_event("DOMContentLoaded");
        self.run_content_phase("document_idle");
        self.js.set_ready_state("complete");
        self.js.dispatch_window_event("load");
        self.start_autoplay_media();
    }

    fn navigate(&mut self, raw_url: &str, push_hist: bool) {
        self.navigate_opt(raw_url, push_hist, false);
    }

    fn navigate_opt(&mut self, raw_url: &str, push_hist: bool, replace: bool) {
        sync_adblock_flag();
        if raw_url.len() >= 11 && raw_url[..11].eq_ignore_ascii_case("javascript:") {
            let code = percent_decode(&raw_url[11..]);
            let _ = self.js.eval(&code);
            self.flush_js_all();
            self.relayout();
            rearm_loop_timer(&self.env);
            return;
        }
        if !self.url.is_empty() && self.doc_seq != 0 {
            let cur_no_hash = self.url.split('#').next().unwrap_or(&self.url);
            let next_no_hash = raw_url.split('#').next().unwrap_or(raw_url);
            if cur_no_hash == next_no_hash && (raw_url.contains('#') || self.url.contains('#')) {
                self.handle_hash_nav(raw_url, push_hist, replace);
                return;
            }
        }
        self.start_http_nav(raw_url, push_hist, replace);
    }

    fn start_http_nav(&mut self, raw_url: &str, push_hist: bool, replace: bool) {
        sync_adblock_flag();
        self.nav_seq += 1;
        let seq = self.nav_seq;
        let referer = self.url.clone();
        self.pending_nav = Some((seq, raw_url.to_string(), push_hist, referer));
        self.pending_replace = replace;
        post(Ev::Loading(self.tab_id));

        if let Some(cid) = crate::crx::download_id(raw_url, "") {
            self.pending_nav = None;
            self.pending_replace = false;
            post(Ev::InstallCrx(cid));
            post(Ev::Loaded(self.tab_id, true, 0));
            return;
        }
        if self.tab_id != POP_ID && !self.private {
            broadcast_bg_event(
                &self.env,
                "webNavigation.onBeforeNavigate",
                vec![json!({ "tabId": self.tab_id, "url": raw_url, "frameId": 0 })],
            );
        }

        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = if self.private { None } else { Some(self.env.ext.clone()) };
        let tab_id = self.tab_id;
        let url_owned = raw_url.to_string();
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        std::thread::spawn(move || {
            let res = net::fetch(
                &HttpRequest::get(&url_owned),
                &jar,
                ext.as_deref(),
                adblock,
                None,
                "main_frame",
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); wake_engine(); },
            );
            let _ = tx.send(NetEvent::PageLoaded { tab_id, seq, url: url_owned, result: res });
            wake_engine();
        });
    }

    fn run_content_phase(&mut self, phase: &str) {
        if self.private { return; }
        let matched = self.env.ext.scripts_for_url(&self.url, phase);
        for ms in matched {
            for c in ms.css {
                let sheet = css::parse_css_with_base(&c, Some(format!("chrome-extension://{}/", ms.ext_id)));
                self.queue_sheet_fonts(self.nav_seq, &sheet);
                self.sheets.push((Some((ms.ext_id.clone(), "__manifest__".into())), sheet));
            }
            if ms.js.is_empty() { continue; }
            if ms.world.eq_ignore_ascii_case("MAIN") {
                for j in ms.js { let _ = self.js.eval(&j); }
            } else {
                let wk = world_key_for_script(&ms.world);
                let is_user_script = wk.starts_with("USER_SCRIPT:");
                let doc_rc = self.doc.clone();
                let url = self.url.clone();
                let ext = self.env.ext.clone();
                let jar = self.jar.clone();
                let ls = self.local_storage.clone();
                let lb = self.layout_bridge.clone();
                let ms_rc = self.media_states.clone();
                let adblock = ADBLOCK.get();
                let tab_id = self.tab_id;
                let w = self.ext_worlds.entry((ms.ext_id.clone(), wk.clone())).or_insert_with(|| {
                    let mut eng = if is_user_script {
                        let wid = wk.strip_prefix("USER_SCRIPT:").unwrap_or("");
                        let (_csp, allow_messaging) = ext.user_script_world_config(&ms.ext_id, wid);
                        JsEngine::new_user_script_world(Some(doc_rc), &url, &ms.ext_id, allow_messaging)
                    } else {
                        JsEngine::new(Some(doc_rc), &url, Some(ext), Some(&ms.ext_id))
                    };
                    configure_js(&mut eng, jar, ls, Some(lb), Some(ms_rc), adblock);
                    eng.set_caller_tab_id(Some(tab_id));
                    eng
                });
                for j in ms.js { let _ = w.eval(&j); }
            }
        }
    }

    fn spawn_module_fetch(&self, seq: u64, url: String) {
        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = if self.private { None } else { Some(self.env.ext.clone()) };
        let tab_id = self.tab_id;
        let initiator = self.url.clone();
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        std::thread::spawn(move || {
            let res = net::fetch(
                &HttpRequest::get(&url),
                &jar,
                ext.as_deref(),
                adblock,
                Some(&initiator),
                "script",
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); wake_engine(); },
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
        let pending = self.pending_nav.take();
        let replace = std::mem::take(&mut self.pending_replace);
        let (push_hist, prev_referer) = pending.map(|(_, _, ph, r)| (ph, r)).unwrap_or((false, self.url.clone()));
        let resp = match result {
            Ok(r) => {
                self.record_net_log(r.status, &r.final_url, r.body.len());
                r
            }
            Err(e) => {
                self.record_net_log(0, &_req_url, 0);
                post(Ev::Loaded(self.tab_id, false, e.code));
                return;
            }
        };

        let ct = resp.content_type.to_ascii_lowercase();
        let cd = resp.content_disposition.to_ascii_lowercase();
        let suggested = net::parse_cd_name(&resp.content_disposition);
        if let Some(cid) = crate::crx::download_id(&resp.final_url, suggested.as_deref().unwrap_or("")) {
            post(Ev::InstallCrx(cid));
            post(Ev::Loaded(self.tab_id, true, 0));
            return;
        }
        classify_and_post_media(self.tab_id, &resp, &prev_referer, &self.jar);
        if cd.contains("attachment")
            || (!ct.is_empty()
                && !ct.contains("html")
                && !ct.contains("xml")
                && !ct.contains("text/")
                && !ct.contains("javascript")
                && !ct.contains("json"))
        {
            let ref_opt = (!prev_referer.is_empty()).then_some(prev_referer);
            start_download(self.tab_id, &resp.final_url, suggested.as_deref(), Some(self.jar.clone()), ref_opt);
            post(Ev::Loaded(self.tab_id, true, 0));
            return;
        }

        cleanup_tab_ext_state(&self.env, self.tab_id);
        self.base_url_override = None;
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
        self.sb_drag = false;
        self.selection = None;
        self.focused = None;
        self.active = None;
        self.quick_tip = None;
        self.find_matches.clear();
        self.tr_orig.clear();
        self.tr_title_orig = None;
        self.tr_node_ids.clear();
        self.tr_batch_texts.clear();
        self.tr_batch_is_title = false;
        self.tr_queue.clear();
        self.tr_gen = self.tr_gen.wrapping_add(1);
        self.tr_tl.clear();
        self.tr_active = false;
        self.autoplay_started.clear();
        self.meta_refresh = None;
        self.reader_overlay = None;
        self.last_title.clear();
        self.seen_scripts.clear();
        self.reset_page_transient_state();

        self.doc_seq = self.doc_seq.wrapping_add(1);
        self.url = resp.final_url.clone();
        if push_hist || self.history.is_empty() {
            if !self.history.is_empty() {
                self.history.truncate(self.hist_idx + 1);
            }
            self.history.push((resp.final_url.clone(), self.doc_seq));
            self.hist_idx = self.history.len() - 1;
        } else if replace || self.hist_idx < self.history.len() {
            if let Some(last) = self.history.get_mut(self.hist_idx) {
                *last = (resp.final_url.clone(), self.doc_seq);
            }
        }
        post(Ev::Nav(self.tab_id, self.hist_idx > 0, self.hist_idx + 1 < self.history.len()));
        self.env.ext.clear_tab_action_state(self.tab_id);
        post(Ev::Source(self.tab_id, resp.final_url.clone(), true));
        if self.tab_id != POP_ID && !self.private {
            broadcast_bg_event(
                &self.env,
                "webNavigation.onCommitted",
                vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0 })],
            );
        }

        let doc = html::parse_html(&resp.text());
        let title = doc.title();
        if !title.is_empty() {
            self.last_title = title.clone();
            post(Ev::Title(self.tab_id, title));
        }

        let page_base = ParsedUrl::parse(&resp.final_url);
        let eff_base = doc
            .base_href()
            .and_then(|bh| page_base.as_ref().and_then(|pb| pb.resolve(&bh)))
            .or_else(|| page_base.clone());
        self.base_url_override = eff_base.as_ref().map(|b| b.raw.clone());
        let base_str = self.base_url_override.clone().unwrap_or_else(|| resp.final_url.clone());
        if let Some((delay, target_opt)) = doc.meta_refresh() {
            let next_url = match target_opt {
                Some(ref raw_t) => eff_base.as_ref().and_then(|b| b.resolve(raw_t)).map(|u| u.raw).unwrap_or_else(|| raw_t.clone()),
                None => self.url.clone(),
            };
            self.meta_refresh = Some((Instant::now() + Duration::from_secs(delay.min(3600)), next_url));
        }
        let inline_raw = doc.inline_styles();
        self.seen_inline_style_hash = inline_styles_hash(&inline_raw);
        let inline_sheets: Vec<CssSheet> = inline_raw
            .into_iter()
            .map(|s| css::parse_css_with_base(&s, Some(base_str.clone())))
            .collect();
        let ext_css = eff_base.as_ref().map(|b| doc.stylesheet_urls(b)).unwrap_or_default();
        let favs = eff_base.as_ref().map(|b| doc.favicon_urls(b)).unwrap_or_default();
        let scripts = eff_base.as_ref().map(|b| doc.scripts(b)).unwrap_or_default();
        self.seen_scripts = doc
            .iter_elements(doc.root)
            .into_iter()
            .filter(|&id| doc.elem(id).is_some_and(|e| e.tag == "script"))
            .collect();

        let doc_rc = Rc::new(RefCell::new(doc));
        self.doc = doc_rc.clone();
        self.images.clear();
        self.requested_images.clear();
        self.requested_css.clear();
        self.autoplay_started.clear();
        self.fonts.clear_all();
        self.requested_fonts.clear();
        self.ext_worlds.clear();
        self.modules = ModuleGraph::default();
        self.pending_scripts.clear();
        self.waiting_script = None;
        self.defer_scripts.clear();
        self.sheets = inline_sheets.into_iter().map(|s| (Some(("__page__".into(), "__dyn_inline__".into())), s)).collect();
        self.apply_adclean_sheet();

        let ext_id_opt = page_base.as_ref().filter(|b| b.scheme == "chrome-extension").map(|b| b.host.clone());
        let ext_for_js = if self.private { None } else { Some(self.env.ext.clone()) };
        let mut js = JsEngine::new(Some(doc_rc), &self.url, ext_for_js, ext_id_opt.as_deref());
        configure_js(
            &mut js,
            self.jar.clone(),
            self.local_storage.clone(),
            Some(self.layout_bridge.clone()),
            Some(self.media_states.clone()),
            ADBLOCK.get(),
        );
        js.set_caller_tab_id(Some(self.tab_id));
        js.set_ready_state("loading");
        if ADBLOCK.get() {
            if let Some(code) = page_base.as_ref().and_then(|b| adclean_js(&b.host)) {
                let _ = js.eval(code);
            }
        }
        self.js = js;

        for (_, sh) in self.sheets.clone() {
            self.queue_sheet_imports(seq, &sh);
            self.queue_sheet_fonts(seq, &sh);
        }

        self.run_content_phase("document_start");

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
            self.finish_document_ready();
        }
        self.flush_js_all();
        if is_chrome_web_store(&self.url) {
            scrub_chrome_web_store(&mut self.doc.borrow_mut());
        }
        self.emit_media_dom();

        let new_title = self.doc.borrow().title();
        if !new_title.is_empty() && new_title != self.last_title {
            self.last_title = new_title.clone();
            post(Ev::Title(self.tab_id, new_title));
        }

        self.relayout();
        let cur_url = self.url.clone();
        self.scroll_to_hash(&cur_url);
        post(Ev::Loaded(self.tab_id, true, 0));
        if self.tab_id != POP_ID && !self.private {
            broadcast_bg_event(
                &self.env,
                "webNavigation.onCompleted",
                vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0 })],
            );
        }

        for css_url in ext_css.into_iter().take(12) {
            if self.requested_css.insert(css_url.clone()) {
                self.spawn_subresource(seq, css_url, "stylesheet", String::new());
            }
        }
        self.queue_doc_images(seq);
        if let Some(fav_url) = favs.into_iter().next().or_else(|| page_base.map(|b| format!("{}/favicon.ico", b.origin()))) {
            self.spawn_subresource(seq, fav_url, "favicon", String::new());
        }
        rearm_loop_timer(&self.env);
    }

    fn spawn_subresource(&self, seq: u64, url: String, kind: &'static str, orig_key: String) {
        sync_adblock_flag();
        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = if self.private { None } else { Some(self.env.ext.clone()) };
        let tab_id = self.tab_id;
        let initiator = self.url.clone();
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        std::thread::spawn(move || {
            let res = net::fetch(
                &HttpRequest::get(&url),
                &jar,
                ext.as_deref(),
                adblock,
                Some(&initiator),
                kind,
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); wake_engine(); },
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
                "favicon" => NetEvent::FaviconLoaded { tab_id, bytes: resp.body, ct },
                _ => return,
            };
            let _ = tx.send(ev);
            wake_engine();
        });
    }

    fn submit_form(&mut self, form: NodeId, btn: Option<NodeId>) {
        sync_adblock_flag();
        self.js.dispatch_event(form, "submit");
        if self.js.was_prevented() {
            self.flush_js_all();
            self.relayout();
            return;
        }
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
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let Some(base) = ParsedUrl::parse(base_str) else { return };
        let target = if action.is_empty() { base } else { let Some(r) = base.resolve(&action) else { return }; r };
        if method == "POST" {
            self.nav_seq += 1;
            let seq = self.nav_seq;
            let referer = self.url.clone();
            self.pending_nav = Some((seq, target.raw.clone(), true, referer.clone()));
            self.pending_replace = false;
            post(Ev::Loading(self.tab_id));
            if self.tab_id != POP_ID && !self.private {
                broadcast_bg_event(
                    &self.env,
                    "webNavigation.onBeforeNavigate",
                    vec![json!({ "tabId": self.tab_id, "url": target.raw, "frameId": 0 })],
                );
            }
            let tx = self.env.net_tx.clone();
            let jar = self.jar.clone();
            let ext = if self.private { None } else { Some(self.env.ext.clone()) };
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
                let ref_opt = (!referer.is_empty()).then_some(referer.as_str());
                let res = net::fetch(&req, &jar, ext.as_deref(), adblock, ref_opt, "main_frame", &|| {
                    GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed);
                    wake_engine();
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
            self.navigate_opt(&next, true, false);
        }
    }
}

fn pick_font_url(ff: &FontFaceRule, base: &ParsedUrl) -> Option<String> {
    let mut best: Option<(u8, String)> = None;
    for (raw, fmt) in &ff.src_urls {
        let low_fmt = fmt.as_deref().unwrap_or("").to_ascii_lowercase();
        let low_u = raw.to_ascii_lowercase();
        let score = if low_fmt.contains("woff2") || low_u.ends_with(".woff2") || low_u.starts_with("data:font/woff2") {
            3
        } else if low_fmt.contains("woff") || low_u.ends_with(".woff") || low_u.starts_with("data:font/woff") {
            2
        } else if low_fmt.contains("truetype") || low_fmt.contains("opentype") || low_u.ends_with(".ttf") || low_u.ends_with(".otf") || low_u.starts_with("data:font/") {
            1
        } else {
            0
        };
        if let Some(resolved) = base.resolve(raw) {
            if best.as_ref().is_none_or(|(s, _)| score > *s) {
                best = Some((score, resolved.raw));
            }
        }
    }
    best.map(|(_, u)| u)
}

struct EngineOutputs {
    cmds: Vec<HostCmd>,
    fetches: Vec<crate::web::js::PendingFetch>,
    msgs: Vec<OutExtMsg>,
    dyn_imps: Vec<(String, PromiseHandle)>,
    nav: Option<String>,
    actions: Vec<OutAction>,
    ws_cmds: Vec<OutWsCmd>,
    media_cmds: Vec<OutMediaCmd>,
}

impl Default for EngineOutputs {
    fn default() -> Self {
        Self {
            cmds: Vec::new(),
            fetches: Vec::new(),
            msgs: Vec::new(),
            dyn_imps: Vec::new(),
            nav: None,
            actions: Vec::new(),
            ws_cmds: Vec::new(),
            media_cmds: Vec::new(),
        }
    }
}

fn configure_js(
    eng: &mut JsEngine,
    jar: Arc<CookieJar>,
    ls: Arc<OriginStorage>,
    lb: Option<Rc<RefCell<LayoutBridge>>>,
    media_states: Option<Rc<RefCell<HashMap<NodeId, MediaStateSnapshot>>>>,
    adblock: bool,
) {
    eng.set_cookie_jar(jar);
    eng.set_local_storage(ls);
    if let Some(b) = lb { eng.set_layout_bridge(b); }
    if let Some(m) = media_states { eng.set_media_states(m); }
    eng.ctx.adblock = adblock;
}

fn collect_node_rects(b: &LayoutBox, out: &mut HashMap<NodeId, RectF>) {
    if b.node.0 != usize::MAX {
        out.entry(b.node).or_insert(b.rect);
    }
    for c in &b.children {
        collect_node_rects(c, out);
    }
}

fn resolve_media_url(doc: &Document, node: NodeId) -> Option<(String, bool)> {
    let e = doc.elem(node)?;
    if e.tag != "video" && e.tag != "audio" { return None; }
    let is_video = e.tag == "video";
    if let Some(s) = e.get_attr("src").filter(|s| !s.is_empty()) {
        return Some((s.to_string(), is_video));
    }
    for child in doc.iter_elements(node) {
        if doc.elem(child).is_some_and(|ce| ce.tag == "source") {
            if let Some(s) = doc.get_attr(child, "src").filter(|s| !s.is_empty()) {
                return Some((s.to_string(), is_video));
            }
        }
    }
    None
}

fn dispatch_ws_cmds(
    env: &Env,
    jar: &Arc<CookieJar>,
    ws_txs: &mut HashMap<u64, mpsc::Sender<WsOut>>,
    target: JsTarget,
    seq: u64,
    cmds: Vec<OutWsCmd>,
) {
    for cmd in cmds {
        match cmd {
            OutWsCmd::Connect { ws_id, url, protocols, origin } => {
                let cookie = ParsedUrl::parse(&url).map(|u| jar.header_for(&u)).filter(|s| !s.is_empty());
                let tx_net = env.net_tx.clone();
                let target_c = target.clone();
                let sender = net::spawn_websocket(
                    &url,
                    &protocols,
                    origin.as_deref(),
                    cookie.as_deref(),
                    Box::new(move |ev| {
                        let _ = tx_net.send(NetEvent::WsEvent { target: target_c.clone(), seq, ws_id, ev });
                        wake_engine();
                    }),
                );
                ws_txs.insert(ws_id, sender);
            }
            OutWsCmd::SendText { ws_id, text } => {
                if let Some(tx) = ws_txs.get(&ws_id) {
                    let _ = tx.send(WsOut::Text(text));
                }
            }
            OutWsCmd::SendBinary { ws_id, data } => {
                if let Some(tx) = ws_txs.get(&ws_id) {
                    let _ = tx.send(WsOut::Binary(data));
                }
            }
            OutWsCmd::Close { ws_id, code, reason } => {
                if let Some(tx) = ws_txs.remove(&ws_id) {
                    let _ = tx.send(WsOut::Close(code, reason));
                }
            }
        }
    }
}

fn dispatch_bg_ws_cmds(env: &Env, ext_id: &str, cmds: Vec<OutWsCmd>) {
    if cmds.is_empty() { return; }
    let mut map = env.bg_ws_txs.borrow_mut();
    for cmd in cmds {
        match cmd {
            OutWsCmd::Connect { ws_id, url, protocols, origin } => {
                let cookie = ParsedUrl::parse(&url).map(|u| env.jar.header_for(&u)).filter(|s| !s.is_empty());
                let tx_net = env.net_tx.clone();
                let eid = ext_id.to_string();
                let sender = net::spawn_websocket(
                    &url,
                    &protocols,
                    origin.as_deref(),
                    cookie.as_deref(),
                    Box::new(move |ev| {
                        let _ = tx_net.send(NetEvent::WsEvent { target: JsTarget::Background(eid.clone()), seq: 0, ws_id, ev });
                        wake_engine();
                    }),
                );
                map.insert((ext_id.to_string(), ws_id), sender);
            }
            OutWsCmd::SendText { ws_id, text } => {
                if let Some(tx) = map.get(&(ext_id.to_string(), ws_id)) {
                    let _ = tx.send(WsOut::Text(text));
                }
            }
            OutWsCmd::SendBinary { ws_id, data } => {
                if let Some(tx) = map.get(&(ext_id.to_string(), ws_id)) {
                    let _ = tx.send(WsOut::Binary(data));
                }
            }
            OutWsCmd::Close { ws_id, code, reason } => {
                if let Some(tx) = map.remove(&(ext_id.to_string(), ws_id)) {
                    let _ = tx.send(WsOut::Close(code, reason));
                }
            }
        }
    }
}

fn drain_engine_outputs(js: &mut JsEngine) -> EngineOutputs {
    EngineOutputs {
        cmds: std::mem::take(&mut js.ctx.host_cmds),
        fetches: std::mem::take(&mut js.ctx.pending_fetches),
        msgs: std::mem::take(&mut js.ctx.out_ext_msgs),
        dyn_imps: std::mem::take(&mut js.ctx.pending_mod_imports),
        nav: js.ctx.nav_request.take(),
        actions: std::mem::take(&mut js.ctx.out_actions),
        ws_cmds: std::mem::take(&mut js.ctx.out_ws_cmds),
        media_cmds: std::mem::take(&mut js.ctx.out_media_cmds),
    }
}

fn spawn_js_fetch(
    env: &Env,
    jar: &Arc<CookieJar>,
    use_ext: bool,
    target: JsTarget,
    seq: u64,
    initiator: &str,
    req: crate::web::js::PendingFetch,
) {
    sync_adblock_flag();
    let tx = env.net_tx.clone();
    let jar_c = jar.clone();
    let ext = if use_ext { Some(env.ext.clone()) } else { None };
    let init = initiator.to_string();
    let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
    std::thread::spawn(move || {
        if adblock
            && ParsedUrl::parse(&init).is_some_and(|u| is_spotify_host(&u.host))
            && is_spotify_ad_url(&req.url)
        {
            GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed);
            wake_engine();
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
        let result = net::fetch(&hreq, &jar_c, ext.as_deref(), adblock, Some(&init), "xmlhttprequest", &|| {
            GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed);
            wake_engine();
        });
        let _ = tx.send(NetEvent::JsFetchDone { target, seq, fetch_id: req.fetch_id, result });
        wake_engine();
    });
}

fn flush_bg_outputs(env: &Env, eid: &str, out: EngineOutputs) {
    register_host_rpc_waiters(env, &JsTarget::Background(eid.to_string()), &out.cmds);
    for cmd in out.cmds {
        post_cross(CrossEv::ExtRpc(cmd));
    }
    for req in out.fetches {
        spawn_js_fetch(
            env,
            &env.jar,
            true,
            JsTarget::Background(eid.to_string()),
            0,
            &format!("chrome-extension://{eid}/"),
            req,
        );
    }
    dispatch_bg_ws_cmds(env, eid, out.ws_cmds);
    if !out.msgs.is_empty() {
        route_ext_messages(env, out.msgs, None, None, None, None);
    }
}

fn with_bg<R>(env: &Env, ext_id: &str, f: impl FnOnce(&mut JsEngine) -> R) -> Option<R> {
    let (res, out) = {
        let mut bm = env.bg_engines.try_borrow_mut().ok()?;
        let bg = bm.get_mut(ext_id)?;
        let r = f(bg);
        let o = drain_engine_outputs(bg);
        (r, o)
    };
    flush_bg_outputs(env, ext_id, out);
    Some(res)
}

pub fn resolve_host_rpc_reply(reply_id: u64, res: Result<Value, String>) {
    let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) else { return };
    let Some(target) = env.host_rpc_waiters.borrow_mut().remove(&reply_id) else { return };
    match target {
        JsTarget::Page(tab_id) => {
            PAGES.with(|map| {
                let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                for p in pages {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.tab_id == tab_id {
                            st.js.resolve_host_rpc(reply_id, res);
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
        JsTarget::ContentScript(tab_id, wk) => {
            PAGES.with(|map| {
                let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                for p in pages {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.tab_id == tab_id {
                            if let Some(w) = st.ext_worlds.get_mut(&wk) {
                                w.resolve_host_rpc(reply_id, res);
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
        JsTarget::Background(eid) => {
            let _ = with_bg(&env, &eid, |bg| bg.resolve_host_rpc(reply_id, res));
        }
    }
    rearm_loop_timer(&env);
}

fn deliver_reply_to_caller(
    env: &Env,
    ext_id: &str,
    from_tab: Option<u64>,
    caller_wk: &str,
    caller_is_page: bool,
    caller_js: &mut Option<&mut JsEngine>,
    caller_worlds: &mut Option<&mut HashMap<(String, String), JsEngine>>,
    reply: PromiseHandle,
    value: Value,
) {
    let res = Ok(value);
    if caller_is_page {
        if let Some(js) = caller_js.as_deref_mut() {
            js.resolve_ext_reply(reply, res);
            return;
        }
    }
    if let Some(ws) = caller_worlds.as_deref_mut() {
        if let Some(w) = ws.get_mut(&(ext_id.to_string(), caller_wk.to_string())) {
            w.resolve_ext_reply(reply, res);
            return;
        }
    }
    if let Some(tid) = from_tab {
        let mut delivered = false;
        PAGES.with(|map| {
            let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
            for p in pages {
                if let Ok(mut st) = p.try_borrow_mut() {
                    if st.tab_id == tid {
                        if caller_is_page {
                            st.js.resolve_ext_reply(reply.clone(), res.clone());
                            delivered = true;
                        } else if let Some(w) = st.ext_worlds.get_mut(&(ext_id.to_string(), caller_wk.to_string())) {
                            w.resolve_ext_reply(reply.clone(), res.clone());
                            delivered = true;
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
        if delivered {
            rearm_loop_timer(env);
        }
        return;
    }
    let _ = with_bg(env, ext_id, |bg| bg.resolve_ext_reply(reply, res));
}

fn route_ext_messages(
    env: &Env,
    msgs: Vec<OutExtMsg>,
    from_tab: Option<u64>,
    from_world_key: Option<&str>,
    mut caller_js: Option<&mut JsEngine>,
    mut caller_worlds: Option<&mut HashMap<(String, String), JsEngine>>,
) {
    let from_page_js = from_world_key.is_none() && caller_js.is_some();
    let caller_wk = from_world_key.unwrap_or("ISOLATED").to_string();
    for m in msgs {
        match m {
            OutExtMsg::RuntimeSend { ext_id, message, reply, from_user_script } => {
                let sender = sender_json(&ext_id, from_tab);
                let rid = env.next_reply_id.get();
                env.next_reply_id.set(rid.wrapping_add(1));
                let mut agg_res = with_bg(env, &ext_id, |bg| {
                    if from_user_script {
                        bg.dispatch_user_script_message(&message, &sender, rid)
                    } else {
                        bg.dispatch_runtime_message(&message, &sender, rid)
                    }
                })
                .unwrap_or(RuntimeMsgResult::NoReply);

                if !matches!(agg_res, RuntimeMsgResult::Immediate(_)) {
                    let ext_prefix = format!("chrome-extension://{ext_id}/");
                    if let Some(tid) = from_tab {
                        if let Some(js) = caller_js.as_deref_mut() {
                            if js.ctx.page_url.starts_with(&ext_prefix) {
                                let r = if from_user_script {
                                    js.dispatch_user_script_message(&message, &sender, rid)
                                } else {
                                    js.dispatch_runtime_message(&message, &sender, rid)
                                };
                                match r {
                                    RuntimeMsgResult::Immediate(v) => agg_res = RuntimeMsgResult::Immediate(v),
                                    RuntimeMsgResult::Deferred if !matches!(agg_res, RuntimeMsgResult::Immediate(_)) => {
                                        agg_res = RuntimeMsgResult::Deferred;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        let _ = tid;
                    }
                    if !matches!(agg_res, RuntimeMsgResult::Immediate(_)) {
                        PAGES.with(|map| {
                            let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                            for p in pages {
                                if let Ok(mut st) = p.try_borrow_mut() {
                                    if from_tab == Some(st.tab_id) || !st.url.starts_with(&ext_prefix) {
                                        continue;
                                    }
                                    let r = if from_user_script {
                                        st.js.dispatch_user_script_message(&message, &sender, rid)
                                    } else {
                                        st.js.dispatch_runtime_message(&message, &sender, rid)
                                    };
                                    st.flush_js_all();
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        st.relayout();
                                    }
                                    match r {
                                        RuntimeMsgResult::Immediate(v) => {
                                            agg_res = RuntimeMsgResult::Immediate(v);
                                            break;
                                        }
                                        RuntimeMsgResult::Deferred => {
                                            agg_res = RuntimeMsgResult::Deferred;
                                        }
                                        RuntimeMsgResult::NoReply => {}
                                    }
                                }
                            }
                        });
                    }
                }
                let res_val = match agg_res {
                    RuntimeMsgResult::Immediate(v) => v,
                    RuntimeMsgResult::Deferred => {
                        env.pending_async_replies
                            .borrow_mut()
                            .insert(rid, (from_tab, from_page_js, (ext_id.clone(), caller_wk.clone()), reply));
                        continue;
                    }
                    RuntimeMsgResult::NoReply => Value::Null,
                };
                deliver_reply_to_caller(env, &ext_id, from_tab, &caller_wk, from_page_js, &mut caller_js, &mut caller_worlds, reply, res_val);
            }
            OutExtMsg::TabSend { ext_id, tab_id, message, reply } => {
                let sender = sender_json(&ext_id, from_tab);
                let rid = env.next_reply_id.get();
                env.next_reply_id.set(rid.wrapping_add(1));
                let ext_prefix = format!("chrome-extension://{ext_id}/");
                let mut agg_res = RuntimeMsgResult::NoReply;
                let iso_key = (ext_id.clone(), "ISOLATED".to_string());
                if from_tab == Some(tab_id) {
                    if let Some(ws) = caller_worlds.as_deref_mut() {
                        if let Some(w) = ws.get_mut(&iso_key) {
                            agg_res = w.dispatch_runtime_message(&message, &sender, rid);
                        }
                    }
                    if !matches!(agg_res, RuntimeMsgResult::Immediate(_)) {
                        if let Some(js) = caller_js.as_deref_mut() {
                            if js.ctx.page_url.starts_with(&ext_prefix) {
                                let r = js.dispatch_runtime_message(&message, &sender, rid);
                                match r {
                                    RuntimeMsgResult::Immediate(v) => agg_res = RuntimeMsgResult::Immediate(v),
                                    RuntimeMsgResult::Deferred => agg_res = RuntimeMsgResult::Deferred,
                                    RuntimeMsgResult::NoReply => {}
                                }
                            }
                        }
                    }
                } else {
                    PAGES.with(|map| {
                        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                        for p in pages {
                            if let Ok(mut st) = p.try_borrow_mut() {
                                if st.tab_id != tab_id { continue; }
                                if let Some(w) = st.ext_worlds.get_mut(&iso_key) {
                                    agg_res = w.dispatch_runtime_message(&message, &sender, rid);
                                }
                                if !matches!(agg_res, RuntimeMsgResult::Immediate(_)) && st.url.starts_with(&ext_prefix) {
                                    let r = st.js.dispatch_runtime_message(&message, &sender, rid);
                                    match r {
                                        RuntimeMsgResult::Immediate(v) => agg_res = RuntimeMsgResult::Immediate(v),
                                        RuntimeMsgResult::Deferred => agg_res = RuntimeMsgResult::Deferred,
                                        RuntimeMsgResult::NoReply => {}
                                    }
                                }
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    st.relayout();
                                }
                                break;
                            }
                        }
                    });
                }
                let res_val = match agg_res {
                    RuntimeMsgResult::Deferred => {
                        env.pending_async_replies
                            .borrow_mut()
                            .insert(rid, (from_tab, from_page_js, (ext_id, caller_wk.clone()), reply));
                        continue;
                    }
                    RuntimeMsgResult::Immediate(v) => v,
                    RuntimeMsgResult::NoReply => Value::Null,
                };
                deliver_reply_to_caller(env, &ext_id, from_tab, &caller_wk, from_page_js, &mut caller_js, &mut caller_worlds, reply, res_val);
            }
            OutExtMsg::TabConnect { ext_id, tab_id, name, port_id } => {
                let sender = sender_json(&ext_id, from_tab);
                let ext_prefix = format!("chrome-extension://{ext_id}/");
                let iso_key = (ext_id.clone(), "ISOLATED".to_string());
                let mut target_is_page = false;
                if from_tab == Some(tab_id) {
                    if let Some(ws) = caller_worlds.as_deref_mut() {
                        if let Some(w) = ws.get_mut(&iso_key) {
                            w.dispatch_port_connect(&ext_id, port_id, &name, &sender);
                        }
                    }
                    if let Some(js) = caller_js.as_deref_mut() {
                        if js.ctx.page_url.starts_with(&ext_prefix) {
                            target_is_page = true;
                            js.dispatch_port_connect(&ext_id, port_id, &name, &sender);
                        }
                    }
                } else {
                    PAGES.with(|map| {
                        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                        for p in pages {
                            if let Ok(mut st) = p.try_borrow_mut() {
                                if st.tab_id != tab_id { continue; }
                                if let Some(w) = st.ext_worlds.get_mut(&iso_key) {
                                    w.dispatch_port_connect(&ext_id, port_id, &name, &sender);
                                } else if st.url.starts_with(&ext_prefix) {
                                    target_is_page = true;
                                    st.js.dispatch_port_connect(&ext_id, port_id, &name, &sender);
                                }
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    st.relayout();
                                }
                                break;
                            }
                        }
                    });
                }
                env.port_owners
                    .borrow_mut()
                    .insert(port_id, (iso_key, Some(tab_id), target_is_page));
            }
            OutExtMsg::AsyncReply { reply_id, value } => {
                let Some((target_tab, is_page_js, (ext_id, target_wk), reply)) =
                    env.pending_async_replies.borrow_mut().remove(&reply_id)
                else {
                    continue;
                };
                if target_tab == from_tab && target_tab.is_some() {
                    deliver_reply_to_caller(env, &ext_id, from_tab, &target_wk, is_page_js, &mut caller_js, &mut caller_worlds, reply, value);
                    continue;
                }
                deliver_reply_to_caller(env, &ext_id, target_tab, &target_wk, is_page_js, &mut None, &mut None, reply, value);
                rearm_loop_timer(env);
            }
            OutExtMsg::PortConnect { ext_id, port_id, name, from_user_script } => {
                env.port_owners
                    .borrow_mut()
                    .insert(port_id, ((ext_id.clone(), caller_wk.clone()), from_tab, from_page_js));
                let sender = sender_json(&ext_id, from_tab);
                let _ = with_bg(env, &ext_id, |bg| {
                    if from_user_script {
                        bg.dispatch_user_script_port_connect(&ext_id, port_id, &name, &sender);
                    } else {
                        bg.dispatch_port_connect(&ext_id, port_id, &name, &sender);
                    }
                });
                let ext_prefix = format!("chrome-extension://{ext_id}/");
                PAGES.with(|map| {
                    let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                    for p in pages {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if from_tab == Some(st.tab_id) || !st.url.starts_with(&ext_prefix) {
                                continue;
                            }
                            if from_user_script {
                                st.js.dispatch_user_script_port_connect(&ext_id, port_id, &name, &sender);
                            } else {
                                st.js.dispatch_port_connect(&ext_id, port_id, &name, &sender);
                            }
                            st.flush_js_all();
                            if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                st.relayout();
                            }
                        }
                    }
                });
            }
            OutExtMsg::PortMessage { ext_id, port_id, message, from_bg } => {
                let owner = env.port_owners.borrow().get(&port_id).cloned();
                if from_bg {
                    if let Some((wk, Some(tid), is_page_js)) = owner {
                        if Some(tid) == from_tab {
                            if is_page_js {
                                if let Some(js) = caller_js.as_deref_mut() {
                                    js.dispatch_port_message(port_id, &message);
                                }
                            } else if let Some(ws) = caller_worlds.as_deref_mut() {
                                if let Some(w) = ws.get_mut(&wk) {
                                    w.dispatch_port_message(port_id, &message);
                                }
                            }
                        } else {
                            PAGES.with(|map| {
                                let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                                for p in pages {
                                    if let Ok(mut st) = p.try_borrow_mut() {
                                        if st.tab_id == tid {
                                            if is_page_js {
                                                st.js.dispatch_port_message(port_id, &message);
                                            } else if let Some(w) = st.ext_worlds.get_mut(&wk) {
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
                    let _ = with_bg(env, &ext_id, |bg| bg.dispatch_port_message(port_id, &message));
                    let ext_prefix = format!("chrome-extension://{ext_id}/");
                    let iso_key = (ext_id.clone(), "ISOLATED".to_string());
                    PAGES.with(|map| {
                        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                        for p in pages {
                            if let Ok(mut st) = p.try_borrow_mut() {
                                if from_tab == Some(st.tab_id) { continue; }
                                if st.url.starts_with(&ext_prefix) {
                                    st.js.dispatch_port_message(port_id, &message);
                                } else if owner.as_ref().is_some_and(|(_, ot, _)| *ot == Some(st.tab_id)) {
                                    if let Some(w) = st.ext_worlds.get_mut(&iso_key) {
                                        w.dispatch_port_message(port_id, &message);
                                    }
                                } else {
                                    continue;
                                }
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    st.relayout();
                                }
                            }
                        }
                    });
                }
            }
            OutExtMsg::PortDisconnect { ext_id, port_id, from_bg } => {
                let owner = env.port_owners.borrow_mut().remove(&port_id);
                if from_bg {
                    if let Some((wk, Some(tid), is_page_js)) = owner {
                        if Some(tid) == from_tab {
                            if is_page_js {
                                if let Some(js) = caller_js.as_deref_mut() {
                                    js.dispatch_port_disconnect(port_id);
                                }
                            } else if let Some(ws) = caller_worlds.as_deref_mut() {
                                if let Some(w) = ws.get_mut(&wk) {
                                    w.dispatch_port_disconnect(port_id);
                                }
                            }
                        } else {
                            PAGES.with(|map| {
                                let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                                for p in pages {
                                    if let Ok(mut st) = p.try_borrow_mut() {
                                        if st.tab_id == tid {
                                            if is_page_js {
                                                st.js.dispatch_port_disconnect(port_id);
                                            } else if let Some(w) = st.ext_worlds.get_mut(&wk) {
                                                w.dispatch_port_disconnect(port_id);
                                            }
                                            break;
                                        }
                                    }
                                }
                            });
                        }
                    }
                } else {
                    let _ = with_bg(env, &ext_id, |bg| bg.dispatch_port_disconnect(port_id));
                    let ext_prefix = format!("chrome-extension://{ext_id}/");
                    let iso_key = (ext_id.clone(), "ISOLATED".to_string());
                    PAGES.with(|map| {
                        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                        for p in pages {
                            if let Ok(mut st) = p.try_borrow_mut() {
                                if from_tab == Some(st.tab_id) { continue; }
                                if st.url.starts_with(&ext_prefix) {
                                    st.js.dispatch_port_disconnect(port_id);
                                } else if owner.as_ref().is_some_and(|(_, ot, _)| *ot == Some(st.tab_id)) {
                                    if let Some(w) = st.ext_worlds.get_mut(&iso_key) {
                                        w.dispatch_port_disconnect(port_id);
                                    }
                                }
                            }
                        }
                    });
                }
            }
        }
    }
}

pub fn broadcast_storage_changed(ext_id: &str, area: &str, changes: &Value) {
    let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) else { return };
    let args = vec![changes.clone(), Value::String(area.to_string())];
    let _ = with_bg(&env, ext_id, |bg| bg.dispatch_ext_event("storage.onChanged", args.clone()));
    let ext_prefix = format!("chrome-extension://{ext_id}/");
    let iso_key = (ext_id.to_string(), "ISOLATED".to_string());
    PAGES.with(|map| {
        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
        for p in pages {
            if let Ok(mut st) = p.try_borrow_mut() {
                let mut touched = false;
                if st.url.starts_with(&ext_prefix) {
                    st.js.dispatch_ext_event("storage.onChanged", args.clone());
                    touched = true;
                }
                if let Some(w) = st.ext_worlds.get_mut(&iso_key) {
                    w.dispatch_ext_event("storage.onChanged", args.clone());
                    touched = true;
                }
                if touched {
                    st.flush_js_all();
                    if st.doc.borrow().mutation_ver != st.last_dom_ver { st.relayout(); }
                }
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
    for eid in bg_ids {
        let _ = with_bg(env, &eid, |bg| bg.dispatch_ext_event(event, args.clone()));
    }
    let enabled = env.ext.ext_ids_enabled();
    if !enabled.is_empty() {
        PAGES.with(|map| {
            let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
            for p in pages {
                if let Ok(mut st) = p.try_borrow_mut() {
                    if let Some(rest) = st.url.strip_prefix("chrome-extension://") {
                        let host = rest.split('/').next().unwrap_or("");
                        if enabled.contains(host) {
                            st.js.dispatch_ext_event(event, args.clone());
                            st.flush_js_all();
                            if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                st.relayout();
                            }
                        }
                    }
                }
            }
        });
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
            if old.pinned != t.pinned { change.insert("pinned".into(), json!(t.pinned)); }
            if old.audible != t.audible { change.insert("audible".into(), json!(t.audible)); }
            if old.muted != t.muted { change.insert("mutedInfo".into(), json!({ "muted": t.muted })); }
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
    let _ = with_bg(&env, ext_id, |bg| bg.dispatch_ext_event("action.onClicked", vec![tab_obj]));
    rearm_loop_timer(&env);
}

fn dispatch_context_menu_click(ext_id: &str, menu_id: &str, tab_id: u64, info: Value) {
    let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) else { return };
    let mut payload = info;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("menuItemId".into(), json!(menu_id));
    }
    let tab_obj = env.ext.tab_json_by_id(tab_id);
    let _ = with_bg(&env, ext_id, |bg| bg.dispatch_ext_event("contextMenus.onClicked", vec![payload, tab_obj]));
    rearm_loop_timer(&env);
}

fn start_bg_worker(
    env: &Env,
    id: &str,
    entries: &[String],
    fire_installed: bool,
) -> (JsEngine, EngineOutputs) {
    let first = entries.first().map(String::as_str).unwrap_or("");
    let sw_url = format!("chrome-extension://{id}/{first}");
    let mut eng = JsEngine::new(None, &sw_url, Some(env.ext.clone()), Some(id));
    configure_js(&mut eng, env.jar.clone(), env.local_storage.clone(), None, None, GLOBAL_ADBLOCK.load(Ordering::Relaxed));
    if env.ext.service_worker_is_module(id) && entries.len() == 1 && !first.is_empty() {
        if let Some((bytes, _)) = env.ext.read_file(id, first) {
            if let Ok(code) = String::from_utf8(bytes) {
                let mut mg = ModuleGraph::default();
                mg.entries.push(sw_url.clone());
                let mut queue = mg.register_source(sw_url, code);
                while let Some(dep_url) = queue.pop() {
                    if let Some(p) = ParsedUrl::parse(&dep_url).filter(|u| u.scheme == "chrome-extension") {
                        let rel = percent_decode(p.path.trim_start_matches('/'));
                        if let Some((db, _)) = env.ext.read_file(&p.host, &rel) {
                            if let Ok(ds) = String::from_utf8(db) {
                                queue.extend(mg.register_source(dep_url, ds));
                            }
                        }
                    }
                }
                mg.eval_ready(&mut eng);
            }
        }
    } else {
        for entry in entries {
            if entry.is_empty() { continue; }
            if let Some((bytes, _)) = env.ext.read_file(id, entry) {
                if let Ok(code) = String::from_utf8(bytes) {
                    let _ = eng.eval(&code);
                }
            }
        }
    }
    if fire_installed {
        eng.dispatch_ext_event("runtime.onInstalled", vec![json!({ "reason": "install" })]);
    } else {
        eng.dispatch_ext_event("runtime.onStartup", Vec::new());
    }
    let out = drain_engine_outputs(&mut eng);
    (eng, out)
}

pub fn ext_badge(ext_id: &str, tab_id: Option<u64>) -> Option<(String, u32, u32)> {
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
    PAGES.with(|m| {
        for p in m.borrow().values() {
            if let Ok(mut st) = p.try_borrow_mut() {
                st.shutdown_media();
                st.ws_txs.clear();
            }
        }
        m.borrow_mut().clear();
    });
    ACTIVE_ENV.with(|e| {
        if let Some(env) = e.borrow().as_ref() {
            env.bg_ws_txs.borrow_mut().clear();
            env.host_rpc_waiters.borrow_mut().clear();
            env.pending_async_replies.borrow_mut().clear();
            env.port_owners.borrow_mut().clear();
        }
        *e.borrow_mut() = None;
    });
    os_d2d::shutdown_d2d_tls();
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
    let now = Instant::now();
    PAGES.with(|map| {
        for p in map.borrow().values() {
            if let Ok(st) = p.try_borrow() {
                if st.suspended { continue; }
                if let Some((due, _)) = st.meta_refresh {
                    earliest = Some(earliest.map_or(due, |cur| cur.min(due)));
                }
                if !st.media_players.is_empty()
                    && st.media_players.values().any(|mp| !mp.is_paused() && !mp.is_ended() && !mp.has_error())
                {
                    let d = now + std::time::Duration::from_millis(250);
                    earliest = Some(earliest.map_or(d, |cur| cur.min(d)));
                }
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
    let prev_blocked = BLOCK_COUNT.get();
    sync_adblock_flag();
    if BLOCK_COUNT.get() != prev_blocked {
        let raw = main_hwnd_raw();
        if raw != 0 {
            unsafe { let _ = InvalidateRect(Some(HWND(raw as _)), None, false); }
        }
    }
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
                    if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            st.on_page_loaded(seq, url, result);
                        }
                    }
                }
                NetEvent::CssLoaded { tab_id, seq, base_url, css } => {
                    if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if st.nav_seq == seq {
                                st.record_net_log(200, &base_url, css.len());
                                let sheet = css::parse_css_with_base(&css, Some(base_url));
                                st.queue_sheet_imports(seq, &sheet);
                                st.queue_sheet_fonts(seq, &sheet);
                                st.sheets.push((None, sheet));
                                st.relayout();
                            }
                        }
                    }
                }
                NetEvent::FontLoaded { tab_id, seq, family, bold, italic, bytes } => {
                    if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if st.nav_seq == seq && st.fonts.webfonts.register(&family, bold, italic, &bytes).is_ok() {
                                st.fonts.clear_hfonts();
                                st.relayout();
                            }
                        }
                    }
                }
                NetEvent::ImgLoaded { tab_id, seq, src, bytes } => {
                    if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if st.nav_seq == seq {
                                st.record_net_log(200, &src, bytes.len());
                                if let Some(img) = Image::from_bytes(&bytes) {
                                    st.images.insert(src, Rc::new(img));
                                    st.relayout();
                                }
                            }
                        }
                    }
                }
                NetEvent::ScriptLoaded { tab_id, seq, url, code, is_module } => {
                    if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if st.nav_seq == seq {
                                st.record_net_log(if code.is_empty() { 0 } else { 200 }, &url, code.len());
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
                                            st.finish_document_ready();
                                        }
                                    }
                                }
                                st.flush_js_all();
                                if is_chrome_web_store(&st.url) {
                                    scrub_chrome_web_store(&mut st.doc.borrow_mut());
                                }
                                st.emit_media_dom();
                                st.relayout();
                                st.maybe_translate_dynamic_nodes();
                            }
                        }
                    }
                }
                NetEvent::ModuleDepLoaded { tab_id, seq, url, code } => {
                    if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if st.nav_seq == seq {
                                match code {
                                    Ok(src) => {
                                        st.record_net_log(200, &url, src.len());
                                        let deps = st.modules.register_source(url, src);
                                        for dep in deps { st.spawn_module_fetch(seq, dep); }
                                    }
                                    Err(_) => {
                                        st.record_net_log(0, &url, 0);
                                        st.modules.failed.insert(url);
                                    }
                                }
                                let s = &mut *st;
                                s.modules.eval_ready(&mut s.js);
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    st.relayout();
                                    st.maybe_translate_dynamic_nodes();
                                }
                            }
                        }
                    }
                }
                NetEvent::JsFetchDone { target, seq, fetch_id, result } => match target {
                    JsTarget::Page(tab_id) => {
                        if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                            if let Ok(mut st) = p.try_borrow_mut() {
                                if st.nav_seq == seq {
                                    match &result {
                                        Ok(resp) => {
                                            st.record_net_log(resp.status, &resp.final_url, resp.body.len());
                                            classify_and_post_media(tab_id, resp, &st.url, &st.jar);
                                        }
                                        Err(e) => {
                                            let label = format!("fetch-err:{}", e.code);
                                            st.record_net_log(0, &label, 0);
                                        }
                                    }
                                    st.js.resolve_fetch(fetch_id, result);
                                    st.flush_js_all();
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        if is_chrome_web_store(&st.url) {
                                            scrub_chrome_web_store(&mut st.doc.borrow_mut());
                                        }
                                        st.emit_media_dom();
                                        st.relayout();
                                        st.maybe_translate_dynamic_nodes();
                                    }
                                }
                            }
                        }
                    }
                    JsTarget::ContentScript(tab_id, wk) => {
                        if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                            if let Ok(mut st) = p.try_borrow_mut() {
                                if st.nav_seq == seq {
                                    if let Ok(ref resp) = result {
                                        classify_and_post_media(tab_id, resp, &st.url, &st.jar);
                                    }
                                    if let Some(w) = st.ext_worlds.get_mut(&wk) { w.resolve_fetch(fetch_id, result); }
                                    st.flush_js_all();
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        if is_chrome_web_store(&st.url) {
                                            scrub_chrome_web_store(&mut st.doc.borrow_mut());
                                        }
                                        st.emit_media_dom();
                                        st.relayout();
                                        st.maybe_translate_dynamic_nodes();
                                    }
                                }
                            }
                        }
                    }
                    JsTarget::Background(eid) => {
                        let _ = with_bg(&env, &eid, |bg| bg.resolve_fetch(fetch_id, result));
                    }
                },
                NetEvent::SubresourceMedia { tab_id, seq, resp } => {
                    if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                        if let Ok(st) = p.try_borrow() {
                            if st.nav_seq == seq {
                                classify_and_post_media(tab_id, &resp, &st.url, &st.jar);
                            }
                        }
                    }
                }
                NetEvent::FaviconLoaded { tab_id, bytes, ct } => {
                    let png = crate::icon::to_png(&bytes).or_else(|| {
                        let is_svg = ct.contains("svg") || {
                            let s: Vec<u8> = bytes.iter().copied().skip_while(|b| b.is_ascii_whitespace()).take(8).collect();
                            let head = String::from_utf8_lossy(&s).to_ascii_lowercase();
                            head.starts_with("<svg") || head.starts_with("<?xml")
                        };
                        if is_svg {
                            os_d2d::rasterize_svg_to_png(&String::from_utf8_lossy(&bytes), 64, 64)
                        } else {
                            None
                        }
                    }).unwrap_or(bytes);
                    let img = Image::from_bytes(&png);
                    post(Ev::Favicon(tab_id, img, png));
                }
                NetEvent::WsEvent { target, seq, ws_id, ev: wsev } => {
                    let is_close = matches!(wsev, WsEvent::Close(..));
                    match target {
                        JsTarget::Page(tab_id) => {
                            if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                                if let Ok(mut st) = p.try_borrow_mut() {
                                    if st.nav_seq == seq {
                                        if is_close { st.ws_txs.remove(&ws_id); }
                                        st.js.on_ws_event(ws_id, wsev);
                                        st.flush_js_all();
                                        if st.doc.borrow().mutation_ver != st.last_dom_ver { st.relayout(); }
                                    }
                                }
                            }
                        }
                        JsTarget::ContentScript(tab_id, wk) => {
                            if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                                if let Ok(mut st) = p.try_borrow_mut() {
                                    if st.nav_seq == seq {
                                        if is_close { st.ws_txs.remove(&ws_id); }
                                        if let Some(w) = st.ext_worlds.get_mut(&wk) { w.on_ws_event(ws_id, wsev); }
                                        st.flush_js_all();
                                        if st.doc.borrow().mutation_ver != st.last_dom_ver { st.relayout(); }
                                    }
                                }
                            }
                        }
                        JsTarget::Background(eid) => {
                            if is_close { env.bg_ws_txs.borrow_mut().remove(&(eid.clone(), ws_id)); }
                            let _ = with_bg(&env, &eid, |bg| bg.on_ws_event(ws_id, wsev));
                        }
                    }
                }
            }
        }
    }

    let now = Instant::now();
    let pages: Vec<Rc<RefCell<PageState>>> = PAGES.with(|map| map.borrow().values().cloned().collect());
    for p in pages {
        let Ok(mut st) = p.try_borrow_mut() else { continue };
        if st.suspended { continue; }
        let due_refresh = st
            .meta_refresh
            .as_ref()
            .is_some_and(|(due, _)| now >= *due)
            .then(|| st.meta_refresh.take().map(|(_, u)| u))
            .flatten();
        if let Some(target_url) = due_refresh {
            if target_url == st.url {
                st.start_http_nav(&target_url, false, false);
            } else {
                st.navigate_opt(&target_url, true, false);
            }
            continue;
        }
        let mut ticked = st.js.tick_timers(now);
        for w in st.ext_worlds.values_mut() {
            if w.tick_timers(now) { ticked = true; }
        }
        if ticked {
            st.flush_js_all();
            if st.doc.borrow().mutation_ver != st.last_dom_ver { st.relayout(); }
        } else if st.js.take_canvas_dirty() && st.doc.borrow().mutation_ver == st.last_dom_ver {
            unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
        }
        if !st.media_players.is_empty() {
            let mut dirty = false;
            let mut meta_changed = false;
            let mut media_events: Vec<(NodeId, &'static str)> = Vec::new();
            let mut closed_pip_nodes: Vec<NodeId> = Vec::new();
            {
                let s = &mut *st;
                let mut ms = s.media_states.borrow_mut();
                let doc_ref = s.doc.borrow();
                for (&nid, mp) in &mut s.media_players {
                    if mp.poll_pip_closed() {
                        closed_pip_nodes.push(nid);
                        dirty = true;
                    }
                    if mp.poll_error_event() {
                        media_events.push((nid, "error"));
                        dirty = true;
                    }
                    let playing = mp.is_playing();
                    let paused = mp.is_paused();
                    let ended = mp.is_ended();
                    let pos = mp.position_secs();
                    let dur = mp.duration_secs();
                    let (nw, nh) = mp.native_size();
                    let entry = ms.entry(nid).or_default();
                    let prev_dur = entry.duration;
                    let prev_pos = entry.current_time;
                    let prev_ended = entry.ended;
                    let prev_nw = entry.video_width;
                    let mut eff_ended = ended;
                    let mut eff_paused = paused;
                    if (prev_dur == 0.0 && dur > 0.0) || (prev_nw == 0 && nw > 0) {
                        media_events.push((nid, "loadedmetadata"));
                        meta_changed = true;
                    }
                    if (prev_pos - pos).abs() > 0.25 && playing {
                        media_events.push((nid, "timeupdate"));
                    }
                    if !prev_ended && ended {
                        if doc_ref.get_attr(nid, "loop").is_some() {
                            mp.seek(0.0);
                            mp.play();
                            eff_ended = false;
                            eff_paused = false;
                        } else {
                            media_events.push((nid, "ended"));
                            meta_changed = true;
                        }
                    }
                    if (prev_pos - pos).abs() > 0.2 || entry.paused != eff_paused || prev_ended != eff_ended || (prev_dur - dur).abs() > 0.1 {
                        dirty = true;
                    }
                    entry.current_time = pos;
                    entry.duration = dur;
                    entry.paused = eff_paused;
                    entry.ended = eff_ended;
                    entry.video_width = nw;
                    entry.video_height = nh;
                }
            }
            for nid in closed_pip_nodes {
                if st.pip_node == Some(nid) {
                    st.pip_node = None;
                    post(Ev::Pip(st.tab_id, false, true));
                }
            }
            if !media_events.is_empty() {
                for (nid, ev_name) in media_events {
                    st.js.dispatch_media_event(nid, ev_name);
                }
                st.flush_js_all();
            }
            if meta_changed {
                st.emit_media_dom();
            }
            st.update_audio_indicator();
            if dirty {
                st.sync_media_bounds();
                unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
            }
        }
    }

    let bg_ids: Vec<String> = env.bg_engines.borrow().keys().cloned().collect();
    for eid in bg_ids {
        let out_opt = {
            let Ok(mut bm) = env.bg_engines.try_borrow_mut() else { continue };
            bm.get_mut(&eid).and_then(|bg| bg.tick_timers(now).then(|| drain_engine_outputs(bg)))
        };
        if let Some(out) = out_opt {
            flush_bg_outputs(&env, &eid, out);
        }
    }

    for (eid, alarm) in env.ext.tick_alarms() {
        let _ = with_bg(&env, &eid, |bg| bg.dispatch_ext_event("alarms.onAlarm", vec![alarm]));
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
    let jar = if private { CookieJar::new(None) } else { env.jar.clone() };
    let local_storage = if private { OriginStorage::new(None) } else { env.local_storage.clone() };
    let layout_bridge = Rc::new(RefCell::new(LayoutBridge::default()));
    let media_states = Rc::new(RefCell::new(HashMap::new()));
    let doc = Rc::new(RefCell::new(Document::new()));
    let ext_opt = if private { None } else { Some(env.ext.clone()) };
    let mut js = JsEngine::new(Some(doc.clone()), "about:blank", ext_opt, None);
    configure_js(
        &mut js,
        jar.clone(),
        local_storage.clone(),
        Some(layout_bridge.clone()),
        Some(media_states.clone()),
        ADBLOCK.get(),
    );
    js.set_caller_tab_id(Some(id));
    let (dark, paper_rgb) = LOOK.get();
    let state = Rc::new(RefCell::new(PageState {
        tab_id: id,
        hwnd: child,
        env: env.clone(),
        private,
        tab_visible: true,
        paper_rgb,
        jar,
        local_storage,
        layout_bridge,
        media_states,
        media_players: HashMap::new(),
        autoplay_started: HashSet::new(),
        last_audio_playing: false,
        tab_muted: false,
        pip_node: None,
        fullscreen_node: None,
        box_scrolls: HashMap::new(),
        ws_txs: HashMap::new(),
        doc,
        sheets: Vec::new(),
        layout: None,
        total_w: 0.0,
        total_h: 0.0,
        images: HashMap::new(),
        requested_images: HashSet::new(),
        requested_css: HashSet::new(),
        seen_inline_style_hash: 0,
        seen_scripts: HashSet::new(),
        last_title: String::new(),
        in_observer_flush: false,
        js,
        ext_worlds: HashMap::new(),
        requested_fonts: HashSet::new(),
        modules: ModuleGraph::default(),
        pending_scripts: VecDeque::new(),
        waiting_script: None,
        defer_scripts: Vec::new(),
        base_url_override: None,
        last_dom_ver: 0,
        doc_seq: 0,
        pending_nav: None,
        pending_replace: false,
        meta_refresh: None,
        history: Vec::new(),
        hist_idx: 0,
        url: String::new(),
        nav_seq: 0,
        scroll_x: 0.0,
        scroll_y: 0.0,
        sb_drag: false,
        sb_drag_off: 0.0,
        zoom: 1.0,
        dark,
        vw: 1,
        vh: 1,
        hovered: None,
        focused: None,
        active: None,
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
        tr_title_orig: None,
        tr_tl: String::new(),
        tr_gen: 0,
        tr_node_ids: Vec::new(),
        tr_batch_texts: Vec::new(),
        tr_batch_is_title: false,
        tr_queue: VecDeque::new(),
        tr_cache: HashMap::new(),
        tr_active: false,
        inspector_open: false,
        inspector_repl: String::new(),
        net_log: VecDeque::new(),
        reader_overlay: None,
        next_measure_slot: 0,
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
                    if let Some(err_s) = v["err"].as_str() {
                        st.quick_tip = Some(QuickTipData {
                            x: st.quick_pos.0,
                            y: st.quick_pos.1,
                            text: err_s.to_string(),
                            src_lang: String::new(),
                            dst_lang: String::new(),
                            phonetic: String::new(),
                            dict: Vec::new(),
                            error: true,
                        });
                        unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
                    } else if let Some(txt) = v["res"]["text"].as_str().filter(|s| !s.is_empty()) {
                        let src_lang = v["res"]["src"].as_str().unwrap_or("").to_string();
                        let dst_lang = v["res"]["tl"].as_str().unwrap_or("").to_string();
                        let phonetic = v["res"]["phonetic"].as_str().unwrap_or("").to_string();
                        let dict = v["res"]["dict"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|e| {
                                        let pos = e["pos"].as_str().unwrap_or("").to_string();
                                        let terms: Vec<String> = e["terms"]
                                            .as_array()
                                            .map(|ts| ts.iter().filter_map(Value::as_str).map(String::from).collect())
                                            .unwrap_or_default();
                                        if pos.is_empty() && terms.is_empty() { None } else { Some((pos, terms)) }
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        st.quick_tip = Some(QuickTipData {
                            x: st.quick_pos.0,
                            y: st.quick_pos.1,
                            text: txt.to_string(),
                            src_lang,
                            dst_lang,
                            phonetic,
                            dict,
                            error: false,
                        });
                        unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
                    }
                }
                return;
            }
            if v["rid"].as_u64() != Some(st.tr_gen) {
                return;
            }
            if let Some(arr) = v["items"].as_array() {
                let ids = std::mem::take(&mut st.tr_node_ids);
                let batch_texts = std::mem::take(&mut st.tr_batch_texts);
                let is_title = std::mem::take(&mut st.tr_batch_is_title);
                let tl = st.tr_tl.clone();
                let mut batch_map: HashMap<String, String> = HashMap::new();
                for (orig_s, val) in batch_texts.iter().zip(arr.iter()) {
                    if let Some(repl) = val.as_str() {
                        st.tr_cache.insert((tl.clone(), orig_s.clone()), repl.to_string());
                        batch_map.insert(orig_s.clone(), repl.to_string());
                    }
                }
                if is_title {
                    if let Some(tr_title) = arr.first().and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        st.doc.borrow_mut().set_title(tr_title);
                        post(Ev::Title(tab_id, tr_title.to_string()));
                        st.tr_active = true;
                    }
                } else {
                    let mut replacements = Vec::new();
                    let mut orig_entries = Vec::new();
                    {
                        let d = st.doc.borrow();
                        for id in ids {
                            let orig = st.tr_orig.get(&id).cloned().or_else(|| {
                                if let Some(crate::web::dom::NodeKind::Text(t)) = d.nodes.get(id.0).map(|n| &n.kind) {
                                    Some(t.clone())
                                } else {
                                    None
                                }
                            });
                            let Some(orig) = orig else { continue };
                            let repl = batch_map
                                .get(&orig)
                                .cloned()
                                .or_else(|| st.tr_cache.get(&(tl.clone(), orig.clone())).cloned());
                            if let Some(repl) = repl {
                                orig_entries.push((id, orig));
                                replacements.push((id, repl));
                            }
                        }
                    }
                    for (id, orig) in orig_entries {
                        st.tr_orig.entry(id).or_insert(orig);
                    }
                    if !replacements.is_empty() {
                        let mut d = st.doc.borrow_mut();
                        for (id, repl) in replacements {
                            if let Some(crate::web::dom::NodeKind::Text(node_txt)) = d.nodes.get_mut(id.0).map(|n| &mut n.kind) {
                                *node_txt = repl;
                            }
                        }
                        d.mutation_ver = d.mutation_ver.wrapping_add(1);
                        drop(d);
                        st.tr_active = true;
                        st.relayout();
                    }
                }
                st.dispatch_next_tr_batch();
            } else if let Some(err_s) = v["err"].as_str() {
                st.tr_node_ids.clear();
                st.tr_batch_texts.clear();
                st.tr_batch_is_title = false;
                st.tr_queue.clear();
                let was_on = st.tr_active;
                st.quick_tip = Some(QuickTipData {
                    x: 24,
                    y: 24,
                    text: err_s.to_string(),
                    src_lang: String::new(),
                    dst_lang: String::new(),
                    phonetic: String::new(),
                    dict: Vec::new(),
                    error: true,
                });
                unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
                post(Ev::TrReq(tab_id, json!({ "__madify_tr": true, "kind": "state", "on": was_on, "busy": false }).to_string()));
            }
        }
    }

    pub fn eval_ext_js_result(&self, ext_id: &str, js: &str, world: &str) -> Result<Value, String> {
        let (res, env) = {
            let mut st = self.handle.state.borrow_mut();
            let eval_res = if world.eq_ignore_ascii_case("MAIN") {
                st.js.eval(js).map(|v| v.to_json())
            } else {
                let doc_rc = st.doc.clone();
                let url = st.url.clone();
                let ext = st.env.ext.clone();
                let jar = st.jar.clone();
                let ls = st.local_storage.clone();
                let lb = st.layout_bridge.clone();
                let ms_rc = st.media_states.clone();
                let adblock = ADBLOCK.get();
                let tab_id = st.tab_id;
                let w = st.ext_worlds.entry((ext_id.to_string(), "ISOLATED".to_string())).or_insert_with(|| {
                    let mut eng = JsEngine::new(Some(doc_rc), &url, Some(ext), Some(ext_id));
                    configure_js(&mut eng, jar, ls, Some(lb), Some(ms_rc), adblock);
                    eng.set_caller_tab_id(Some(tab_id));
                    eng
                });
                w.eval(js).map(|v| v.to_json())
            };
            st.flush_js_all();
            st.relayout();
            (eval_res, st.env.clone())
        };
        rearm_loop_timer(&env);
        res
    }

    pub fn inject_ext_css(&self, ext_id: &str, css_src: &str) {
        let mut st = self.handle.state.borrow_mut();
        let sheet = css::parse_css_with_base(css_src, Some(format!("chrome-extension://{ext_id}/")));
        let seq = st.nav_seq;
        st.queue_sheet_fonts(seq, &sheet);
        let key = inject_css_key(css_src);
        st.sheets.push((Some((ext_id.to_string(), key)), sheet));
        st.relayout();
    }

    pub fn remove_ext_css(&self, ext_id: &str, css_key: Option<&str>) {
        let mut st = self.handle.state.borrow_mut();
        st.sheets.retain(|(owner, _)| match (owner.as_ref(), css_key) {
            (Some((oid, ok)), Some(k)) => !(oid == ext_id && ok == k),
            (Some((oid, ok)), None) => !(oid == ext_id && ok != "__manifest__"),
            (None, _) => true,
        });
        st.relayout();
    }

    pub fn cookie_jar(&self) -> Arc<CookieJar> {
        self.handle.state.borrow().jar.clone()
    }

    pub fn capture_visible_png(&self, format: &str) -> Option<String> {
        let mut st = self.handle.state.borrow_mut();
        let (w, h) = (st.vw.max(1), st.vh.max(1));
        let hwnd = st.hwnd;
        let p_media = st.paint_media_map();
        let bgra = unsafe {
            let ref_dc = GetDC(Some(hwnd));
            if ref_dc.is_invalid() {
                return None;
            }
            let surf = Surface::new(ref_dc, w, h);
            let canvas = Canvas::new(surf.dc);
            let s = &mut *st;
            if let Some(ov) = s.reader_overlay.as_ref() {
                let empty_imgs = HashMap::new();
                render_page_ext(&canvas, &ov.layout, &empty_imgs, w, h, 0.0, ov.scroll_y, ov.total_w, ov.total_h, None, &[], None, None, ov.paper_rgb, &mut s.fonts, None, None);
            } else if let Some(root) = s.layout.as_ref() {
                let doc_ref = s.doc.borrow();
                render_page_ext(&canvas, root, &s.images, w, h, s.scroll_x, s.scroll_y, s.total_w, s.total_h, None, &[], None, None, s.paper_rgb, &mut s.fonts, Some(&doc_ref.canvases), Some(&p_media));
            } else {
                canvas.fill(&RECT { left: 0, top: 0, right: w, bottom: h }, s.paper_rgb);
            }
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
            let hbmp = HBITMAP(GetCurrentObject(surf.dc, OBJ_BITMAP).0);
            let rows = GetDIBits(surf.dc, hbmp, 0, h as u32, Some(buf.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS);
            let _ = ReleaseDC(Some(hwnd), ref_dc);
            if rows == 0 {
                return None;
            }
            for px in buf.chunks_exact_mut(4) {
                px[3] = 0xff;
            }
            buf
        };
        let is_jpeg = format.eq_ignore_ascii_case("jpeg") || format.eq_ignore_ascii_case("jpg");
        let bytes = encode_bgra_image(w, h, &bgra, is_jpeg)?;
        let mime = if is_jpeg { "image/jpeg" } else { "image/png" };
        Some(format!("data:{mime};base64,{}", b64_encode(&bytes)))
    }

    pub fn translate_page(&self, target: &str) {
        let tl = crate::translate::valid_target(target).to_string();
        let mut st = self.handle.state.borrow_mut();
        st.tr_node_ids.clear();
        st.tr_batch_texts.clear();
        st.tr_batch_is_title = false;
        st.tr_queue.clear();
        st.tr_gen = st.tr_gen.wrapping_add(1);
        st.tr_tl = tl.clone();
        let raw_nodes = st.doc.borrow().collect_text_nodes();
        let mut nodes: Vec<(usize, u8, NodeId, String)> = {
            let lb = st.layout_bridge.borrow();
            let vp_top = st.scroll_y;
            let vp_bot = st.scroll_y + st.vh.max(1) as f32;
            raw_nodes
                .into_iter()
                .enumerate()
                .map(|(ord, (id, cur))| {
                    let orig = st.tr_orig.get(&id).cloned().unwrap_or(cur);
                    let bucket = lb
                        .node_rects
                        .get(&id)
                        .map(|r| {
                            if r.y + r.h >= vp_top && r.y <= vp_bot {
                                0u8
                            } else if r.y > vp_bot {
                                1u8
                            } else {
                                2u8
                            }
                        })
                        .unwrap_or(1u8);
                    (ord, bucket, id, orig)
                })
                .collect()
        };
        nodes.sort_by_key(|(ord, bucket, _, _)| (*bucket, *ord));
        let ordered: Vec<(NodeId, String)> = nodes.into_iter().map(|(_, _, id, s)| (id, s)).collect();

        let orig_title = st.tr_title_orig.clone().unwrap_or_else(|| st.doc.borrow().title());
        if !orig_title.is_empty() {
            st.tr_title_orig.get_or_insert_with(|| orig_title.clone());
            if let Some(cached) = st.tr_cache.get(&(tl.clone(), orig_title.clone())).cloned() {
                st.doc.borrow_mut().set_title(&cached);
                post(Ev::Title(st.tab_id, cached));
                st.tr_active = true;
            } else {
                st.tr_queue.push_back((Vec::new(), vec![orig_title], true));
            }
        }
        if ordered.is_empty() && st.tr_queue.is_empty() {
            return;
        }
        let tab_id = st.tab_id;
        let on = st.tr_active;
        post(Ev::TrReq(tab_id, json!({ "__madify_tr": true, "kind": "state", "on": on, "busy": true }).to_string()));
        st.enqueue_translate_nodes(ordered, &tl);
    }

    pub fn translate_restore(&self) {
        let mut st = self.handle.state.borrow_mut();
        let tab_id = st.tab_id;
        let orig = std::mem::take(&mut st.tr_orig);
        let orig_title = st.tr_title_orig.take();
        let changed = !orig.is_empty() || orig_title.is_some();
        st.tr_gen = st.tr_gen.wrapping_add(1);
        st.tr_node_ids.clear();
        st.tr_batch_texts.clear();
        st.tr_batch_is_title = false;
        st.tr_queue.clear();
        st.tr_tl.clear();
        if let Some(title) = orig_title {
            st.doc.borrow_mut().set_title(&title);
            post(Ev::Title(tab_id, title));
        }
        if !orig.is_empty() {
            let mut d = st.doc.borrow_mut();
            for (id, text) in orig {
                if let Some(crate::web::dom::NodeKind::Text(t)) = d.nodes.get_mut(id.0).map(|n| &mut n.kind) { *t = text; }
            }
            d.mutation_ver = d.mutation_ver.wrapping_add(1);
        }
        st.tr_active = false;
        if changed {
            st.relayout();
        }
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

    pub fn paper(&self, rgb: u32) {
        let mut st = self.handle.state.borrow_mut();
        if st.paper_rgb != rgb {
            st.paper_rgb = rgb;
            unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
        }
    }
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
        if st.hist_idx > 0 {
            let next = st.hist_idx - 1;
            st.navigate_history_index(next);
        }
    }

    pub fn forward(&self) {
        let mut st = self.handle.state.borrow_mut();
        if st.hist_idx + 1 < st.history.len() {
            let next = st.hist_idx + 1;
            st.navigate_history_index(next);
        }
    }

    pub fn reload(&self) {
        let mut st = self.handle.state.borrow_mut();
        let u = st.url.clone();
        if !u.is_empty() { st.start_http_nav(&u, false, false); }
    }

    pub fn stop(&self) {
        let tab_id = {
            let mut st = self.handle.state.borrow_mut();
            st.nav_seq += 1;
            st.pending_nav = None;
            st.pending_replace = false;
            st.tab_id
        };
        post(Ev::Loaded(tab_id, true, 0));
    }

    pub fn bounds(&self, r: RECT) {
        let w = (r.right - r.left).max(1);
        let h = (r.bottom - r.top).max(1);
        unsafe { let _ = MoveWindow(self.handle.hwnd, r.left, r.top, w, h, true); }
        let mut st = self.handle.state.borrow_mut();
        if st.vw != w || st.vh != h {
            st.vw = w;
            st.vh = h;
            if !st.suspended {
                st.relayout();
            }
        }
    }

    pub fn moved(&self) {}
    pub fn focus(&self) { unsafe { let _ = SetFocus(Some(self.handle.hwnd)); } }

    pub fn show(&mut self, on: bool) {
        if on && self.suspended {
            self.suspended = false;
            {
                let mut st = self.handle.state.borrow_mut();
                st.suspended = false;
                st.tab_visible = true;
                if st.images.is_empty() && !st.url.is_empty() {
                    let seq = st.nav_seq;
                    st.queue_doc_images(seq);
                }
                if !st.url.is_empty() {
                    st.relayout();
                }
                st.sync_media_bounds();
                for mp in st.media_players.values() {
                    if !mp.is_pip() {
                        mp.update_video();
                    }
                }
            }
            rearm_loop_timer(&self.env);
        } else {
            let mut st = self.handle.state.borrow_mut();
            st.tab_visible = on;
            st.sync_media_bounds();
            if on {
                for mp in st.media_players.values() {
                    if !mp.is_pip() {
                        mp.update_video();
                    }
                }
            }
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
            for mp in st.media_players.values() {
                mp.pause();
                if !mp.is_pip() {
                    mp.sync_bounds(0, 0, 1, 1, false);
                }
            }
            for s in st.media_states.borrow_mut().values_mut() {
                s.paused = true;
            }
            if st.last_audio_playing {
                st.last_audio_playing = false;
                post(Ev::Audio(st.tab_id, false));
            }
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
        let mut active_srcs: HashSet<String> = {
            let doc = st.doc.borrow();
            let mut set = HashSet::new();
            for id in doc.iter_elements(doc.root) {
                let Some(e) = doc.elem(id) else { continue };
                if e.tag == "img" {
                    if let Some(s) = e.get_attr("src") { set.insert(s.to_string()); }
                } else if e.tag == "video" {
                    if let Some(s) = e.get_attr("poster") { set.insert(s.to_string()); }
                }
            }
            set
        };
        for style in &st.layout_bridge.borrow().styles {
            if let BackgroundImage::Url(ref u) = style.background_image {
                if !u.is_empty() { active_srcs.insert(u.clone()); }
            }
        }
        st.images.retain(|k, _| active_srcs.contains(k));
        st.images.shrink_to_fit();
        if st.fonts.hfont_count() > 32 {
            st.fonts.clear_hfonts();
        }
    }

    pub fn toggle_inspector(&self) {
        let mut st = self.handle.state.borrow_mut();
        st.inspector_open = !st.inspector_open;
        st.sync_media_bounds();
        unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
    }
    pub fn mute(&self, on: bool) {
        let mut st = self.handle.state.borrow_mut();
        st.tab_muted = on;
        for mp in st.media_players.values() {
            mp.set_mute(on);
        }
        for s in st.media_states.borrow_mut().values_mut() {
            s.muted = on;
        }
        if on && st.last_audio_playing {
            st.last_audio_playing = false;
            post(Ev::Audio(st.tab_id, false));
        }
    }
    pub fn downloads(&self) {
        post(Ev::Cmd(crate::app::Cmd::Downloads));
    }
    pub fn clear_data(&self) {
        let st = self.handle.state.borrow();
        st.jar.clear();
        st.local_storage.clear();
        st.env.local_storage.clear();
    }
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
                        let p_media = st.paint_media_map();
                        let canvases_opt = st.doc.borrow().canvases.clone();
                        render_page_ext(&canvas, &root, &imgs, vw, vh, 0.0, sy, tw, th, None, &[], None, None, st.paper_rgb, &mut st.fonts, Some(&canvases_opt), Some(&p_media));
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
        let (bg, added, failed) = self.env.ext.sync(&want);
        for (id, _dir, on, gone) in &want {
            if *gone { post(Ev::Ext(ExtEv::Gone(id.clone()))); }
            else if added.contains(id) { post(Ev::Ext(ExtEv::Added(id.clone(), Ok(*on)))); }
        }
        for (id, msg) in failed {
            post(Ev::Ext(ExtEv::Added(id, Err(windows::core::Error::new(E_FAIL, msg)))));
        }
        let enabled = self.env.ext.ext_ids_enabled();
        let mut pending_side_effects = Vec::new();
        {
            let mut bg_map = self.env.bg_engines.borrow_mut();
            bg_map.retain(|id, _| bg.iter().any(|(bid, _)| bid == id));
            for (id, entries) in bg {
                if !bg_map.contains_key(&id) {
                    let (eng, out) = start_bg_worker(&self.env, &id, &entries, added.contains(&id));
                    pending_side_effects.push((id.clone(), out));
                    bg_map.insert(id, eng);
                }
            }
        }
        self.env.bg_ws_txs.borrow_mut().retain(|(eid, _), _| enabled.contains(eid));
        self.env.port_owners.borrow_mut().retain(|_, ((eid, _), _, _)| enabled.contains(eid));
        self.env.pending_async_replies.borrow_mut().retain(|_, (_, _, (eid, _), _)| enabled.contains(eid));
        self.env.host_rpc_waiters.borrow_mut().retain(|_, t| match t {
            JsTarget::Background(eid) | JsTarget::ContentScript(_, (eid, _)) => enabled.contains(eid),
            JsTarget::Page(_) => true,
        });
        PAGES.with(|map| {
            let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
            for p in pages {
                if let Ok(mut st) = p.try_borrow_mut() {
                    st.ext_worlds.retain(|(eid, _), _| enabled.contains(eid));
                    let before = st.sheets.len();
                    st.sheets.retain(|(owner, _)| !matches!(owner, Some((oid, _)) if oid != "__page__" && oid != "__madify__" && !enabled.contains(oid)));
                    if st.sheets.len() != before && !st.suspended {
                        st.relayout();
                    }
                }
            }
        });
        for (id, out) in pending_side_effects {
            flush_bg_outputs(&self.env, &id, out);
        }
        rearm_loop_timer(&self.env);
    }

    pub fn reload_ext(&self, id: String, dir: &Path, on: bool, quiet: bool) {
        match self.env.ext.reload_one(&id, dir, on) {
            Ok(_) => {
                self.env.bg_engines.borrow_mut().remove(&id);
                self.env.bg_ws_txs.borrow_mut().retain(|(eid, _), _| eid != &id);
                self.env.port_owners.borrow_mut().retain(|_, ((eid, _), _, _)| eid != &id);
                self.env.pending_async_replies.borrow_mut().retain(|_, (_, _, (eid, _), _)| eid != &id);
                PAGES.with(|map| {
                    let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                    for p in pages {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            st.ext_worlds.retain(|(eid, _), _| eid != &id);
                            let before = st.sheets.len();
                            st.sheets.retain(|(owner, _)| !matches!(owner, Some((oid, _)) if oid == &id));
                            if st.sheets.len() != before && !st.suspended {
                                st.relayout();
                            }
                        }
                    }
                });
                if on {
                    let entries = self.env.ext.bg_entry_scripts(&id);
                    if !entries.is_empty() {
                        let (eng, out) = start_bg_worker(&self.env, &id, &entries, false);
                        self.env.bg_engines.borrow_mut().insert(id.clone(), eng);
                        flush_bg_outputs(&self.env, &id, out);
                    }
                }
                rearm_loop_timer(&self.env);
                if !quiet { post(Ev::Ext(ExtEv::Reloaded(id, Ok(())))); }
            }
            Err(_) => { post(Ev::Ext(ExtEv::Reloaded(id, Err(windows::core::Error::from(E_FAIL))))); }
        }
    }

    pub fn arm_scripts(&self, _names: &[String]) {}

    pub fn measure(&self, wait: u32) {
        if wait == 0 {
            let st = self.handle.state.borrow();
            let dpi = unsafe { GetDpiForWindow(self.handle.hwnd) }.max(96) as f32;
            let raw_w = st.layout.as_ref().map_or(360.0, |b| st.total_w.max(b.rect.w));
            let w = (raw_w * 96.0 / dpi).ceil() as i32;
            let h = (st.total_h * 96.0 / dpi).ceil() as i32;
            post(Ev::Ext(ExtEv::Size(w.clamp(240, 800), h.clamp(80, 600))));
            return;
        }
        let mut st = self.handle.state.borrow_mut();
        let slot = st.next_measure_slot % TIMER_MEASURE_SLOTS;
        st.next_measure_slot = st.next_measure_slot.wrapping_add(1);
        let timer_id = TIMER_MEASURE_BASE + slot;
        unsafe { SetTimer(Some(self.handle.hwnd), timer_id, wait.clamp(16, 5_000), None); }
    }

    pub fn pip(&self, id: u64) {
        let (on, off) = self.handle.state.borrow_mut().toggle_pip_node(None);
        post(Ev::Pip(id, on, off));
    }

    pub fn reader(&self, dark: bool) {
        let mut st = self.handle.state.borrow_mut();
        st.quick_tip = None;
        if st.reader_overlay.take().is_some() {
            st.sync_media_bounds();
            unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
            return;
        }
        let Some(reader_html) = st.doc.borrow().extract_reader_html(dark) else { return };
        let doc = html::parse_html(&reader_html);
        let sheets: Vec<CssSheet> = doc.inline_styles().into_iter().map(|s| css::parse_css(&s)).collect();
        let z = st.zoom.max(0.25);
        let eff_vw = (st.vw.max(1) as f32) / z;
        let eff_vh = (st.vh.max(1) as f32) / z;
        let styles = css::compute_styles(&doc, &sheets, dark, eff_vw, eff_vh, None, None);
        let empty_imgs = HashMap::new();
        let (layout, total_h) = {
            let metrics = st.fonts.metrics();
            layout::build_layout(
                &doc,
                &styles,
                st.vw.max(1) as f32,
                st.vh.max(1) as f32,
                st.zoom,
                None,
                &metrics,
                &empty_imgs,
            )
        };
        let total_w = max_content_width(&layout);
        let paper_rgb = if dark { 0x16161a } else { 0xfaf9f6 };
        st.reader_overlay = Some(ReaderOverlay { doc, sheets, layout, total_w, total_h, scroll_y: 0.0, paper_rgb });
        st.sync_media_bounds();
        unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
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

fn word_at_point(root: &LayoutBox, vx: f32, vy: f32, scroll_x: f32, scroll_y: f32, vh: f32) -> Option<String> {
    fn walk(b: &LayoutBox, vx: f32, vy: f32, sx: f32, sy: f32, sticky_off: f32, vh: f32) -> Option<String> {
        let (eff_sx, eff_sy, next_sticky) = if b.style.position == css::Position::Fixed {
            (0.0, 0.0, 0.0)
        } else {
            (sx, sy, sticky_off + sticky_delta(b, sy))
        };
        let sr = RectF { x: b.rect.x - eff_sx, y: b.rect.y - eff_sy + next_sticky, w: b.rect.w, h: b.rect.h };
        if b.style.clips_overflow() && !sr.contains(vx, vy) {
            return None;
        }
        let child_sx = eff_sx + b.scroll_x;
        let child_sy = eff_sy + b.scroll_y;
        for ch in b.children.iter().rev() {
            if let Some(w) = walk(ch, vx, vy, child_sx, child_sy, next_sticky, vh) {
                return Some(w);
            }
        }
        if sr.contains(vx, vy) {
            if let BoxKind::TextRun { text, .. } = &b.kind {
                let chars: Vec<char> = text.chars().collect();
                if !chars.is_empty() && sr.w > 0.5 {
                    let frac = ((vx - sr.x) / sr.w).clamp(0.0, 0.9999);
                    let idx = (frac * chars.len() as f32) as usize;
                    let is_word = |c: char| c.is_alphanumeric() || c == '\'' || c == '-';
                    if idx < chars.len() && is_word(chars[idx]) {
                        let mut l = idx;
                        while l > 0 && is_word(chars[l - 1]) { l -= 1; }
                        let mut r = idx + 1;
                        while r < chars.len() && is_word(chars[r]) { r += 1; }
                        let word: String = chars[l..r].iter().collect();
                        let len = word.chars().count();
                        if (2..=64).contains(&len) {
                            return Some(word);
                        }
                    }
                }
            }
        }
        None
    }
    walk(root, vx, vy, scroll_x, scroll_y, 0.0, vh)
}

fn vk_to_key_code(vk: u16) -> (&'static str, &'static str) {
    match VIRTUAL_KEY(vk) {
        VK_RETURN => ("Enter", "Enter"),
        VK_ESCAPE => ("Escape", "Escape"),
        VK_BACK => ("Backspace", "Backspace"),
        VK_TAB => ("Tab", "Tab"),
        VK_SPACE => (" ", "Space"),
        VK_DELETE => ("Delete", "Delete"),
        VK_LEFT => ("ArrowLeft", "ArrowLeft"),
        VK_RIGHT => ("ArrowRight", "ArrowRight"),
        VK_UP => ("ArrowUp", "ArrowUp"),
        VK_DOWN => ("ArrowDown", "ArrowDown"),
        VK_HOME => ("Home", "Home"),
        VK_END => ("End", "End"),
        VK_PRIOR => ("PageUp", "PageUp"),
        VK_NEXT => ("PageDown", "PageDown"),
        VK_SHIFT => ("Shift", "ShiftLeft"),
        VK_CONTROL => ("Control", "ControlLeft"),
        _ => match vk {
            0x41..=0x5A => {
                const KEYS: [&str; 26] = ["a","b","c","d","e","f","g","h","i","j","k","l","m","n","o","p","q","r","s","t","u","v","w","x","y","z"];
                const CODES: [&str; 26] = ["KeyA","KeyB","KeyC","KeyD","KeyE","KeyF","KeyG","KeyH","KeyI","KeyJ","KeyK","KeyL","KeyM","KeyN","KeyO","KeyP","KeyQ","KeyR","KeyS","KeyT","KeyU","KeyV","KeyW","KeyX","KeyY","KeyZ"];
                let i = (vk - 0x41) as usize;
                (KEYS[i], CODES[i])
            }
            0x30..=0x39 => {
                const DIGITS: [&str; 10] = ["0","1","2","3","4","5","6","7","8","9"];
                const CODES: [&str; 10] = ["Digit0","Digit1","Digit2","Digit3","Digit4","Digit5","Digit6","Digit7","Digit8","Digit9"];
                let i = (vk - 0x30) as usize;
                (DIGITS[i], CODES[i])
            }
            _ => ("Unidentified", "Unidentified"),
        },
    }
}

pub unsafe extern "system" fn engine_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let key = hwnd.0 as isize;
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let state = PAGES.with(|m| m.borrow().get(&key).cloned());
            if let Some(st_rc) = state {
                if let Ok(mut st) = st_rc.try_borrow_mut() {
                    let (w, h) = (st.vw.max(1), st.vh.max(1));
                    let surf = Surface::new(dc, w, h);
                    let canvas = Canvas::new(surf.dc);
                    let p_media = st.paint_media_map();
                    let s = &mut *st;
                    if let Some(ov) = s.reader_overlay.as_ref() {
                        let empty_imgs = HashMap::new();
                        render_page_ext(&canvas, &ov.layout, &empty_imgs, w, h, 0.0, ov.scroll_y, ov.total_w, ov.total_h, None, &[], None, None, ov.paper_rgb, &mut s.fonts, None, None);
                    } else if let Some(root) = s.layout.as_ref() {
                        let (sx, sy, tw, th, sel, paper) = (s.scroll_x, s.scroll_y, s.total_w, s.total_h, s.selection, s.paper_rgb);
                        let fmatches: Vec<(RectF, bool)> = s
                            .find_matches
                            .iter()
                            .enumerate()
                            .map(|(i, &r)| (r, i == s.find_idx))
                            .collect();
                        let fbar = s.find_open.then(|| FindOverlay {
                            query: &s.find_query,
                            active_idx: s.find_idx,
                            total: s.find_matches.len(),
                        });
                        let qtip = s.quick_tip.as_ref().map(|q| QuickTip {
                            x: q.x,
                            y: q.y,
                            text: &q.text,
                            src_lang: &q.src_lang,
                            dst_lang: &q.dst_lang,
                            phonetic: &q.phonetic,
                            dict: &q.dict,
                            dark: s.dark,
                            error: q.error,
                        });
                        let doc_ref = s.doc.borrow();
                        render_page_ext(&canvas, root, &s.images, w, h, sx, sy, tw, th, sel, &fmatches, fbar.as_ref(), qtip.as_ref(), paper, &mut s.fonts, Some(&doc_ref.canvases), Some(&p_media));
                    } else {
                        canvas.fill(&RECT { left: 0, top: 0, right: w, bottom: h }, s.paper_rgb);
                    }
                    if s.inspector_open {
                        let console_rows: Vec<(u8, String)> = s
                            .js
                            .ctx
                            .logs
                            .iter()
                            .map(|line| {
                                let lvl = if line.starts_with("[error]")
                                    || line.starts_with("Error")
                                    || line.starts_with("TypeError")
                                    || line.starts_with("ReferenceError")
                                    || line.starts_with("SyntaxError")
                                {
                                    2u8
                                } else if line.starts_with("[warn]") {
                                    1u8
                                } else {
                                    0u8
                                };
                                (lvl, line.clone())
                            })
                            .collect();
                        let doc_nodes = s.doc.borrow().nodes.len();
                        let dom_summary = format!("DOM: {} nodes | {} CSS | {}", doc_nodes, s.sheets.len(), s.url);
                        let net_rows: Vec<(u16, String, usize)> = s.net_log.iter().cloned().collect();
                        let insp = InspectorOverlay {
                            console: &console_rows,
                            dom_summary: &dom_summary,
                            network: &net_rows,
                            repl_input: &s.inspector_repl,
                            dark: s.dark,
                            height: 220,
                        };
                        render_inspector_overlay(&canvas, &insp, w, h, &mut s.fonts);
                    }
                    surf.copy_to(dc, 0, 0);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        WM_TIMER => {
            if (TIMER_MEASURE_BASE..TIMER_MEASURE_BASE + TIMER_MEASURE_SLOTS).contains(&wp.0) {
                let _ = KillTimer(Some(hwnd), wp.0);
                if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                    if let Ok(st) = st_rc.try_borrow() {
                        let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                        let raw_w = st.layout.as_ref().map_or(360.0, |b| st.total_w.max(b.rect.w));
                        let w = (raw_w * 96.0 / dpi).ceil() as i32;
                        let h = (st.total_h * 96.0 / dpi).ceil() as i32;
                        post(Ev::Ext(ExtEv::Size(w.clamp(240, 800), h.clamp(80, 600))));
                    }
                }
                return LRESULT(0);
            }
        }
        WM_CONTEXTMENU => {
            let mut screen_pt = POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 };
            if lp.0 == -1 {
                let _ = GetCursorPos(&mut screen_pt);
            }
            let mut client_pt = screen_pt;
            let _ = ScreenToClient(hwnd, &mut client_pt);
            let ctx_info = PAGES.with(|m| m.borrow().get(&key).cloned()).and_then(|st_rc| {
                let st = st_rc.borrow();
                if st.reader_overlay.is_some() {
                    return None;
                }
                let hit = st.layout.as_ref().and_then(|r| {
                    hit_test(r, client_pt.x as f32, client_pt.y as f32, st.scroll_x, st.scroll_y, st.vh.max(1) as f32)
                });
                let base_str = st.base_url_override.as_deref().unwrap_or(&st.url);
                let base = ParsedUrl::parse(base_str);
                let link_url = hit.as_ref().and_then(|h| h.link_href.as_ref()).and_then(|href| base.as_ref().and_then(|b| b.resolve(href))).map(|u| u.raw);
                let img_url = hit.as_ref().and_then(|h| h.image_src.as_ref()).and_then(|src| base.as_ref().and_then(|b| b.resolve(src))).map(|u| u.raw);
                let sel_text = st.selection.and_then(|(a, b)| st.layout.as_ref().map(|r| extract_selected_text(r, a, b))).filter(|s| !s.trim().is_empty());
                let ext_items = if st.private {
                    Vec::new()
                } else {
                    st.env.ext.context_menus_for(sel_text.is_some(), link_url.is_some(), img_url.is_some(), &st.url)
                };
                Some((st_rc.clone(), st.tab_id, st.url.clone(), st.hist_idx > 0, st.hist_idx + 1 < st.history.len(), link_url, img_url, sel_text, ext_items))
            });
            let Some((st_rc, tab_id, page_url, can_back, can_fwd, link_url, img_url, sel_text, ext_items)) = ctx_info else {
                return LRESULT(0);
            };
            let Ok(menu) = CreatePopupMenu() else { return LRESULT(0) };
            let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
            let t_back = wide(crate::lang::tr("Kembali"));
            let t_fwd = wide(crate::lang::tr("Maju"));
            let t_reload = wide(crate::lang::tr("Muat ulang"));
            let t_copy = wide(crate::lang::tr("Salin"));
            let t_open_link = wide(crate::lang::tr("Buka tautan di tab baru"));
            let t_save_link = wide(crate::lang::tr("Simpan tautan sebagai..."));
            let t_save_img = wide(crate::lang::tr("Simpan gambar sebagai..."));
            let t_view_src = wide(crate::lang::tr("Lihat sumber halaman"));
            let t_inspect = wide(crate::lang::tr("Inspeksi"));
            let _ = AppendMenuW(menu, if can_back { MF_STRING } else { MF_STRING | MF_GRAYED }, 1, PCWSTR(t_back.as_ptr()));
            let _ = AppendMenuW(menu, if can_fwd { MF_STRING } else { MF_STRING | MF_GRAYED }, 2, PCWSTR(t_fwd.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, 3, PCWSTR(t_reload.as_ptr()));
            if sel_text.is_some() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, 4, PCWSTR(t_copy.as_ptr()));
            }
            if link_url.is_some() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, 5, PCWSTR(t_open_link.as_ptr()));
                let _ = AppendMenuW(menu, MF_STRING, 6, PCWSTR(t_save_link.as_ptr()));
            }
            if img_url.is_some() {
                let _ = AppendMenuW(menu, MF_STRING, 7, PCWSTR(t_save_img.as_ptr()));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, 8, PCWSTR(t_view_src.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, 9, PCWSTR(t_inspect.as_ptr()));
            let mut ext_titles: Vec<Vec<u16>> = Vec::new();
            if !ext_items.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                for (i, (_, _, title)) in ext_items.iter().enumerate() {
                    ext_titles.push(wide(title));
                    let _ = AppendMenuW(menu, MF_STRING, 100 + i, PCWSTR(ext_titles[i].as_ptr()));
                }
            }
            let cmd = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY, screen_pt.x, screen_pt.y, None, hwnd, None).0 as usize;
            let _ = DestroyMenu(menu);
            match cmd {
                1 => {
                    let mut st = st_rc.borrow_mut();
                    if st.hist_idx > 0 {
                        let next = st.hist_idx - 1;
                        st.navigate_history_index(next);
                    }
                }
                2 => {
                    let mut st = st_rc.borrow_mut();
                    if st.hist_idx + 1 < st.history.len() {
                        let next = st.hist_idx + 1;
                        st.navigate_history_index(next);
                    }
                }
                3 => {
                    let mut st = st_rc.borrow_mut();
                    let u = st.url.clone();
                    if !u.is_empty() { st.start_http_nav(&u, false, false); }
                }
                4 => {
                    if let Some(txt) = sel_text { crate::clip_set_text(hwnd, &txt); }
                }
                5 => {
                    if let Some(u) = link_url { post(Ev::OpenTab(tab_id, u)); }
                }
                6 => {
                    if let Some(u) = link_url {
                        let jar = st_rc.borrow().jar.clone();
                        start_download(tab_id, &u, None, Some(jar), Some(page_url));
                    }
                }
                7 => {
                    if let Some(u) = img_url {
                        let jar = st_rc.borrow().jar.clone();
                        start_download(tab_id, &u, None, Some(jar), Some(page_url));
                    }
                }
                8 => {
                    let src = {
                        let st = st_rc.borrow();
                        let d = st.doc.borrow();
                        d.outer_html(d.root)
                    };
                    let data_url = format!("data:text/plain;charset=utf-8,{}", encode_form_component(&src));
                    post(Ev::OpenTab(tab_id, data_url));
                }
                9 => {
                    if let Ok(mut st) = st_rc.try_borrow_mut() {
                        st.inspector_open = !st.inspector_open;
                        st.sync_media_bounds();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                id if id >= 100 && id - 100 < ext_items.len() => {
                    let (ext_id, menu_id, _) = ext_items[id - 100].clone();
                    let mut info = json!({ "pageUrl": page_url, "editable": false });
                    if let Some(ref s) = sel_text { info["selectionText"] = json!(s); }
                    if let Some(ref u) = link_url { info["linkUrl"] = json!(u); }
                    if let Some(ref u) = img_url {
                        info["srcUrl"] = json!(u);
                        info["mediaType"] = json!("image");
                    }
                    dispatch_context_menu_click(&ext_id, &menu_id, tab_id, info);
                }
                _ => {}
            }
            return LRESULT(0);
        }
        WM_SIZE => {
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let env_opt = {
                    if let Ok(mut st) = st_rc.try_borrow_mut() {
                        let nw = (r.right - r.left).max(1);
                        let nh = (r.bottom - r.top).max(1);
                        if nw != st.vw || nh != st.vh {
                            st.vw = nw;
                            st.vh = nh;
                            if !st.suspended {
                                st.relayout();
                                st.js.dispatch_window_event("resize");
                                st.flush_observers_and_outputs();
                            }
                            Some(st.env.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some(env) = env_opt {
                    rearm_loop_timer(&env);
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
                if let Ok(mut st) = st_rc.try_borrow_mut() {
                    st.last_mouse = (x as i32, y as i32);
                    let py = y + st.scroll_y;
                    if st.sb_drag {
                        let vh = st.vh.max(1) as f32;
                        let thumb_h = (vh * vh / st.total_h.max(vh)).max(24.0);
                        let track = (vh - thumb_h).max(1.0);
                        let frac = ((y - st.sb_drag_off) / track).clamp(0.0, 1.0);
                        st.scroll_y = frac * (st.total_h - vh).max(0.0);
                        st.on_root_scroll_changed();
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
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                if let Ok(mut st) = st_rc.try_borrow_mut() {
                    let changed = st.hovered.take().is_some() | st.active.take().is_some();
                    if changed { st.relayout(); }
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONDBLCLK => {
            let x = lp.0 as i16 as f32;
            let y = (lp.0 >> 16) as i16 as f32;
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                if let Ok(mut st) = st_rc.try_borrow_mut() {
                    if st.tab_id != POP_ID && st.quick_on && st.reader_overlay.is_none() {
                        if let Some(word) = st.layout.as_ref().and_then(|r| word_at_point(r, x, y, st.scroll_x, st.scroll_y, st.vh.max(1) as f32)) {
                            st.quick_rid = st.quick_rid.wrapping_add(1);
                            let rid = st.quick_rid;
                            let tab_id = st.tab_id;
                            st.quick_pos = (x as i32, y as i32);
                            let tl = TR_CFG.with(|c| crate::translate::valid_target(&c.borrow().0).to_string());
                            let req = json!({ "__madify_tr": true, "kind": "quick", "rid": rid, "tl": tl, "text": word, "auto": true }).to_string();
                            post_cross(CrossEv::TrReq(tab_id, req));
                        }
                    }
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let _ = SetFocus(Some(hwnd));
            SetCapture(hwnd);
            let x = lp.0 as i16 as f32;
            let y = (lp.0 >> 16) as i16 as f32;
            let env_opt = if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let Ok(mut st) = st_rc.try_borrow_mut() else { return LRESULT(0) };
                let env_c = st.env.clone();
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
                    st.active = Some(h.node);
                    if let Some(ext_id) = crate::crx::store_id(&st.url) {
                        if closest_store_install_button(&st.doc.borrow(), h.node) {
                            let _ = ReleaseCapture();
                            post(Ev::InstallCrx(ext_id.to_string()));
                            return LRESULT(0);
                        }
                    }
                    let label_target = {
                        let d = st.doc.borrow();
                        let direct_ctrl = h.is_input || h.is_select || h.is_checkbox || h.is_button || h.link_href.is_some();
                        if !direct_ctrl {
                            d.closest_tag(h.node, "label").and_then(|lid| {
                                if let Some(fid) = d.get_attr(lid, "for").filter(|s| !s.is_empty()) {
                                    d.get_element_by_id(fid)
                                } else {
                                    d.iter_elements(lid).into_iter().find(|&cid| {
                                        d.elem(cid).is_some_and(|e| matches!(e.tag.as_str(), "input" | "textarea" | "select" | "button"))
                                    })
                                }
                            })
                        } else {
                            None
                        }
                    };
                    let (eff_node, is_input, is_select, is_checkbox, is_button) = if let Some(target) = label_target {
                        let d = st.doc.borrow();
                        if let Some(e) = d.elem(target) {
                            let it = e.get_attr("type").unwrap_or("").to_ascii_lowercase();
                            let chk = e.tag == "input" && matches!(it.as_str(), "checkbox" | "radio");
                            let btn = e.tag == "button" || (e.tag == "input" && matches!(it.as_str(), "submit" | "button" | "reset"));
                            let sel = e.tag == "select";
                            let inp = (e.tag == "textarea") || (e.tag == "input" && !chk && !btn && it != "hidden");
                            (target, inp, sel, chk, btn)
                        } else {
                            (h.node, h.is_input, h.is_select, h.is_checkbox, h.is_button)
                        }
                    } else {
                        (h.node, h.is_input, h.is_select, h.is_checkbox, h.is_button)
                    };
                    let ctrl_disabled = is_control_disabled(&st.doc.borrow(), eff_node);
                    if is_input {
                        if !ctrl_disabled {
                            st.focused = Some(eff_node);
                        }
                        st.relayout();
                    } else if is_select {
                        if !ctrl_disabled {
                            st.focused = Some(eff_node);
                            {
                                let mut d = st.doc.borrow_mut();
                                let opts: Vec<(NodeId, String)> = d
                                    .iter_elements(eff_node)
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
                                                || d.elem(eff_node).is_some_and(|se| !se.value.is_empty() && se.value == *val)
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
                                    if let Some(se) = d.elem_mut(eff_node) {
                                        se.value = next_val;
                                    }
                                }
                            }
                            st.js.dispatch_event(eff_node, "change");
                            st.js.dispatch_event(eff_node, "input");
                            st.flush_js_all();
                        }
                        st.relayout();
                    } else if is_checkbox {
                        if !ctrl_disabled {
                            st.focused = Some(eff_node);
                            {
                                let mut d = st.doc.borrow_mut();
                                let input_type = d.get_attr(eff_node, "type").unwrap_or("").to_ascii_lowercase();
                                if input_type == "radio" {
                                    let name = d.get_attr(eff_node, "name").unwrap_or("").to_string();
                                    if !name.is_empty() {
                                        let scope = d.closest_tag(eff_node, "form").unwrap_or(d.root);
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
                                            if let Some(e) = d.elem_mut(pid) { e.checked = pid == eff_node; }
                                        }
                                    } else if let Some(e) = d.elem_mut(eff_node) {
                                        e.checked = true;
                                    }
                                } else if let Some(e) = d.elem_mut(eff_node) {
                                    e.checked = !e.checked;
                                }
                            }
                            st.js.dispatch_event(eff_node, "change");
                            st.flush_js_all();
                        }
                        st.relayout();
                    } else if is_button {
                        if !ctrl_disabled {
                            st.focused = Some(eff_node);
                            st.js.dispatch_event(eff_node, "click");
                            let prevented = st.js.was_prevented();
                            st.flush_js_all();
                            let (btn_type, form) = {
                                let d = st.doc.borrow();
                                let bt = d.get_attr(eff_node, "type").unwrap_or("").to_ascii_lowercase();
                                let f = if prevented { None } else { d.closest_tag(eff_node, "form") };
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
                                st.submit_form(form, Some(eff_node));
                            } else {
                                st.relayout();
                            }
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
                                let dl_attr = h
                                    .link_node
                                    .and_then(|ln| st.doc.borrow().get_attr(ln, "download").map(String::from));
                                if let Some(suggested_raw) = dl_attr {
                                    let suggested = (!suggested_raw.is_empty()).then_some(suggested_raw.as_str());
                                    if resolved.raw.starts_with("blob:") {
                                        if let Some((bytes, _)) = st.js.resolve_blob_url(&resolved.raw) {
                                            let op = DlOp::start_bytes(&resolved.raw, suggested, bytes);
                                            post(Ev::Download(st.tab_id, 1));
                                            post(Ev::DlNew(st.tab_id, op));
                                        }
                                    } else {
                                        let ref_opt = (!st.url.is_empty()).then(|| st.url.clone());
                                        start_download(st.tab_id, &resolved.raw, suggested, Some(st.jar.clone()), ref_opt);
                                    }
                                } else {
                                    let target_blank = h
                                        .link_node
                                        .and_then(|ln| st.doc.borrow().get_attr(ln, "target").map(String::from))
                                        .is_some_and(|t| t == "_blank");
                                    if target_blank { post(Ev::OpenTab(st.tab_id, resolved.raw)); }
                                    else { st.navigate_opt(&resolved.raw, true, false); }
                                }
                            }
                        } else {
                            st.relayout();
                        }
                    } else {
                        let media_info = st.doc.borrow().elem(h.node).and_then(|e| {
                            if e.tag == "video" || e.tag == "audio" {
                                Some((e.tag == "video", e.get_attr("controls").is_some()))
                            } else {
                                None
                            }
                        });
                        if let Some((is_video, has_controls)) = media_info {
                            st.focused = None;
                            st.js.dispatch_event(h.node, "click");
                            let prevented = st.js.was_prevented();
                            st.flush_js_all();
                            if !prevented {
                                let bw = h.box_rect.w.round().max(1.0) as i32;
                                let bh = h.box_rect.h.round().max(1.0) as i32;
                                let rx = x - h.box_rect.x;
                                let ry = y - h.box_rect.y;
                                let bar_h = if is_video { 34.min(bh / 2).max(24) } else { bh };
                                if is_video && has_controls && bh >= 36 && bw >= 80 && ry >= (bh - bar_h) as f32 {
                                    let right_icons_w = if bw >= 180 { 52 } else { 28 };
                                    let time_w = if bw >= 260 { 84 } else { 0 };
                                    let track_l = 36.0;
                                    let track_r = (bw - right_icons_w - time_w - 8).max(36 + 16) as f32;
                                    if rx < 36.0 {
                                        st.start_or_toggle_media(h.node, None, true);
                                    } else if bw >= 180 && rx >= (bw - 28) as f32 {
                                        if st.fullscreen_node == Some(h.node) {
                                            st.fullscreen_node = None;
                                            post(Ev::PageFullscreen(st.tab_id, false));
                                        } else {
                                            st.fullscreen_node = Some(h.node);
                                            post(Ev::PageFullscreen(st.tab_id, true));
                                        }
                                    } else if rx >= (bw - right_icons_w) as f32 {
                                        let next_mute = {
                                            let mut ms = st.media_states.borrow_mut();
                                            let entry = ms.entry(h.node).or_default();
                                            entry.muted = !entry.muted;
                                            entry.muted
                                        };
                                        if let Some(mp) = st.media_players.get(&h.node) {
                                            mp.set_mute(next_mute || st.tab_muted);
                                        }
                                        st.js.dispatch_media_event(h.node, "volumechange");
                                        st.update_audio_indicator();
                                        let _ = InvalidateRect(Some(hwnd), None, false);
                                    } else if rx >= track_l && rx <= track_r {
                                        let dur = st.media_states.borrow().get(&h.node).map_or(0.0, |s| s.duration);
                                        if dur > 0.0 {
                                            let target_t = (((rx - track_l) / (track_r - track_l).max(1.0)).clamp(0.0, 1.0) as f64) * dur;
                                            if let Some(mp) = st.media_players.get(&h.node) { mp.seek(target_t); }
                                            if let Some(s) = st.media_states.borrow_mut().get_mut(&h.node) { s.current_time = target_t; }
                                            st.js.dispatch_media_event(h.node, "timeupdate");
                                            let _ = InvalidateRect(Some(hwnd), None, false);
                                        }
                                    }
                                } else if !is_video {
                                    let time_w = if bw >= 200 { 80 } else { 0 };
                                    let track_l = 38.0;
                                    let track_r = (bw - 34 - time_w).max(38 + 12) as f32;
                                    if rx < 38.0 {
                                        st.start_or_toggle_media(h.node, None, true);
                                    } else if rx >= (bw - 32) as f32 {
                                        let next_mute = {
                                            let mut ms = st.media_states.borrow_mut();
                                            let entry = ms.entry(h.node).or_default();
                                            entry.muted = !entry.muted;
                                            entry.muted
                                        };
                                        if let Some(mp) = st.media_players.get(&h.node) {
                                            mp.set_mute(next_mute || st.tab_muted);
                                        }
                                        st.js.dispatch_media_event(h.node, "volumechange");
                                        st.update_audio_indicator();
                                        let _ = InvalidateRect(Some(hwnd), None, false);
                                    } else if bw >= 80 && rx >= track_l && rx <= track_r {
                                        let dur = st.media_states.borrow().get(&h.node).map_or(0.0, |s| s.duration);
                                        if dur > 0.0 {
                                            let target_t = (((rx - track_l) / (track_r - track_l).max(1.0)).clamp(0.0, 1.0) as f64) * dur;
                                            if let Some(mp) = st.media_players.get(&h.node) { mp.seek(target_t); }
                                            if let Some(s) = st.media_states.borrow_mut().get_mut(&h.node) { s.current_time = target_t; }
                                            st.js.dispatch_media_event(h.node, "timeupdate");
                                            let _ = InvalidateRect(Some(hwnd), None, false);
                                        }
                                    } else {
                                        st.start_or_toggle_media(h.node, None, true);
                                    }
                                } else {
                                    st.start_or_toggle_media(h.node, None, true);
                                }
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
                Some(env_c)
            } else {
                None
            };
            if let Some(env) = env_opt {
                rearm_loop_timer(&env);
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                if let Ok(mut st) = st_rc.try_borrow_mut() {
                st.sb_drag = false;
                st.drag_start = None;
                if st.active.take().is_some() {
                    st.relayout();
                }
                if let Some((a, b)) = st.selection {
                    if (a - b).abs() < 6.0 {
                        st.selection = None;
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    } else if st.tab_id != POP_ID && st.quick_on {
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
                    let next = st.hist_idx - 1;
                    st.navigate_history_index(next);
                } else if btn == 2 && st.hist_idx + 1 < st.history.len() {
                    let next = st.hist_idx + 1;
                    st.navigate_history_index(next);
                }
            }
            return LRESULT(1);
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as i16 as f32;
            let mut pt = POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 };
            let _ = ScreenToClient(hwnd, &mut pt);
            let (x, y) = (pt.x as f32, pt.y as f32);
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let Ok(mut st) = st_rc.try_borrow_mut() else { return LRESULT(0) };
                st.quick_tip = None;
                let vh = st.vh.max(1) as f32;
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                if let Some(ov) = st.reader_overlay.as_mut() {
                    let max_scroll = (ov.total_h - vh).max(0.0);
                    ov.scroll_y = (ov.scroll_y - delta * 0.65).clamp(0.0, max_scroll);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                } else if ctrl {
                    let step = if delta > 0.0 { 0.1f32 } else { -0.1f32 };
                    st.zoom = (st.zoom + step).clamp(0.4, 3.0);
                    st.relayout();
                } else {
                    let z = st.zoom.max(0.25);
                    let mut consumed = false;
                    if let Some(root) = st.layout.as_ref() {
                        if let Some((nid, max_sx, max_sy, cur_sx, cur_sy)) = find_scrollable_at(root, x, y, st.scroll_x, st.scroll_y, vh) {
                            if shift && max_sx > 0.5 {
                                let next_sx = (cur_sx - delta * 0.65).clamp(0.0, max_sx);
                                if (next_sx - cur_sx).abs() > 0.1 {
                                    st.box_scrolls.insert(nid, (next_sx / z, cur_sy / z));
                                    consumed = true;
                                }
                            } else if !shift && max_sy > 0.5 {
                                let next_sy = (cur_sy - delta * 0.65).clamp(0.0, max_sy);
                                if (next_sy - cur_sy).abs() > 0.1 {
                                    st.box_scrolls.insert(nid, (cur_sx / z, next_sy / z));
                                    consumed = true;
                                }
                            }
                        }
                    }
                    if consumed {
                        st.relayout();
                    } else if shift {
                        let max_sx = (st.total_w - st.vw.max(1) as f32).max(0.0);
                        st.scroll_x = (st.scroll_x - delta * 0.65).clamp(0.0, max_sx);
                        st.on_root_scroll_changed();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    } else {
                        let max_scroll = (st.total_h - vh).max(0.0);
                        st.scroll_y = (st.scroll_y - delta * 0.65).clamp(0.0, max_scroll);
                        st.on_root_scroll_changed();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_SYSCHAR => return LRESULT(0),
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u16;
            if VIRTUAL_KEY(vk) == VK_ESCAPE {
                if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                    if let Ok(mut st) = st_rc.try_borrow_mut() {
                        if st.fullscreen_node.take().is_some() {
                            post(Ev::PageFullscreen(st.tab_id, false));
                            return LRESULT(0);
                        }
                        if st.reader_overlay.take().is_some() {
                            st.sync_media_bounds();
                            let _ = InvalidateRect(Some(hwnd), None, false);
                            return LRESULT(0);
                        }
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
                        if st.inspector_open {
                            st.inspector_open = false;
                            st.sync_media_bounds();
                            let _ = InvalidateRect(Some(hwnd), None, false);
                            return LRESULT(0);
                        }
                    }
                }
            }
            if let Some(cmd) = key_to_cmd(vk) { post(Ev::Cmd(cmd)); return LRESULT(0); }
            let env_opt = if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let Ok(mut st) = st_rc.try_borrow_mut() else { return LRESULT(0) };
                let env_c = st.env.clone();
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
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
                if st.inspector_open && !st.find_open && st.focused.is_none() {
                    match VIRTUAL_KEY(vk) {
                        VK_BACK => {
                            st.inspector_repl.pop();
                            let _ = InvalidateRect(Some(hwnd), None, false);
                            return LRESULT(0);
                        }
                        VK_RETURN => {
                            let expr = std::mem::take(&mut st.inspector_repl);
                            if !expr.trim().is_empty() {
                                st.js.ctx.logs.push(format!("> {expr}"));
                                match st.js.eval(&expr) {
                                    Ok(v) => st.js.ctx.logs.push(v.to_str_val()),
                                    Err(e) => st.js.ctx.logs.push(format!("[error] {e}")),
                                }
                                st.flush_js_all();
                                st.relayout();
                            }
                            let _ = InvalidateRect(Some(hwnd), None, false);
                            drop(st);
                            rearm_loop_timer(&env_c);
                            return LRESULT(0);
                        }
                        VK_SPACE => return LRESULT(0),
                        _ => {}
                    }
                }
                if ctrl && VIRTUAL_KEY(vk) == VK_A {
                    if st.focused.is_none() {
                        st.selection = Some((0.0, st.total_h.max(1.0)));
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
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
                        let editable = {
                            let d = st.doc.borrow();
                            d.elem(fid).is_some_and(|e| {
                                let it = e.get_attr("type").unwrap_or("").to_ascii_lowercase();
                                (e.tag == "textarea" || (e.tag == "input" && !matches!(it.as_str(), "checkbox" | "radio" | "submit" | "button" | "reset" | "hidden")))
                                    && !is_control_disabled(&d, fid)
                                    && !is_control_readonly(&d, fid)
                            })
                        };
                        if editable {
                            let pasted = crate::clip_text(hwnd);
                            let mut d = st.doc.borrow_mut();
                            let max_len = control_maxlength(&d, fid);
                            if let Some(e) = d.elem_mut(fid) {
                                if let Some(limit) = max_len {
                                    let avail = limit.saturating_sub(e.value.chars().count());
                                    e.value.extend(pasted.chars().take(avail));
                                } else {
                                    e.value.push_str(&pasted);
                                }
                            }
                            drop(d);
                            st.js.dispatch_event(fid, "input");
                            st.flush_js_all();
                            st.relayout();
                        }
                    }
                    drop(st);
                    rearm_loop_timer(&env_c);
                    return LRESULT(0);
                }
                if VIRTUAL_KEY(vk) == VK_TAB && !ctrl {
                    let focusables: Vec<NodeId> = {
                        let d = st.doc.borrow();
                        d.iter_elements(d.root)
                            .into_iter()
                            .filter(|&id| is_focusable_element(&d, id))
                            .collect()
                    };
                    if !focusables.is_empty() {
                        let prev = st.focused;
                        let next_node = match prev.and_then(|f| focusables.iter().position(|&id| id == f)) {
                            Some(idx) if shift => focusables[(idx + focusables.len() - 1) % focusables.len()],
                            Some(idx) => focusables[(idx + 1) % focusables.len()],
                            None if shift => *focusables.last().unwrap(),
                            None => focusables[0],
                        };
                        if let Some(old) = prev {
                            if old != next_node {
                                st.js.dispatch_event(old, "blur");
                            }
                        }
                        st.focused = Some(next_node);
                        st.js.dispatch_event(next_node, "focus");
                        st.flush_js_all();
                        let rect_opt = st.layout_bridge.borrow().node_rects.get(&next_node).copied();
                        if let Some(r) = rect_opt {
                            let vh = st.vh.max(1) as f32;
                            let max_sy = (st.total_h - vh).max(0.0);
                            if r.y < st.scroll_y || r.y + r.h > st.scroll_y + vh {
                                st.scroll_y = r.y.clamp(0.0, max_sy);
                                st.on_root_scroll_changed();
                            }
                        }
                        st.relayout();
                    }
                    drop(st);
                    rearm_loop_timer(&env_c);
                    return LRESULT(0);
                }
                let vh = st.vh.max(1) as f32;
                if let Some(ov) = st.reader_overlay.as_mut() {
                    let max_s = (ov.total_h - vh).max(0.0);
                    match VIRTUAL_KEY(vk) {
                        VK_DOWN => { ov.scroll_y = (ov.scroll_y + 48.0).clamp(0.0, max_s); let _ = InvalidateRect(Some(hwnd), None, false); return LRESULT(0); }
                        VK_UP => { ov.scroll_y = (ov.scroll_y - 48.0).max(0.0); let _ = InvalidateRect(Some(hwnd), None, false); return LRESULT(0); }
                        VK_NEXT | VK_SPACE => { ov.scroll_y = (ov.scroll_y + vh * 0.85).clamp(0.0, max_s); let _ = InvalidateRect(Some(hwnd), None, false); return LRESULT(0); }
                        VK_PRIOR => { ov.scroll_y = (ov.scroll_y - vh * 0.85).max(0.0); let _ = InvalidateRect(Some(hwnd), None, false); return LRESULT(0); }
                        _ => {}
                    }
                }
                let alt = msg == WM_SYSKEYDOWN;
                let target = st.focused.unwrap_or_else(|| {
                    let d = st.doc.borrow();
                    d.body().unwrap_or(d.root)
                });
                let (kname, kcode) = vk_to_key_code(vk);
                st.js.dispatch_keyboard_event(target, "keydown", kname, kcode, ctrl, shift, alt);
                st.flush_js_all();
                match VIRTUAL_KEY(vk) {
                    VK_BACK => {
                        if let Some(fid) = st.focused {
                            let editable = {
                                let d = st.doc.borrow();
                                d.elem(fid).is_some_and(|e| {
                                    let it = e.get_attr("type").unwrap_or("").to_ascii_lowercase();
                                    (e.tag == "textarea" || (e.tag == "input" && !matches!(it.as_str(), "checkbox" | "radio" | "submit" | "button" | "reset" | "hidden")))
                                        && !is_control_disabled(&d, fid)
                                        && !is_control_readonly(&d, fid)
                                })
                            };
                            if editable {
                                if let Some(e) = st.doc.borrow_mut().elem_mut(fid) { e.value.pop(); }
                                st.js.dispatch_event(fid, "input");
                                st.flush_js_all();
                                st.relayout();
                            }
                        }
                    }
                    VK_SPACE if st.focused.is_some() => {
                        if let Some(fid) = st.focused {
                            let kind_opt = {
                                let d = st.doc.borrow();
                                if is_control_disabled(&d, fid) {
                                    None
                                } else {
                                    d.elem(fid).and_then(|e| {
                                        if e.tag == "input" {
                                            let it = e.get_attr("type").unwrap_or("").to_ascii_lowercase();
                                            matches!(it.as_str(), "checkbox" | "radio").then_some(it)
                                        } else {
                                            None
                                        }
                                    })
                                }
                            };
                            if let Some(input_type) = kind_opt {
                                {
                                    let mut d = st.doc.borrow_mut();
                                    if input_type == "radio" {
                                        let name = d.get_attr(fid, "name").unwrap_or("").to_string();
                                        if !name.is_empty() {
                                            let scope = d.closest_tag(fid, "form").unwrap_or(d.root);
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
                                                if let Some(e) = d.elem_mut(pid) { e.checked = pid == fid; }
                                            }
                                        } else if let Some(e) = d.elem_mut(fid) {
                                            e.checked = true;
                                        }
                                    } else if let Some(e) = d.elem_mut(fid) {
                                        e.checked = !e.checked;
                                    }
                                }
                                st.js.dispatch_event(fid, "change");
                                st.flush_js_all();
                                st.relayout();
                            }
                        }
                    }
                    VK_RETURN => {
                        if let Some(fid) = st.focused {
                            let (is_ta, disabled, readonly) = {
                                let d = st.doc.borrow();
                                (
                                    d.elem(fid).is_some_and(|e| e.tag == "textarea"),
                                    is_control_disabled(&d, fid),
                                    is_control_readonly(&d, fid),
                                )
                            };
                            if is_ta {
                                if !disabled && !readonly {
                                    let mut d = st.doc.borrow_mut();
                                    let max_len = control_maxlength(&d, fid);
                                    if let Some(e) = d.elem_mut(fid) {
                                        if max_len.is_none_or(|limit| e.value.chars().count() < limit) {
                                            e.value.push('\n');
                                        }
                                    }
                                    drop(d);
                                    st.js.dispatch_event(fid, "input");
                                    st.flush_js_all();
                                    st.relayout();
                                }
                            } else if !disabled {
                                let form = st.doc.borrow().closest_tag(fid, "form");
                                if let Some(form) = form { st.submit_form(form, None); }
                            }
                        }
                    }
                    VK_DOWN if st.focused.is_none() => {
                        let max_s = (st.total_h - vh).max(0.0);
                        st.scroll_y = (st.scroll_y + 48.0).clamp(0.0, max_s);
                        st.on_root_scroll_changed();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    VK_UP if st.focused.is_none() => {
                        st.scroll_y = (st.scroll_y - 48.0).max(0.0);
                        st.on_root_scroll_changed();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    VK_NEXT | VK_SPACE if st.focused.is_none() => {
                        let max_s = (st.total_h - vh).max(0.0);
                        st.scroll_y = (st.scroll_y + vh * 0.85).clamp(0.0, max_s);
                        st.on_root_scroll_changed();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    VK_PRIOR if st.focused.is_none() => {
                        st.scroll_y = (st.scroll_y - vh * 0.85).max(0.0);
                        st.on_root_scroll_changed();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    _ => {
                        if msg == WM_SYSKEYDOWN {
                            return DefWindowProcW(hwnd, msg, wp, lp);
                        }
                    }
                }
                Some(env_c)
            } else {
                None
            };
            if let Some(env) = env_opt {
                rearm_loop_timer(&env);
            }
            return LRESULT(0);
        }
        WM_KEYUP => {
            let vk = wp.0 as u16;
            let env_opt = if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                if let Ok(mut st) = st_rc.try_borrow_mut() {
                    let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                    let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    let target = st.focused.unwrap_or_else(|| {
                        let d = st.doc.borrow();
                        d.body().unwrap_or(d.root)
                    });
                    let (kname, kcode) = vk_to_key_code(vk);
                    st.js.dispatch_keyboard_event(target, "keyup", kname, kcode, ctrl, shift, false);
                    st.flush_js_all();
                    Some(st.env.clone())
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(env) = env_opt {
                rearm_loop_timer(&env);
            }
            return LRESULT(0);
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wp.0 as u32) {
                if !ch.is_control() {
                    let env_opt = if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                        if let Ok(mut st) = st_rc.try_borrow_mut() {
                            if st.find_open {
                                st.find_query.push(ch);
                                st.update_find_matches();
                            } else if st.inspector_open && st.focused.is_none() {
                                st.inspector_repl.push(ch);
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            } else if let Some(fid) = st.focused {
                                let editable = {
                                    let d = st.doc.borrow();
                                    d.elem(fid).is_some_and(|e| {
                                        let it = e.get_attr("type").unwrap_or("").to_ascii_lowercase();
                                        (e.tag == "textarea" || (e.tag == "input" && !matches!(it.as_str(), "checkbox" | "radio" | "submit" | "button" | "reset" | "hidden")))
                                            && !is_control_disabled(&d, fid)
                                            && !is_control_readonly(&d, fid)
                                    })
                                };
                                if editable {
                                    let mut d = st.doc.borrow_mut();
                                    let max_len = control_maxlength(&d, fid);
                                    let mut pushed = false;
                                    if let Some(e) = d.elem_mut(fid) {
                                        if max_len.is_none_or(|limit| e.value.chars().count() < limit) {
                                            e.value.push(ch);
                                            pushed = true;
                                        }
                                    }
                                    drop(d);
                                    if pushed {
                                        st.js.dispatch_event(fid, "input");
                                        st.flush_js_all();
                                        st.relayout();
                                    }
                                }
                            }
                            Some(st.env.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(env) = env_opt {
                        rearm_loop_timer(&env);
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
