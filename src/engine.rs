use crate::app::{key_to_cmd, main_hwnd_raw, post, post_cross, CrossEv, Ev, ExtEv, WM_ENGINE};
use crate::engine_bridge::{
    self, CommittedFrame, CursorKind as BridgeCursor, InputEvent, InputMods, MediaUiOp,
    MediaUiSnap, MenuEntry, PageCmd, UiMsg, WorkerCmd,
};
use crate::gfx::{decode_web_bytes_bg, DecodedWebImage, Image};
use crate::web::css::{self, BackgroundImage, CssSheet, CursorKind, FontFaceRule};
use crate::web::display_list::{argb_from_rgb, DisplayList, DisplayRecorder, TextAlign, TextFontSpec};
use crate::web::dom::{self, Document, NodeId, SelectedFile};
use crate::web::ext_runtime::{format_context_menu_title, BgLoadSpec, ExtRuntime, FrameSnap, HostCmd};
use crate::web::gpu;
use crate::web::html;
use crate::web::js::{
    extract_module_imports, parse_import_map, resolve_import_specifier, JsEngine, JsVal,
    LayoutBridge, MediaStateSnapshot, MouseEvInit, OriginStorage, OutAction, OutExtMsg,
    OutMediaCmd, OutWsCmd, PromiseHandle, RuntimeMsgResult,
};
use crate::web::layout::{
    self, extract_selected_text_2d_scrolled, find_scrollable_at, find_text_matches_ext, hit_test,
    max_content_width, sticky_delta, BoxKind, FindMatch, LayoutBox, RectF, TextSel,
};
use crate::web::net::{
    self, CacheMode, CookieJar, HttpRequest, HttpResponse, WsEvent, WsOut, DEFAULT_UA, ERR_BLOCKED,
    ERR_DNS, ERR_TIMEOUT, ERR_TLS,
};
use crate::web::os_d2d;
use crate::web::os_uia;
use crate::web::paint::{
    compute_input_caret_xy, measure_input_caret_for_click, record_inspector_overlay_with_ime,
    record_page_v2, textarea_visual_line_bounds, textarea_visual_move_vert, FindOverlay,
    FontCache, InputCaret, InspectorOverlay, PaintOverlay, QuickTip,
};
use crate::web::sandbox::{SiteInstanceKey, SiteInstanceManager, SwHibernationTracker};
use crate::web::security::{check_x_frame_options, CspDirective, CspPolicySet, RequestMode};
use crate::web::sqlite_store::{CacheStorageDb, IndexedDbStore};
use crate::web::url::{
    b64_decode, b64_encode, encode_form_component, encode_uri_component, percent_decode,
    percent_decode_bytes, ParsedUrl,
};
use crate::web::worker_pool;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, E_FAIL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, InvalidateRect, ScreenToClient, PAINTSTRUCT,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_ContainerFormatPng,
    GUID_WICPixelFormat32bppBGRA, IWICImagingFactory, WICBitmapEncoderNoCache,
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
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VIRTUAL_KEY,
    VK_A, VK_BACK, VK_C, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F3, VK_HOME,
    VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP, VK_V, VK_W, VK_X,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, KillTimer,
    MoveWindow, PostMessageW, SetTimer, ShowWindow, SW_HIDE, SW_SHOW, WINDOW_EX_STYLE,
    WM_CAPTURECHANGED, WM_CHAR, WM_CONTEXTMENU, WM_ERASEBKGND, WM_GETOBJECT, WM_KEYDOWN, WM_KEYUP,
    WM_KILLFOCUS,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_PAINT, WM_SETFOCUS, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_XBUTTONUP,
    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};

pub use crate::web::net::DlOp;

pub const TIMER_LOOP_ID: usize = 6;
const TICK_ENGINE_BUDGET_MS: u64 = 24;
const PAGE_JS_EXEC_BUDGET_MS: u64 = 10_000;
const MAX_PAGE_STYLESHEETS: usize = 64;
const MAX_SUBFRAME_STYLESHEETS: usize = 24;
const MAX_PAGE_MODULES: usize = 96;
const BG_TAB_TIMER_CADENCE: Duration = Duration::from_millis(250);
const MAX_PAGE_DECODED_IMAGE_BYTES: usize = 32 * 1024 * 1024;
// 16 MB stack prevents Windows 1-2 MB default stack overflow during deep JS recursion (MAX_DEPTH = 256).
const ENGINE_WORKER_STACK_SIZE: usize = 16 * 1024 * 1024;

thread_local! {
    pub static ADBLOCK: Cell<bool> = const { Cell::new(true) };
    pub static LOOK: Cell<(bool, u32)> = const { Cell::new((true, 0)) };
    static TR_CFG: RefCell<(String, bool)> = const { RefCell::new((String::new(), false)) };
    static DNS_ON: RefCell<String> = const { RefCell::new(String::new()) };
    pub static BLOCK_COUNT: Cell<u64> = const { Cell::new(0) };
    static ACTIVE_ENV: RefCell<Option<EnvCore>> = const { RefCell::new(None) };
    static PAGES: RefCell<HashMap<isize, Rc<RefCell<PageState>>>> = RefCell::new(HashMap::new());
    static PAGE_META: RefCell<HashMap<isize, (u64, Option<String>)>> = RefCell::new(HashMap::new());
    static UI_HIGH_SURROGATE: Cell<Option<u16>> = const { Cell::new(None) };
}

struct WorkerRuntime {
    tx: mpsc::Sender<WorkerCmd>,
    ext: Arc<ExtRuntime>,
    private: bool,
    join: Option<std::thread::JoinHandle<()>>,
}

static WORKER_RUNTIME: Mutex<Option<WorkerRuntime>> = Mutex::new(None);
static UI_MEDIA_TIMER_ARMED: AtomicBool = AtomicBool::new(false);
static PENDING_SYNC_EXTS: Mutex<VecDeque<Vec<(String, PathBuf, bool, bool)>>> =
    Mutex::new(VecDeque::new());
static PENDING_RELOAD_EXTS: Mutex<VecDeque<(String, PathBuf, bool, bool)>> =
    Mutex::new(VecDeque::new());
static PENDING_CLOSE_OFFSCREEN_REPLIES: Mutex<VecDeque<(String, u64)>> =
    Mutex::new(VecDeque::new());
static PENDING_EVAL_FRAME_IDS: Mutex<VecDeque<(isize, u64, Option<Vec<i64>>)>> =
    Mutex::new(VecDeque::new());

static GLOBAL_BLOCK_COUNT: AtomicU64 = AtomicU64::new(0);
static GLOBAL_ADBLOCK: AtomicBool = AtomicBool::new(true);

#[derive(Clone)]
struct NetWaker {
    tx: Option<mpsc::Sender<WorkerCmd>>,
    pending: Arc<AtomicBool>,
}

impl NetWaker {
    fn wake(&self) {
        if self
            .pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            if let Some(ref tx) = self.tx {
                let _ = tx.send(WorkerCmd::WakeNet);
                return;
            }
            self.pending.store(false, Ordering::Release);
            let raw = main_hwnd_raw();
            if raw != 0 {
                let _ = unsafe { PostMessageW(Some(HWND(raw as _)), WM_ENGINE, WPARAM(0), LPARAM(0)) };
            }
        }
    }
}

fn to_bridge_cursor(c: CursorKind) -> BridgeCursor {
    match c {
        CursorKind::Default => BridgeCursor::Arrow,
        CursorKind::Pointer => BridgeCursor::Hand,
        CursorKind::Text => BridgeCursor::IBeam,
        CursorKind::NotAllowed => BridgeCursor::NotAllowed,
    }
}

fn send_worker_cmd(cmd: WorkerCmd) {
    if let Ok(g) = WORKER_RUNTIME.lock() {
        if let Some(rt) = g.as_ref() {
            let _ = rt.tx.send(cmd);
        }
    }
}

fn with_active_ext<R>(f: impl FnOnce(&Arc<ExtRuntime>) -> R) -> Option<R> {
    if let Some(ext) = ACTIVE_ENV.with(|e| e.borrow().as_ref().map(|env| env.ext.clone())) {
        return Some(f(&ext));
    }
    let ext = WORKER_RUNTIME
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|rt| rt.ext.clone()))?;
    Some(f(&ext))
}

pub const POP_ID: u64 = u64::MAX;
pub const DL_HELD: &str = "Ditahan pemeriksaan keamanan";

pub fn set_translate_cfg(lang: &str, quick: bool) {
    TR_CFG.with(|c| *c.borrow_mut() = (lang.into(), quick));
    send_worker_cmd(WorkerCmd::SetTranslateCfg(lang.into(), quick));
}

pub fn set_ui_locale(code: &str) {
    let _ = with_active_ext(|ext| ext.set_locale(code));
}

pub fn set_dns(dns: &str) {
    DNS_ON.with(|d| *d.borrow_mut() = dns.into());
    let _ = net::configure_doh(dns);
    send_worker_cmd(WorkerCmd::SetDns(dns.into()));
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

const WM_IME_STARTCOMPOSITION: u32 = 0x010D;
const WM_IME_ENDCOMPOSITION: u32 = 0x010E;
const WM_IME_COMPOSITION: u32 = 0x010F;
const GCS_COMPSTR: u32 = 0x0008;
const GCS_RESULTSTR: u32 = 0x0800;
const CFS_POINT: u32 = 0x0002;
const VK_PROCESSKEY: u16 = 0x00E5;

#[repr(C)]
struct CompositionForm {
    dw_style: u32,
    pt_current_pos: POINT,
    rc_area: RECT,
}

#[link(name = "imm32")]
extern "system" {
    fn ImmGetContext(hwnd: HWND) -> isize;
    fn ImmReleaseContext(hwnd: HWND, himc: isize) -> i32;
    fn ImmGetCompositionStringW(himc: isize, dw_index: u32, lp_buf: *mut u16, dw_buf_len: u32) -> i32;
    fn ImmSetCompositionWindow(himc: isize, lp_comp_form: *const CompositionForm) -> i32;
}

unsafe fn position_ime_point(himc: isize, x: i32, y: i32) {
    let cf = CompositionForm {
        dw_style: CFS_POINT,
        pt_current_pos: POINT { x, y },
        rc_area: RECT::default(),
    };
    ImmSetCompositionWindow(himc, &cf);
}

unsafe fn read_imm_string(himc: isize, index: u32) -> String {
    let byte_len = ImmGetCompositionStringW(himc, index, std::ptr::null_mut(), 0);
    if byte_len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (byte_len as usize) / 2];
    let got = ImmGetCompositionStringW(himc, index, buf.as_mut_ptr(), byte_len as u32);
    if got <= 0 {
        return String::new();
    }
    buf.truncate((got as usize) / 2);
    String::from_utf16_lossy(&buf)
}

struct DeferredExtBatch {
    from_tab: Option<u64>,
    from_url: Option<String>,
    caller_is_page: bool,
    caller_wk: String,
    pages_only: bool,
    had_listener: bool,
    had_deferred: bool,
    target_tabs: Vec<u64>,
    msgs: Vec<OutExtMsg>,
}

struct PendingScriptEval {
    tab_id: u64,
    ext_id: String,
    remaining: usize,
    results: Vec<(i64, Value)>,
    first_err: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SubFrameSandbox {
    enabled: bool,
    allow_scripts: bool,
    allow_same_origin: bool,
    allow_forms: bool,
    allow_popups: bool,
    allow_top_nav: bool,
}

impl SubFrameSandbox {
    fn parse(attr: Option<&str>) -> Self {
        let Some(raw) = attr else {
            return Self::default();
        };
        let mut sb = Self {
            enabled: true,
            ..Self::default()
        };
        for tok in raw.split_ascii_whitespace() {
            match tok.to_ascii_lowercase().as_str() {
                "allow-scripts" => sb.allow_scripts = true,
                "allow-same-origin" => sb.allow_same_origin = true,
                "allow-forms" => sb.allow_forms = true,
                "allow-popups" => sb.allow_popups = true,
                "allow-top-navigation" | "allow-top-navigation-by-user-activation" => {
                    sb.allow_top_nav = true;
                }
                _ => {}
            }
        }
        sb
    }

    fn scripts_allowed(self) -> bool {
        !self.enabled || self.allow_scripts
    }

    fn opaque_origin(self) -> bool {
        self.enabled && !self.allow_same_origin
    }

    fn forms_allowed(self) -> bool {
        !self.enabled || self.allow_forms
    }

    fn popups_allowed(self) -> bool {
        !self.enabled || self.allow_popups
    }

    fn top_nav_allowed(self) -> bool {
        !self.enabled || self.allow_top_nav
    }
}

#[derive(Clone)]
pub struct Env {
    pub ext: Arc<ExtRuntime>,
    pub jar: Arc<CookieJar>,
    pub local_storage: Arc<OriginStorage>,
    private: bool,
    worker_tx: mpsc::Sender<WorkerCmd>,
}

struct EngineEnvCore {
    ext: Arc<ExtRuntime>,
    jar: Arc<CookieJar>,
    local_storage: Arc<OriginStorage>,
    indexed_db: Arc<IndexedDbStore>,
    cache_storage: Arc<CacheStorageDb>,
    private: bool,
    ext_initialized: Cell<bool>,
    known_ext_ids: RefCell<HashSet<String>>,
    bg_engines: RefCell<HashMap<String, JsEngine>>,
    bg_modules: RefCell<HashMap<String, ModuleGraph>>,
    bg_ws_txs: RefCell<HashMap<(String, u64), mpsc::Sender<WsOut>>>,
    offscreen_engines: RefCell<HashMap<String, JsEngine>>,
    offscreen_modules: RefCell<HashMap<String, ModuleGraph>>,
    offscreen_ws_txs: RefCell<HashMap<(String, u64), mpsc::Sender<WsOut>>>,
    pending_async_replies: RefCell<HashMap<u64, (Option<u64>, bool, (String, String), PromiseHandle)>>,
    deferred_ext_msgs: RefCell<VecDeque<DeferredExtBatch>>,
    deferred_host_replies: RefCell<VecDeque<(u64, Result<Value, String>)>>,
    host_rpc_waiters: RefCell<HashMap<u64, JsTarget>>,
    pending_script_evals: RefCell<HashMap<u64, PendingScriptEval>>,
    script_eval_tokens: RefCell<HashMap<u64, (u64, i64)>>,
    next_script_token: Cell<u64>,
    next_reply_id: Cell<u64>,
    port_owners: RefCell<HashMap<u64, ((String, String), Option<u64>, bool)>>,
    port_initiators: RefCell<HashMap<u64, ((String, String), Option<u64>, bool)>>,
    site_instances: RefCell<SiteInstanceManager>,
    sw_hibernation: RefCell<SwHibernationTracker>,
    pending_net_events: RefCell<VecDeque<NetEvent>>,
    net_rx: RefCell<mpsc::Receiver<NetEvent>>,
    net_tx: mpsc::Sender<NetEvent>,
    wake_tx: Option<mpsc::Sender<WorkerCmd>>,
    wake_pending: Arc<AtomicBool>,
}

impl EngineEnvCore {
    fn net_waker(&self) -> NetWaker {
        NetWaker {
            tx: self.wake_tx.clone(),
            pending: self.wake_pending.clone(),
        }
    }

    fn wake_net(&self) {
        self.net_waker().wake();
    }
}

type EnvCore = Rc<EngineEnvCore>;

fn open_indexed_db_store(dir: Option<&Path>) -> Arc<IndexedDbStore> {
    let store = dir
        .filter(|d| !d.as_os_str().is_empty())
        .and_then(|d| IndexedDbStore::open(&d.join("indexeddb.sqlite")).ok())
        .unwrap_or_else(|| IndexedDbStore::open_in_memory().expect("in-memory IndexedDbStore"));
    Arc::new(store)
}

fn open_cache_storage_db(dir: Option<&Path>) -> Arc<CacheStorageDb> {
    let store = dir
        .filter(|d| !d.as_os_str().is_empty())
        .and_then(|d| CacheStorageDb::open(&d.join("cache_storage.sqlite")).ok())
        .unwrap_or_else(|| CacheStorageDb::open_in_memory().expect("in-memory CacheStorageDb"));
    Arc::new(store)
}

struct PreparsedPage {
    raw_html: String,
    doc: Box<Document>,
}

#[derive(Clone)]
enum JsTarget {
    Page(u64),
    ContentScript(u64, (String, String)),
    SubFrame(u64, NodeId),
    SubFrameWorld(u64, NodeId, (String, String)),
    Background(String),
    Offscreen(String),
}

enum NetEvent {
    PageLoaded {
        tab_id: u64,
        seq: u64,
        url: String,
        result: Result<HttpResponse, net::NetErr>,
        preparsed: Option<PreparsedPage>,
    },
    CssLoaded {
        tab_id: u64,
        seq: u64,
        req_url: String,
        base_url: String,
        sheet: Option<Box<CssSheet>>,
        byte_len: usize,
        ok: bool,
    },
    FontLoaded {
        tab_id: u64,
        seq: u64,
        family: String,
        weight: u16,
        italic: bool,
        unicode_range: Option<String>,
        bytes: Vec<u8>,
        fallback_urls: Vec<String>,
    },
    ImgLoaded {
        tab_id: u64,
        seq: u64,
        src: String,
        ct: String,
        decoded: Option<DecodedWebImage>,
        bytes: Vec<u8>,
        byte_len: usize,
        ok: bool,
    },
    ScriptLoaded { tab_id: u64, seq: u64, url: String, code: String, is_module: bool, ok: bool },
    ModuleDepLoaded {
        tab_id: u64,
        seq: u64,
        url: String,
        code: Result<String, String>,
        imports: Vec<String>,
    },
    IframeLoaded {
        tab_id: u64,
        seq: u64,
        node: NodeId,
        url: String,
        html: String,
        parsed_doc: Option<Box<Document>>,
        headers: Vec<(String, String)>,
        ok: bool,
    },
    IframeCssLoaded {
        tab_id: u64,
        seq: u64,
        node: NodeId,
        sheet: Option<Box<CssSheet>>,
        ok: bool,
    },
    IframeImgLoaded {
        tab_id: u64,
        seq: u64,
        node: NodeId,
        src: String,
        resolved: String,
        ct: String,
        decoded: Option<DecodedWebImage>,
        bytes: Vec<u8>,
        ok: bool,
    },
    IframeScriptLoaded { tab_id: u64, seq: u64, node: NodeId, code: String, ok: bool },
    JsFetchDone { target: JsTarget, seq: u64, fetch_id: u64, result: Result<HttpResponse, net::NetErr> },
    SubresourceMedia { tab_id: u64, seq: u64, resp: HttpResponse },
    MediaFetched {
        tab_id: u64,
        seq: u64,
        node: NodeId,
        is_video: bool,
        autoplay: bool,
        ext_hint: String,
        bytes: Vec<u8>,
    },
    FaviconLoaded { tab_id: u64, seq: u64, url: String, bytes: Vec<u8>, ct: String },
    WsEvent { target: JsTarget, seq: u64, ws_id: u64, ev: WsEvent },
    CookieChanged(Value),
    WebRequest { event: String, details: Value },
    WebRequestBlocking { event: String, details: Value, reply_tx: mpsc::SyncSender<Option<Value>> },
}

impl NetEvent {
    fn target_tab_id(&self) -> Option<u64> {
        match self {
            NetEvent::PageLoaded { tab_id, .. }
            | NetEvent::CssLoaded { tab_id, .. }
            | NetEvent::FontLoaded { tab_id, .. }
            | NetEvent::ImgLoaded { tab_id, .. }
            | NetEvent::ScriptLoaded { tab_id, .. }
            | NetEvent::ModuleDepLoaded { tab_id, .. }
            | NetEvent::IframeLoaded { tab_id, .. }
            | NetEvent::IframeCssLoaded { tab_id, .. }
            | NetEvent::IframeImgLoaded { tab_id, .. }
            | NetEvent::IframeScriptLoaded { tab_id, .. }
            | NetEvent::SubresourceMedia { tab_id, .. }
            | NetEvent::MediaFetched { tab_id, .. }
            | NetEvent::FaviconLoaded { tab_id, .. } => Some(*tab_id),
            NetEvent::JsFetchDone { target, .. } | NetEvent::WsEvent { target, .. } => match target {
                JsTarget::Page(id)
                | JsTarget::ContentScript(id, _)
                | JsTarget::SubFrame(id, _)
                | JsTarget::SubFrameWorld(id, _, _) => Some(*id),
                JsTarget::Background(_) | JsTarget::Offscreen(_) => None,
            },
            NetEvent::CookieChanged(_)
            | NetEvent::WebRequest { .. }
            | NetEvent::WebRequestBlocking { .. } => None,
        }
    }
}

struct EvalSlice {
    deadline: Instant,
    done: usize,
    max_evals: usize,
    yielded: bool,
}

fn is_url_like_module_spec(s: &str) -> bool {
    s.starts_with('/') || s.starts_with("./") || s.starts_with("../")
}

fn mark_unique_hwnd(list: &mut Vec<isize>, hwnd_raw: isize) {
    if !list.contains(&hwnd_raw) {
        list.push(hwnd_raw);
    }
}

fn collect_doc_import_maps(doc: &Document, base_url: Option<&str>, modules: &mut ModuleGraph) {
    for id in doc.iter_elements(doc.root) {
        let Some(e) = doc.elem(id) else { continue };
        if e.tag != "script" || e.get_attr("src").is_some() {
            continue;
        }
        if e.get_attr("type").unwrap_or("").trim().eq_ignore_ascii_case("importmap") {
            let json_src = doc.text_content(id);
            if !json_src.trim().is_empty() {
                modules.add_import_map_json(&json_src, base_url);
            }
        }
    }
}

#[derive(Default)]
struct ModuleGraph {
    entries: Vec<String>,
    sources: HashMap<String, String>,
    loaded: HashSet<String>,
    imports: HashMap<String, Vec<String>>,
    import_map: HashMap<String, String>,
    requested: HashSet<String>,
    in_flight: HashSet<String>,
    failed: HashSet<String>,
    namespaces: HashMap<String, JsVal>,
    dyn_waiters: HashMap<String, Vec<crate::web::js::PromiseHandle>>,
    has_deferred_evals: bool,
}

impl ModuleGraph {
    fn add_import_map_json(&mut self, json_src: &str, doc_base_url: Option<&str>) {
        let parsed = parse_import_map(json_src);
        let base = doc_base_url.and_then(ParsedUrl::parse);
        for (spec, target) in parsed {
            let norm_spec = if is_url_like_module_spec(&spec) {
                base.as_ref().and_then(|b| b.resolve(&spec)).map(|u| u.raw).unwrap_or(spec)
            } else {
                spec
            };
            let resolved_target = if let Some(ref b) = base {
                b.resolve(&target).map(|u| u.raw).unwrap_or(target)
            } else {
                target
            };
            if norm_spec.ends_with('/') && !resolved_target.ends_with('/') {
                continue;
            }
            self.import_map.entry(norm_spec).or_insert(resolved_target);
        }
    }

    fn resolve_specifier(&self, spec: &str, base_url: &str) -> Option<String> {
        resolve_import_specifier(spec, &self.import_map, base_url)
    }

    fn register_source(&mut self, url: String, code: String) -> Vec<String> {
        let imports = extract_module_imports(&code).unwrap_or_default();
        self.register_source_with_imports(url, code, imports)
    }

    fn has_url(&self, url: &str) -> bool {
        self.loaded.contains(url) || self.sources.contains_key(url) || self.namespaces.contains_key(url)
    }

    fn known_count(&self) -> usize {
        self.in_flight.len()
            + self.loaded.len()
            + self.failed.iter().filter(|u| !self.loaded.contains(*u)).count()
    }

    fn try_start_fetch(&mut self, url: &str, max_modules: usize) -> bool {
        if self.has_url(url) || self.failed.contains(url) || self.in_flight.contains(url) {
            return false;
        }
        self.requested.insert(url.to_string());
        if self.known_count() >= max_modules {
            self.failed.insert(url.to_string());
            return false;
        }
        self.in_flight.insert(url.to_string());
        true
    }

    fn mark_failed(&mut self, url: String) {
        self.in_flight.remove(&url);
        self.sources.remove(&url);
        self.imports.remove(&url);
        self.failed.insert(url);
    }

    fn register_source_with_imports(&mut self, url: String, code: String, imports: Vec<String>) -> Vec<String> {
        self.in_flight.remove(&url);
        self.loaded.insert(url.clone());
        let mut to_fetch = Vec::new();
        let mut deps = Vec::with_capacity(imports.len());
        for spec in imports {
            if let Some(resolved) = self.resolve_specifier(&spec, &url) {
                if resolved == url {
                    continue;
                }
                if !self.has_url(&resolved) && !self.failed.contains(&resolved) && self.requested.insert(resolved.clone()) {
                    to_fetch.push(resolved);
                }
            }
            deps.push(spec);
        }
        if !self.namespaces.contains_key(&url) && !self.failed.contains(&url) {
            self.imports.insert(url.clone(), deps);
            self.sources.insert(url, code);
        }
        to_fetch
    }

    fn build_eval_deps(&self, url: &str) -> HashMap<String, JsVal> {
        let mut deps = HashMap::new();
        let base = ParsedUrl::parse(url);
        if let Some(imports) = self.imports.get(url) {
            for spec in imports {
                if let Some(mapped) = self.resolve_specifier(spec, url) {
                    if mapped == url {
                        continue;
                    }
                    if let Some(ns) = self.namespaces.get(&mapped) {
                        deps.insert(mapped, ns.clone());
                        deps.insert(spec.clone(), ns.clone());
                        if let Some(naive) = base.as_ref().and_then(|b| b.resolve(spec)).map(|u| u.raw) {
                            deps.insert(naive, ns.clone());
                        }
                    }
                }
            }
        }
        deps
    }

    fn eval_ready(&mut self, js: &mut JsEngine) {
        let _ = self.eval_ready_inner(js, None);
    }

    fn eval_ready_sliced(&mut self, js: &mut JsEngine, budget: Duration, max_evals: usize) -> bool {
        let slice = EvalSlice {
            deadline: Instant::now() + budget,
            done: 0,
            max_evals: max_evals.max(1),
            yielded: false,
        };
        self.eval_ready_inner(js, Some(slice))
    }

    fn eval_ready_inner(&mut self, js: &mut JsEngine, mut slice: Option<EvalSlice>) -> bool {
        self.has_deferred_evals = false;
        let entries = self.entries.clone();
        let mut visiting = HashSet::new();
        for e in entries {
            if slice.as_ref().is_some_and(|sl| sl.yielded) {
                break;
            }
            self.eval_one_budgeted(&e, js, &mut visiting, &mut slice);
        }
        let waiters: Vec<String> = self.dyn_waiters.keys().cloned().collect();
        for url in waiters {
            if slice.as_ref().is_some_and(|sl| sl.yielded) {
                break;
            }
            if self.eval_one_budgeted(&url, js, &mut visiting, &mut slice) {
                if let (Some(list), Some(ns)) = (self.dyn_waiters.remove(&url), self.namespaces.get(&url).cloned()) {
                    for p in list { js.resolve_module_import(p, Ok(ns.clone())); }
                }
            } else if self.failed.contains(&url) {
                if let Some(list) = self.dyn_waiters.remove(&url) {
                    for p in list { js.resolve_module_import(p, Err("module load failed".into())); }
                }
            }
        }
        let yielded = slice.is_some_and(|sl| sl.yielded);
        self.has_deferred_evals = yielded;
        yielded
    }

    fn eval_one_budgeted(
        &mut self,
        url: &str,
        js: &mut JsEngine,
        visiting: &mut HashSet<String>,
        budget: &mut Option<EvalSlice>,
    ) -> bool {
        if self.namespaces.contains_key(url) { return true; }
        if self.failed.contains(url) { return false; }
        if visiting.contains(url) { return true; }
        if !self.sources.contains_key(url) { return false; }
        if let Some(sl) = budget.as_mut() {
            if sl.done > 0 && (sl.done >= sl.max_evals || Instant::now() >= sl.deadline) {
                sl.yielded = true;
                return false;
            }
        }
        visiting.insert(url.to_string());
        let mut all_ok = true;
        let mut perm_failed = false;
        if let Some(imports) = self.imports.get(url).cloned() {
            for spec in &imports {
                let Some(resolved) = self.resolve_specifier(spec, url) else {
                    all_ok = false;
                    perm_failed = true;
                    continue;
                };
                if resolved == url {
                    continue;
                }
                if !self.eval_one_budgeted(&resolved, js, visiting, budget) {
                    all_ok = false;
                    if self.failed.contains(&resolved) {
                        perm_failed = true;
                    }
                    if budget.as_ref().is_some_and(|sl| sl.yielded) {
                        break;
                    }
                }
            }
        }
        visiting.remove(url);
        if !all_ok {
            if perm_failed {
                self.mark_failed(url.to_string());
            }
            return false;
        }
        if let Some(sl) = budget.as_mut() {
            if sl.done > 0 && (sl.done >= sl.max_evals || Instant::now() >= sl.deadline) {
                sl.yielded = true;
                return false;
            }
        }
        let Some(code) = self.sources.remove(url) else { return false };
        let eval_res = if self.import_map.is_empty() {
            js.eval_module(url, &code, &self.namespaces)
        } else {
            let deps = self.build_eval_deps(url);
            js.eval_module(url, &code, &deps)
        };
        drop(code);
        self.imports.remove(url);
        if let Some(sl) = budget.as_mut() {
            sl.done += 1;
        }
        if let Ok(ns) = eval_res {
            self.namespaces.insert(url.to_string(), ns);
            true
        } else {
            self.failed.insert(url.to_string());
            false
        }
    }

    fn all_settled(&self) -> bool {
        !self.has_deferred_evals
            && self
                .entries
                .iter()
                .all(|u| self.has_url(u) || self.failed.contains(u))
            && self
                .requested
                .iter()
                .all(|u| self.has_url(u) || self.failed.contains(u))
    }
}

fn sync_adblock_flag() {
    let on = ADBLOCK.get();
    GLOBAL_ADBLOCK.store(on, Ordering::Relaxed);
    net::set_adblock(on);
    BLOCK_COUNT.set(GLOBAL_BLOCK_COUNT.load(Ordering::Relaxed) + net::blocked_total());
}

fn sync_adblock_local() {
    sync_adblock_flag();
    let on = ADBLOCK.get();
    ACTIVE_ENV.with(|e| {
        if let Some(env) = e.borrow().as_ref() {
            if let Ok(mut bm) = env.bg_engines.try_borrow_mut() {
                for bg in bm.values_mut() {
                    bg.set_adblock(on);
                }
            }
            if let Ok(mut om) = env.offscreen_engines.try_borrow_mut() {
                for eng in om.values_mut() {
                    eng.set_adblock(on);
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

pub fn sync_adblock() {
    sync_adblock_flag();
    let on = ADBLOCK.get();
    if ACTIVE_ENV.with(|e| e.borrow().is_some()) {
        sync_adblock_local();
    } else {
        send_worker_cmd(WorkerCmd::SetAdblock(on));
    }
}

fn prepare_page_loaded_payload(res: &Result<HttpResponse, net::NetErr>) -> Option<PreparsedPage> {
    let Ok(resp) = res else { return None };
    let suggested = net::parse_cd_name(&resp.content_disposition);
    if crate::crx::download_id(&resp.final_url, suggested.as_deref().unwrap_or("")).is_some() {
        return None;
    }
    if net::is_likely_download_response(
        resp.status,
        &resp.content_type,
        &resp.content_disposition,
        &resp.final_url,
    ) {
        return None;
    }
    let ct_base = base_mime(&resp.content_type);
    let is_attachment = resp.content_disposition.to_ascii_lowercase().contains("attachment");
    let is_plain_text = matches!(
        ct_base.as_str(),
        "text/plain"
            | "application/json"
            | "text/javascript"
            | "application/javascript"
            | "application/x-javascript"
            | "text/css"
    ) || ct_base.ends_with("+json");
    let is_inline_img = !is_attachment && ct_base.starts_with("image/") && !ct_base.contains("svg");
    let is_inline_video = !is_attachment && ct_base.starts_with("video/");
    let is_inline_audio = !is_attachment && ct_base.starts_with("audio/");
    if is_inline_img || is_inline_video || is_inline_audio {
        return None;
    }
    let raw_html = resp.text();
    let doc = if is_plain_text {
        let esc = html_escape(&raw_html);
        let wrapped = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><style>body{{margin:8px;font:13px/1.45 Consolas,monospace;white-space:pre-wrap;word-break:break-word}}</style></head><body><pre>{esc}</pre></body></html>"
        );
        Box::new(html::parse_html(&wrapped))
    } else {
        Box::new(html::parse_html(&raw_html))
    };
    Some(PreparsedPage { raw_html, doc })
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn base_mime(ct: &str) -> String {
    ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

fn caller_ext_from_url(url: &str) -> Option<String> {
    ParsedUrl::parse(url)
        .filter(|u| u.scheme == "chrome-extension" && !u.host.is_empty())
        .map(|u| u.host)
}

fn is_node_attached(doc: &Document, mut id: NodeId) -> bool {
    if id == doc.root {
        return true;
    }
    while let Some(p) = doc.parent_of(id) {
        if p == doc.root {
            return true;
        }
        id = p;
    }
    false
}

fn ancestor_chain(doc: &Document, mut id: NodeId) -> Vec<NodeId> {
    let mut chain = Vec::new();
    loop {
        chain.push(id);
        match doc.parent_of(id) {
            Some(p) => id = p,
            None => break,
        }
    }
    chain
}

fn origin_matches(target_origin: &str, dest_url: &str) -> bool {
    if target_origin == "*" {
        return true;
    }
    let Some(want) = ParsedUrl::parse(target_origin).map(|u| u.origin()) else {
        return false;
    };
    ParsedUrl::parse(dest_url).map(|u| u.origin()).as_deref() == Some(want.as_str())
}

fn now_epoch_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

fn default_media_snapshot() -> MediaStateSnapshot {
    MediaStateSnapshot {
        current_time: 0.0,
        duration: 0.0,
        paused: true,
        ended: false,
        muted: false,
        volume: 1.0,
        playback_rate: 1.0,
        video_width: 0,
        video_height: 0,
    }
}

fn decode_web_image(bytes: &[u8], content_type: &str, scale: f32) -> (Option<Image>, Option<f32>) {
    if crate::gfx::is_svg_payload(bytes, content_type) {
        let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        (crate::gfx::from_svg_scaled(bytes, s), (s > 1.0).then_some(s))
    } else {
        (Image::from_web_bytes(bytes, content_type), None)
    }
}

#[allow(dead_code)]
fn parse_hex_color_ref(s: &str) -> COLORREF {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() == 6 && hex.is_ascii() {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&hex[0..2], 16),
            u8::from_str_radix(&hex[2..4], 16),
            u8::from_str_radix(&hex[4..6], 16),
        ) {
            return COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16));
        }
    }
    COLORREF(0)
}

fn parse_hex_rgb_u32(s: &str) -> u32 {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() == 6 && hex.is_ascii() {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&hex[0..2], 16),
            u8::from_str_radix(&hex[2..4], 16),
            u8::from_str_radix(&hex[4..6], 16),
        ) {
            return ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
        }
    }
    0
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
    if !s.as_bytes().get(..5).is_some_and(|p| p.eq_ignore_ascii_case(b"data:")) {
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

fn is_control_readonly(doc: &Document, id: NodeId) -> bool {
    doc.get_attr(id, "readonly").is_some()
}

fn control_maxlength(doc: &Document, id: NodeId) -> Option<usize> {
    doc.get_attr(id, "maxlength").and_then(|v| v.trim().parse::<usize>().ok())
}

fn is_focusable_element(doc: &Document, id: NodeId) -> bool {
    let Some(e) = doc.elem(id) else { return false };
    if doc.is_control_disabled(id) {
        return false;
    }
    match e.tag.as_str() {
        "input" => !e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
        "textarea" | "select" | "button" => true,
        "a" => e.get_attr("href").is_some(),
        _ => e.get_attr("tabindex").and_then(|t| t.trim().parse::<i32>().ok()).is_some_and(|n| n >= 0),
    }
}

fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices().nth(char_idx).map_or(s.len(), |(b, _)| b)
}

fn replace_char_range(s: &mut String, lo: usize, hi: usize, insert: &str, max_len: Option<usize>) -> usize {
    let total = s.chars().count();
    let lo = lo.min(total);
    let hi = hi.min(total).max(lo);
    let removed = hi - lo;
    let ins: String = match max_len {
        Some(limit) => {
            let remaining = total.saturating_sub(removed);
            let avail = limit.saturating_sub(remaining);
            insert.chars().take(avail).collect()
        }
        None => insert.to_string(),
    };
    let ins_chars = ins.chars().count();
    let b_lo = char_to_byte(s, lo);
    let b_hi = char_to_byte(s, hi);
    s.replace_range(b_lo..b_hi, &ins);
    lo + ins_chars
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

fn frame_id_from_caller_wk(caller_wk: Option<&str>) -> i64 {
    caller_wk
        .and_then(|wk| wk.strip_prefix("__SF__:"))
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(fid_s, _)| fid_s.parse::<i64>().ok())
        .unwrap_or(0)
}

fn sender_json(
    env: &EnvCore,
    ext_id: &str,
    from_tab: Option<u64>,
    from_url: Option<&str>,
    caller_wk: Option<&str>,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), json!(ext_id));
    obj.insert("frameId".into(), json!(frame_id_from_caller_wk(caller_wk)));
    if let Some(u) = from_url.filter(|s| !s.is_empty()) {
        obj.insert("url".into(), json!(u));
        if let Some(parsed) = ParsedUrl::parse(u) {
            obj.insert("origin".into(), json!(parsed.origin()));
        }
    }
    if let Some(tid) = from_tab {
        if tid != POP_ID {
            let tab_val = env.ext.tab_json_by_id(tid).unwrap_or_else(|| json!({ "id": tid }));
            obj.insert("tab".into(), tab_val);
        }
    }
    Value::Object(obj)
}

fn register_host_rpc_waiters(env: &EnvCore, target: &JsTarget, cmds: &[HostCmd]) {
    let mut waiters = env.host_rpc_waiters.borrow_mut();
    for cmd in cmds {
        let rid = match cmd {
            HostCmd::TabCreate { reply_id, .. }
            | HostCmd::TabUpdate { reply_id, .. }
            | HostCmd::TabDuplicate { reply_id, .. }
            | HostCmd::TabMove { reply_id, .. }
            | HostCmd::TabDiscard { reply_id, .. }
            | HostCmd::TabGetZoom { reply_id, .. }
            | HostCmd::TabSetZoom { reply_id, .. }
            | HostCmd::WindowCreate { reply_id, .. }
            | HostCmd::Download { reply_id, .. }
            | HostCmd::InjectScript { reply_id, .. }
            | HostCmd::BookmarkCreate { reply_id, .. }
            | HostCmd::BookmarkRemove { reply_id, .. }
            | HostCmd::CaptureVisibleTab { reply_id, .. }
            | HostCmd::CreateOffscreen { reply_id, .. }
            | HostCmd::CloseOffscreen { reply_id, .. }
            | HostCmd::PermissionsRequest { reply_id, .. } => *reply_id,
            _ => 0,
        };
        if rid != 0 {
            waiters.insert(rid, target.clone());
        }
    }
}

fn notify_ext_pages_port_disconnect(
    env: &EnvCore,
    ext_id: &str,
    port_id: u64,
    from_tab: Option<u64>,
    caller_wk: &str,
) {
    let ext_prefix = format!("chrome-extension://{ext_id}/");
    let mut busy_tabs: Vec<u64> = Vec::new();
    PAGES.with(|map| {
        let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
            map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
        for (k, p) in entries {
            match p.try_borrow_mut() {
                Ok(mut st) => {
                    if from_tab == Some(st.tab_id) || !st.url.starts_with(&ext_prefix) {
                        continue;
                    }
                    st.js.dispatch_port_disconnect(port_id);
                    st.flush_js_all();
                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                        st.relayout();
                    }
                }
                Err(_) => {
                    let busy_tid = PAGE_META.with(|pm| {
                        pm.borrow().get(&k).and_then(|(pt, pe)| {
                            (from_tab != Some(*pt) && pe.as_deref() == Some(ext_id)).then_some(*pt)
                        })
                    });
                    if let Some(tid) = busy_tid {
                        if !busy_tabs.contains(&tid) {
                            busy_tabs.push(tid);
                        }
                    }
                }
            }
        }
    });
    if !busy_tabs.is_empty() {
        defer_ext_msg_ext(
            env,
            from_tab,
            None,
            false,
            caller_wk,
            true,
            false,
            false,
            busy_tabs,
            OutExtMsg::PortDisconnect { ext_id: ext_id.to_string(), port_id, from_bg: false },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_port_disconnect_to_endpoint(
    env: &EnvCore,
    port_id: u64,
    endpoint: ((String, String), Option<u64>, bool),
    from_tab: Option<u64>,
    caller_js: Option<&mut JsEngine>,
    caller_worlds: Option<&mut HashMap<(String, String), JsEngine>>,
    caller_subframes: Option<&mut HashMap<NodeId, SubFrame>>,
) -> Option<NodeId> {
    let (wk, ot, is_page_js) = endpoint;
    if let Some(tid) = ot {
        if from_tab == Some(tid) {
            if wk.1.starts_with("__SF__:") {
                if let Some(sfs) = caller_subframes {
                    return dispatch_subframe_port_disconnect(sfs, &wk.0, &wk.1, port_id);
                }
            } else if is_page_js {
                if let Some(js) = caller_js {
                    js.dispatch_port_disconnect(port_id);
                    return None;
                }
            } else if let Some(ws) = caller_worlds {
                if let Some(w) = ws.get_mut(&wk) {
                    w.dispatch_port_disconnect(port_id);
                }
                return None;
            }
        }
        let mut delivered = false;
        let mut any_busy = false;
        PAGES.with(|map| {
            let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
            for (k, p) in entries {
                match p.try_borrow_mut() {
                    Ok(mut st) => {
                        if st.tab_id == tid {
                            if wk.1.starts_with("__SF__:") {
                                if let Some(sf_nid) = dispatch_subframe_port_disconnect(
                                    &mut st.subframes,
                                    &wk.0,
                                    &wk.1,
                                    port_id,
                                ) {
                                    st.flush_subframe_messages(sf_nid);
                                }
                            } else if is_page_js {
                                st.js.dispatch_port_disconnect(port_id);
                            } else if st.ext_worlds.contains_key(&wk) {
                                let before = st.snapshot_style_nodes_if_csp();
                                if let Some(w) = st.ext_worlds.get_mut(&wk) {
                                    w.dispatch_port_disconnect(port_id);
                                }
                                st.record_new_ext_styles(before);
                            }
                            delivered = true;
                            st.flush_js_all();
                            if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                st.relayout();
                            }
                            break;
                        }
                    }
                    Err(_) => {
                        let matches_tid = PAGE_META.with(|pm| {
                            pm.borrow().get(&k).is_none_or(|(pt, _)| *pt == tid)
                        });
                        if matches_tid {
                            any_busy = true;
                        }
                    }
                }
            }
        });
        if !delivered && any_busy {
            let ext_id = wk.0.clone();
            env.port_owners.borrow_mut().insert(port_id, (wk, Some(tid), is_page_js));
            defer_ext_msg_ext(
                env,
                None,
                None,
                false,
                "ISOLATED",
                false,
                false,
                false,
                vec![tid],
                OutExtMsg::PortDisconnect { ext_id, port_id, from_bg: true },
            );
        }
    } else if wk.1 == "__OFFSCREEN__" {
        let _ = with_offscreen(env, &wk.0, |eng| eng.dispatch_port_disconnect(port_id));
    } else {
        let _ = with_bg_if_live(env, &wk.0, |bg| bg.dispatch_port_disconnect(port_id));
    }
    None
}

fn cleanup_tab_ext_state(env: &EnvCore, tab_id: u64) {
    let dead_ports: Vec<(u64, String)> = {
        let mut po = env.port_owners.borrow_mut();
        let mut pi = env.port_initiators.borrow_mut();
        let ids: Vec<(u64, String)> = po
            .iter()
            .filter_map(|(&pid, ((eid, _), tid, _))| (*tid == Some(tab_id)).then(|| (pid, eid.clone())))
            .collect();
        for (pid, _) in &ids {
            po.remove(pid);
            pi.remove(pid);
        }
        ids
    };
    let dead_init_ports: Vec<(u64, ((String, String), Option<u64>, bool))> = {
        let mut pi = env.port_initiators.borrow_mut();
        let mut po = env.port_owners.borrow_mut();
        let ids: Vec<u64> = pi
            .iter()
            .filter_map(|(&pid, (_, tid, _))| (*tid == Some(tab_id)).then_some(pid))
            .collect();
        let mut out = Vec::new();
        for pid in ids {
            pi.remove(&pid);
            if let Some(receiver) = po.remove(&pid) {
                out.push((pid, receiver));
            }
        }
        out
    };
    for (pid, eid) in dead_ports {
        let _ = with_bg_if_live(env, &eid, |bg| bg.dispatch_port_disconnect(pid));
        let _ = with_offscreen(env, &eid, |eng| eng.dispatch_port_disconnect(pid));
        notify_ext_pages_port_disconnect(env, &eid, pid, Some(tab_id), "ISOLATED");
    }
    for (pid, receiver) in dead_init_ports {
        dispatch_port_disconnect_to_endpoint(env, pid, receiver, None, None, None, None);
    }
    env.pending_async_replies.borrow_mut().retain(|_, (tid, _, _, _)| *tid != Some(tab_id));
    env.host_rpc_waiters.borrow_mut().retain(|_, t| !matches!(t, JsTarget::Page(tid) | JsTarget::ContentScript(tid, _) | JsTarget::SubFrame(tid, _) | JsTarget::SubFrameWorld(tid, _, _) if *tid == tab_id));
    cancel_pending_script_evals(env, Some(tab_id), None, None);
}

fn cleanup_subframe_ext_state(env: &EnvCore, tab_id: u64, node: NodeId, frame_id: i64) {
    let sf_prefix = format!("__SF__:{frame_id}:");
    let dead_ports: Vec<(u64, String)> = {
        let mut po = env.port_owners.borrow_mut();
        let mut pi = env.port_initiators.borrow_mut();
        let ids: Vec<(u64, String)> = po
            .iter()
            .filter_map(|(&pid, ((eid, wk), tid, _))| {
                (*tid == Some(tab_id) && wk.starts_with(&sf_prefix)).then(|| (pid, eid.clone()))
            })
            .collect();
        for (pid, _) in &ids {
            po.remove(pid);
            pi.remove(pid);
        }
        ids
    };
    let dead_init_ports: Vec<(u64, ((String, String), Option<u64>, bool))> = {
        let mut pi = env.port_initiators.borrow_mut();
        let mut po = env.port_owners.borrow_mut();
        let ids: Vec<u64> = pi
            .iter()
            .filter_map(|(&pid, ((_, wk), tid, _))| {
                (*tid == Some(tab_id) && wk.starts_with(&sf_prefix)).then_some(pid)
            })
            .collect();
        let mut out = Vec::new();
        for pid in ids {
            pi.remove(&pid);
            if let Some(receiver) = po.remove(&pid) {
                out.push((pid, receiver));
            }
        }
        out
    };
    env.pending_async_replies
        .borrow_mut()
        .retain(|_, (tid, _, (_, wk), _)| !(*tid == Some(tab_id) && wk.starts_with(&sf_prefix)));
    env.host_rpc_waiters.borrow_mut().retain(|_, t| {
        !matches!(
            t,
            JsTarget::SubFrame(tid, nid) | JsTarget::SubFrameWorld(tid, nid, _)
                if *tid == tab_id && *nid == node
        )
    });
    let sf_wk = format!("__SF__:{frame_id}:ISOLATED");
    for (pid, eid) in dead_ports {
        let _ = with_bg_if_live(env, &eid, |bg| bg.dispatch_port_disconnect(pid));
        let _ = with_offscreen(env, &eid, |eng| eng.dispatch_port_disconnect(pid));
        notify_ext_pages_port_disconnect(env, &eid, pid, Some(tab_id), &sf_wk);
    }
    for (pid, receiver) in dead_init_ports {
        dispatch_port_disconnect_to_endpoint(env, pid, receiver, None, None, None, None);
    }
    cancel_pending_script_evals(env, Some(tab_id), Some(frame_id), None);
}

fn cancel_pending_script_evals(
    env: &EnvCore,
    match_tab: Option<u64>,
    match_frame: Option<i64>,
    match_ext: Option<&str>,
) {
    let settled: Vec<(u64, Result<Value, String>)> = {
        let mut evals = env.pending_script_evals.borrow_mut();
        let mut toks = env.script_eval_tokens.borrow_mut();
        let mut dead_tokens: Vec<(u64, u64)> = Vec::new();
        for (&tok, &(outer_rid, fid)) in toks.iter() {
            let matches = match evals.get(&outer_rid) {
                Some(entry) => {
                    match_tab.is_none_or(|t| entry.tab_id == t)
                        && match_frame.is_none_or(|f| fid == f)
                        && match_ext.is_none_or(|e| entry.ext_id == e)
                }
                None => true,
            };
            if matches {
                dead_tokens.push((tok, outer_rid));
            }
        }
        let mut done_rids: Vec<u64> = Vec::new();
        for (tok, outer_rid) in dead_tokens {
            toks.remove(&tok);
            if let Some(entry) = evals.get_mut(&outer_rid) {
                entry.remaining = entry.remaining.saturating_sub(1);
                if entry.remaining == 0 {
                    done_rids.push(outer_rid);
                }
            }
        }
        done_rids.sort_unstable();
        done_rids.dedup();
        let mut out = Vec::with_capacity(done_rids.len());
        for rid in done_rids {
            if let Some(mut entry) = evals.remove(&rid) {
                entry.results.sort_by_key(|(f, _)| *f);
                let final_res = if entry.results.is_empty() {
                    if let Some(e) = entry.first_err {
                        Err(e)
                    } else {
                        Err("Target frame closed".into())
                    }
                } else {
                    let arr = entry
                        .results
                        .into_iter()
                        .map(|(f, v)| json!({ "frameId": f, "result": v }))
                        .collect();
                    Ok(Value::Array(arr))
                };
                out.push((rid, final_res));
            }
        }
        out
    };
    for (rid, res) in settled {
        resolve_host_rpc_reply_env(env, rid, res);
    }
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
if(typeof Response!=="undefined"&&Response.prototype&&Response.prototype.json){const rj=Response.prototype.json;Response.prototype.json=function(){return rj.call(this).then(v=>{if(v&&typeof v==="object"&&(v.adPlacements||v.adSlots||v.playerAds||v.playerResponse))scrub(v);return v;});};}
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
        || url.starts_with("https://microsoftedge.microsoft.com/addons/")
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
    let origin_s = ParsedUrl::parse(referer)
        .or_else(|| base_for_media.clone())
        .map(|u| u.origin())
        .unwrap_or_default();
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

fn shutdown_worker_only() {
    let rt_opt = WORKER_RUNTIME.lock().ok().and_then(|mut g| g.take());
    if let Some(mut rt) = rt_opt {
        let _ = rt.tx.send(WorkerCmd::Shutdown);
        drop(rt.tx);
        if let Some(join) = rt.join.take() {
            let _ = join.join();
        }
    }
    if let Ok(mut q) = PENDING_SYNC_EXTS.lock() {
        q.clear();
    }
    if let Ok(mut q) = PENDING_RELOAD_EXTS.lock() {
        q.clear();
    }
    if let Ok(mut q) = PENDING_CLOSE_OFFSCREEN_REPLIES.lock() {
        q.clear();
    }
    if let Ok(mut q) = PENDING_EVAL_FRAME_IDS.lock() {
        q.clear();
    }
}

pub fn create_env(dir: &Path, dns: &str, _grab: &str, _lean: bool, private: bool) -> windows::core::Result<()> {
    shutdown_worker_only();
    DNS_ON.with(|d| *d.borrow_mut() = dns.into());
    let _ = net::configure_doh(dns);
    sync_adblock_flag();
    let storage_dir = (!private && !dir.as_os_str().is_empty()).then_some(dir);
    if let Some(d) = storage_dir {
        net::init_persistent_http_cache(d);
    }
    let cookie_file = if private { None } else { Some(dir.join("cookies.json")) };
    let ls_file = if private { None } else { Some(dir.join("local_storage.json")) };
    let jar = CookieJar::new(cookie_file);
    let local_storage = OriginStorage::new(ls_file);
    let indexed_db = open_indexed_db_store(storage_dir);
    let cache_storage = open_cache_storage_db(storage_dir);
    let ext = ExtRuntime::new(dir.to_path_buf(), crate::lang::code(), jar.clone());
    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
    let init_adblock = ADBLOCK.get();
    let init_look = LOOK.get();
    let init_tr_cfg = TR_CFG.with(|c| c.borrow().clone());
    let init_dns = dns.to_string();
    let w_ext = ext.clone();
    let w_jar = jar.clone();
    let w_ls = local_storage.clone();
    let w_tx = cmd_tx.clone();
    let handle = std::thread::Builder::new()
        .name("madify-engine-worker".into())
        .stack_size(ENGINE_WORKER_STACK_SIZE)
        .spawn(move || {
            run_engine_worker_loop(
                w_ext,
                w_jar,
                w_ls,
                indexed_db,
                cache_storage,
                private,
                init_adblock,
                init_look,
                init_tr_cfg,
                init_dns,
                cmd_rx,
                w_tx,
                true,
                None,
            );
        })
        .map_err(|_| windows::core::Error::from(E_FAIL))?;
    if let Ok(mut g) = WORKER_RUNTIME.lock() {
        *g = Some(WorkerRuntime {
            tx: cmd_tx.clone(),
            ext: ext.clone(),
            private,
            join: Some(handle),
        });
    }
    let env = Env {
        ext,
        jar,
        local_storage,
        private,
        worker_tx: cmd_tx,
    };
    post(Ev::EnvReady(Ok(env)));
    Ok(())
}

pub struct ViewHandle {
    hwnd_raw: isize,
    jar: Arc<CookieJar>,
    worker_tx: mpsc::Sender<WorkerCmd>,
}

impl ViewHandle {
    pub fn close(&self) {
        engine_bridge::remove_ui_tab(self.hwnd_raw);
        os_uia::remove_uia_snapshot(self.hwnd_raw);
        let _ = self.worker_tx.send(WorkerCmd::ClosePage { hwnd_key: self.hwnd_raw });
        if self.hwnd_raw != 0 {
            unsafe {
                let _ = DestroyWindow(HWND(self.hwnd_raw as _));
            }
        }
    }
}

struct ContextMenuState {
    tab_id: u64,
    page_url: String,
    link_url: Option<String>,
    img_url: Option<String>,
    media_type: Option<&'static str>,
    media_src: Option<String>,
    editable_node: Option<NodeId>,
    sel_text: Option<String>,
    ext_items: Vec<(String, String, String)>,
}

enum PendingScript {
    Inline(String),
    External(String, Option<String>, bool),
}

struct SubFrame {
    frame_id: i64,
    sandbox: SubFrameSandbox,
    jar: Arc<CookieJar>,
    local_storage: Arc<OriginStorage>,
    session_storage: Arc<OriginStorage>,
    url: String,
    doc: Rc<RefCell<Document>>,
    sheets: Vec<Rc<CssSheet>>,
    ext_sheets: Vec<Rc<CssSheet>>,
    injected_ext_sheets: Vec<((String, String), Rc<CssSheet>)>,
    requested_css: HashSet<String>,
    images: HashMap<String, Rc<Image>>,
    svg_scales: HashMap<String, f32>,
    requested_images: HashSet<String>,
    requested_scripts: HashSet<String>,
    layout: Option<LayoutBox>,
    js: JsEngine,
    ext_worlds: HashMap<(String, String), JsEngine>,
    scroll_x: f32,
    scroll_y: f32,
    total_w: f32,
    total_h: f32,
    display_list: Option<Arc<DisplayList>>,
    last_w: i32,
    last_h: i32,
    last_dom_ver: u64,
    last_scale: f32,
    loaded: bool,
    dirty: bool,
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
const MAX_SUBFRAMES: usize = 16;

struct SyncLayoutSnap {
    sheets: Vec<Rc<CssSheet>>,
    sheets_version: u64,
    inline_style_keys: HashSet<(NodeId, u64)>,
    ext_style_nodes: HashSet<NodeId>,
    base_url: String,
    csp_empty: bool,
    dark: bool,
    vw: f32,
    vh: f32,
    zoom: f32,
    focused: Option<NodeId>,
    hovered: Option<NodeId>,
    active: Option<NodeId>,
    img_sizes: HashMap<String, (u32, u32)>,
    box_scrolls: HashMap<NodeId, (f32, f32)>,
    sync_ran: Cell<bool>,
}

impl SyncLayoutSnap {
    fn new(dark: bool, vw: f32, vh: f32, zoom: f32) -> Self {
        Self {
            sheets: Vec::new(),
            sheets_version: 0,
            inline_style_keys: HashSet::new(),
            ext_style_nodes: HashSet::new(),
            base_url: String::new(),
            csp_empty: true,
            dark,
            vw: vw.max(1.0),
            vh: vh.max(1.0),
            zoom: zoom.max(0.25),
            focused: None,
            hovered: None,
            active: None,
            img_sizes: HashMap::new(),
            box_scrolls: HashMap::new(),
            sync_ran: Cell::new(false),
        }
    }
}

fn parse_ext_css_target(raw_key: &str) -> (&str, bool, Option<Vec<i64>>) {
    if let Some(rest) = raw_key.strip_prefix("__all_frames__:") {
        return (rest, true, None);
    }
    if let Some(rest) = raw_key.strip_prefix("__frames__:") {
        if let Some((ids_str, k)) = rest.split_once(':') {
            let ids: Vec<i64> = ids_str
                .split(',')
                .filter_map(|s| s.trim().parse::<i64>().ok())
                .collect();
            return (k, false, Some(ids));
        }
    }
    (raw_key, false, None)
}

struct PageState {
    tab_id: u64,
    hwnd_key: isize,
    env: EnvCore,
    burn: bool,
    private: bool,
    tab_visible: bool,
    paper_rgb: u32,
    dpi: u32,
    frame_dirty: bool,
    jar: Arc<CookieJar>,
    local_storage: Arc<OriginStorage>,
    session_storage: Arc<OriginStorage>,
    layout_bridge: Rc<RefCell<LayoutBridge>>,
    sync_layout_snap: Rc<RefCell<SyncLayoutSnap>>,
    sync_fonts: Rc<RefCell<FontCache>>,
    media_states: Rc<RefCell<HashMap<NodeId, MediaStateSnapshot>>>,
    media_nodes: HashSet<NodeId>,
    media_snaps: HashMap<NodeId, MediaUiSnap>,
    media_meta_emitted: HashSet<NodeId>,
    pending_media_ops: Vec<MediaUiOp>,
    media_fetch_retried: HashSet<NodeId>,
    select_defaults: HashMap<NodeId, Option<NodeId>>,
    autoplay_started: HashSet<NodeId>,
    last_audio_playing: bool,
    tab_muted: bool,
    pip_node: Option<NodeId>,
    fullscreen_node: Option<NodeId>,
    box_scrolls: HashMap<NodeId, (f32, f32)>,
    ws_txs: HashMap<u64, mpsc::Sender<WsOut>>,
    doc: Rc<RefCell<Document>>,
    raw_html: String,
    sheets: Vec<(Option<(String, String)>, Rc<CssSheet>)>,
    sheets_version: u64,
    compiled_style_index: Option<css::CompiledStyleIndex>,
    style_index_key: (u64, bool, i32, i32),
    prev_match_state: dom::MatchState,
    layout_cache: layout::LayoutCache,
    img_version: u64,
    last_layout_key: (i32, i32, u32, Option<NodeId>, u64, u64),
    #[allow(dead_code)]
    relayout_count: u64,
    loaded_css: HashMap<String, Rc<CssSheet>>,
    inline_sheet_cache: HashMap<(NodeId, u64), Rc<CssSheet>>,
    last_style_sig: u64,
    layout: Option<LayoutBox>,
    total_w: f32,
    total_h: f32,
    images: HashMap<String, Rc<Image>>,
    image_order: VecDeque<String>,
    svg_scales: HashMap<String, f32>,
    requested_images: HashSet<String>,
    requested_css: HashSet<String>,
    favicon_queue: VecDeque<String>,
    seen_scripts: HashSet<NodeId>,
    last_title: String,
    in_observer_flush: bool,
    csp: CspPolicySet,
    ext_style_nodes: HashSet<NodeId>,
    js: JsEngine,
    ext_worlds: HashMap<(String, String), JsEngine>,
    ready_state: &'static str,
    subframes: HashMap<NodeId, SubFrame>,
    next_frame_id: i64,
    requested_iframes: HashMap<NodeId, String>,
    focused_subframe: Option<(NodeId, NodeId)>,
    focused_subframe_sel_all: bool,
    requested_fonts: HashSet<String>,
    modules: ModuleGraph,
    pending_scripts: VecDeque<PendingScript>,
    waiting_script: Option<String>,
    defer_scripts: Vec<(String, Option<String>)>,
    base_url_override: Option<String>,
    last_dom_ver: u64,
    doc_seq: u64,
    pending_nav: Option<(u64, String, bool, String)>,
    pending_nav_is_post: bool,
    subresource_cache_mode: CacheMode,
    pending_replace: bool,
    pending_hist_idx: Option<usize>,
    pending_transition: &'static str,
    ready_dispatched: bool,
    pending_hash: Option<String>,
    opened_by_script: bool,
    meta_refresh: Option<(Instant, String, bool)>,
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
    focused_caret: usize,
    focused_sel: Option<usize>,
    focused_initial_val: String,
    active: Option<NodeId>,
    mouse_down_node: Option<NodeId>,
    mouse_down_pos: (f32, f32),
    cursor: CursorKind,
    drag_start: Option<(f32, f32)>,
    selection: Option<TextSel>,
    last_mouse: (i32, i32),
    find_open: bool,
    find_focused: bool,
    find_sel_all: bool,
    find_query: String,
    find_matches: Vec<FindMatch>,
    find_idx: usize,
    ime_preedit: String,
    ime_composing: bool,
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
    pending_context_menu: Option<ContextMenuState>,
    pending_select_menu: Option<(NodeId, Vec<Option<(NodeId, String)>>)>,
    measure_deadlines: Vec<Instant>,
    published_blobs: Vec<String>,
    last_bg_tick: Option<Instant>,
    suspended: bool,
}

fn collect_script_nonces(doc: &Document, base: &ParsedUrl) -> Vec<Option<String>> {
    let mut out = Vec::new();
    for id in doc.iter_elements(doc.root) {
        let Some(e) = doc.elem(id) else { continue };
        if e.tag != "script" {
            continue;
        }
        let kind = e.get_attr("type").unwrap_or("").trim().to_ascii_lowercase();
        let is_module = kind == "module";
        if !kind.is_empty()
            && !is_module
            && !matches!(kind.as_str(), "text/javascript" | "application/javascript")
        {
            continue;
        }
        let nonce = e.get_attr("nonce").map(str::to_string);
        if let Some(src) = e.get_attr("src").filter(|s| !s.is_empty()) {
            if base.resolve(src).is_some() {
                out.push(nonce);
            }
        } else if !doc.text_content(id).trim().is_empty() {
            out.push(nonce);
        }
    }
    out
}

fn subframe_embedding_allowed(
    headers: &[(String, String)],
    parent_url: &str,
    sub_url: &str,
) -> bool {
    let mut sub_csp = CspPolicySet::default();
    let mut xfo_values: Vec<&str> = Vec::new();
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-security-policy") {
            sub_csp.add_header(v, false);
        } else if k.eq_ignore_ascii_case("content-security-policy-report-only") {
            sub_csp.add_header(v, true);
        } else if k.eq_ignore_ascii_case("x-frame-options") {
            xfo_values.push(v.as_str());
        }
    }
    if !sub_csp.allows_frame_ancestor(parent_url, sub_url) {
        return false;
    }
    if !sub_csp.has_enforced_frame_ancestors() {
        for xfo in xfo_values {
            if !check_x_frame_options(xfo, parent_url, sub_url) {
                return false;
            }
        }
    }
    true
}

impl PageState {
    fn csp_allows_url(&self, directive: CspDirective, url: &str) -> bool {
        self.csp.is_empty() || self.csp.allows_url(directive, url, &self.url)
    }

    fn csp_allows_script_url(&self, url: &str, nonce: Option<&str>, parser_inserted: bool) -> bool {
        self.csp.is_empty()
            || self.csp.allows_script_url(CspDirective::ScriptSrcElem, url, &self.url, nonce, parser_inserted)
    }

    fn mark_dirty(&mut self) {
        self.frame_dirty = true;
    }

    fn queue_media_op(&mut self, op: MediaUiOp) {
        if let MediaUiOp::SyncBounds(_) = &op {
            if matches!(self.pending_media_ops.last(), Some(MediaUiOp::SyncBounds(_))) {
                self.pending_media_ops.pop();
            }
        }
        self.pending_media_ops.push(op);
    }

    fn flush_media_ops(&mut self) {
        if !self.pending_media_ops.is_empty() {
            let ops = std::mem::take(&mut self.pending_media_ops);
            engine_bridge::post_ui_msg(UiMsg::MediaOps {
                hwnd_key: self.hwnd_key,
                ops,
            });
        }
    }

    fn publish_blob_if_present(&mut self, url: &str) {
        let trimmed = url.trim_start();
        if !trimmed.as_bytes().get(..5).is_some_and(|p| p.eq_ignore_ascii_case(b"blob:")) {
            return;
        }
        let resolved = self
            .js
            .resolve_blob_url(trimmed)
            .or_else(|| self.ext_worlds.values().find_map(|w| w.resolve_blob_url(trimmed)))
            .or_else(|| {
                self.subframes.values().find_map(|sf| {
                    sf.js
                        .resolve_blob_url(trimmed)
                        .or_else(|| sf.ext_worlds.values().find_map(|w| w.resolve_blob_url(trimmed)))
                })
            });
        if let Some((bytes, mime)) = resolved {
            engine_bridge::set_shared_blob(trimmed.to_string(), bytes, mime);
            if !self.published_blobs.iter().any(|u| u == trimmed) {
                self.published_blobs.push(trimmed.to_string());
            }
        }
    }

    fn clear_published_blobs(&mut self) {
        if !self.published_blobs.is_empty() {
            let urls = std::mem::take(&mut self.published_blobs);
            engine_bridge::remove_shared_blobs(&urls);
        }
    }

    fn compute_ime_rect(&self) -> Option<(i32, i32, i32)> {
        let scale = self.effective_scale();
        if self.find_open && self.find_focused {
            let has_v = self.total_h > self.vh as f32;
            let bar_w = 280.min((self.vw - 24).max(120));
            let right_pad = if has_v { 16 } else { 10 };
            return Some(((self.vw - right_pad - bar_w + 16).max(0), 36, 20));
        }
        if self.inspector_open && self.focused.is_none() && self.focused_subframe.is_none() {
            return Some((32, (self.vh - 24).max(0), 18));
        }
        let fid = self.focused?;
        let origin = self.layout_bridge.borrow().screen_rects.get(&fid).copied();
        if let Some((sx, sy, sw, sh)) = origin {
            let (val, multiline, password) = {
                let d = self.doc.borrow();
                d.elem(fid)
                    .map(|e| {
                        let ml = e.tag == "textarea";
                        let pw = e.tag == "input"
                            && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password"));
                        (e.value.clone(), ml, pw)
                    })
                    .unwrap_or_else(|| (String::new(), false, false))
            };
            let disp = if password { "•".repeat(val.chars().count()) } else { val };
            let (font_px, bold, italic, mono, families, _, _) = input_style_and_box(self, fid);
            let (cx, cy) = compute_input_caret_xy(
                &disp,
                font_px,
                bold,
                italic,
                mono,
                &families,
                sw * scale,
                sh * scale,
                multiline,
                self.focused_caret,
            );
            Some((
                (sx * scale + cx).round() as i32,
                (sy * scale + cy).round() as i32,
                (font_px * 1.2).round().max(12.0) as i32,
            ))
        } else {
            Some((16, 32, 16))
        }
    }

    fn build_committed_frame(&mut self) -> (CommittedFrame, Option<(i32, i32, i32)>) {
        let (w, h) = (self.vw.max(1), self.vh.max(1));
        let p_media = self.paint_media_map();
        let mut dl = if let Some((fs_vid, bar_h)) = self
            .fullscreen_video_and_bar_h()
            .filter(|_| self.reader_overlay.is_none())
        {
            let mstate = p_media.get(&fs_vid).copied().unwrap_or((false, 0.0, 0.0, false));
            let scale = self.effective_scale();
            record_fullscreen_video_bar(w, h, bar_h, scale, mstate)
        } else if let Some(ov) = self.reader_overlay.as_ref() {
            let empty_imgs = HashMap::new();
            let empty_iframes: HashMap<NodeId, (Arc<DisplayList>, i32, i32)> = HashMap::new();
            let po = PaintOverlay {
                selection_2d: None,
                find_matches: &[],
                find_cur: 0,
                caret: None,
                ime_preedit: None,
                iframes: &empty_iframes,
            };
            record_page_v2(
                &ov.layout,
                &empty_imgs,
                w,
                h,
                0.0,
                ov.scroll_y,
                ov.total_w,
                ov.total_h,
                &po,
                None,
                None,
                ov.paper_rgb,
                &mut self.fonts,
                None,
                None,
            )
        } else {
            self.prepare_subframes();
            if let Some(root) = self.layout.as_ref() {
                let (sx, sy, tw, th, sel, paper) = (
                    self.scroll_x,
                    self.scroll_y,
                    self.total_w,
                    self.total_h,
                    self.selection,
                    self.paper_rgb,
                );
                let fbar = self.find_open.then(|| FindOverlay {
                    query: &self.find_query,
                    active_idx: self.find_idx,
                    total: self.find_matches.len(),
                });
                let qtip = self.quick_tip.as_ref().map(|q| QuickTip {
                    x: q.x,
                    y: q.y,
                    text: &q.text,
                    src_lang: &q.src_lang,
                    dst_lang: &q.dst_lang,
                    phonetic: &q.phonetic,
                    dict: &q.dict,
                    dark: self.dark,
                    error: q.error,
                });
                let find_active = self.find_open && self.find_focused;
                let caret = if find_active {
                    None
                } else {
                    self.focused.map(|node| InputCaret {
                        node,
                        caret: self.focused_caret,
                        sel_anchor: self.focused_sel,
                    })
                };
                let ime_pre = if (find_active || self.focused.is_some()) && !self.ime_preedit.is_empty() {
                    Some(self.ime_preedit.as_str())
                } else {
                    None
                };
                let iframe_map: HashMap<NodeId, (Arc<DisplayList>, i32, i32)> = self
                    .subframes
                    .iter()
                    .filter_map(|(&nid, sf)| {
                        sf.display_list
                            .as_ref()
                            .map(|d| (nid, (Arc::clone(d), sf.last_w, sf.last_h)))
                    })
                    .collect();
                let po = PaintOverlay {
                    selection_2d: sel,
                    find_matches: &self.find_matches,
                    find_cur: self.find_idx,
                    caret,
                    ime_preedit: ime_pre,
                    iframes: &iframe_map,
                };
                let doc_ref = self.doc.borrow();
                record_page_v2(
                    root,
                    &self.images,
                    w,
                    h,
                    sx,
                    sy,
                    tw,
                    th,
                    &po,
                    fbar.as_ref(),
                    qtip.as_ref(),
                    paper,
                    &mut self.fonts,
                    Some(&doc_ref.canvases),
                    Some(&p_media),
                )
            } else {
                DisplayList::empty(w, h, argb_from_rgb(self.paper_rgb))
            }
        };
        if self.inspector_open {
            let console_rows: Vec<(u8, String)> = self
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
            let doc_nodes = self.doc.borrow().nodes.len();
            let dom_summary = format!("DOM: {} nodes | {} CSS | {}", doc_nodes, self.sheets.len(), self.url);
            let net_rows: Vec<(u16, String, usize)> = self.net_log.iter().cloned().collect();
            let insp = InspectorOverlay {
                console: &console_rows,
                dom_summary: &dom_summary,
                network: &net_rows,
                repl_input: &self.inspector_repl,
                dark: self.dark,
                height: 220,
            };
            let insp_ime = (!(self.find_open && self.find_focused)
                && self.focused.is_none()
                && self.focused_subframe.is_none()
                && !self.ime_preedit.is_empty())
                .then_some(self.ime_preedit.as_str());
            record_inspector_overlay_with_ime(&mut dl, &insp, insp_ime, w, h, &mut self.fonts);
        }
        let (wf_gen, wf_blobs) = self.fonts.webfonts.sfnt_blobs();
        let frame = CommittedFrame {
            display_list: Arc::new(dl),
            webfonts: (wf_gen, Arc::from(wf_blobs)),
        };
        let ime_rect = self.compute_ime_rect();
        (frame, ime_rect)
    }

    fn effective_scale(&self) -> f32 {
        self.zoom.max(0.25) * self.dpr().max(1.0)
    }

    fn snapshot_style_nodes_if_csp(&self) -> Option<(u64, usize, HashSet<NodeId>)> {
        if self.csp.is_empty() {
            return None;
        }
        let d = self.doc.borrow();
        let mut existing = HashSet::new();
        for (idx, n) in d.nodes.iter().enumerate() {
            if let dom::NodeKind::Element(e) = &n.kind {
                if e.tag == "style" {
                    existing.insert(NodeId(idx));
                }
            }
        }
        Some((d.mutation_ver, d.nodes.len(), existing))
    }

    fn record_new_ext_styles(&mut self, snap: Option<(u64, usize, HashSet<NodeId>)>) {
        let Some((ver0, len0, existing)) = snap else {
            return;
        };
        let added = {
            let d = self.doc.borrow();
            if d.mutation_ver == ver0 && d.nodes.len() == len0 {
                return;
            }
            let mut out = Vec::new();
            for (idx, n) in d.nodes.iter().enumerate() {
                if let dom::NodeKind::Element(e) = &n.kind {
                    if e.tag == "style" {
                        let nid = NodeId(idx);
                        if !existing.contains(&nid) {
                            out.push(nid);
                        }
                    }
                }
            }
            out
        };
        if !added.is_empty() {
            for nid in added {
                self.ext_style_nodes.insert(nid);
            }
            self.last_style_sig = 0;
            if let Ok(mut s) = self.sync_layout_snap.try_borrow_mut() {
                s.ext_style_nodes = self.ext_style_nodes.clone();
            }
        }
    }

    fn compute_layout_img_sizes(&self, doc: &Document, scale: f32) -> HashMap<String, (u32, u32)> {
        let mut img_sizes: HashMap<String, (u32, u32)> = self
            .images
            .iter()
            .map(|(k, img)| {
                let (w, h) = img.size();
                let svg_s = self.svg_scales.get(k).copied().filter(|s| *s > 1.0);
                let (lw, lh) = if let Some(s) = svg_s {
                    (
                        (w.max(1) as f32 / s).round().max(1.0) as u32,
                        (h.max(1) as f32 / s).round().max(1.0) as u32,
                    )
                } else {
                    (w.max(1) as u32, h.max(1) as u32)
                };
                (k.clone(), (lw, lh))
            })
            .collect();
        if scale > 1.0 {
            for id in doc.iter_elements(doc.root) {
                let Some(e) = doc.elem(id) else { continue };
                if e.tag != "img" {
                    continue;
                }
                let Some((src_hi, d_hi)) = doc.effective_img_src_with_density(id, scale) else {
                    continue;
                };
                let Some((src_1, d_1)) = doc.effective_img_src_with_density(id, 1.0) else {
                    continue;
                };
                if src_hi != src_1 && d_hi > d_1.max(1.0) {
                    if let (Some(img_hi), Some(img_1)) =
                        (self.images.get(&src_hi), self.images.get(&src_1))
                    {
                        if Rc::ptr_eq(img_hi, img_1) {
                            let (w, h) = img_hi.size();
                            let ratio = d_1.max(1.0) / d_hi;
                            img_sizes.insert(
                                src_1,
                                (
                                    (w.max(1) as f32 * ratio).round().max(1.0) as u32,
                                    (h.max(1) as f32 * ratio).round().max(1.0) as u32,
                                ),
                            );
                        }
                    }
                }
            }
        }
        img_sizes
    }

    fn update_sync_layout_snap_with_imgs(&self, img_sizes: Option<HashMap<String, (u32, u32)>>) {
        let scale = self.effective_scale();
        let resolved_imgs = img_sizes.unwrap_or_else(|| {
            let d = self.doc.borrow();
            self.compute_layout_img_sizes(&d, scale)
        });
        if let Ok(mut snap) = self.sync_layout_snap.try_borrow_mut() {
            snap.sheets = self.sheets.iter().map(|(_, s)| Rc::clone(s)).collect();
            snap.sheets_version = self.sheets_version;
            snap.inline_style_keys = self.inline_sheet_cache.keys().copied().collect();
            snap.ext_style_nodes = self.ext_style_nodes.clone();
            snap.base_url = self
                .base_url_override
                .clone()
                .unwrap_or_else(|| self.url.clone());
            snap.csp_empty = self.csp.is_empty();
            snap.dark = self.dark;
            snap.vw = self.vw.max(1) as f32;
            snap.vh = self.vh.max(1) as f32;
            snap.zoom = scale;
            snap.focused = self.focused;
            snap.hovered = self.hovered;
            snap.active = self.active;
            snap.img_sizes = resolved_imgs;
            snap.box_scrolls = self.box_scrolls.clone();
        }
    }

    fn update_sync_layout_snap(&self) {
        self.update_sync_layout_snap_with_imgs(None);
    }

    fn install_sync_layout_hook(&self) {
        let doc = Rc::clone(&self.doc);
        let snap = Rc::clone(&self.sync_layout_snap);
        let fonts = Rc::clone(&self.sync_fonts);
        let bridge_weak = Rc::downgrade(&self.layout_bridge);
        let mut cached_index: Option<((u64, bool, i32, i32), css::CompiledStyleIndex)> = None;
        let hook: Rc<RefCell<dyn FnMut()>> = Rc::new(RefCell::new(move || {
            let Some(bridge_rc) = bridge_weak.upgrade() else {
                return;
            };
            let (cur_ver, sx_css, sy_css) = {
                let Ok(d) = doc.try_borrow() else { return; };
                let Ok(lb) = bridge_rc.try_borrow() else { return; };
                let ver = d.mutation_ver;
                if ver == lb.last_layout_ver.get() {
                    return;
                }
                (ver, lb.scroll_x, lb.scroll_y)
            };

            let Ok(d) = doc.try_borrow() else { return; };
            let Ok(s) = snap.try_borrow() else { return; };
            let Ok(f) = fonts.try_borrow() else { return; };

            let scale = s.zoom.max(0.25);
            let inv_scale = 1.0 / scale;
            let vw_px = s.vw.max(1.0);
            let vh_px = s.vh.max(1.0);
            let eff_vw = (vw_px * inv_scale).max(1.0);
            let eff_vh = (vh_px * inv_scale).max(1.0);

            let mut extra_sheets: Vec<Rc<CssSheet>> = Vec::new();
            for (idx, n) in d.nodes.iter().enumerate() {
                if n.parent.is_none() {
                    continue;
                }
                let dom::NodeKind::Element(e) = &n.kind else {
                    continue;
                };
                if e.tag != "style" {
                    continue;
                }
                let id = NodeId(idx);
                if !s.csp_empty && !s.ext_style_nodes.contains(&id) {
                    continue;
                }
                let css_txt = d.text_content(id);
                let th = fnv1a_bytes(&[css_txt.as_bytes()]);
                if !s.inline_style_keys.contains(&(id, th)) {
                    extra_sheets.push(Rc::new(css::parse_css_with_base(
                        &css_txt,
                        (!s.base_url.is_empty()).then(|| s.base_url.clone()),
                    )));
                }
            }

            let (styles, pseudos, root, total_h) = if extra_sheets.is_empty() {
                let idx_key = (
                    s.sheets_version,
                    s.dark,
                    eff_vw.round() as i32,
                    eff_vh.round() as i32,
                );
                if cached_index.as_ref().is_none_or(|(k, _)| *k != idx_key) {
                    cached_index = Some((
                        idx_key,
                        css::CompiledStyleIndex::build(&s.sheets, s.dark, eff_vw, eff_vh),
                    ));
                }
                let index = &cached_index.as_ref().expect("cached sync index").1;
                let styles = css::compute_styles_with_index(
                    &d,
                    index,
                    s.dark,
                    eff_vw,
                    eff_vh,
                    s.hovered,
                    s.focused,
                    s.active,
                );
                let pseudos = css::compute_pseudo_styles_with_index(
                    &d,
                    index,
                    s.dark,
                    eff_vw,
                    eff_vh,
                    s.hovered,
                    s.focused,
                    s.active,
                    &styles,
                );
                let metrics = f.metrics();
                let container_env = layout::LayoutContainerEnv {
                    index,
                    dark: s.dark,
                    vw: eff_vw,
                    vh: eff_vh,
                    match_state: dom::MatchState {
                        hovered: s.hovered,
                        focused: s.focused,
                        active: s.active,
                    },
                };
                let (root, total_h) = layout::build_layout_ng(
                    &d,
                    &styles,
                    vw_px,
                    vh_px,
                    scale,
                    s.focused,
                    &metrics,
                    &s.img_sizes,
                    &s.box_scrolls,
                    Some(&pseudos),
                    None,
                    Some(&container_env),
                );
                (styles, pseudos, root, total_h)
            } else {
                let mut all_sheets = Vec::with_capacity(s.sheets.len() + extra_sheets.len());
                all_sheets.extend(s.sheets.iter().cloned());
                all_sheets.extend(extra_sheets);
                let index = css::CompiledStyleIndex::build(&all_sheets, s.dark, eff_vw, eff_vh);
                let styles = css::compute_styles_with_index(
                    &d,
                    &index,
                    s.dark,
                    eff_vw,
                    eff_vh,
                    s.hovered,
                    s.focused,
                    s.active,
                );
                let pseudos = css::compute_pseudo_styles_with_index(
                    &d,
                    &index,
                    s.dark,
                    eff_vw,
                    eff_vh,
                    s.hovered,
                    s.focused,
                    s.active,
                    &styles,
                );
                let metrics = f.metrics();
                let container_env = layout::LayoutContainerEnv {
                    index: &index,
                    dark: s.dark,
                    vw: eff_vw,
                    vh: eff_vh,
                    match_state: dom::MatchState {
                        hovered: s.hovered,
                        focused: s.focused,
                        active: s.active,
                    },
                };
                let (root, total_h) = layout::build_layout_ng(
                    &d,
                    &styles,
                    vw_px,
                    vh_px,
                    scale,
                    s.focused,
                    &metrics,
                    &s.img_sizes,
                    &s.box_scrolls,
                    Some(&pseudos),
                    None,
                    Some(&container_env),
                );
                (styles, pseudos, root, total_h)
            };

            let total_w = max_content_width(&root);
            let mut rects = HashMap::new();
            collect_node_rects(&root, inv_scale, &mut rects);
            let mut screen_rects = HashMap::new();
            collect_screen_rects(
                &root,
                sx_css * scale,
                sy_css * scale,
                0.0,
                false,
                inv_scale,
                &mut screen_rects,
            );
            let mut box_scrolls = HashMap::new();
            collect_box_scrolls(&root, inv_scale, &mut box_scrolls);
            s.sync_ran.set(true);
            drop(f);
            drop(s);
            drop(d);

            if let Ok(mut lb) = bridge_rc.try_borrow_mut() {
                lb.styles = styles;
                lb.pseudo_before = pseudos.before;
                lb.pseudo_after = pseudos.after;
                lb.node_rects = rects;
                lb.screen_rects = screen_rects;
                lb.box_scrolls = box_scrolls;
                lb.total_w = total_w * inv_scale;
                lb.total_h = total_h * inv_scale;
                lb.vw = eff_vw;
                lb.vh = eff_vh;
                lb.last_layout_ver.set(cur_ver);
            };
        }));
        if let Ok(mut lb) = self.layout_bridge.try_borrow_mut() {
            lb.sync_layout_hook = Some(hook);
            lb.last_layout_ver.set(u64::MAX);
        }
    }

    fn inject_ext_css_in_frames(
        &mut self,
        ext_id: &str,
        key: &str,
        css_src: &str,
        all_frames: bool,
        frame_ids: Option<&[i64]>,
    ) {
        let sheet = Rc::new(css::parse_css_with_base(
            css_src,
            Some(format!("chrome-extension://{ext_id}/")),
        ));
        let eff_key = if key.is_empty() {
            "__inject__".to_string()
        } else {
            key.to_string()
        };
        let run_main = frame_ids.is_none_or(|ids| ids.contains(&0));
        if run_main {
            let seq = self.nav_seq;
            self.queue_sheet_fonts(seq, sheet.as_ref());
            self.sheets
                .push((Some((ext_id.to_string(), eff_key.clone())), Rc::clone(&sheet)));
            self.sheets_version = self.sheets_version.wrapping_add(1);
        }
        let mut any_sf = false;
        for sf in self.subframes.values_mut() {
            let targeted = match frame_ids {
                Some(ids) => ids.contains(&sf.frame_id),
                None => all_frames,
            };
            if targeted && !sf.sandbox.opaque_origin() {
                sf.injected_ext_sheets
                    .push(((ext_id.to_string(), eff_key.clone()), Rc::clone(&sheet)));
                sf.sheets.push(Rc::clone(&sheet));
                sf.dirty = true;
                any_sf = true;
            }
        }
        if run_main {
            self.relayout();
        } else if any_sf {
            self.mark_dirty();
        }
    }

    fn remove_ext_css_in_frames(
        &mut self,
        ext_id: &str,
        key: &str,
        all_frames: bool,
        frame_ids: Option<&[i64]>,
    ) {
        let key_opt = (!key.is_empty()).then_some(key);
        let run_main = frame_ids.is_none_or(|ids| ids.contains(&0));
        let mut main_changed = false;
        if run_main {
            let before = self.sheets.len();
            self.sheets.retain(|(owner, _)| match (owner.as_ref(), key_opt) {
                (Some((oid, ok)), Some(k)) => !(oid == ext_id && ok == k),
                (Some((oid, ok)), None) => !(oid == ext_id && ok != "__manifest__"),
                (None, _) => true,
            });
            if self.sheets.len() != before {
                self.sheets_version = self.sheets_version.wrapping_add(1);
                main_changed = true;
            }
        }
        let mut any_sf = false;
        for sf in self.subframes.values_mut() {
            let targeted = match frame_ids {
                Some(ids) => ids.contains(&sf.frame_id),
                None => all_frames,
            };
            if !targeted {
                continue;
            }
            let before = sf.injected_ext_sheets.len();
            sf.injected_ext_sheets.retain(|((oid, ok), _)| match key_opt {
                Some(k) => !(oid == ext_id && ok == k),
                None => oid != ext_id,
            });
            if sf.injected_ext_sheets.len() != before {
                let mut merged: Vec<Rc<CssSheet>> = sf
                    .doc
                    .borrow()
                    .inline_styles()
                    .into_iter()
                    .map(|s| Rc::new(css::parse_css_with_base(&s, Some(sf.url.clone()))))
                    .collect();
                merged.extend(sf.ext_sheets.iter().cloned());
                merged.extend(sf.injected_ext_sheets.iter().map(|(_, s)| Rc::clone(s)));
                sf.sheets = merged;
                sf.dirty = true;
                any_sf = true;
            }
        }
        if main_changed || run_main {
            self.relayout();
        } else if any_sf {
            self.mark_dirty();
        }
    }

    fn sync_page_selection_text(&self) {
        let txt = self
            .selection
            .and_then(|sel| {
                self.layout
                    .as_ref()
                    .map(|r| extract_selected_text_2d_scrolled(r, sel, self.scroll_x, self.scroll_y, &HashMap::new()))
            })
            .unwrap_or_default();
        self.layout_bridge.borrow_mut().selection_text = txt;
    }

    fn set_ready_state_all(&mut self, state: &'static str) {
        self.ready_state = state;
        self.js.set_ready_state(state);
        for w in self.ext_worlds.values_mut() {
            w.set_ready_state(state);
        }
    }

    fn update_media_queries_all(&mut self) {
        self.js.update_media_queries();
        if !self.ext_worlds.is_empty() {
            let before = self.snapshot_style_nodes_if_csp();
            for w in self.ext_worlds.values_mut() {
                w.update_media_queries();
            }
            self.record_new_ext_styles(before);
        }
    }

    fn dispatch_window_event_all(&mut self, ev_type: &str) {
        self.js.dispatch_window_event(ev_type);
        if !self.ext_worlds.is_empty() {
            let before = self.snapshot_style_nodes_if_csp();
            for w in self.ext_worlds.values_mut() {
                w.dispatch_window_event(ev_type);
            }
            self.record_new_ext_styles(before);
        }
    }

    fn dispatch_event_all(&mut self, node: NodeId, ev_type: &str) -> bool {
        self.js.dispatch_event(node, ev_type);
        let mut prevented = self.js.was_prevented();
        if !self.ext_worlds.is_empty() {
            let before = self.snapshot_style_nodes_if_csp();
            for w in self.ext_worlds.values_mut() {
                w.dispatch_event(node, ev_type);
                prevented |= w.was_prevented();
            }
            self.record_new_ext_styles(before);
        }
        prevented
    }

    fn dispatch_mouse_event_all(&mut self, target: NodeId, ev_type: &str, init: &MouseEvInit) -> bool {
        self.js.dispatch_mouse_event(target, ev_type, init);
        let mut prevented = self.js.was_prevented();
        if !self.ext_worlds.is_empty() {
            let before = self.snapshot_style_nodes_if_csp();
            for w in self.ext_worlds.values_mut() {
                w.dispatch_mouse_event(target, ev_type, init);
                prevented |= w.was_prevented();
            }
            self.record_new_ext_styles(before);
        }
        prevented
    }

    fn dispatch_wheel_event_all(&mut self, target: NodeId, init: &MouseEvInit, dx: f32, dy: f32) -> bool {
        self.js.dispatch_wheel_event(target, init, dx, dy);
        let mut prevented = self.js.was_prevented();
        if !self.ext_worlds.is_empty() {
            let before = self.snapshot_style_nodes_if_csp();
            for w in self.ext_worlds.values_mut() {
                w.dispatch_wheel_event(target, init, dx, dy);
                prevented |= w.was_prevented();
            }
            self.record_new_ext_styles(before);
        }
        prevented
    }

    fn dispatch_focus_event_all(&mut self, target: NodeId, ev_type: &str, related: Option<NodeId>) {
        self.js.dispatch_focus_event(target, ev_type, related);
        if !self.ext_worlds.is_empty() {
            let before = self.snapshot_style_nodes_if_csp();
            for w in self.ext_worlds.values_mut() {
                w.dispatch_focus_event(target, ev_type, related);
            }
            self.record_new_ext_styles(before);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_keyboard_event_all(
        &mut self,
        target: NodeId,
        ev_type: &str,
        key: &str,
        code: &str,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> bool {
        self.js.dispatch_keyboard_event(target, ev_type, key, code, ctrl, shift, alt);
        let mut prevented = self.js.was_prevented();
        if !self.ext_worlds.is_empty() {
            let before = self.snapshot_style_nodes_if_csp();
            for w in self.ext_worlds.values_mut() {
                w.dispatch_keyboard_event(target, ev_type, key, code, ctrl, shift, alt);
                prevented |= w.was_prevented();
            }
            self.record_new_ext_styles(before);
        }
        prevented
    }

    fn dispatch_media_event_all(&mut self, target: NodeId, ev_type: &str) {
        self.js.dispatch_media_event(target, ev_type);
        if !self.ext_worlds.is_empty() {
            let before = self.snapshot_style_nodes_if_csp();
            for w in self.ext_worlds.values_mut() {
                w.dispatch_media_event(target, ev_type);
            }
            self.record_new_ext_styles(before);
        }
    }

    fn set_fullscreen_state(&mut self, target: Option<NodeId>, notify_host: bool, from_js: bool) {
        if self.fullscreen_node == target {
            if !from_js && target.is_none() {
                let _ = self.js.eval("if(document.fullscreenElement)document.exitFullscreen();");
                self.js.ctx.out_media_cmds.retain(|c| !matches!(c, OutMediaCmd::ExitFullscreen));
            }
            return;
        }
        let prev = self.fullscreen_node;
        self.fullscreen_node = target;
        if !from_js {
            if let Some(nid) = target {
                let vid_idx = {
                    let d = self.doc.borrow();
                    d.get_elements_by_tag_name(d.root, "video")
                        .iter()
                        .position(|&id| id == nid)
                };
                if let Some(i) = vid_idx {
                    let _ = self.js.eval(&format!(
                        "var __mfv=document.getElementsByTagName('video')[{i}];if(__mfv&&__mfv.requestFullscreen)__mfv.requestFullscreen();"
                    ));
                    self.js
                        .ctx
                        .out_media_cmds
                        .retain(|c| !matches!(c, OutMediaCmd::RequestFullscreen(n) if *n == nid));
                }
            } else {
                let _ = self.js.eval("if(document.fullscreenElement)document.exitFullscreen();");
                self.js
                    .ctx
                    .out_media_cmds
                    .retain(|c| !matches!(c, OutMediaCmd::ExitFullscreen));
            }
        }
        let ev_target = target.or(prev).unwrap_or_else(|| self.doc.borrow().root);
        self.dispatch_event_all(ev_target, "fullscreenchange");
        self.sync_media_bounds();
        if notify_host {
            post(Ev::PageFullscreen(self.tab_id, target.is_some()));
        }
        self.mark_dirty();
    }

    fn update_find_matches(&mut self) {
        if self.find_query.trim().is_empty() {
            self.find_matches.clear();
            self.find_idx = 0;
        } else if let Some(root) = self.layout.as_ref() {
            self.find_matches = find_text_matches_ext(root, &self.find_query, &HashMap::new());
            if self.find_matches.is_empty() {
                self.find_idx = 0;
            } else {
                self.find_idx %= self.find_matches.len();
                self.scroll_to_active_match();
            }
        }
        self.mark_dirty();
    }

    fn apply_box_scroll_in_place(&mut self, target: NodeId, css_sx: f32, css_sy: f32) -> bool {
        let scale = self.effective_scale();
        let clamped = match self.layout.as_mut() {
            Some(root) => layout::update_box_scroll_in_place(root, target, css_sx * scale, css_sy * scale),
            None => None,
        };
        let Some((clamped_phys_x, clamped_phys_y)) = clamped else {
            return false;
        };
        let inv_scale = 1.0 / scale;
        let clamped_css = (clamped_phys_x * inv_scale, clamped_phys_y * inv_scale);
        self.box_scrolls.insert(target, clamped_css);
        self.layout_bridge.borrow_mut().box_scrolls.insert(target, clamped_css);
        if self.find_open && !self.find_query.trim().is_empty() {
            if let Some(root) = self.layout.as_ref() {
                self.find_matches = find_text_matches_ext(root, &self.find_query, &HashMap::new());
                if !self.find_matches.is_empty() {
                    self.find_idx %= self.find_matches.len();
                } else {
                    self.find_idx = 0;
                }
            }
        }
        self.sync_page_selection_text();
        self.sync_bridge_scroll();
        self.sync_media_bounds();
        self.mark_dirty();
        true
    }

    fn scroll_to_active_match(&mut self) {
        let Some(mut m) = self.find_matches.get(self.find_idx).copied() else { return };
        if let Some((cid, sx_phys, sy_phys)) = m.scroll_container {
            let inv_scale = 1.0 / self.effective_scale();
            let next = ((sx_phys * inv_scale).max(0.0), (sy_phys * inv_scale).max(0.0));
            let cur = self.box_scrolls.get(&cid).copied().unwrap_or((0.0, 0.0));
            if (cur.0 - next.0).abs() > 0.5 || (cur.1 - next.1).abs() > 0.5 {
                if !self.apply_box_scroll_in_place(cid, next.0, next.1) {
                    self.box_scrolls.insert(cid, next);
                    self.relayout();
                }
                if let Some(updated) = self.find_matches.get(self.find_idx).copied() {
                    m = updated;
                }
            }
        }
        if m.is_fixed {
            return;
        }
        let mx = m.rect.x - m.scroll_dx;
        let my = m.rect.y - m.scroll_dy;
        let vh = self.vh.max(1) as f32;
        let vw = self.vw.max(1) as f32;
        let max_sy = (self.total_h - vh).max(0.0);
        let max_sx = (self.total_w - vw).max(0.0);
        if my < self.scroll_y + 40.0 || my + m.rect.h > self.scroll_y + vh - 24.0 {
            self.scroll_y = (my - vh * 0.35).clamp(0.0, max_sy);
        }
        if mx < self.scroll_x || mx + m.rect.w > self.scroll_x + vw {
            self.scroll_x = (mx - 40.0).clamp(0.0, max_sx);
        }
        self.on_root_scroll_changed();
    }

    fn on_root_scroll_changed(&mut self) {
        self.sync_bridge_scroll();
        self.sync_media_bounds();
        self.publish_uia_snapshot();
        self.dispatch_window_event_all("scroll");
        self.flush_observers_and_outputs();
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
        if !self.ext_worlds.is_empty() {
            let before = self.snapshot_style_nodes_if_csp();
            for w in self.ext_worlds.values_mut() {
                w.flush_observers();
            }
            self.record_new_ext_styles(before);
        }
        let mutated = self.doc.borrow().mutation_ver != self.last_dom_ver;
        let any_ext_out = self.ext_worlds.values().any(|w| {
            !w.ctx.pending_fetches.is_empty()
                || !w.ctx.out_actions.is_empty()
                || !w.ctx.out_ws_cmds.is_empty()
                || !w.ctx.out_ext_msgs.is_empty()
                || w.ctx.canvas_dirty
        });
        if mutated
            || !self.js.ctx.pending_fetches.is_empty()
            || !self.js.ctx.out_actions.is_empty()
            || !self.js.ctx.out_ws_cmds.is_empty()
            || !self.js.ctx.out_ext_msgs.is_empty()
            || self.js.ctx.canvas_dirty
            || any_ext_out
        {
            self.flush_js_all();
            let seq = self.nav_seq;
            self.queue_doc_images(seq);
        }
        self.in_observer_flush = false;
    }

    fn sync_dynamic_inline_styles(&mut self) {
        let base_str = self.base_url_override.clone().unwrap_or_else(|| self.url.clone());
        let base = ParsedUrl::parse(&base_str);
        enum StyleEntry {
            Inline(NodeId, u64, String),
            Link(String),
        }
        let (entries, sig) = {
            let d = self.doc.borrow();
            if !self.ext_style_nodes.is_empty() {
                self.ext_style_nodes
                    .retain(|&id| d.elem(id).is_some_and(|e| e.tag == "style"));
            }
            let mut entries = Vec::new();
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            let mix = |h: &mut u64, bytes: &[u8]| {
                for &b in bytes {
                    *h ^= b as u64;
                    *h = h.wrapping_mul(0x0100_0000_01b3);
                }
            };
            for id in d.iter_elements(d.root) {
                let Some(e) = d.elem(id) else { continue };
                if e.tag == "style" {
                    let css_txt = d.text_content(id);
                    if !self.csp.is_empty()
                        && !self.ext_style_nodes.contains(&id)
                        && !self.csp.allows_inline_style(e.get_attr("nonce"), &css_txt)
                    {
                        continue;
                    }
                    let th = fnv1a_bytes(&[css_txt.as_bytes()]);
                    mix(&mut h, b"S");
                    mix(&mut h, &(id.0 as u64).to_le_bytes());
                    mix(&mut h, &th.to_le_bytes());
                    entries.push(StyleEntry::Inline(id, th, css_txt));
                } else if e.tag == "link" {
                    let rel = e.get_attr("rel").unwrap_or("").to_ascii_lowercase();
                    if rel.split_whitespace().any(|r| r == "stylesheet") {
                        if let Some(href) = e.get_attr("href").filter(|h| !h.is_empty()) {
                            let resolved = base
                                .as_ref()
                                .and_then(|b| b.resolve(href))
                                .map(|u| u.raw)
                                .unwrap_or_else(|| href.to_string());
                            let is_loaded = self.loaded_css.contains_key(&resolved) as u8;
                            mix(&mut h, b"L");
                            mix(&mut h, resolved.as_bytes());
                            mix(&mut h, &[is_loaded]);
                            entries.push(StyleEntry::Link(resolved));
                        }
                    }
                }
            }
            mix(&mut h, &(self.loaded_css.len() as u64).to_le_bytes());
            (entries, h)
        };
        if sig == self.last_style_sig {
            return;
        }
        self.last_style_sig = sig;
        let ext_sheets: Vec<(Option<(String, String)>, Rc<CssSheet>)> = self
            .sheets
            .drain(..)
            .filter(|(owner, _)| matches!(owner, Some((o, _)) if o != "__page__"))
            .collect();
        let mut ordered: Vec<(Option<(String, String)>, Rc<CssSheet>)> = Vec::new();
        let mut active_inline_keys: HashSet<(NodeId, u64)> = HashSet::new();
        let mut visited_urls: HashSet<String> = HashSet::new();
        let mut to_queue: Vec<Rc<CssSheet>> = Vec::new();
        for entry in entries {
            match entry {
                StyleEntry::Inline(nid, th, css_txt) => {
                    active_inline_keys.insert((nid, th));
                    let sheet = Rc::clone(
                        self.inline_sheet_cache
                            .entry((nid, th))
                            .or_insert_with(|| {
                                let sh = Rc::new(css::parse_css_with_base(&css_txt, Some(base_str.clone())));
                                to_queue.push(Rc::clone(&sh));
                                sh
                            }),
                    );
                    if !sheet.imports.is_empty() {
                        let imp_base = sheet.base_url.as_deref().unwrap_or(&base_str);
                        if let Some(ib) = ParsedUrl::parse(imp_base) {
                            for imp in &sheet.imports {
                                if let Some(res) = ib.resolve(imp) {
                                    push_css_with_imports(
                                        &res.raw,
                                        &self.loaded_css,
                                        &mut visited_urls,
                                        &mut ordered,
                                    );
                                }
                            }
                        }
                    }
                    ordered.push((Some(("__page__".into(), "__dyn_inline__".into())), sheet));
                }
                StyleEntry::Link(url) => {
                    push_css_with_imports(&url, &self.loaded_css, &mut visited_urls, &mut ordered);
                }
            }
        }
        self.inline_sheet_cache.retain(|k, _| active_inline_keys.contains(k));
        ordered.extend(ext_sheets);
        self.sheets = ordered;
        self.sheets_version = self.sheets_version.wrapping_add(1);
        if let Ok(mut snap) = self.sync_layout_snap.try_borrow_mut() {
            snap.sheets = self.sheets.iter().map(|(_, s)| Rc::clone(s)).collect();
            snap.sheets_version = self.sheets_version;
            snap.inline_style_keys = self.inline_sheet_cache.keys().copied().collect();
            snap.ext_style_nodes = self.ext_style_nodes.clone();
            snap.base_url = base_str;
            snap.csp_empty = self.csp.is_empty();
        }
        if let Ok(lb) = self.layout_bridge.try_borrow() {
            lb.last_layout_ver.set(u64::MAX);
        }
        let seq = self.nav_seq;
        for sh in &to_queue {
            self.queue_sheet_imports(seq, sh.as_ref());
            self.queue_sheet_fonts(seq, sh.as_ref());
        }
    }

    fn sync_dynamic_dom_resources(&mut self) {
        let seq = self.nav_seq;
        self.sync_dynamic_inline_styles();
        let base_str = self.base_url_override.clone().unwrap_or_else(|| self.url.clone());
        let base = ParsedUrl::parse(&base_str);
        let (title, css_urls, new_import_maps, new_scripts) = {
            let d = self.doc.borrow();
            let t = d.title();
            let css = base.as_ref().map(|b| d.stylesheet_urls(b)).unwrap_or_default();
            let mut import_maps = Vec::new();
            let mut scripts = Vec::new();
            for id in d.iter_elements(d.root) {
                let Some(e) = d.elem(id) else { continue };
                if e.tag != "script" || self.seen_scripts.contains(&id) {
                    continue;
                }
                let kind = e.get_attr("type").unwrap_or("").trim().to_ascii_lowercase();
                if kind == "importmap" {
                    if e.get_attr("src").is_none() {
                        let json_src = d.text_content(id);
                        if !json_src.trim().is_empty() {
                            import_maps.push((id, json_src));
                        }
                    }
                    continue;
                }
                if !kind.is_empty() && kind != "module" && !matches!(kind.as_str(), "text/javascript" | "application/javascript") {
                    continue;
                }
                let nonce = e.get_attr("nonce").map(str::to_string);
                let is_async = e.get_attr("async").is_some();
                if let Some(src) = e.get_attr("src").filter(|s| !s.is_empty()) {
                    let full = base.as_ref().and_then(|b| b.resolve(src)).map(|u| u.raw).unwrap_or_else(|| src.to_string());
                    scripts.push((id, Some(full), String::new(), kind == "module", is_async, nonce));
                } else {
                    let code = d.text_content(id);
                    if !code.trim().is_empty() {
                        scripts.push((id, None, code, kind == "module", is_async, nonce));
                    }
                }
            }
            (t, css, import_maps, scripts)
        };
        if !title.is_empty() && title != self.last_title {
            self.last_title = title.clone();
            post(Ev::Title(self.tab_id, title));
        }
        for css_url in css_urls {
            if self.csp_allows_url(CspDirective::StyleSrcElem, &css_url)
                && self.requested_css.insert(css_url.clone())
            {
                self.spawn_subresource(seq, css_url, "stylesheet", String::new());
            }
        }
        self.queue_doc_images(seq);
        self.sync_iframes(seq);
        for (id, json_src) in new_import_maps {
            self.seen_scripts.insert(id);
            self.modules.add_import_map_json(&json_src, Some(&base_str));
        }
        for (id, src_opt, code, is_module, is_async, nonce) in new_scripts {
            self.seen_scripts.insert(id);
            if let Some(remote_url) = src_opt {
                if !self.csp_allows_script_url(&remote_url, nonce.as_deref(), false) {
                    continue;
                }
                if is_module {
                    self.modules.entries.push(remote_url.clone());
                    if !self.modules.has_url(&remote_url)
                        && !self.modules.failed.contains(&remote_url)
                        && self.modules.requested.insert(remote_url.clone())
                    {
                        self.spawn_module_fetch(seq, remote_url);
                    }
                } else if !is_async && !self.ready_dispatched {
                    self.pending_scripts.push_back(PendingScript::External(remote_url, nonce, false));
                    let _ = self.pump_scripts();
                } else {
                    self.spawn_subresource(seq, remote_url, "script", String::new());
                }
            } else {
                if !self.csp.is_empty() && !self.csp.allows_inline_script(nonce.as_deref(), &code) {
                    continue;
                }
                if is_module {
                    let mod_url = format!("{}#dyn-module-{}", self.url, id.0);
                    self.modules.entries.push(mod_url.clone());
                    let deps = self.modules.register_source(mod_url, code);
                    for dep in deps { self.spawn_module_fetch(seq, dep); }
                    let more_mods = {
                        let s = &mut *self;
                        s.modules.eval_ready_sliced(&mut s.js, Duration::from_millis(TICK_ENGINE_BUDGET_MS), 2)
                    };
                    if more_mods {
                        self.env.wake_net();
                    }
                } else {
                    let _ = self.js.eval(&code);
                }
            }
        }
        self.start_autoplay_media();
    }

    fn sync_iframes(&mut self, seq: u64) {
        let base_str = self.base_url_override.clone().unwrap_or_else(|| self.url.clone());
        let base = ParsedUrl::parse(&base_str);
        let iframe_specs: Vec<(NodeId, Option<String>, Option<String>, SubFrameSandbox)> = {
            let d = self.doc.borrow();
            let mut out = Vec::new();
            for id in d.iter_elements(d.root) {
                if out.len() >= MAX_SUBFRAMES {
                    break;
                }
                let Some(e) = d.elem(id) else { continue };
                if e.tag != "iframe" {
                    continue;
                }
                let srcdoc = e.get_attr("srcdoc").map(String::from);
                let src = e.get_attr("src").map(|s| s.trim().to_string());
                let sandbox = SubFrameSandbox::parse(e.get_attr("sandbox"));
                out.push((id, srcdoc, src, sandbox));
            }
            out
        };
        let active_ids: HashSet<NodeId> = iframe_specs.iter().map(|(id, _, _, _)| *id).collect();
        let removed_frames: Vec<(NodeId, i64)> = self
            .subframes
            .iter()
            .filter(|(id, _)| !active_ids.contains(id))
            .map(|(&nid, sf)| (nid, sf.frame_id))
            .collect();
        self.subframes.retain(|id, _| active_ids.contains(id));
        self.requested_iframes.retain(|id, _| active_ids.contains(id));
        for (removed_nid, removed_fid) in removed_frames {
            cleanup_subframe_ext_state(&self.env, self.tab_id, removed_nid, removed_fid);
        }
        if let Some((sf_nid, _)) = self.focused_subframe {
            if !active_ids.contains(&sf_nid) {
                self.focused_subframe = None;
                self.focused_subframe_sel_all = false;
            }
        }

        for (nid, srcdoc_opt, src_opt, sandbox) in iframe_specs {
            if let Some(sf) = self.subframes.get_mut(&nid) {
                let prev_opaque = sf.sandbox.opaque_origin();
                let next_opaque = sandbox.opaque_origin();
                sf.sandbox = sandbox;
                if prev_opaque != next_opaque {
                    let (sf_jar, sf_ls, sf_ss) = if next_opaque {
                        (CookieJar::new(None), OriginStorage::new(None), OriginStorage::new(None))
                    } else {
                        (self.jar.clone(), self.local_storage.clone(), self.session_storage.clone())
                    };
                    sf.jar = sf_jar.clone();
                    sf.local_storage = sf_ls.clone();
                    sf.session_storage = sf_ss.clone();
                    sf.js.set_cookie_jar(sf_jar.clone());
                    sf.js.set_local_storage(sf_ls.clone());
                    sf.js.set_session_storage(sf_ss.clone());
                    if !next_opaque && !self.private && !self.burn {
                        sf.js.set_indexed_db(self.env.indexed_db.clone());
                        sf.js.set_cache_storage(self.env.cache_storage.clone());
                    } else {
                        sf.js.set_indexed_db(open_indexed_db_store(None));
                        sf.js.set_cache_storage(open_cache_storage_db(None));
                    }
                    let orig_val = if next_opaque {
                        "null".to_string()
                    } else {
                        ParsedUrl::parse(&sf.url)
                            .map(|u| u.origin())
                            .unwrap_or_else(|| "null".to_string())
                    };
                    let orig_js = format!(
                        r#"try {{ Object.defineProperty(window, "origin", {{ value: {o}, configurable: true }}); Object.defineProperty(location, "origin", {{ value: {o}, configurable: true }}); }} catch (_) {{}}"#,
                        o = json!(orig_val),
                    );
                    let _ = sf.js.eval(&orig_js);
                    for w in sf.ext_worlds.values_mut() {
                        w.set_cookie_jar(sf_jar.clone());
                        w.set_local_storage(sf_ls.clone());
                        w.set_session_storage(sf_ss.clone());
                        let _ = w.eval(&orig_js);
                    }
                    sf.dirty = true;
                }
            }
            if let Some(srcdoc) = srcdoc_opt {
                let key = format!("srcdoc:{:016x}", fnv1a_bytes(&[srcdoc.as_bytes()]));
                if self.requested_iframes.get(&nid).map(String::as_str) != Some(key.as_str()) {
                    self.requested_iframes.insert(nid, key);
                    let frame_url = if self.url.is_empty() {
                        "about:srcdoc".to_string()
                    } else {
                        self.url.clone()
                    };
                    self.init_subframe(nid, frame_url, srcdoc);
                }
                continue;
            }
            let raw_src = src_opt.unwrap_or_default();
            if raw_src.is_empty() || raw_src.eq_ignore_ascii_case("about:blank") {
                if self.requested_iframes.get(&nid).map(String::as_str) != Some("about:blank") {
                    self.requested_iframes.insert(nid, "about:blank".into());
                    self.init_subframe(nid, "about:blank".into(), String::new());
                }
                continue;
            }
            if raw_src.as_bytes().get(..11).is_some_and(|p| p.eq_ignore_ascii_case(b"javascript:")) {
                continue;
            }
            let resolved = base
                .as_ref()
                .and_then(|b| b.resolve(&raw_src))
                .map(|u| u.raw)
                .unwrap_or(raw_src);
            if resolved == self.url {
                continue;
            }
            if self.requested_iframes.get(&nid).map(String::as_str) != Some(resolved.as_str()) {
                self.requested_iframes.insert(nid, resolved.clone());
                if !self.csp_allows_url(CspDirective::FrameSrc, &resolved) {
                    self.subframes.remove(&nid);
                    continue;
                }
                let jar_ov = sandbox.opaque_origin().then(|| CookieJar::new(None));
                self.spawn_iframe_fetch_req(seq, nid, resolved, "GET", None, jar_ov, None);
            }
        }
        self.sync_iframe_docs_to_bridge();
        self.sync_tab_frames();
    }

    fn spawn_iframe_fetch(&self, seq: u64, node: NodeId, url: String) {
        let jar_ov = self
            .subframes
            .get(&node)
            .filter(|sf| sf.sandbox.opaque_origin())
            .map(|sf| sf.jar.clone())
            .or_else(|| {
                let sb = SubFrameSandbox::parse(self.doc.borrow().get_attr(node, "sandbox"));
                sb.opaque_origin().then(|| CookieJar::new(None))
            });
        let ref_ov = self.subframes.get(&node).map(|sf| sf.url.clone());
        self.spawn_iframe_fetch_req(seq, node, url, "GET", None, jar_ov, ref_ov);
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_iframe_fetch_req(
        &self,
        seq: u64,
        node: NodeId,
        url: String,
        method: &'static str,
        body: Option<(String, Vec<u8>)>,
        jar_override: Option<Arc<CookieJar>>,
        referer_override: Option<String>,
    ) {
        if !self.csp_allows_url(CspDirective::FrameSrc, &url) {
            let tx = self.env.net_tx.clone();
            let waker = self.env.net_waker();
            let _ = tx.send(NetEvent::IframeLoaded {
                tab_id: self.tab_id,
                seq,
                node,
                url,
                html: String::new(),
                parsed_doc: None,
                headers: Vec::new(),
                ok: false,
            });
            waker.wake();
            return;
        }
        sync_adblock_flag();
        let tx = self.env.net_tx.clone();
        let jar = jar_override.unwrap_or_else(|| self.jar.clone());
        let ext = if self.private { None } else { Some(self.env.ext.clone()) };
        let tab_id = self.tab_id;
        let initiator = referer_override.unwrap_or_else(|| self.url.clone());
        let caller_ext_id = caller_ext_from_url(&initiator).or_else(|| caller_ext_from_url(&self.url));
        let cache_mode = self.subresource_cache_mode;
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        let waker = self.env.net_waker();
        worker_pool::spawn_io(move || {
            let mut req = HttpRequest::get(&url);
            req.method = method.to_string();
            if let Some((ct, bytes)) = body {
                req.headers.push(("Content-Type".into(), ct));
                req.body = Some(bytes);
            }
            req.tab_id = Some(tab_id);
            req.cache_mode = cache_mode;
            req.caller_ext_id = caller_ext_id;
            let res = net::fetch(
                &req,
                &jar,
                ext.as_deref(),
                adblock,
                (!initiator.is_empty()).then_some(initiator.as_str()),
                "sub_frame",
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); waker.wake(); },
            );
            let (final_url, html, parsed_doc, headers, ok) = match res {
                Ok(resp) if resp.status < 400 => {
                    let ct = base_mime(&resp.content_type);
                    let body_html = if matches!(
                        ct.as_str(),
                        "text/plain" | "application/json" | "text/javascript" | "application/javascript" | "text/css"
                    ) || ct.ends_with("+json")
                    {
                        format!(
                            "<!doctype html><html><head><meta charset=\"utf-8\"><style>body{{margin:6px;font:12px/1.4 Consolas,monospace;white-space:pre-wrap}}</style></head><body><pre>{}</pre></body></html>",
                            html_escape(&resp.text())
                        )
                    } else {
                        resp.text()
                    };
                    let doc = Box::new(html::parse_html(&body_html));
                    (resp.final_url, body_html, Some(doc), resp.headers, true)
                }
                _ => (url, String::new(), None, Vec::new(), false),
            };
            let _ = tx.send(NetEvent::IframeLoaded {
                tab_id,
                seq,
                node,
                url: final_url,
                html,
                parsed_doc,
                headers,
                ok,
            });
            waker.wake();
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn on_iframe_loaded(
        &mut self,
        seq: u64,
        node: NodeId,
        url: String,
        html: String,
        parsed_doc: Option<Box<Document>>,
        headers: Vec<(String, String)>,
        ok: bool,
    ) -> bool {
        if self.nav_seq != seq || !is_node_attached(&self.doc.borrow(), node) {
            return false;
        }
        self.record_net_log(if ok { 200 } else { 0 }, &url, html.len());
        if ok {
            if !subframe_embedding_allowed(&headers, &self.url, &url) {
                self.init_subframe_parsed(node, "about:blank".into(), String::new(), None);
                self.dispatch_event_all(node, "error");
            } else {
                self.init_subframe_parsed(node, url, html, parsed_doc);
                self.dispatch_event_all(node, "load");
            }
        } else {
            self.dispatch_event_all(node, "error");
        }
        true
    }

    fn init_subframe(&mut self, node: NodeId, url: String, html_src: String) {
        self.init_subframe_parsed(node, url, html_src, None);
    }

    fn init_subframe_parsed(
        &mut self,
        node: NodeId,
        url: String,
        html_src: String,
        parsed_doc: Option<Box<Document>>,
    ) {
        let sandbox = SubFrameSandbox::parse(self.doc.borrow().get_attr(node, "sandbox"));
        let existing_fid = self.subframes.remove(&node).map(|sf| sf.frame_id);
        let frame_id = existing_fid.unwrap_or_else(|| {
            let fid = self.next_frame_id.max(1);
            self.next_frame_id = fid + 1;
            fid
        });
        if let Some(old_fid) = existing_fid {
            cleanup_subframe_ext_state(&self.env, self.tab_id, node, old_fid);
        }
        let (sf_jar, sf_ls, sf_ss) = if sandbox.opaque_origin() {
            (CookieJar::new(None), OriginStorage::new(None), OriginStorage::new(None))
        } else {
            (self.jar.clone(), self.local_storage.clone(), self.session_storage.clone())
        };
        let doc = parsed_doc.map(|b| *b).unwrap_or_else(|| html::parse_html(&html_src));
        let sheets: Vec<Rc<CssSheet>> = doc
            .inline_styles()
            .into_iter()
            .map(|s| Rc::new(css::parse_css_with_base(&s, Some(url.clone()))))
            .collect();
        let inline_scripts: Vec<String> = if sandbox.scripts_allowed() {
            doc.iter_elements(doc.root)
                .into_iter()
                .filter_map(|id| {
                    let e = doc.elem(id)?;
                    if e.tag != "script" || e.get_attr("src").is_some() {
                        return None;
                    }
                    let kind = e.get_attr("type").unwrap_or("").trim().to_ascii_lowercase();
                    if !kind.is_empty() && !matches!(kind.as_str(), "text/javascript" | "application/javascript") {
                        return None;
                    }
                    let code = doc.text_content(id);
                    (!code.trim().is_empty()).then_some(code)
                })
                .collect()
        } else {
            Vec::new()
        };
        let doc_rc = Rc::new(RefCell::new(doc));
        let (sf_ext_rt, sf_ext_id) = if !self.private && !sandbox.opaque_origin() {
            let eid = caller_ext_from_url(&url);
            (eid.as_ref().map(|_| self.env.ext.clone()), eid)
        } else {
            (None, None)
        };
        let mut js = JsEngine::new_with_session(
            Some(doc_rc.clone()),
            &url,
            sf_ext_rt,
            sf_ext_id,
            Some(sf_ls.clone()),
            Some(sf_ss.clone()),
            false,
        );
        if !self.private && !self.burn && !sandbox.opaque_origin() {
            js.set_indexed_db(self.env.indexed_db.clone());
            js.set_cache_storage(self.env.cache_storage.clone());
        }
        configure_js(
            &mut js,
            sf_jar.clone(),
            sf_ls.clone(),
            None,
            None,
            ADBLOCK.get(),
            Some(PAGE_JS_EXEC_BUDGET_MS),
        );
        js.set_caller_tab_id(Some(self.tab_id));
        js.set_subframe(true);
        if sandbox.opaque_origin() {
            let _ = js.eval(
                r#"try { Object.defineProperty(window, "origin", { value: "null", configurable: true }); Object.defineProperty(location, "origin", { value: "null", configurable: true }); } catch (_) {}"#,
            );
        }
        js.set_ready_state("loading");
        let init_ver = doc_rc.borrow().mutation_ver;
        if self.focused_subframe.is_some_and(|(sf_n, _)| sf_n == node) {
            self.focused_subframe = None;
            self.focused_subframe_sel_all = false;
        }
        self.subframes.insert(
            node,
            SubFrame {
                frame_id,
                sandbox,
                jar: sf_jar,
                local_storage: sf_ls,
                session_storage: sf_ss,
                url,
                doc: doc_rc,
                sheets,
                ext_sheets: Vec::new(),
                injected_ext_sheets: Vec::new(),
                requested_css: HashSet::new(),
                images: HashMap::new(),
                svg_scales: HashMap::new(),
                requested_images: HashSet::new(),
                requested_scripts: HashSet::new(),
                layout: None,
                js,
                ext_worlds: HashMap::new(),
                scroll_x: 0.0,
                scroll_y: 0.0,
                total_w: 0.0,
                total_h: 0.0,
                display_list: None,
                last_w: 0,
                last_h: 0,
                last_dom_ver: init_ver,
                last_scale: 0.0,
                loaded: true,
                dirty: true,
            },
        );
        self.sync_iframe_docs_to_bridge();
        self.sync_tab_frames();
        self.run_subframe_content_phase(node, "document_start", "loading");
        if sandbox.scripts_allowed() {
            if let Some(sf) = self.subframes.get_mut(&node) {
                for code in inline_scripts {
                    let _ = sf.js.eval(&code);
                }
                sf.js.set_ready_state("interactive");
                for w in sf.ext_worlds.values_mut() {
                    w.set_ready_state("interactive");
                }
            }
            self.run_subframe_content_phase(node, "document_end", "interactive");
            if let Some(sf) = self.subframes.get_mut(&node) {
                sf.js.dispatch_window_event("DOMContentLoaded");
                for w in sf.ext_worlds.values_mut() {
                    w.dispatch_window_event("DOMContentLoaded");
                }
            }
            self.run_subframe_content_phase(node, "document_idle", "interactive");
            if let Some(sf) = self.subframes.get_mut(&node) {
                sf.js.set_ready_state("complete");
                for w in sf.ext_worlds.values_mut() {
                    w.set_ready_state("complete");
                }
                sf.js.dispatch_window_event("load");
                for w in sf.ext_worlds.values_mut() {
                    w.dispatch_window_event("load");
                }
            }
        } else {
            if let Some(sf) = self.subframes.get_mut(&node) {
                sf.js.set_ready_state("interactive");
                for w in sf.ext_worlds.values_mut() {
                    w.set_ready_state("interactive");
                }
            }
            self.run_subframe_content_phase(node, "document_end", "interactive");
            if let Some(sf) = self.subframes.get_mut(&node) {
                for w in sf.ext_worlds.values_mut() {
                    w.dispatch_window_event("DOMContentLoaded");
                }
            }
            self.run_subframe_content_phase(node, "document_idle", "interactive");
            if let Some(sf) = self.subframes.get_mut(&node) {
                sf.js.set_ready_state("complete");
                for w in sf.ext_worlds.values_mut() {
                    w.set_ready_state("complete");
                }
                for w in sf.ext_worlds.values_mut() {
                    w.dispatch_window_event("load");
                }
            }
        }
        if let Some(sf) = self.subframes.get_mut(&node) {
            let cur_ver = sf.doc.borrow().mutation_ver;
            if cur_ver != init_ver {
                let mut merged: Vec<Rc<CssSheet>> = sf
                    .doc
                    .borrow()
                    .inline_styles()
                    .into_iter()
                    .map(|s| Rc::new(css::parse_css_with_base(&s, Some(sf.url.clone()))))
                    .collect();
                merged.extend(sf.ext_sheets.iter().cloned());
                merged.extend(sf.injected_ext_sheets.iter().map(|(_, s)| Rc::clone(s)));
                sf.sheets = merged;
                sf.last_dom_ver = cur_ver;
                sf.dirty = true;
            }
        }
        let seq = self.nav_seq;
        self.queue_subframe_resources(seq, node);
        self.flush_subframe_messages(node);
    }

    fn run_subframe_content_phase(&mut self, node: NodeId, phase: &str, ready_state: &str) {
        if self.private { return; }
        let (sf_url, opaque, scripts_allowed) = {
            let Some(sf) = self.subframes.get(&node) else { return };
            (sf.url.clone(), sf.sandbox.opaque_origin(), sf.sandbox.scripts_allowed())
        };
        if opaque { return; }
        let matched = self.env.ext.scripts_for_url_in_frame(&sf_url, phase, true);
        if matched.is_empty() { return; }
        let mut ran_any = false;
        for ms in matched {
            if !ms.css.is_empty() {
                if let Some(sf) = self.subframes.get_mut(&node) {
                    for c in ms.css {
                        let sheet = Rc::new(css::parse_css_with_base(&c, Some(format!("chrome-extension://{}/", ms.ext_id))));
                        sf.ext_sheets.push(Rc::clone(&sheet));
                        sf.sheets.push(sheet);
                    }
                    sf.dirty = true;
                }
            }
            if ms.js.is_empty() { continue; }
            if ms.world.eq_ignore_ascii_case("MAIN") {
                if !scripts_allowed { continue; }
                if let Some(sf) = self.subframes.get_mut(&node) {
                    for j in ms.js {
                        let _ = sf.js.eval(&j);
                    }
                    ran_any = true;
                }
            } else if let Some(w) = self.get_or_create_subframe_ext_world(node, &ms.ext_id, &ms.world) {
                w.set_ready_state(ready_state);
                for j in ms.js {
                    let _ = w.eval(&j);
                }
                ran_any = true;
            }
        }
        if ran_any {
            if let Some(sf) = self.subframes.get_mut(&node) {
                sf.dirty = true;
            }
        }
    }

    fn spawn_iframe_subresource(
        &self,
        seq: u64,
        node: NodeId,
        initiator: String,
        url: String,
        kind: &'static str,
        orig_key: String,
    ) {
        sync_adblock_flag();
        let tx = self.env.net_tx.clone();
        let jar = self
            .subframes
            .get(&node)
            .map(|sf| sf.jar.clone())
            .unwrap_or_else(|| self.jar.clone());
        let ext = if self.private { None } else { Some(self.env.ext.clone()) };
        let tab_id = self.tab_id;
        let caller_ext_id = caller_ext_from_url(&initiator).or_else(|| caller_ext_from_url(&self.url));
        let cache_mode = self.subresource_cache_mode;
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        let waker = self.env.net_waker();
        worker_pool::spawn_io(move || {
            let mut req = HttpRequest::get(&url);
            req.tab_id = Some(tab_id);
            req.cache_mode = cache_mode;
            req.caller_ext_id = caller_ext_id;
            let res = net::fetch(
                &req,
                &jar,
                ext.as_deref(),
                adblock,
                (!initiator.is_empty()).then_some(initiator.as_str()),
                kind,
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); waker.wake(); },
            );
            let ev = match res {
                Ok(resp) if resp.status < 400 => match kind {
                    "stylesheet" => {
                        let css_text = resp.text();
                        let sheet = (!css_text.is_empty())
                            .then(|| Box::new(css::parse_css_with_base(&css_text, Some(resp.final_url))));
                        NetEvent::IframeCssLoaded {
                            tab_id,
                            seq,
                            node,
                            sheet,
                            ok: true,
                        }
                    }
                    "image" => {
                        let decoded = decode_web_bytes_bg(&resp.body);
                        let bytes = if decoded.is_some() { Vec::new() } else { resp.body };
                        NetEvent::IframeImgLoaded {
                            tab_id,
                            seq,
                            node,
                            src: orig_key,
                            resolved: resp.final_url,
                            ct: resp.content_type.to_ascii_lowercase(),
                            decoded,
                            bytes,
                            ok: true,
                        }
                    }
                    "script" => NetEvent::IframeScriptLoaded {
                        tab_id,
                        seq,
                        node,
                        code: resp.text(),
                        ok: true,
                    },
                    _ => return,
                },
                _ => match kind {
                    "stylesheet" => NetEvent::IframeCssLoaded { tab_id, seq, node, sheet: None, ok: false },
                    "image" => NetEvent::IframeImgLoaded {
                        tab_id,
                        seq,
                        node,
                        src: orig_key,
                        resolved: url,
                        ct: String::new(),
                        decoded: None,
                        bytes: Vec::new(),
                        ok: false,
                    },
                    "script" => NetEvent::IframeScriptLoaded { tab_id, seq, node, code: String::new(), ok: false },
                    _ => return,
                },
            };
            let _ = tx.send(ev);
            waker.wake();
        });
    }

    fn queue_subframe_resources(&mut self, seq: u64, node: NodeId) {
        let scale = self.effective_scale();
        let (sf_url, css_to_fetch, imgs_to_fetch, scripts_to_fetch, blob_dirty) = {
            let Some(sf) = self.subframes.get_mut(&node) else { return };
            let base = ParsedUrl::parse(&sf.url);
            let mut css_list = Vec::new();
            let mut img_list = Vec::new();
            let mut script_list = Vec::new();
            let mut decoded_blob = false;
            let (css_urls, img_srcs, script_srcs) = {
                let d = sf.doc.borrow();
                let c = base.as_ref().map(|b| d.stylesheet_urls(b)).unwrap_or_default();
                let mut imgs = Vec::new();
                let mut scripts = Vec::new();
                for id in d.iter_elements(d.root) {
                    let Some(e) = d.elem(id) else { continue };
                    if e.tag == "img" {
                        if let Some((src, _)) = d.effective_img_src_with_density(id, scale).filter(|(s, _)| !s.is_empty()) {
                            let resolved = base.as_ref().and_then(|b| b.resolve(&src)).map(|u| u.raw).unwrap_or_else(|| src.clone());
                            imgs.push((src, resolved));
                        }
                    } else if e.tag == "script" && sf.sandbox.scripts_allowed() {
                        let kind = e.get_attr("type").unwrap_or("").trim().to_ascii_lowercase();
                        if !kind.is_empty() && !matches!(kind.as_str(), "text/javascript" | "application/javascript") {
                            continue;
                        }
                        if let Some(src) = e.get_attr("src").filter(|s| !s.is_empty()) {
                            if let Some(resolved) = base.as_ref().and_then(|b| b.resolve(src)).map(|u| u.raw) {
                                scripts.push(resolved);
                            }
                        }
                    }
                }
                (c, imgs, scripts)
            };
            for u in css_urls.into_iter().take(MAX_SUBFRAME_STYLESHEETS) {
                if sf.requested_css.insert(u.clone()) {
                    css_list.push(u);
                }
            }
            for (raw_src, full_url) in img_srcs {
                if sf.requested_images.len() >= 32 {
                    break;
                }
                if sf.requested_images.insert(raw_src.clone()) {
                    if full_url.starts_with("blob:") {
                        if let Some((bytes, mime)) = sf.js.resolve_blob_url(&full_url) {
                            if let (Some(img), svg_s) = decode_web_image(&bytes, &mime, scale) {
                                let rc_img = Rc::new(img);
                                if let Some(s) = svg_s {
                                    sf.svg_scales.insert(raw_src.clone(), s);
                                    sf.svg_scales.entry(full_url.clone()).or_insert(s);
                                }
                                sf.images.insert(raw_src, rc_img.clone());
                                sf.images.entry(full_url).or_insert(rc_img);
                                decoded_blob = true;
                            }
                        }
                    } else {
                        img_list.push((raw_src, full_url));
                    }
                }
            }
            for u in script_srcs.into_iter().take(16) {
                if sf.requested_scripts.insert(u.clone()) {
                    script_list.push(u);
                }
            }
            if decoded_blob {
                sf.dirty = true;
            }
            (sf.url.clone(), css_list, img_list, script_list, decoded_blob)
        };
        for u in css_to_fetch {
            self.spawn_iframe_subresource(seq, node, sf_url.clone(), u, "stylesheet", String::new());
        }
        for (raw_src, full_url) in imgs_to_fetch {
            self.spawn_iframe_subresource(seq, node, sf_url.clone(), full_url, "image", raw_src);
        }
        for u in scripts_to_fetch {
            self.spawn_iframe_subresource(seq, node, sf_url.clone(), u, "script", String::new());
        }
        if blob_dirty {
            self.mark_dirty();
        }
    }

    fn sync_iframe_docs_to_bridge(&self) {
        let parent_origin = ParsedUrl::parse(&self.url).map(|u| u.origin());
        let mut lb = self.layout_bridge.borrow_mut();
        lb.iframe_docs.clear();
        for (&nid, sf) in &self.subframes {
            if !sf.loaded || sf.sandbox.opaque_origin() {
                continue;
            }
            let same_origin = sf.url == "about:blank"
                || sf.url == "about:srcdoc"
                || (parent_origin.is_some()
                    && ParsedUrl::parse(&sf.url).map(|u| u.origin()) == parent_origin);
            if same_origin {
                lb.iframe_docs.insert(nid, sf.doc.clone());
            }
        }
    }

    fn sync_tab_frames(&self) {
        if self.private || self.tab_id == POP_ID {
            return;
        }
        let mut frames: Vec<FrameSnap> = self
            .subframes
            .values()
            .map(|sf| FrameSnap {
                frame_id: sf.frame_id,
                parent_frame_id: 0,
                url: sf.url.clone(),
            })
            .collect();
        frames.sort_by_key(|f| f.frame_id);
        self.env.ext.set_tab_frames(self.tab_id, frames);
    }

    fn sync_page_meta(&self) {
        let ext_id = caller_ext_from_url(&self.url);
        let tab_id = self.tab_id;
        let hwnd_key = self.hwnd_key;
        PAGE_META.with(|m| {
            m.borrow_mut().insert(hwnd_key, (tab_id, ext_id));
        });
        if !self.url.is_empty() {
            if let Ok(mut sites) = self.env.site_instances.try_borrow_mut() {
                let _ = sites.assign_tab(hwnd_key, &self.url);
            }
        }
    }

    fn publish_uia_snapshot(&self) {
        let Some(ref root_box) = self.layout else { return };
        let doc_ref = self.doc.borrow();
        let fallback_title = if self.last_title.is_empty() {
            doc_ref.title()
        } else {
            String::new()
        };
        let title = if self.last_title.is_empty() {
            fallback_title.as_str()
        } else {
            self.last_title.as_str()
        };
        let snap = os_uia::build_uia_snapshot(
            &doc_ref,
            root_box,
            title,
            &self.url,
            self.scroll_x,
            self.scroll_y,
            self.vw.max(1) as f32,
            self.vh.max(1) as f32,
            self.focused,
        );
        os_uia::update_uia_snapshot(self.hwnd_key, snap);
    }

    fn get_or_create_subframe_ext_world(&mut self, node: NodeId, ext_id: &str, world: &str) -> Option<&mut JsEngine> {
        let wk = world_key_for_script(world);
        let is_user_script = wk.starts_with("USER_SCRIPT:");
        let ext = self.env.ext.clone();
        let adblock = ADBLOCK.get();
        let tab_id = self.tab_id;
        let sf = self.subframes.get_mut(&node)?;
        let doc_rc = sf.doc.clone();
        let url = sf.url.clone();
        let jar = sf.jar.clone();
        let ls = sf.local_storage.clone();
        let ss = sf.session_storage.clone();
        let opaque = sf.sandbox.opaque_origin();
        let eng = sf.ext_worlds.entry((ext_id.to_string(), wk.clone())).or_insert_with(|| {
            let mut e = if is_user_script {
                let wid = wk.strip_prefix("USER_SCRIPT:").unwrap_or("");
                let (_csp, allow_messaging) = ext.user_script_world_config(ext_id, wid);
                let mut ue = JsEngine::new_user_script_world(Some(doc_rc), &url, ext_id, allow_messaging);
                ue.set_session_storage(ss);
                ue
            } else {
                JsEngine::new_with_session(
                    Some(doc_rc),
                    &url,
                    Some(ext),
                    Some(ext_id.to_string()),
                    Some(ls.clone()),
                    Some(ss),
                    false,
                )
            };
            configure_js(&mut e, jar, ls, None, None, adblock, Some(PAGE_JS_EXEC_BUDGET_MS));
            e.set_caller_tab_id(Some(tab_id));
            e.set_subframe(true);
            if opaque {
                let _ = e.eval(
                    r#"try { Object.defineProperty(window, "origin", { value: "null", configurable: true }); Object.defineProperty(location, "origin", { value: "null", configurable: true }); } catch (_) {}"#,
                );
            }
            e.set_ready_state("complete");
            e
        });
        Some(eng)
    }

    fn submit_subframe_form(&mut self, iframe_node: NodeId, form: NodeId, btn: Option<NodeId>) {
        let submit_plan = {
            let Some(sf) = self.subframes.get_mut(&iframe_node) else { return };
            if !sf.sandbox.forms_allowed() {
                return;
            }
            sf.js.dispatch_event(form, "submit");
            if sf.js.was_prevented() {
                sf.dirty = true;
                None
            } else {
                let (method, action, enctype, target_attr) = {
                    let d = sf.doc.borrow();
                    let m = btn
                        .and_then(|b| d.get_attr(b, "formmethod").filter(|s| !s.is_empty()))
                        .or_else(|| d.get_attr(form, "method"))
                        .unwrap_or("get")
                        .trim()
                        .to_ascii_uppercase();
                    let a = btn
                        .and_then(|b| d.get_attr(b, "formaction").filter(|s| !s.is_empty()))
                        .or_else(|| d.get_attr(form, "action"))
                        .unwrap_or("")
                        .to_string();
                    let enc = btn
                        .and_then(|b| d.get_attr(b, "formenctype").filter(|s| !s.is_empty()))
                        .or_else(|| d.get_attr(form, "enctype"))
                        .unwrap_or("application/x-www-form-urlencoded")
                        .trim()
                        .to_ascii_lowercase();
                    let t = btn
                        .and_then(|b| d.get_attr(b, "formtarget").filter(|s| !s.is_empty()))
                        .or_else(|| d.get_attr(form, "target"))
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    (m, a, enc, t)
                };
                let nav_t = match target_attr.as_str() {
                    "_blank" => {
                        if !sf.sandbox.popups_allowed() {
                            return;
                        }
                        IframeNavTarget::NewTab
                    }
                    "_top" | "_parent" => {
                        if !sf.sandbox.top_nav_allowed() {
                            return;
                        }
                        IframeNavTarget::ParentPage
                    }
                    _ => IframeNavTarget::SelfFrame,
                };
                let fields = sf.doc.borrow().collect_form_data(form, btn);
                let resolved = ParsedUrl::parse(&sf.url).and_then(|b| {
                    if action.is_empty() {
                        Some(b)
                    } else {
                        b.resolve(&action)
                    }
                });
                resolved.map(|target| (method, enctype, target.raw, fields, nav_t, sf.url.clone(), sf.jar.clone()))
            }
        };
        self.flush_subframe_messages(iframe_node);
        let Some((method, enctype, target_url, fields, nav_t, sf_url, sf_jar)) = submit_plan else {
            return;
        };
        if method == "POST" {
            let (content_type, body_bytes) = if enctype == "text/plain" {
                let body = fields
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("\r\n")
                    .into_bytes();
                ("text/plain".to_string(), body)
            } else {
                let encoded = fields
                    .iter()
                    .map(|(k, v)| format!("{}={}", encode_form_component(k), encode_form_component(v)))
                    .collect::<Vec<_>>()
                    .join("&");
                ("application/x-www-form-urlencoded".to_string(), encoded.into_bytes())
            };
            match nav_t {
                IframeNavTarget::SelfFrame => {
                    let seq = self.nav_seq;
                    self.requested_iframes.insert(iframe_node, target_url.clone());
                    self.spawn_iframe_fetch_req(
                        seq,
                        iframe_node,
                        target_url,
                        "POST",
                        Some((content_type, body_bytes)),
                        Some(sf_jar),
                        Some(sf_url),
                    );
                }
                IframeNavTarget::ParentPage => {
                    sync_adblock_flag();
                    self.nav_seq += 1;
                    let seq = self.nav_seq;
                    self.pending_nav = Some((seq, target_url.clone(), true, sf_url.clone()));
                    self.pending_nav_is_post = true;
                    self.subresource_cache_mode = CacheMode::Default;
                    self.pending_replace = false;
                    self.pending_hist_idx = None;
                    post(Ev::Loading(self.tab_id));
                    let tx = self.env.net_tx.clone();
                    let jar = self.jar.clone();
                    let ext = if self.private { None } else { Some(self.env.ext.clone()) };
                    let tab_id = self.tab_id;
                    let caller_ext_id = caller_ext_from_url(&target_url).or_else(|| caller_ext_from_url(&self.url));
                    let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
                    let waker = self.env.net_waker();
                    worker_pool::spawn_io(move || {
                        let req = HttpRequest {
                            method: "POST".into(),
                            url: target_url.clone(),
                            body: Some(body_bytes),
                            headers: vec![("Content-Type".into(), content_type)],
                            redirect: net::RedirectMode::Follow,
                            credentials: net::CredentialsMode::Include,
                            tab_id: Some(tab_id),
                            cache_mode: CacheMode::Default,
                            caller_ext_id,
                            stop_if_attachment: false,
                        };
                        let ref_opt = (!sf_url.is_empty()).then_some(sf_url.as_str());
                        let res = net::fetch(&req, &jar, ext.as_deref(), adblock, ref_opt, "main_frame", &|| {
                            GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed);
                            waker.wake();
                        });
                        let preparsed = prepare_page_loaded_payload(&res);
                        let _ = tx.send(NetEvent::PageLoaded {
                            tab_id,
                            seq,
                            url: target_url,
                            result: res,
                            preparsed,
                        });
                        waker.wake();
                    });
                }
                IframeNavTarget::NewTab => {
                    post(Ev::OpenTab(self.tab_id, target_url));
                }
            }
        } else {
            let encoded = fields
                .iter()
                .map(|(k, v)| format!("{}={}", encode_form_component(k), encode_form_component(v)))
                .collect::<Vec<_>>()
                .join("&");
            let next_url = if encoded.is_empty() {
                target_url
            } else {
                let base_no_q = target_url.split('?').next().unwrap_or(&target_url);
                format!("{base_no_q}?{encoded}")
            };
            match nav_t {
                IframeNavTarget::SelfFrame => {
                    let seq = self.nav_seq;
                    self.requested_iframes.insert(iframe_node, next_url.clone());
                    self.spawn_iframe_fetch(seq, iframe_node, next_url);
                }
                IframeNavTarget::ParentPage => {
                    self.navigate_opt(&next_url, true, false);
                }
                IframeNavTarget::NewTab => {
                    post(Ev::OpenTab(self.tab_id, next_url));
                }
            }
        }
    }

    fn prepare_subframes(&mut self) {
        if self.subframes.is_empty() {
            return;
        }
        let Some(root) = self.layout.as_ref() else { return };
        let mut targets = Vec::new();
        collect_iframe_boxes(root, &mut targets);
        if targets.is_empty() {
            return;
        }
        let scale = self.effective_scale();
        let dark = self.dark;
        let focused_sf = self.focused_subframe;
        let sf_sel_all = self.focused_subframe_sel_all;
        let empty_scrolls: HashMap<NodeId, (f32, f32)> = HashMap::new();
        let empty_iframes: HashMap<NodeId, (Arc<DisplayList>, i32, i32)> = HashMap::new();
        for (nid, cw, ch) in targets {
            if cw <= 0 || ch <= 0 {
                continue;
            }
            let Some(sf) = self.subframes.get_mut(&nid) else { continue };
            let doc_ver = sf.doc.borrow().mutation_ver;
            let needs_rebuild = sf.dirty
                || sf.layout.is_none()
                || sf.last_w != cw
                || sf.last_h != ch
                || sf.display_list.is_none()
                || doc_ver != sf.last_dom_ver
                || (sf.last_scale - scale).abs() > 0.001;
            if !needs_rebuild {
                continue;
            }
            let eff_w = (cw as f32 / scale).max(1.0);
            let eff_h = (ch as f32 / scale).max(1.0);
            let mut doc_mut = sf.doc.borrow_mut();
            if doc_ver != sf.last_dom_ver {
                let mut merged: Vec<Rc<CssSheet>> = doc_mut
                    .inline_styles()
                    .into_iter()
                    .map(|s| Rc::new(css::parse_css_with_base(&s, Some(sf.url.clone()))))
                    .collect();
                merged.extend(sf.ext_sheets.iter().cloned());
                merged.extend(sf.injected_ext_sheets.iter().map(|(_, s)| Rc::clone(s)));
                sf.sheets = merged;
            }
            let sf_focus = focused_sf.and_then(|(ifn, inp)| (ifn == nid).then_some(inp));
            let sf_img_sizes: HashMap<String, (u32, u32)> = sf
                .images
                .iter()
                .map(|(k, img)| {
                    let (iw, ih) = img.size();
                    let (lw, lh) = if let Some(&s) = sf.svg_scales.get(k).filter(|&&s| s > 1.0) {
                        ((iw.max(1) as f32 / s).round().max(1.0) as u32, (ih.max(1) as f32 / s).round().max(1.0) as u32)
                    } else {
                        (iw.max(1) as u32, ih.max(1) as u32)
                    };
                    (k.clone(), (lw, lh))
                })
                .collect();
            let sf_index = css::CompiledStyleIndex::build(&sf.sheets, dark, eff_w, eff_h);
            let mut styles = Vec::new();
            doc_mut.full_restyle_needed = true;
            let _ = css::compute_styles_incremental(
                &mut doc_mut,
                &sf_index,
                dark,
                eff_w,
                eff_h,
                None,
                sf_focus,
                None,
                dom::MatchState::default(),
                &mut styles,
            );
            let pseudos = css::compute_pseudo_styles_with_index(
                &doc_mut,
                &sf_index,
                dark,
                eff_w,
                eff_h,
                None,
                sf_focus,
                None,
                &styles,
            );
            let (sub_root, sub_h) = {
                let metrics = self.fonts.metrics();
                layout::build_layout_ext(
                    &doc_mut,
                    &styles,
                    cw as f32,
                    ch as f32,
                    scale,
                    sf_focus,
                    &metrics,
                    &sf_img_sizes,
                    &empty_scrolls,
                    Some(&pseudos),
                )
            };
            let sub_w = max_content_width(&sub_root);
            let max_sx = (sub_w - cw as f32).max(0.0);
            let max_sy = (sub_h - ch as f32).max(0.0);
            sf.scroll_x = sf.scroll_x.clamp(0.0, max_sx);
            sf.scroll_y = sf.scroll_y.clamp(0.0, max_sy);
            let sf_caret = sf_focus.map(|fid| {
                let len = doc_mut.elem(fid).map(|e| e.value.chars().count()).unwrap_or(0);
                InputCaret { node: fid, caret: len, sel_anchor: (sf_sel_all && len > 0).then_some(0) }
            });
            let ov = PaintOverlay {
                selection_2d: None,
                find_matches: &[],
                find_cur: 0,
                caret: sf_caret,
                ime_preedit: None,
                iframes: &empty_iframes,
            };
            let dl = record_page_v2(
                &sub_root,
                &sf.images,
                cw,
                ch,
                sf.scroll_x,
                sf.scroll_y,
                sub_w,
                sub_h,
                &ov,
                None,
                None,
                0xffff_ffff,
                &mut self.fonts,
                Some(&doc_mut.canvases),
                None,
            );
            drop(doc_mut);
            sf.total_w = sub_w;
            sf.total_h = sub_h;
            sf.layout = Some(sub_root);
            sf.display_list = Some(Arc::new(dl));
            sf.last_w = cw;
            sf.last_h = ch;
            sf.last_dom_ver = doc_ver;
            sf.last_scale = scale;
            sf.dirty = false;
        }
    }

    fn flush_subframe_messages(&mut self, node: NodeId) {
        let (sf_url, sf_frame_id, sf_sandbox, sf_jar, child_origin, sf_out, world_outs) = {
            let Some(sf) = self.subframes.get_mut(&node) else { return };
            let orig = if sf.sandbox.opaque_origin() {
                "null".into()
            } else {
                ParsedUrl::parse(&sf.url)
                    .map(|u| u.origin())
                    .unwrap_or_else(|| "null".into())
            };
            let main_out = drain_engine_outputs(&mut sf.js);
            let mut w_outs = Vec::new();
            let w_keys: Vec<(String, String)> = sf.ext_worlds.keys().cloned().collect();
            for wk in w_keys {
                if let Some(w) = sf.ext_worlds.get_mut(&wk) {
                    let wo = drain_engine_outputs(w);
                    if !wo.cmds.is_empty() || !wo.fetches.is_empty() || !wo.msgs.is_empty() || !wo.actions.is_empty() || wo.nav.is_some() {
                        w_outs.push((wk, wo));
                    }
                }
            }
            (
                sf.url.clone(),
                sf.frame_id,
                sf.sandbox,
                sf.jar.clone(),
                orig,
                main_out,
                w_outs,
            )
        };
        let env = self.env.clone();
        let use_ext = !self.private && !sf_sandbox.opaque_origin();
        let seq = self.nav_seq;
        let tab_id = self.tab_id;
        let mut next_nav = sf_out.nav;
        let mut actions = sf_out.actions;
        register_host_rpc_waiters(&env, &JsTarget::SubFrame(tab_id, node), &sf_out.cmds);
        for cmd in sf_out.cmds {
            if let HostCmd::Download { ref url, .. } = cmd {
                self.publish_blob_if_present(url);
            }
            post_cross(CrossEv::ExtRpc(cmd));
        }
        for req in sf_out.fetches {
            spawn_js_fetch(&env, &sf_jar, use_ext, JsTarget::SubFrame(tab_id, node), seq, &sf_url, req);
        }
        if !sf_out.msgs.is_empty() {
            let sf_wk = format!("__SF__:{sf_frame_id}:PAGE");
            route_ext_messages(&env, sf_out.msgs, Some(tab_id), Some(&sf_url), Some(&sf_wk), None, None, None);
        }
        for (wk, wo) in world_outs {
            register_host_rpc_waiters(&env, &JsTarget::SubFrameWorld(tab_id, node, wk.clone()), &wo.cmds);
            for cmd in wo.cmds {
                if let HostCmd::Download { ref url, .. } = cmd {
                    self.publish_blob_if_present(url);
                }
                post_cross(CrossEv::ExtRpc(cmd));
            }
            for req in wo.fetches {
                spawn_js_fetch(&env, &sf_jar, !self.private, JsTarget::SubFrameWorld(tab_id, node, wk.clone()), seq, &sf_url, req);
            }
            if !wo.msgs.is_empty() {
                let sf_wk = format!("__SF__:{sf_frame_id}:{}", wk.1);
                route_ext_messages(&env, wo.msgs, Some(tab_id), Some(&sf_url), Some(&sf_wk), None, None, None);
            }
            actions.extend(wo.actions);
            if next_nav.is_none() {
                next_nav = wo.nav;
            }
        }
        for act in actions {
            match act {
                OutAction::PostFrameMessage { target_node: None, msg, target_origin } => {
                    if origin_matches(&target_origin, &self.url) {
                        self.js.dispatch_window_message_with_source(&msg, &child_origin, Some(node));
                    }
                }
                OutAction::Navigate { url, .. } => {
                    if next_nav.is_none() {
                        next_nav = Some(url);
                    }
                }
                OutAction::Reload => {
                    if next_nav.is_none() && !sf_url.is_empty() {
                        next_nav = Some(sf_url.clone());
                    }
                }
                OutAction::OpenTab(u) => {
                    if sf_sandbox.popups_allowed() {
                        let resolved = ParsedUrl::parse(&sf_url)
                            .and_then(|b| b.resolve(&u))
                            .map(|r| r.raw)
                            .unwrap_or(u);
                        post(Ev::OpenTab(tab_id, resolved));
                    }
                }
                _ => {}
            }
        }
        if let Some(raw_next) = next_nav {
            let resolved = ParsedUrl::parse(&sf_url)
                .and_then(|b| b.resolve(&raw_next))
                .map(|u| u.raw)
                .unwrap_or(raw_next);
            if resolved.eq_ignore_ascii_case("about:blank") {
                self.requested_iframes.insert(node, "about:blank".into());
                self.init_subframe(node, "about:blank".into(), String::new());
            } else if !resolved.is_empty() && !resolved.eq_ignore_ascii_case(&self.url) {
                self.requested_iframes.insert(node, resolved.clone());
                self.spawn_iframe_fetch(seq, node, resolved);
            }
        }
    }

    fn queue_sheet_imports(&mut self, seq: u64, sheet: &CssSheet) {
        if sheet.imports.is_empty() { return; }
        let base_str = sheet.base_url.as_deref().unwrap_or(&self.url);
        let Some(base) = ParsedUrl::parse(base_str) else { return };
        for imp in &sheet.imports {
            if let Some(resolved) = base.resolve(imp) {
                if self.csp_allows_url(CspDirective::StyleSrcElem, &resolved.raw)
                    && self.requested_css.insert(resolved.raw.clone())
                {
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
                    let mut updated = false;
                    if let Some(dom::NodeKind::Text(t)) = d.nodes.get_mut(id.0).map(|n| &mut n.kind) {
                        *t = repl;
                        updated = true;
                    }
                    if updated {
                        d.mark_layout_dirty(id);
                        if let Some(p) = d.parent_of(id) {
                            d.mark_layout_dirty(p);
                        }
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
        if !self.tr_active
            || self.tr_tl.is_empty()
            || !self.tr_queue.is_empty()
            || !self.tr_node_ids.is_empty()
        {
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

    fn dpr(&self) -> f32 {
        self.dpi.max(96) as f32 / 96.0
    }

    fn sync_selection_to_bridge(&self) {
        if let Some(fid) = self.focused {
            let (lo, hi) = match self.focused_sel {
                Some(a) => (a.min(self.focused_caret), a.max(self.focused_caret)),
                None => (self.focused_caret, self.focused_caret),
            };
            self.layout_bridge.borrow_mut().input_selection.insert(fid, (lo, hi));
        }
    }

    fn get_or_create_ext_world(&mut self, ext_id: &str, world: &str) -> &mut JsEngine {
        let wk = world_key_for_script(world);
        let is_user_script = wk.starts_with("USER_SCRIPT:");
        let doc_rc = self.doc.clone();
        let url = self.url.clone();
        let ext = self.env.ext.clone();
        let jar = self.jar.clone();
        let ls = self.local_storage.clone();
        let ss = self.session_storage.clone();
        let lb = self.layout_bridge.clone();
        let ms_rc = self.media_states.clone();
        let adblock = ADBLOCK.get();
        let tab_id = self.tab_id;
        let ready_state = self.ready_state;
        self.ext_worlds.entry((ext_id.to_string(), wk.clone())).or_insert_with(|| {
            let mut eng = if is_user_script {
                let wid = wk.strip_prefix("USER_SCRIPT:").unwrap_or("");
                let (_csp, allow_messaging) = ext.user_script_world_config(ext_id, wid);
                let mut e = JsEngine::new_user_script_world(Some(doc_rc), &url, ext_id, allow_messaging);
                e.set_session_storage(ss);
                e
            } else {
                JsEngine::new_with_session(
                    Some(doc_rc),
                    &url,
                    Some(ext),
                    Some(ext_id.to_string()),
                    Some(ls.clone()),
                    Some(ss),
                    false,
                )
            };
            configure_js(&mut eng, jar, ls, Some(lb), Some(ms_rc), adblock, Some(PAGE_JS_EXEC_BUDGET_MS));
            eng.set_shared_mutation_pump(true);
            eng.set_caller_tab_id(Some(tab_id));
            eng.set_ready_state(ready_state);
            eng
        })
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
                self.start_or_toggle_media(nid, None, false, true);
            }
        }
    }

    fn shutdown_media(&mut self) {
        if !self.media_nodes.is_empty() {
            self.queue_media_op(MediaUiOp::ShutdownAll);
        }
        self.media_nodes.clear();
        self.media_snaps.clear();
        self.media_meta_emitted.clear();
        self.media_states.borrow_mut().clear();
        self.pip_node = None;
    }

    fn reset_page_transient_state(&mut self) {
        self.shutdown_media();
        self.clear_published_blobs();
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
        let scale = self.effective_scale();
        let inv_scale = 1.0 / scale;
        let mut lb = self.layout_bridge.borrow_mut();
        lb.scroll_x = self.scroll_x * inv_scale;
        lb.scroll_y = self.scroll_y * inv_scale;
        lb.vw = (self.vw.max(1) as f32 * inv_scale).max(1.0);
        lb.vh = (self.vh.max(1) as f32 * inv_scale).max(1.0);
        lb.total_w = self.total_w * inv_scale;
        lb.total_h = self.total_h * inv_scale;
        lb.dark = self.dark;
        lb.dpr = self.dpr();
        lb.screen_rects.clear();
        if let Some(root) = self.layout.as_ref() {
            collect_screen_rects(
                root,
                self.scroll_x,
                self.scroll_y,
                0.0,
                false,
                inv_scale,
                &mut lb.screen_rects,
            );
        }
    }

    fn resolve_fullscreen_video(&self, fs_nid: NodeId) -> Option<NodeId> {
        if self.media_nodes.contains(&fs_nid) {
            return Some(fs_nid);
        }
        let doc = self.doc.borrow();
        let mut first_video = None;
        for id in doc.iter_elements(fs_nid) {
            if doc.elem(id).is_some_and(|e| e.tag == "video") {
                if self.media_nodes.contains(&id) {
                    return Some(id);
                }
                if first_video.is_none() {
                    first_video = Some(id);
                }
            }
        }
        first_video
    }

    fn fullscreen_video_and_bar_h(&self) -> Option<(NodeId, i32)> {
        let fs_nid = self.fullscreen_node?;
        let vid_nid = self.resolve_fullscreen_video(fs_nid)?;
        if !self.media_nodes.contains(&vid_nid) {
            return None;
        }
        let vw_i = self.vw.max(1);
        let vh_i = self.vh.max(1);
        let has_controls = self.doc.borrow().elem(vid_nid).is_some_and(|e| e.get_attr("controls").is_some());
        let bar_h = if has_controls && vh_i >= 48 && vw_i >= 80 {
            ((36.0 * self.effective_scale()).round() as i32).min(vh_i / 2).max(24)
        } else {
            0
        };
        Some((vid_nid, bar_h))
    }

    fn sync_media_bounds(&mut self) {
        if self.media_nodes.is_empty() {
            return;
        }
        let detached: Vec<NodeId> = {
            let doc = self.doc.borrow();
            self.media_nodes
                .iter()
                .copied()
                .filter(|&nid| !is_node_attached(&doc, nid))
                .collect()
        };
        for nid in detached {
            self.media_nodes.remove(&nid);
            self.media_snaps.remove(&nid);
            self.media_meta_emitted.remove(&nid);
            self.queue_media_op(MediaUiOp::Remove(nid));
            self.media_states.borrow_mut().remove(&nid);
            if self.pip_node == Some(nid) {
                self.pip_node = None;
                post(Ev::Pip(self.tab_id, false, true));
            }
            if self.fullscreen_node == Some(nid) {
                self.fullscreen_node = None;
                post(Ev::PageFullscreen(self.tab_id, false));
            }
        }
        if self.fullscreen_node.is_some_and(|fs| !is_node_attached(&self.doc.borrow(), fs)) {
            self.fullscreen_node = None;
            post(Ev::PageFullscreen(self.tab_id, false));
        }
        if self.media_nodes.is_empty() {
            self.update_audio_indicator();
            return;
        }
        let vw_i = self.vw.max(1);
        let vh_i = self.vh.max(1);
        let can_show = self.tab_visible && !self.suspended && self.reader_overlay.is_none();
        let mut bounds_out: Vec<(NodeId, i32, i32, i32, i32, bool)> = Vec::new();
        if let Some((vid_nid, bar_h)) = self.fullscreen_video_and_bar_h() {
            let vid_h = (vh_i - bar_h).max(1);
            for &nid in &self.media_nodes {
                if self.pip_node == Some(nid) {
                    continue;
                }
                if nid == vid_nid {
                    bounds_out.push((nid, 0, 0, vw_i, vid_h, can_show));
                } else {
                    bounds_out.push((nid, 0, 0, 1, 1, false));
                }
            }
            if !bounds_out.is_empty() {
                self.queue_media_op(MediaUiOp::SyncBounds(bounds_out));
            }
            return;
        }
        let Some(root) = self.layout.as_ref() else {
            for &nid in &self.media_nodes {
                if self.pip_node != Some(nid) {
                    bounds_out.push((nid, 0, 0, 1, 1, false));
                }
            }
            if !bounds_out.is_empty() {
                self.queue_media_op(MediaUiOp::SyncBounds(bounds_out));
            }
            return;
        };
        let mut boxes = Vec::new();
        collect_video_screen_rects(root, self.scroll_x, self.scroll_y, 0.0, false, &mut boxes);
        let vw = vw_i as f32;
        let vh = vh_i as f32;
        let insp_h = if self.inspector_open { 220 } else { 0 };
        let doc = self.doc.borrow();
        let mut laid_out: HashSet<NodeId> = HashSet::new();
        for (node, srect) in boxes {
            laid_out.insert(node);
            if self.media_nodes.contains(&node) {
                if self.pip_node == Some(node) {
                    continue;
                }
                let has_controls = doc.elem(node).is_some_and(|e| e.get_attr("controls").is_some());
                let sw = srect.w.round().max(1.0) as i32;
                let bh = srect.h.round().max(1.0) as i32;
                let bar_h = if has_controls && bh >= 36 && sw >= 80 {
                    34.min(bh / 2).max(24)
                } else {
                    0
                };
                let sx = srect.x.round() as i32;
                let sy = srect.y.round() as i32;
                let sh = (bh - bar_h).max(1);
                let visible = can_show
                    && sx + sw > 0
                    && sy + sh > 0
                    && (sx as f32) < vw
                    && (sy as f32) < (vh - insp_h as f32);
                bounds_out.push((node, sx, sy, sw, sh, visible));
            }
        }
        for &nid in &self.media_nodes {
            if !laid_out.contains(&nid) && self.pip_node != Some(nid) {
                bounds_out.push((nid, 0, 0, 1, 1, false));
            }
        }
        drop(doc);
        if !bounds_out.is_empty() {
            self.queue_media_op(MediaUiOp::SyncBounds(bounds_out));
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
                self.queue_media_op(MediaUiOp::ExitPip(active));
                self.pip_node = None;
                self.sync_media_bounds();
                return (false, true);
            }
        }
        let target = preferred
            .filter(|n| self.media_nodes.contains(n))
            .or_else(|| {
                let d = self.doc.borrow();
                let ms = self.media_states.borrow();
                let mut candidates: Vec<(bool, u64, NodeId)> = self
                    .media_nodes
                    .iter()
                    .copied()
                    .filter(|nid| d.elem(*nid).is_some_and(|e| e.tag == "video"))
                    .map(|nid| {
                        let playing = self
                            .media_snaps
                            .get(&nid)
                            .map(|s| s.playing)
                            .unwrap_or_else(|| ms.get(&nid).is_some_and(|s| !s.paused && !s.ended));
                        let area = ms
                            .get(&nid)
                            .map(|s| (s.video_width as u64) * (s.video_height as u64))
                            .unwrap_or(0);
                        (playing, area, nid)
                    })
                    .collect();
                candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
                candidates.first().map(|c| c.2)
            });
        if let Some(nid) = target {
            if let Some(prev) = self.pip_node.take() {
                self.queue_media_op(MediaUiOp::ExitPip(prev));
            }
            self.queue_media_op(MediaUiOp::EnterPip(nid));
            self.pip_node = Some(nid);
            return (true, false);
        }
        (false, false)
    }

    fn init_media_node_state(&mut self, node: NodeId, autoplay: bool) -> (bool, f32, f32, bool) {
        let (attr_muted, loop_on, prev_state) = {
            let d = self.doc.borrow();
            let am = d.get_attr(node, "muted").is_some();
            let lp = d.get_attr(node, "loop").is_some();
            let ps = self.media_states.borrow().get(&node).cloned();
            (am, lp, ps)
        };
        let init_muted = prev_state.as_ref().map_or(attr_muted, |s| s.muted || attr_muted);
        let init_vol = prev_state
            .as_ref()
            .map(|s| s.volume)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
        let init_rate = prev_state
            .as_ref()
            .map(|s| s.playback_rate)
            .filter(|r| r.is_finite() && *r > 0.0)
            .unwrap_or(1.0);
        self.media_nodes.insert(node);
        self.media_snaps.remove(&node);
        self.media_meta_emitted.remove(&node);
        self.media_states.borrow_mut().insert(node, MediaStateSnapshot {
            current_time: 0.0,
            duration: 0.0,
            paused: !autoplay,
            ended: false,
            muted: init_muted,
            volume: init_vol,
            playback_rate: init_rate,
            video_width: 0,
            video_height: 0,
        });
        (init_muted, init_vol, init_rate, loop_on)
    }

    fn finish_media_open(&mut self, node: NodeId, autoplay: bool) {
        self.sync_media_bounds();
        self.emit_media_dom();
        self.update_audio_indicator();
        if autoplay {
            self.js.dispatch_media_event(node, "play");
        }
        self.mark_dirty();
    }

    fn open_media_url(&mut self, node: NodeId, url: String, is_video: bool, autoplay: bool) {
        let (init_muted, init_vol, init_rate, loop_on) = self.init_media_node_state(node, autoplay);
        self.queue_media_op(MediaUiOp::OpenUrl {
            node,
            url,
            has_video: is_video,
            muted: init_muted || self.tab_muted,
            volume: init_vol,
            rate: init_rate,
            autoplay,
            loop_on,
        });
        self.finish_media_open(node, autoplay);
    }

    fn open_media_bytes(&mut self, node: NodeId, bytes: Vec<u8>, mime: String, is_video: bool, autoplay: bool) {
        let (init_muted, init_vol, init_rate, loop_on) = self.init_media_node_state(node, autoplay);
        self.queue_media_op(MediaUiOp::OpenBytes {
            node,
            bytes,
            mime,
            has_video: is_video,
            muted: init_muted || self.tab_muted,
            volume: init_vol,
            rate: init_rate,
            autoplay,
            loop_on,
        });
        self.finish_media_open(node, autoplay);
    }

    fn mark_media_error(&mut self, node: NodeId) {
        if self.media_nodes.remove(&node) {
            self.queue_media_op(MediaUiOp::Remove(node));
        }
        self.media_snaps.remove(&node);
        self.media_meta_emitted.remove(&node);
        {
            let mut ms = self.media_states.borrow_mut();
            ms.entry(node).or_insert_with(default_media_snapshot).paused = true;
        }
        self.update_audio_indicator();
        self.js.dispatch_media_event(node, "error");
        self.flush_js_all();
        self.mark_dirty();
    }

    fn spawn_media_fetch(&mut self, node: NodeId, url: String, is_video: bool, autoplay: bool) {
        sync_adblock_flag();
        let seq = self.nav_seq;
        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = if self.private { None } else { Some(self.env.ext.clone()) };
        let tab_id = self.tab_id;
        let initiator = self.url.clone();
        let caller_ext_id = caller_ext_from_url(&self.url);
        let cache_mode = self.subresource_cache_mode;
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        let fallback_ext = mime_to_ext_hint(crate::media::infer_mime_from_url(&url, is_video)).to_string();
        let waker = self.env.net_waker();
        worker_pool::spawn_media_io(move || {
            let mut req = HttpRequest::get(&url);
            req.tab_id = Some(tab_id);
            req.cache_mode = cache_mode;
            req.caller_ext_id = caller_ext_id;
            let res = net::fetch(
                &req,
                &jar,
                ext.as_deref(),
                adblock,
                (!initiator.is_empty()).then_some(initiator.as_str()),
                "media",
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); waker.wake(); },
            );
            let (ext_hint, bytes) = match res {
                Ok(mut resp) if resp.status < 400 && !resp.body.is_empty() => {
                    let hint = mime_to_ext_hint(&resp.content_type);
                    let final_hint = if hint == "bin" { fallback_ext } else { hint.to_string() };
                    let body = std::mem::take(&mut resp.body);
                    if resp.content_length.is_none() {
                        resp.content_length = Some(body.len() as u64);
                    }
                    let _ = tx.send(NetEvent::SubresourceMedia { tab_id, seq, resp });
                    (final_hint, body)
                }
                _ => (fallback_ext, Vec::new()),
            };
            let _ = tx.send(NetEvent::MediaFetched {
                tab_id,
                seq,
                node,
                is_video,
                autoplay,
                ext_hint,
                bytes,
            });
            waker.wake();
        });
    }

    fn start_or_toggle_media(&mut self, node: NodeId, src_override: Option<&str>, toggle: bool, autoplay: bool) {
        if self.media_nodes.contains(&node) {
            let currently_playing = self
                .media_snaps
                .get(&node)
                .map(|s| s.playing)
                .unwrap_or_else(|| self.media_states.borrow().get(&node).is_some_and(|s| !s.paused && !s.ended));
            if toggle {
                if currently_playing {
                    self.queue_media_op(MediaUiOp::Pause(node));
                    if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.paused = true; }
                    if let Some(sn) = self.media_snaps.get_mut(&node) { sn.playing = false; sn.paused = true; }
                    self.js.dispatch_media_event(node, "pause");
                } else {
                    self.queue_media_op(MediaUiOp::Play(node));
                    if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.paused = false; }
                    if let Some(sn) = self.media_snaps.get_mut(&node) { sn.playing = true; sn.paused = false; }
                    self.js.dispatch_media_event(node, "play");
                }
                self.update_audio_indicator();
                self.mark_dirty();
                return;
            }
            if src_override.is_none() {
                if autoplay {
                    self.queue_media_op(MediaUiOp::Play(node));
                    if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.paused = false; }
                    if let Some(sn) = self.media_snaps.get_mut(&node) { sn.playing = true; sn.paused = false; }
                    self.js.dispatch_media_event(node, "play");
                } else {
                    self.queue_media_op(MediaUiOp::Pause(node));
                    if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.paused = true; }
                    if let Some(sn) = self.media_snaps.get_mut(&node) { sn.playing = false; sn.paused = true; }
                }
                self.update_audio_indicator();
                self.mark_dirty();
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
            crate::media::infer_mime_from_url(&url, is_video),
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
        if self.media_nodes.remove(&node) {
            self.queue_media_op(MediaUiOp::Remove(node));
        }
        self.media_snaps.remove(&node);
        self.media_meta_emitted.remove(&node);
        self.media_fetch_retried.remove(&node);
        let is_http = url.starts_with("http://") || url.starts_with("https://");
        if url.starts_with("blob:") {
            match self.js.resolve_blob_url(&url) {
                Some((bytes, mime)) => self.open_media_bytes(node, bytes, mime, is_video, autoplay),
                None => self.mark_media_error(node),
            }
            return;
        }
        if url.as_bytes().get(..5).is_some_and(|p| p.eq_ignore_ascii_case(b"data:")) {
            match decode_data_url(&url) {
                Some((bytes, mime)) => self.open_media_bytes(node, bytes, mime, is_video, autoplay),
                None => self.mark_media_error(node),
            }
            return;
        }
        if is_http && !cookie_s.is_empty() {
            self.media_fetch_retried.insert(node);
            self.spawn_media_fetch(node, url, is_video, autoplay);
            return;
        }
        self.open_media_url(node, url, is_video, autoplay);
    }

    fn handle_media_snaps(&mut self, snaps: Vec<MediaUiSnap>) {
        if snaps.is_empty() {
            return;
        }
        let mut dirty = false;
        let mut meta_changed = false;
        let mut media_events: Vec<(NodeId, &'static str)> = Vec::new();
        let mut retry_fetch_nodes: Vec<(NodeId, String, bool, bool)> = Vec::new();
        let mut closed_pip_nodes: Vec<NodeId> = Vec::new();
        let mut failed_nodes: Vec<NodeId> = Vec::new();
        {
            let mut ms = self.media_states.borrow_mut();
            let doc_ref = self.doc.borrow();
            let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
            for snap in snaps {
                let nid = snap.node;
                if !self.media_nodes.contains(&nid) {
                    continue;
                }
                if snap.pip_closed {
                    closed_pip_nodes.push(nid);
                    dirty = true;
                }
                if snap.has_error {
                    let fallback = if !self.media_fetch_retried.contains(&nid) {
                        resolve_media_url(&doc_ref, nid).and_then(|(raw, is_v)| {
                            let full = ParsedUrl::parse(base_str)
                                .and_then(|b| b.resolve(&raw))
                                .map(|u| u.raw)
                                .unwrap_or(raw);
                            (full.starts_with("http://") || full.starts_with("https://")).then_some((full, is_v))
                        })
                    } else {
                        None
                    };
                    if let Some((full, is_v)) = fallback {
                        let want_play = !ms.get(&nid).is_some_and(|e| e.paused);
                        retry_fetch_nodes.push((nid, full, is_v, want_play));
                    } else {
                        failed_nodes.push(nid);
                        if let Some(e) = ms.get_mut(&nid) {
                            e.paused = true;
                        }
                        media_events.push((nid, "error"));
                    }
                    dirty = true;
                    continue;
                }
                let entry = ms.entry(nid).or_insert_with(default_media_snapshot);
                let prev_dur = entry.duration;
                let prev_pos = entry.current_time;
                let prev_ended = entry.ended;
                let mut emitted_meta_this_tick = false;
                if (snap.duration > 0.0 || snap.playing) && self.media_meta_emitted.insert(nid) {
                    media_events.push((nid, "loadedmetadata"));
                    media_events.push((nid, "loadeddata"));
                    media_events.push((nid, "canplay"));
                    if snap.playing || !entry.paused {
                        media_events.push((nid, "playing"));
                    }
                    emitted_meta_this_tick = true;
                    meta_changed = true;
                    dirty = true;
                }
                if !emitted_meta_this_tick && prev_dur == 0.0 && snap.duration > 0.0 {
                    media_events.push((nid, "loadedmetadata"));
                    meta_changed = true;
                }
                if (prev_pos - snap.current_time).abs() > 0.25 && snap.playing {
                    media_events.push((nid, "timeupdate"));
                }
                if !prev_ended && snap.ended {
                    media_events.push((nid, "ended"));
                    meta_changed = true;
                }
                if (prev_pos - snap.current_time).abs() > 0.2
                    || entry.paused != snap.paused
                    || prev_ended != snap.ended
                    || (prev_dur - snap.duration).abs() > 0.1
                {
                    dirty = true;
                }
                entry.current_time = snap.current_time;
                entry.duration = snap.duration;
                entry.paused = snap.paused;
                entry.ended = snap.ended;
                self.media_snaps.insert(nid, snap);
            }
        }
        for nid in failed_nodes {
            self.media_nodes.remove(&nid);
            self.media_snaps.remove(&nid);
            self.media_meta_emitted.remove(&nid);
            self.queue_media_op(MediaUiOp::Remove(nid));
        }
        for (nid, full, is_v, want_play) in retry_fetch_nodes {
            self.media_nodes.remove(&nid);
            self.media_snaps.remove(&nid);
            self.media_meta_emitted.remove(&nid);
            self.queue_media_op(MediaUiOp::Remove(nid));
            self.media_fetch_retried.insert(nid);
            self.spawn_media_fetch(nid, full, is_v, want_play);
        }
        for nid in closed_pip_nodes {
            if self.pip_node == Some(nid) {
                self.pip_node = None;
                post(Ev::Pip(self.tab_id, false, true));
            }
        }
        if !media_events.is_empty() {
            for (nid, ev_name) in media_events {
                self.dispatch_media_event_all(nid, ev_name);
            }
            self.flush_js_all();
        }
        if meta_changed {
            self.emit_media_dom();
        }
        self.update_audio_indicator();
        if dirty {
            self.sync_media_bounds();
            self.mark_dirty();
        }
    }

    fn update_audio_indicator(&mut self) {
        let any_playing = !self.tab_muted
            && self.media_nodes.iter().any(|nid| {
                self.media_snaps
                    .get(nid)
                    .is_some_and(|s| s.playing && !s.has_error)
            });
        if any_playing != self.last_audio_playing {
            self.last_audio_playing = any_playing;
            post(Ev::Audio(self.tab_id, any_playing));
        }
    }

    fn relayout(&mut self) {
        self.sync_dynamic_inline_styles();
        let sync_ran = self.sync_layout_snap.borrow().sync_ran.replace(false);
        if sync_ran {
            self.layout_cache.clear();
        }
        let scale = self.effective_scale();
        let inv_scale = 1.0 / scale;
        let eff_vw = (self.vw.max(1) as f32 * inv_scale).max(1.0);
        let eff_vh = (self.vh.max(1) as f32 * inv_scale).max(1.0);
        let idx_key = (
            self.sheets_version,
            self.dark,
            eff_vw.round() as i32,
            eff_vh.round() as i32,
        );
        if self.compiled_style_index.is_none() || self.style_index_key != idx_key {
            let sheet_rcs: Vec<Rc<CssSheet>> =
                self.sheets.iter().map(|(_, s)| Rc::clone(s)).collect();
            self.compiled_style_index = Some(css::CompiledStyleIndex::build(
                &sheet_rcs,
                self.dark,
                eff_vw,
                eff_vh,
            ));
            self.style_index_key = idx_key;
            self.doc.borrow_mut().full_restyle_needed = true;
            self.layout_cache.clear();
        }
        let cur_layout_key = (
            self.vw,
            self.vh,
            scale.to_bits(),
            self.focused,
            self.img_version,
            self.sheets_version,
        );
        let mut styles = std::mem::take(&mut self.layout_bridge.borrow_mut().styles);
        let mut doc_mut = self.doc.borrow_mut();
        let layout_ver = doc_mut.mutation_ver;
        let new_match_state = dom::MatchState {
            hovered: self.hovered,
            focused: self.focused,
            active: self.active,
        };
        let prev_match_state = self.prev_match_state;
        let index = self
            .compiled_style_index
            .as_ref()
            .expect("compiled style index");
        let stats = css::compute_styles_incremental(
            &mut doc_mut,
            index,
            self.dark,
            eff_vw,
            eff_vh,
            self.hovered,
            self.focused,
            self.active,
            prev_match_state,
            &mut styles,
        );
        self.prev_match_state = new_match_state;
        let pseudos = css::compute_pseudo_styles_with_index(
            &doc_mut,
            index,
            self.dark,
            eff_vw,
            eff_vh,
            self.hovered,
            self.focused,
            self.active,
            &styles,
        );
        let root_layout_dirty = doc_mut
            .nodes
            .get(doc_mut.root.0)
            .map_or(0, |n| n.dirty)
            & (dom::DIRTY_LAYOUT | dom::DIRTY_CHILD_LAYOUT);
        let pseudo_clean = {
            let lb = self.layout_bridge.borrow();
            (pseudos.before.is_empty()
                && pseudos.after.is_empty()
                && lb.pseudo_before.is_empty()
                && lb.pseudo_after.is_empty())
                || (prev_match_state == new_match_state
                    && lb.pseudo_before.len() == pseudos.before.len()
                    && lb.pseudo_after.len() == pseudos.after.len()
                    && pseudos.before.keys().all(|k| {
                        lb.pseudo_before.contains_key(k)
                            && (doc_mut.nodes.get(k.0).map_or(0, |n| n.dirty) & dom::DIRTY_PAINT)
                                == 0
                    })
                    && pseudos.after.keys().all(|k| {
                        lb.pseudo_after.contains_key(k)
                            && (doc_mut.nodes.get(k.0).map_or(0, |n| n.dirty) & dom::DIRTY_PAINT)
                                == 0
                    }))
        };
        let paint_only = self.layout.is_some()
            && !sync_ran
            && !stats.full_restyle
            && stats.layout_dirty_nodes == 0
            && root_layout_dirty == 0
            && self.last_layout_key == cur_layout_key
            && !index.has_container_rules
            && !self.find_open
            && self.reader_overlay.is_none()
            && pseudo_clean;
        if paint_only {
            if let Some(root) = self.layout.as_mut() {
                layout::update_paint_styles_in_place(root, &doc_mut, &styles, scale);
            }
            for node in &mut doc_mut.nodes {
                node.dirty &= !dom::DIRTY_PAINT;
            }
            drop(doc_mut);
            let bg_urls = if stats.restyled_nodes > 0 {
                let mut urls = Vec::new();
                for st in styles
                    .iter()
                    .chain(pseudos.before.values())
                    .chain(pseudos.after.values())
                {
                    if let BackgroundImage::Url(ref u) = st.background_image {
                        if !u.is_empty() {
                            urls.push(u.clone());
                        }
                    }
                    if let Some(ref u) = st.mask_image {
                        if !u.is_empty() {
                            urls.push(u.clone());
                        }
                    }
                }
                urls
            } else {
                Vec::new()
            };
            {
                let mut lb = self.layout_bridge.borrow_mut();
                lb.styles = styles;
                lb.pseudo_before = pseudos.before;
                lb.pseudo_after = pseudos.after;
                lb.last_layout_ver.set(layout_ver);
            }
            self.update_sync_layout_snap();
            if !bg_urls.is_empty() {
                self.queue_bg_image_urls(self.nav_seq, &bg_urls);
            }
            self.flush_observers_and_outputs();
            if self.doc.borrow().mutation_ver != layout_ver && !self.in_observer_flush {
                self.in_observer_flush = true;
                self.relayout();
                self.in_observer_flush = false;
                return;
            }
            let cur_ver = self.doc.borrow().mutation_ver;
            self.last_dom_ver = cur_ver;
            self.layout_bridge.borrow().last_layout_ver.set(cur_ver);
            self.publish_uia_snapshot();
            self.mark_dirty();
            return;
        }
        let (_, _, prev_scale_bits, prev_focused, prev_img_ver, prev_sheets_ver) =
            self.last_layout_key;
        if prev_scale_bits != cur_layout_key.2
            || prev_focused != cur_layout_key.3
            || prev_img_ver != cur_layout_key.4
            || prev_sheets_ver != cur_layout_key.5
        {
            self.layout_cache.clear();
        }
        drop(self.layout.take());
        {
            let mut lb = self.layout_bridge.borrow_mut();
            lb.pseudo_before = HashMap::new();
            lb.pseudo_after = HashMap::new();
            lb.node_rects = HashMap::new();
            lb.box_scrolls = HashMap::new();
        }
        let (root, total_h, img_sizes) = {
            let img_sizes = self.compute_layout_img_sizes(&doc_mut, scale);
            let metrics = self.fonts.metrics();
            let container_env = layout::LayoutContainerEnv {
                index,
                dark: self.dark,
                vw: eff_vw,
                vh: eff_vh,
                match_state: new_match_state,
            };
            let (r, th) = layout::build_layout_ng(
                &doc_mut,
                &styles,
                self.vw.max(1) as f32,
                self.vh.max(1) as f32,
                scale,
                self.focused,
                &metrics,
                &img_sizes,
                &self.box_scrolls,
                Some(&pseudos),
                Some(&mut self.layout_cache),
                Some(&container_env),
            );
            (r, th, img_sizes)
        };
        doc_mut.clear_layout_dirty_all();
        for node in &mut doc_mut.nodes {
            node.dirty &= !dom::DIRTY_PAINT;
        }
        drop(doc_mut);
        self.last_layout_key = cur_layout_key;
        self.relayout_count = self.relayout_count.wrapping_add(1);
        let mut bg_urls = Vec::new();
        for st in styles
            .iter()
            .chain(pseudos.before.values())
            .chain(pseudos.after.values())
        {
            if let BackgroundImage::Url(ref u) = st.background_image {
                if !u.is_empty() {
                    bg_urls.push(u.clone());
                }
            }
            if let Some(ref u) = st.mask_image {
                if !u.is_empty() {
                    bg_urls.push(u.clone());
                }
            }
        }
        self.total_w = max_content_width(&root);
        let mut rects = HashMap::new();
        collect_node_rects(&root, inv_scale, &mut rects);
        let mut css_box_scrolls = HashMap::new();
        collect_box_scrolls(&root, inv_scale, &mut css_box_scrolls);
        self.box_scrolls = css_box_scrolls.clone();
        {
            let mut lb = self.layout_bridge.borrow_mut();
            lb.styles = styles;
            lb.pseudo_before = pseudos.before;
            lb.pseudo_after = pseudos.after;
            lb.node_rects = rects;
            lb.box_scrolls = css_box_scrolls;
            lb.focused_node = self.focused;
            lb.image_sizes.clear();
            lb.image_bitmaps.clear();
            for (k, img) in &self.images {
                let (w, h) = img.size();
                let (lw, lh) = if let Some(&s) = self.svg_scales.get(k).filter(|&&s| s > 1.0) {
                    ((w.max(0) as f32 / s).round() as i32, (h.max(0) as f32 / s).round() as i32)
                } else {
                    (w.max(0), h.max(0))
                };
                lb.image_sizes.insert(k.clone(), (lw, lh));
                lb.image_bitmaps.insert(k.clone(), Rc::clone(img));
            }
        }
        self.sync_iframe_docs_to_bridge();
        if self.find_open && !self.find_query.trim().is_empty() {
            self.find_matches = find_text_matches_ext(&root, &self.find_query, &HashMap::new());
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
        self.sync_page_selection_text();
        self.sync_bridge_scroll();
        self.layout_bridge.borrow().last_layout_ver.set(layout_ver);
        self.update_sync_layout_snap_with_imgs(Some(img_sizes));
        self.sync_media_bounds();
        self.queue_bg_image_urls(self.nav_seq, &bg_urls);
        drop(bg_urls);
        self.flush_observers_and_outputs();
        if self.doc.borrow().mutation_ver != layout_ver && !self.in_observer_flush {
            self.in_observer_flush = true;
            self.relayout();
            self.in_observer_flush = false;
            return;
        }
        let cur_ver = self.doc.borrow().mutation_ver;
        self.last_dom_ver = cur_ver;
        self.layout_bridge.borrow().last_layout_ver.set(cur_ver);
        if let Some(mut ov) = self.reader_overlay.take() {
            let r_eff_vw = (self.vw.max(1) as f32 * inv_scale).max(1.0);
            let r_eff_vh = (self.vh.max(1) as f32 * inv_scale).max(1.0);
            let r_styles = css::compute_styles(&ov.doc, &ov.sheets, self.dark, r_eff_vw, r_eff_vh, None, None);
            let empty_imgs = HashMap::new();
            let (r_root, r_h) = {
                let r_metrics = self.fonts.metrics();
                layout::build_layout(
                    &ov.doc,
                    &r_styles,
                    self.vw.max(1) as f32,
                    self.vh.max(1) as f32,
                    scale,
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
        self.publish_uia_snapshot();
        self.mark_dirty();
    }

    fn flush_js_all(&mut self) {
        let seq = self.nav_seq;
        let tab_id = self.tab_id;
        let env = self.env.clone();
        let jar = self.jar.clone();
        let use_ext = !self.private;
        let initiator = self.url.clone();
        let scale = self.effective_scale();

        let (pending_scroll, pending_bs, focused_sel_sync) = {
            let mut lb = self.layout_bridge.borrow_mut();
            let ps = lb.pending_scroll.take();
            let pbs = std::mem::take(&mut lb.pending_box_scrolls);
            let fs = self.focused.and_then(|fid| lb.input_selection.get(&fid).copied().map(|pair| (fid, pair)));
            (ps, pbs, fs)
        };
        if let Some((fid, (lo, hi))) = focused_sel_sync {
            let max_c = self
                .doc
                .borrow()
                .elem(fid)
                .map(|e| e.value.chars().count())
                .unwrap_or(0);
            let clamped_lo = lo.min(max_c);
            let clamped_hi = hi.min(max_c).max(clamped_lo);
            let (cur_lo, cur_hi) = match self.focused_sel {
                Some(a) => (a.min(self.focused_caret), a.max(self.focused_caret)),
                None => (self.focused_caret, self.focused_caret),
            };
            if (clamped_lo, clamped_hi) != (cur_lo, cur_hi) {
                self.focused_caret = clamped_hi;
                self.focused_sel = (clamped_lo != clamped_hi).then_some(clamped_lo);
                self.mark_dirty();
            }
        }
        if let Some((sx, sy)) = pending_scroll {
            let max_sx = (self.total_w - self.vw.max(1) as f32).max(0.0);
            let max_sy = (self.total_h - self.vh.max(1) as f32).max(0.0);
            self.scroll_x = (sx * scale).clamp(0.0, max_sx);
            self.scroll_y = (sy * scale).clamp(0.0, max_sy);
            self.on_root_scroll_changed();
            self.mark_dirty();
        }
        if !pending_bs.is_empty() {
            let dom_dirty = self.doc.borrow().mutation_ver != self.last_dom_ver;
            let mut changed_boxes = Vec::new();
            let mut needs_relayout = false;
            for (nid, sx, sy) in pending_bs {
                let next = (sx.max(0.0), sy.max(0.0));
                let prev = self.box_scrolls.get(&nid).copied();
                if prev != Some(next) {
                    if !dom_dirty && self.apply_box_scroll_in_place(nid, next.0, next.1) {
                        if self.box_scrolls.get(&nid).copied().unwrap_or((0.0, 0.0))
                            != prev.unwrap_or((0.0, 0.0))
                        {
                            changed_boxes.push(nid);
                        }
                    } else {
                        self.box_scrolls.insert(nid, next);
                        needs_relayout = true;
                        changed_boxes.push(nid);
                    }
                }
            }
            if !changed_boxes.is_empty() {
                if needs_relayout && !self.in_observer_flush {
                    self.in_observer_flush = true;
                    self.relayout();
                    self.in_observer_flush = false;
                }
                for nid in changed_boxes {
                    self.dispatch_event_all(nid, "scroll");
                }
            }
        }

        let pump_shared_mutations = |this: &mut PageState| {
            let any_mut = this.js.has_mutation_observers()
                || this.ext_worlds.values().any(|w| w.has_mutation_observers());
            let recs = {
                let mut d = this.doc.borrow_mut();
                d.mutation_logging = any_mut;
                std::mem::take(&mut d.mutations)
            };
            if any_mut {
                this.js.dispatch_mutations(&recs);
                if !this.ext_worlds.is_empty() {
                    let before = this.snapshot_style_nodes_if_csp();
                    for w in this.ext_worlds.values_mut() {
                        w.dispatch_mutations(&recs);
                    }
                    this.record_new_ext_styles(before);
                }
            }
        };

        pump_shared_mutations(self);
        let mut ext_dirty = false;
        for w in self.ext_worlds.values_mut() {
            ext_dirty |= w.take_canvas_dirty();
        }
        let mut canvas_dirty = self.js.take_canvas_dirty() || ext_dirty;
        if self.doc.borrow().mutation_ver != self.last_dom_ver {
            self.sync_dynamic_dom_resources();
        }

        let mut actions: Vec<OutAction> = Vec::new();
        let mut nav_req: Option<String> = None;
        let ext_ws = if use_ext { Some(env.ext.clone()) } else { None };
        for _round in 0..8 {
            pump_shared_mutations(self);
            let out = drain_engine_outputs(&mut self.js);
            canvas_dirty |= self.js.take_canvas_dirty();
            register_host_rpc_waiters(&env, &JsTarget::Page(tab_id), &out.cmds);
            for cmd in out.cmds {
                if let HostCmd::Download { ref url, .. } = cmd {
                    self.publish_blob_if_present(url);
                }
                post_cross(CrossEv::ExtRpc(cmd));
            }
            for req in out.fetches {
                if !self.csp_allows_url(CspDirective::ConnectSrc, &req.url) {
                    self.js.resolve_fetch(req.fetch_id, Err(net::NetErr { code: ERR_BLOCKED }));
                    continue;
                }
                spawn_js_fetch(&env, &jar, use_ext, JsTarget::Page(tab_id), seq, &initiator, req);
            }
            dispatch_ws_cmds(&env, &jar, ext_ws.clone(), Some(tab_id), &mut self.ws_txs, JsTarget::Page(tab_id), seq, out.ws_cmds);
            for mcmd in out.media_cmds {
                match mcmd {
                    OutMediaCmd::Play(node, src) => {
                        self.start_or_toggle_media(node, (!src.is_empty()).then_some(src.as_str()), false, true);
                    }
                    OutMediaCmd::Pause(node) => {
                        if self.media_nodes.contains(&node) {
                            self.queue_media_op(MediaUiOp::Pause(node));
                            if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.paused = true; }
                            if let Some(sn) = self.media_snaps.get_mut(&node) { sn.playing = false; sn.paused = true; }
                            self.dispatch_media_event_all(node, "pause");
                            self.update_audio_indicator();
                            self.mark_dirty();
                        }
                    }
                    OutMediaCmd::Seek(node, t) => {
                        if self.media_nodes.contains(&node) {
                            self.queue_media_op(MediaUiOp::Seek(node, t));
                            if let Some(s) = self.media_states.borrow_mut().get_mut(&node) { s.current_time = t; }
                            self.dispatch_media_event_all(node, "timeupdate");
                            self.mark_dirty();
                        }
                    }
                    OutMediaCmd::SetMute(node, m) => {
                        if self.media_nodes.contains(&node) {
                            self.queue_media_op(MediaUiOp::SetMute(node, m || self.tab_muted));
                        }
                        self.media_states.borrow_mut().entry(node).or_insert_with(default_media_snapshot).muted = m;
                        self.dispatch_media_event_all(node, "volumechange");
                        self.update_audio_indicator();
                        self.mark_dirty();
                    }
                    OutMediaCmd::SetVolume(node, v) => {
                        let clamped = v.clamp(0.0, 1.0);
                        if self.media_nodes.contains(&node) {
                            self.queue_media_op(MediaUiOp::SetVolume(node, clamped));
                        }
                        self.media_states.borrow_mut().entry(node).or_insert_with(default_media_snapshot).volume = clamped;
                        self.dispatch_media_event_all(node, "volumechange");
                    }
                    OutMediaCmd::SetRate(node, r) => {
                        if self.media_nodes.contains(&node) {
                            self.queue_media_op(MediaUiOp::SetRate(node, r));
                        }
                        self.media_states.borrow_mut().entry(node).or_insert_with(default_media_snapshot).playback_rate = r;
                    }
                    OutMediaCmd::Reload(node, src) => {
                        if self.media_nodes.remove(&node) {
                            self.queue_media_op(MediaUiOp::Remove(node));
                        }
                        self.media_snaps.remove(&node);
                        self.media_meta_emitted.remove(&node);
                        self.start_or_toggle_media(node, (!src.is_empty()).then_some(src.as_str()), false, false);
                    }
                    OutMediaCmd::RequestFullscreen(node) => {
                        self.set_fullscreen_state(Some(node), true, true);
                    }
                    OutMediaCmd::ExitFullscreen => {
                        self.set_fullscreen_state(None, true, true);
                    }
                    OutMediaCmd::RequestPip(node) => {
                        let (on, off) = self.toggle_pip_node(Some(node));
                        post(Ev::Pip(tab_id, on, off));
                    }
                }
            }
            for (spec, referrer_url, prom) in out.dyn_imps {
                let base_doc_url = self.base_url_override.as_deref().unwrap_or(&self.url);
                let resolve_base = referrer_url
                    .as_deref()
                    .filter(|u| !u.is_empty())
                    .unwrap_or(base_doc_url);
                if let Some(resolved) = self.modules.resolve_specifier(&spec, resolve_base) {
                    self.modules.dyn_waiters.entry(resolved.clone()).or_default().push(prom);
                    if !self.modules.has_url(&resolved)
                        && !self.modules.failed.contains(&resolved)
                        && self.modules.requested.insert(resolved.clone())
                    {
                        self.spawn_module_fetch(seq, resolved);
                    }
                } else {
                    self.js.resolve_module_import(prom, Err(format!("Failed to resolve module specifier '{spec}'")));
                }
            }
            let more_mods = {
                let s = &mut *self;
                s.modules.eval_ready_sliced(&mut s.js, Duration::from_millis(TICK_ENGINE_BUDGET_MS), 2)
            };
            if more_mods {
                self.env.wake_net();
            }
            actions.extend(out.actions);
            if nav_req.is_none() { nav_req = out.nav; }

            let mut world_msgs: Vec<(String, Vec<OutExtMsg>)> = Vec::new();
            let mut blob_dl_urls: Vec<String> = Vec::new();
            let world_keys: Vec<(String, String)> = self.ext_worlds.keys().cloned().collect();
            for wk in world_keys {
                let Some(wo) = self.ext_worlds.get_mut(&wk).map(|w| {
                    canvas_dirty |= w.take_canvas_dirty();
                    drain_engine_outputs(w)
                }) else {
                    continue;
                };
                register_host_rpc_waiters(&env, &JsTarget::ContentScript(tab_id, wk.clone()), &wo.cmds);
                for cmd in wo.cmds {
                    if let HostCmd::Download { ref url, .. } = cmd {
                        if url.trim_start().as_bytes().get(..5).is_some_and(|p| p.eq_ignore_ascii_case(b"blob:")) {
                            blob_dl_urls.push(url.clone());
                        }
                    }
                    post_cross(CrossEv::ExtRpc(cmd));
                }
                for req in wo.fetches { spawn_js_fetch(&env, &jar, true, JsTarget::ContentScript(tab_id, wk.clone()), seq, &initiator, req); }
                dispatch_ws_cmds(&env, &jar, Some(env.ext.clone()), Some(tab_id), &mut self.ws_txs, JsTarget::ContentScript(tab_id, wk.clone()), seq, wo.ws_cmds);
                if !wo.dyn_imps.is_empty() {
                    let ext_base_url = format!("chrome-extension://{}/", wk.0);
                    let mut mg = ModuleGraph::default();
                    for (spec, referrer_url, prom) in wo.dyn_imps {
                        let base_str = referrer_url
                            .as_deref()
                            .filter(|u| !u.is_empty())
                            .unwrap_or(&ext_base_url);
                        let resolved = mg
                            .resolve_specifier(&spec, base_str)
                            .or_else(|| ParsedUrl::parse(base_str).and_then(|b| b.resolve(&spec)).map(|u| u.raw))
                            .unwrap_or(spec);
                        mg.dyn_waiters.entry(resolved.clone()).or_default().push(prom);
                        if !mg.has_url(&resolved) && !mg.failed.contains(&resolved) && mg.requested.insert(resolved.clone()) {
                            let mut q = vec![resolved];
                            while let Some(dep_url) = q.pop() {
                                let loaded = ParsedUrl::parse(&dep_url)
                                    .filter(|u| u.scheme == "chrome-extension")
                                    .and_then(|p| env.ext.read_file(&p.host, &percent_decode(p.path.trim_start_matches('/'))))
                                    .and_then(|(b, _)| String::from_utf8(b).ok());
                                if let Some(code) = loaded {
                                    q.extend(mg.register_source(dep_url, code));
                                } else {
                                    mg.failed.insert(dep_url);
                                }
                            }
                        }
                    }
                    let before = self.snapshot_style_nodes_if_csp();
                    if let Some(w_mut) = self.ext_worlds.get_mut(&wk) {
                        mg.eval_ready(w_mut);
                        canvas_dirty |= w_mut.take_canvas_dirty();
                    }
                    self.record_new_ext_styles(before);
                }
                actions.extend(wo.actions);
                if nav_req.is_none() { nav_req = wo.nav; }
                if !wo.msgs.is_empty() {
                    world_msgs.push((wk.1, wo.msgs));
                }
            }

            for bu in blob_dl_urls {
                self.publish_blob_if_present(&bu);
            }

            let track_ext_msg_styles = !self.url.starts_with("chrome-extension://");
            let mut routed_any = false;
            let mut routed_sfs: Vec<NodeId> = Vec::new();
            if !out.msgs.is_empty() {
                routed_any = true;
                let before = if track_ext_msg_styles {
                    self.snapshot_style_nodes_if_csp()
                } else {
                    None
                };
                for sf_nid in route_ext_messages(
                    &env,
                    out.msgs,
                    Some(tab_id),
                    Some(&self.url),
                    None,
                    Some(&mut self.js),
                    Some(&mut self.ext_worlds),
                    Some(&mut self.subframes),
                ) {
                    if !routed_sfs.contains(&sf_nid) {
                        routed_sfs.push(sf_nid);
                    }
                }
                self.record_new_ext_styles(before);
            }
            for (world_key, msgs) in world_msgs {
                routed_any = true;
                let before = if track_ext_msg_styles {
                    self.snapshot_style_nodes_if_csp()
                } else {
                    None
                };
                for sf_nid in route_ext_messages(
                    &env,
                    msgs,
                    Some(tab_id),
                    Some(&self.url),
                    Some(&world_key),
                    Some(&mut self.js),
                    Some(&mut self.ext_worlds),
                    Some(&mut self.subframes),
                ) {
                    if !routed_sfs.contains(&sf_nid) {
                        routed_sfs.push(sf_nid);
                    }
                }
                self.record_new_ext_styles(before);
            }
            for sf_nid in routed_sfs {
                self.flush_subframe_messages(sf_nid);
            }
            let before_def = if track_ext_msg_styles {
                self.snapshot_style_nodes_if_csp()
            } else {
                None
            };
            let (deferred, touched_sfs) = drain_deferred_ext_msgs_for_tab(&env, tab_id, &mut self.js, &mut self.ext_worlds, &mut self.subframes);
            self.record_new_ext_styles(before_def);
            for sf_nid in touched_sfs {
                self.flush_subframe_messages(sf_nid);
            }
            if !routed_any && !deferred && self.js.ctx.pending_mod_imports.is_empty() {
                break;
            }
        }
        pump_shared_mutations(self);
        if self.doc.borrow().mutation_ver != self.last_dom_ver {
            self.sync_dynamic_dom_resources();
        }
        if canvas_dirty {
            self.mark_dirty();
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
                    if is_chrome_web_store(&self.url) {
                        scrub_chrome_web_store(&mut self.doc.borrow_mut());
                    }
                    if self.tab_id != POP_ID && !self.private {
                        broadcast_bg_event(
                            &self.env,
                            "webNavigation.onHistoryStateUpdated",
                            vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0, "parentFrameId": -1, "timeStamp": now_epoch_ms() })],
                        );
                    }
                }
                OutAction::HistoryReplace(u) => {
                    let resolved = base.as_ref().and_then(|b| b.resolve(&u)).map(|r| r.raw).unwrap_or(u);
                    self.url = resolved.clone();
                    self.js.set_url(&resolved);
                    if let Some(slot) = self.history.get_mut(self.hist_idx) { *slot = (resolved.clone(), self.doc_seq); }
                    post(Ev::Source(tab_id, resolved, false));
                    if is_chrome_web_store(&self.url) {
                        scrub_chrome_web_store(&mut self.doc.borrow_mut());
                    }
                    if self.tab_id != POP_ID && !self.private {
                        broadcast_bg_event(
                            &self.env,
                            "webNavigation.onHistoryStateUpdated",
                            vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0, "parentFrameId": -1, "timeStamp": now_epoch_ms() })],
                        );
                    }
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
                        self.pending_transition = "reload";
                        self.start_http_nav_mode(&u, false, false, CacheMode::Revalidate);
                        return;
                    }
                }
                OutAction::HashChange(u) => {
                    let resolved = base.as_ref().and_then(|b| b.resolve(&u)).map(|r| r.raw).unwrap_or(u);
                    self.handle_hash_nav(&resolved, true, false);
                }
                OutAction::Focus(opt) => {
                    set_focus_node(self, opt);
                }
                OutAction::ScrollIntoView(nid) => {
                    let rect_opt = self.layout_bridge.borrow().node_rects.get(&nid).copied();
                    if let Some(r) = rect_opt {
                        let ry = r.y * scale;
                        let rh = r.h * scale;
                        let vh = self.vh.max(1) as f32;
                        let max_sy = (self.total_h - vh).max(0.0);
                        if ry < self.scroll_y || ry + rh > self.scroll_y + vh {
                            self.scroll_y = ry.clamp(0.0, max_sy);
                            self.on_root_scroll_changed();
                            self.mark_dirty();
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
                OutAction::StorageChanged { origin, key, old_val, new_val, url } => {
                    let src_ls = self.local_storage.clone();
                    PAGES.with(|map| {
                        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
                        for p in pages {
                            if let Ok(mut other) = p.try_borrow_mut() {
                                if other.tab_id == tab_id
                                    || other.suspended
                                    || !Arc::ptr_eq(&other.local_storage, &src_ls)
                                {
                                    continue;
                                }
                                let same_orig = ParsedUrl::parse(&other.url)
                                    .map(|u| u.origin())
                                    .as_deref()
                                    == Some(origin.as_str());
                                if !same_orig {
                                    continue;
                                }
                                other.js.dispatch_storage_event(
                                    key.as_deref(),
                                    old_val.as_deref(),
                                    new_val.as_deref(),
                                    &url,
                                );
                                if !other.ext_worlds.is_empty() {
                                    let before = other.snapshot_style_nodes_if_csp();
                                    for w in other.ext_worlds.values_mut() {
                                        w.dispatch_storage_event(
                                            key.as_deref(),
                                            old_val.as_deref(),
                                            new_val.as_deref(),
                                            &url,
                                        );
                                    }
                                    other.record_new_ext_styles(before);
                                }
                                other.flush_js_all();
                                if other.doc.borrow().mutation_ver != other.last_dom_ver {
                                    other.relayout();
                                }
                            }
                        }
                    });
                }
                OutAction::Print => {
                    post(Ev::Print(tab_id));
                }
                OutAction::PostFrameMessage { target_node, msg, target_origin } => {
                    if let Some(nid) = target_node {
                        let parent_origin = ParsedUrl::parse(&self.url)
                            .map(|u| u.origin())
                            .unwrap_or_else(|| "null".into());
                        if let Some(sf) = self.subframes.get_mut(&nid) {
                            let ok = if sf.sandbox.opaque_origin() {
                                target_origin == "*"
                            } else {
                                origin_matches(&target_origin, &sf.url)
                            };
                            if ok {
                                sf.js.dispatch_window_message_with_source(&msg, &parent_origin, None);
                                sf.dirty = true;
                            }
                        }
                        self.flush_subframe_messages(nid);
                        self.mark_dirty();
                    }
                }
            }
        }

        if nav_req.is_none()
            && !self.in_observer_flush
            && self.layout.is_some()
            && (self.js.has_pending_observers()
                || self.ext_worlds.values().any(|w| w.has_pending_observers()))
        {
            self.flush_observers_and_outputs();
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

    fn spawn_font_fetch(
        &self,
        seq: u64,
        family: String,
        weight: u16,
        italic: bool,
        unicode_range: Option<String>,
        urls: Vec<String>,
    ) {
        if urls.is_empty() { return; }
        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = if self.private { None } else { Some(self.env.ext.clone()) };
        let tab_id = self.tab_id;
        let initiator = self.url.clone();
        let caller_ext_id = caller_ext_from_url(&self.url);
        let cache_mode = self.subresource_cache_mode;
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        let waker = self.env.net_waker();
        worker_pool::spawn_io(move || {
            for i in 0..urls.len() {
                let url = &urls[i];
                let mut req = HttpRequest::get(url);
                req.tab_id = Some(tab_id);
                req.cache_mode = cache_mode;
                req.caller_ext_id = caller_ext_id.clone();
                if let Ok(resp) = net::fetch(
                    &req,
                    &jar,
                    ext.as_deref(),
                    adblock,
                    Some(&initiator),
                    "font",
                    &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); waker.wake(); },
                ) {
                    if resp.status < 400 && !resp.body.is_empty() {
                        let fallback_urls = urls[i + 1..].to_vec();
                        let _ = tx.send(NetEvent::FontLoaded {
                            tab_id,
                            seq,
                            family,
                            weight,
                            italic,
                            unicode_range,
                            bytes: resp.body,
                            fallback_urls,
                        });
                        waker.wake();
                        return;
                    }
                }
            }
        });
    }

    fn queue_sheet_fonts(&mut self, seq: u64, sheet: &CssSheet) {
        let base_str = sheet.base_url.as_deref().unwrap_or(&self.url);
        let Some(base) = ParsedUrl::parse(base_str) else { return };
        for ff in &sheet.font_faces {
            let urls: Vec<String> = pick_font_urls(ff, &base)
                .into_iter()
                .filter(|u| self.csp_allows_url(CspDirective::FontSrc, u))
                .collect();
            if let Some(first) = urls.first() {
                let dedupe_key = format!("{}|{}|{}|{}|{first}", ff.family, ff.font_weight, ff.italic, ff.unicode_range.as_deref().unwrap_or(""));
                if self.requested_fonts.insert(dedupe_key) {
                    self.spawn_font_fetch(seq, ff.family.clone(), ff.font_weight, ff.italic, ff.unicode_range.clone(), urls);
                }
            }
        }
    }

    fn apply_adclean_sheet(&mut self) {
        let before = self.sheets.len();
        self.sheets.retain(|(owner, _)| !matches!(owner, Some((o, k)) if o == "__madify__" && k == "__adclean__"));
        let mut changed = self.sheets.len() != before;
        if ADBLOCK.get() {
            let host = ParsedUrl::parse(&self.url).map(|u| u.host).unwrap_or_default();
            let sheet = Rc::new(css::parse_css(&adclean_css(&host)));
            self.sheets.push((Some(("__madify__".into(), "__adclean__".into())), sheet));
            changed = true;
        }
        if changed {
            self.sheets_version = self.sheets_version.wrapping_add(1);
        }
    }

    fn queue_bg_image_urls(&mut self, seq: u64, urls: &[String]) {
        let scale = self.effective_scale();
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let base = ParsedUrl::parse(base_str);
        let mut blob_decoded = false;
        for raw in urls {
            if self.requested_images.len() >= MAX_DOC_IMAGES { break; }
            if raw.starts_with("blob:") {
                if !self.csp_allows_url(CspDirective::ImgSrc, raw) {
                    continue;
                }
                if self.requested_images.insert(raw.clone()) {
                    if let Some((bytes, mime)) = self.js.resolve_blob_url(raw) {
                        if let (Some(img), svg_s) = decode_web_image(&bytes, &mime, scale) {
                            self.register_decoded_img_with_svg_scale(raw, img, svg_s);
                            blob_decoded = true;
                        }
                    }
                }
                continue;
            }
            if let Some(resolved) = base.as_ref().and_then(|b| b.resolve(raw)) {
                if !self.csp_allows_url(CspDirective::ImgSrc, &resolved.raw) {
                    continue;
                }
                if self.requested_images.insert(raw.clone()) {
                    if resolved.raw.starts_with("blob:") {
                        if let Some((bytes, mime)) = self.js.resolve_blob_url(&resolved.raw) {
                            if let (Some(img), svg_s) = decode_web_image(&bytes, &mime, scale) {
                                self.register_decoded_img_with_svg_scale(raw, img, svg_s);
                                blob_decoded = true;
                            }
                        }
                    } else {
                        self.spawn_subresource(seq, resolved.raw, "image", raw.clone());
                    }
                }
            }
        }
        if blob_decoded {
            let mut lb = self.layout_bridge.borrow_mut();
            for (k, img) in &self.images {
                let (w, h) = img.size();
                let (lw, lh) = if let Some(&s) = self.svg_scales.get(k).filter(|&&s| s > 1.0) {
                    ((w.max(0) as f32 / s).round() as i32, (h.max(0) as f32 / s).round() as i32)
                } else {
                    (w.max(0), h.max(0))
                };
                lb.image_sizes.insert(k.clone(), (lw, lh));
                lb.image_bitmaps.insert(k.clone(), Rc::clone(img));
            }
            drop(lb);
            self.mark_dirty();
        }
    }

    fn matching_img_nodes(&self, raw_key: &str) -> Vec<NodeId> {
        let dpr = self.effective_scale();
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let base = ParsedUrl::parse(base_str);
        let key_resolved = base.as_ref().and_then(|b| b.resolve(raw_key)).map(|u| u.raw);
        let doc = self.doc.borrow();
        let mut matched = Vec::new();
        for id in doc.iter_elements(doc.root) {
            let Some(e) = doc.elem(id) else { continue };
            if e.tag != "img" { continue; }
            let eff = doc.effective_img_src_with_density(id, dpr).map(|(s, _)| s);
            let raw_attr = e.get_attr("src");
            let hit = eff.as_deref() == Some(raw_key)
                || raw_attr == Some(raw_key)
                || key_resolved.as_deref().is_some_and(|kr| {
                    eff.as_deref().and_then(|s| base.as_ref().and_then(|b| b.resolve(s)).map(|u| u.raw)).as_deref() == Some(kr)
                });
            if hit {
                matched.push(id);
            }
        }
        matched
    }

    fn register_decoded_img(&mut self, raw_key: &str, img: Image) -> Vec<NodeId> {
        self.register_decoded_img_with_svg_scale(raw_key, img, None)
    }

    fn register_decoded_img_with_svg_scale(&mut self, raw_key: &str, img: Image, svg_scale: Option<f32>) -> Vec<NodeId> {
        let rc_img = Rc::new(img);
        self.images.insert(raw_key.to_string(), rc_img.clone());
        self.img_version = self.img_version.wrapping_add(1);
        if let Some(s) = svg_scale {
            self.svg_scales.insert(raw_key.to_string(), s);
        }
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let base = ParsedUrl::parse(base_str);
        let resolved_key = base.as_ref().and_then(|b| b.resolve(raw_key)).map(|u| u.raw);
        if let Some(ref res) = resolved_key {
            if let Some(s) = svg_scale {
                self.svg_scales.entry(res.clone()).or_insert(s);
            }
            self.images.entry(res.clone()).or_insert_with(|| rc_img.clone());
        }
        let matched = self.matching_img_nodes(raw_key);
        let aliases: Vec<String> = {
            let doc = self.doc.borrow();
            let mut out = Vec::new();
            for &id in &matched {
                if let Some(s1) = doc.effective_img_src(id, 1.0) {
                    out.push(s1);
                }
                if let Some(raw_a) = doc.get_attr(id, "src").filter(|s| !s.is_empty()) {
                    out.push(raw_a.to_string());
                    if let Some(res) = base.as_ref().and_then(|b| b.resolve(raw_a)).map(|u| u.raw) {
                        out.push(res);
                    }
                }
            }
            out
        };
        for alias in &aliases {
            if let Some(s) = svg_scale {
                self.svg_scales.entry(alias.clone()).or_insert(s);
            }
            self.images.entry(alias.clone()).or_insert_with(|| rc_img.clone());
        }
        let (iw, ih) = rc_img.size();
        let (lw, lh) = if let Some(s) = svg_scale.filter(|&s| s > 1.0) {
            ((iw.max(0) as f32 / s).round() as i32, (ih.max(0) as f32 / s).round() as i32)
        } else {
            (iw.max(0), ih.max(0))
        };
        let mut lb = self.layout_bridge.borrow_mut();
        lb.image_sizes.insert(raw_key.to_string(), (lw, lh));
        lb.image_bitmaps.insert(raw_key.to_string(), Rc::clone(&rc_img));
        if let Some(ref res) = resolved_key {
            lb.image_sizes.entry(res.clone()).or_insert((lw, lh));
            lb.image_bitmaps.entry(res.clone()).or_insert_with(|| Rc::clone(&rc_img));
        }
        for alias in aliases {
            lb.image_sizes.entry(alias.clone()).or_insert((lw, lh));
            lb.image_bitmaps.entry(alias).or_insert_with(|| Rc::clone(&rc_img));
        }
        drop(lb);
        self.image_order.retain(|k| k != raw_key);
        self.image_order.push_back(raw_key.to_string());
        self.enforce_image_memory_cap(Rc::as_ptr(&rc_img) as usize);
        matched
    }

    fn enforce_image_memory_cap(&mut self, protect_ptr: usize) {
        let mut seen_ptrs: HashSet<usize> = HashSet::with_capacity(self.images.len());
        let mut total_bytes: usize = 0;
        for img in self.images.values() {
            let ptr = Rc::as_ptr(img) as usize;
            if seen_ptrs.insert(ptr) {
                let (w, h) = img.size();
                total_bytes = total_bytes.saturating_add(
                    (w.max(0) as usize)
                        .saturating_mul(h.max(0) as usize)
                        .saturating_mul(4),
                );
            }
        }
        if total_bytes <= MAX_PAGE_DECODED_IMAGE_BYTES {
            return;
        }
        let dpr = self.effective_scale();
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let base = ParsedUrl::parse(base_str);
        let mut active_srcs: HashSet<String> = {
            let doc = self.doc.borrow();
            let mut set = HashSet::new();
            for id in doc.iter_elements(doc.root) {
                let Some(e) = doc.elem(id) else { continue };
                if e.tag == "img" {
                    for cand in [
                        doc.effective_img_src_with_density(id, dpr).map(|(s, _)| s),
                        doc.effective_img_src_with_density(id, 1.0).map(|(s, _)| s),
                        e.get_attr("src").map(String::from),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if let Some(res) = base.as_ref().and_then(|b| b.resolve(&cand)).map(|u| u.raw) {
                            set.insert(res);
                        }
                        set.insert(cand);
                    }
                } else if e.tag == "video" {
                    if let Some(s) = e.get_attr("poster").filter(|s| !s.is_empty()) {
                        if let Some(res) = base.as_ref().and_then(|b| b.resolve(s)).map(|u| u.raw) {
                            set.insert(res);
                        }
                        set.insert(s.to_string());
                    }
                }
            }
            set
        };
        {
            let lb = self.layout_bridge.borrow();
            for style in lb
                .styles
                .iter()
                .chain(lb.pseudo_before.values())
                .chain(lb.pseudo_after.values())
            {
                if let BackgroundImage::Url(ref u) = style.background_image {
                    if !u.is_empty() {
                        if let Some(res) = base.as_ref().and_then(|b| b.resolve(u)).map(|r| r.raw) {
                            active_srcs.insert(res);
                        }
                        active_srcs.insert(u.clone());
                    }
                }
                if let Some(ref u) = style.mask_image {
                    if !u.is_empty() {
                        if let Some(res) = base.as_ref().and_then(|b| b.resolve(u)).map(|r| r.raw) {
                            active_srcs.insert(res);
                        }
                        active_srcs.insert(u.clone());
                    }
                }
            }
        }
        let mut referenced_ptrs: HashSet<usize> = HashSet::new();
        referenced_ptrs.insert(protect_ptr);
        for (k, img) in &self.images {
            if active_srcs.contains(k) {
                referenced_ptrs.insert(Rc::as_ptr(img) as usize);
            }
        }
        let mut evicted_any = false;
        let mut order_candidates: Vec<String> = self.image_order.iter().cloned().collect();
        for k in self.images.keys() {
            if !self.image_order.iter().any(|ok| ok == k) {
                order_candidates.push(k.clone());
            }
        }
        for key in order_candidates {
            if total_bytes <= MAX_PAGE_DECODED_IMAGE_BYTES {
                break;
            }
            let Some((ptr, img_bytes)) = self.images.get(&key).map(|img| {
                let (w, h) = img.size();
                (
                    Rc::as_ptr(img) as usize,
                    (w.max(0) as usize)
                        .saturating_mul(h.max(0) as usize)
                        .saturating_mul(4),
                )
            }) else {
                continue;
            };
            if referenced_ptrs.contains(&ptr) {
                continue;
            }
            let victim_keys: Vec<String> = self
                .images
                .iter()
                .filter_map(|(k, v)| ((Rc::as_ptr(v) as usize) == ptr).then(|| k.clone()))
                .collect();
            let mut lb = self.layout_bridge.borrow_mut();
            for vk in &victim_keys {
                self.images.remove(vk);
                self.svg_scales.remove(vk);
                self.requested_images.remove(vk);
                lb.image_bitmaps.remove(vk);
                lb.image_sizes.remove(vk);
            }
            drop(lb);
            total_bytes = total_bytes.saturating_sub(img_bytes);
            evicted_any = true;
        }
        self.image_order.retain(|k| self.images.contains_key(k));
        if evicted_any {
            self.img_version = self.img_version.wrapping_add(1);
        }
    }

    fn dispatch_subresource_ev(&mut self, tag: &str, attr: &str, url: &str, ev_name: &str) {
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let base = ParsedUrl::parse(base_str);
        let targets: Vec<NodeId> = {
            let doc = self.doc.borrow();
            let mut list = Vec::new();
            for id in doc.iter_elements(doc.root) {
                let Some(e) = doc.elem(id) else { continue };
                if e.tag != tag { continue; }
                if tag == "link" {
                    let rel = e.get_attr("rel").unwrap_or("").to_ascii_lowercase();
                    if !rel.split_whitespace().any(|t| t == "stylesheet") {
                        continue;
                    }
                }
                let Some(raw) = e.get_attr(attr).filter(|s| !s.is_empty()) else { continue };
                let resolved = base.as_ref().and_then(|b| b.resolve(raw)).map(|u| u.raw);
                if raw == url || resolved.as_deref() == Some(url) {
                    list.push(id);
                }
            }
            list
        };
        for nid in targets {
            self.js.dispatch_event(nid, ev_name);
        }
    }

    fn queue_doc_images(&mut self, seq: u64) {
        let dpr = self.effective_scale();
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let Some(base) = ParsedUrl::parse(base_str) else { return };
        let img_srcs: Vec<(String, String)> = {
            let doc = self.doc.borrow();
            let mut list = Vec::new();
            for id in doc.iter_elements(doc.root) {
                let Some(e) = doc.elem(id) else { continue };
                if e.tag == "img" {
                    if let Some((src, _)) = doc.effective_img_src_with_density(id, dpr).filter(|(s, _)| !s.is_empty()) {
                        if let Some(resolved) = base.resolve(&src) {
                            list.push((src, resolved.raw));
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
        let mut blob_events: Vec<(NodeId, &'static str)> = Vec::new();
        let mut blob_decoded = false;
        for (raw_src, full_url) in img_srcs {
            if self.requested_images.len() >= MAX_DOC_IMAGES { break; }
            if !self.csp_allows_url(CspDirective::ImgSrc, &full_url) {
                continue;
            }
            if self.requested_images.insert(raw_src.clone()) {
                if full_url.starts_with("blob:") {
                    let decoded = self
                        .js
                        .resolve_blob_url(&full_url)
                        .map(|(bytes, mime)| decode_web_image(&bytes, &mime, dpr));
                    if let Some((Some(img), svg_s)) = decoded {
                        let matched = self.register_decoded_img_with_svg_scale(&raw_src, img, svg_s);
                        blob_decoded = true;
                        for nid in matched { blob_events.push((nid, "load")); }
                    } else {
                        for nid in self.matching_img_nodes(&raw_src) { blob_events.push((nid, "error")); }
                    }
                } else {
                    self.spawn_subresource(seq, full_url, "image", raw_src);
                }
            }
        }
        if blob_decoded {
            let mut lb = self.layout_bridge.borrow_mut();
            for (k, img) in &self.images {
                let (w, h) = img.size();
                let (lw, lh) = if let Some(&s) = self.svg_scales.get(k).filter(|&&s| s > 1.0) {
                    ((w.max(0) as f32 / s).round() as i32, (h.max(0) as f32 / s).round() as i32)
                } else {
                    (w.max(0), h.max(0))
                };
                lb.image_sizes.insert(k.clone(), (lw, lh));
                lb.image_bitmaps.insert(k.clone(), Rc::clone(img));
            }
            drop(lb);
            self.mark_dirty();
        }
        if !blob_events.is_empty() {
            for (nid, ev) in blob_events {
                self.dispatch_event_all(nid, ev);
            }
        }
    }

    fn pump_scripts(&mut self) -> bool {
        let seq = self.nav_seq;
        while self.waiting_script.is_none() {
            let Some(next) = self.pending_scripts.pop_front() else {
                if !self.defer_scripts.is_empty() {
                    let deferred = std::mem::take(&mut self.defer_scripts);
                    for (u, n) in deferred {
                        self.pending_scripts.push_back(PendingScript::External(u, n, true));
                    }
                    continue;
                }
                return true;
            };
            match next {
                PendingScript::Inline(code) => {
                    let _ = self.js.eval(&code);
                }
                PendingScript::External(url, nonce, parser_inserted) => {
                    if !self.csp_allows_script_url(&url, nonce.as_deref(), parser_inserted) {
                        continue;
                    }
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
        self.pending_hash = Some(frag.to_string());
        if frag.is_empty() || frag.eq_ignore_ascii_case("top") {
            if self.scroll_y != 0.0 {
                self.scroll_y = 0.0;
                self.on_root_scroll_changed();
                self.mark_dirty();
            }
            return;
        }
        let target = {
            let d = self.doc.borrow();
            d.find_anchor(frag).or_else(|| {
                let dec = percent_decode(frag);
                (dec != frag).then(|| d.find_anchor(&dec)).flatten()
            })
        };
        let Some(nid) = target else { return };
        let rect_opt = self.layout_bridge.borrow().node_rects.get(&nid).copied();
        if let Some(r) = rect_opt {
            let scale = self.effective_scale();
            let vh = self.vh.max(1) as f32;
            let max_sy = (self.total_h - vh).max(0.0);
            self.scroll_y = (r.y * scale).clamp(0.0, max_sy);
            self.on_root_scroll_changed();
            self.mark_dirty();
        }
    }

    fn handle_hash_nav(&mut self, raw_url: &str, push_hist: bool, replace: bool) {
        let old_url = self.url.clone();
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
        if raw_url.contains('#') {
            self.scroll_to_hash(raw_url);
        } else if self.scroll_y != 0.0 {
            self.pending_hash = None;
            self.scroll_y = 0.0;
            self.on_root_scroll_changed();
            self.mark_dirty();
        }
        self.js.dispatch_hashchange(&old_url, raw_url);
        if self.tab_id != POP_ID && !self.private {
            broadcast_bg_event(
                &self.env,
                "webNavigation.onReferenceFragmentUpdated",
                vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0, "parentFrameId": -1, "timeStamp": now_epoch_ms() })],
            );
        }
        self.flush_js_all();
        if self.doc.borrow().mutation_ver != self.last_dom_ver {
            self.relayout();
        }
    }

    fn navigate_history_index(&mut self, next_idx: usize) {
        let Some((target_url, target_doc_seq)) = self.history.get(next_idx).cloned() else { return };
        if target_doc_seq == self.doc_seq && self.doc_seq != 0 {
            self.pending_hist_idx = None;
            self.hist_idx = next_idx;
            self.url = target_url.clone();
            let doc_start = self.history.iter().position(|(_, ds)| *ds == self.doc_seq).unwrap_or(0);
            let js_idx = next_idx.saturating_sub(doc_start);
            self.js.sync_history_state(js_idx, &target_url, true);
            post(Ev::Source(self.tab_id, target_url.clone(), false));
            post(Ev::Nav(self.tab_id, self.hist_idx > 0, self.hist_idx + 1 < self.history.len()));
            if target_url.contains('#') {
                self.scroll_to_hash(&target_url);
            } else {
                self.pending_hash = None;
                if self.scroll_y != 0.0 {
                    self.scroll_y = 0.0;
                    self.on_root_scroll_changed();
                    self.mark_dirty();
                }
            }
            if self.tab_id != POP_ID && !self.private {
                broadcast_bg_event(
                    &self.env,
                    "webNavigation.onHistoryStateUpdated",
                    vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0, "parentFrameId": -1, "timeStamp": now_epoch_ms() })],
                );
            }
            self.flush_js_all();
            if self.doc.borrow().mutation_ver != self.last_dom_ver {
                self.relayout();
            }
        } else {
            self.start_http_nav(&target_url, false, false);
            if self.pending_nav.is_some() {
                self.pending_hist_idx = Some(next_idx);
            }
        }
    }

    fn maybe_finish_document_ready(&mut self) {
        if self.ready_dispatched {
            return;
        }
        if !self.pending_scripts.is_empty()
            || self.waiting_script.is_some()
            || !self.defer_scripts.is_empty()
            || !self.modules.all_settled()
        {
            return;
        }
        self.ready_dispatched = true;
        self.set_ready_state_all("interactive");
        self.run_content_phase("document_end");
        self.flush_js_all();
        post(Ev::Dom(self.tab_id));
        self.dispatch_window_event_all("DOMContentLoaded");
        self.flush_js_all();
        if self.tab_id != POP_ID && !self.private {
            broadcast_bg_event(
                &self.env,
                "webNavigation.onDOMContentLoaded",
                vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0, "parentFrameId": -1, "timeStamp": now_epoch_ms() })],
            );
        }
        self.run_content_phase("document_idle");
        self.flush_js_all();
        self.set_ready_state_all("complete");
        self.dispatch_window_event_all("load");
        self.flush_js_all();
        if self.tab_id != POP_ID && !self.private {
            broadcast_bg_event(
                &self.env,
                "webNavigation.onCompleted",
                vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0, "parentFrameId": -1, "timeStamp": now_epoch_ms() })],
            );
        }
        self.start_autoplay_media();
    }

    fn navigate(&mut self, raw_url: &str, push_hist: bool) {
        self.navigate_opt(raw_url, push_hist, false);
    }

    fn navigate_opt(&mut self, raw_url: &str, push_hist: bool, replace: bool) {
        sync_adblock_flag();
        if raw_url.as_bytes().get(..11).is_some_and(|p| p.eq_ignore_ascii_case(b"javascript:")) {
            let code = percent_decode(&raw_url[11..]);
            let _ = self.js.eval(&code);
            self.flush_js_all();
            self.relayout();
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
        self.start_http_nav_mode(raw_url, push_hist, replace, CacheMode::Default);
    }

    fn start_http_nav(&mut self, raw_url: &str, push_hist: bool, replace: bool) {
        self.start_http_nav_mode(raw_url, push_hist, replace, CacheMode::Default);
    }

    fn start_http_nav_mode(&mut self, raw_url: &str, push_hist: bool, replace: bool, cache_mode: CacheMode) {
        sync_adblock_flag();
        self.nav_seq += 1;
        let seq = self.nav_seq;
        let referer = self.url.clone();
        self.pending_nav = Some((seq, raw_url.to_string(), push_hist, referer));
        self.pending_nav_is_post = false;
        self.subresource_cache_mode = if cache_mode == CacheMode::Bypass {
            CacheMode::Bypass
        } else {
            CacheMode::Default
        };
        self.pending_replace = replace;
        self.pending_hist_idx = None;
        post(Ev::Loading(self.tab_id));

        if let Some(cid) = crate::crx::download_id(raw_url, "") {
            self.pending_nav = None;
            self.pending_replace = false;
            post(Ev::InstallCrx(cid));
            post(Ev::Loaded(self.tab_id, true, 0));
            return;
        }
        if !raw_url.is_empty() {
            if let Ok(mut sites) = self.env.site_instances.try_borrow_mut() {
                let _ = sites.assign_tab(self.hwnd_key, raw_url);
            }
        }
        if !self.private {
            self.env.ext.clear_tab_dnr_state(self.tab_id);
        }
        if self.tab_id != POP_ID && !self.private {
            broadcast_bg_event(
                &self.env,
                "webNavigation.onBeforeNavigate",
                vec![json!({ "tabId": self.tab_id, "url": raw_url, "frameId": 0, "parentFrameId": -1, "timeStamp": now_epoch_ms() })],
            );
        }

        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = if self.private { None } else { Some(self.env.ext.clone()) };
        let tab_id = self.tab_id;
        let url_owned = raw_url.to_string();
        let caller_ext_id = caller_ext_from_url(&url_owned).or_else(|| caller_ext_from_url(&self.url));
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        let waker = self.env.net_waker();
        worker_pool::spawn_io(move || {
            let mut req = HttpRequest::get(&url_owned);
            req.tab_id = Some(tab_id);
            req.cache_mode = cache_mode;
            req.caller_ext_id = caller_ext_id;
            req.stop_if_attachment = true;
            let res = net::fetch(
                &req,
                &jar,
                ext.as_deref(),
                adblock,
                None,
                "main_frame",
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); waker.wake(); },
            );
            let preparsed = prepare_page_loaded_payload(&res);
            let _ = tx.send(NetEvent::PageLoaded {
                tab_id,
                seq,
                url: url_owned,
                result: res,
                preparsed,
            });
            waker.wake();
        });
    }

    fn run_content_phase(&mut self, phase: &str) {
        if self.private { return; }
        let matched = self.env.ext.scripts_for_url(&self.url, phase);
        for ms in matched {
            for c in ms.css {
                let sheet = Rc::new(css::parse_css_with_base(&c, Some(format!("chrome-extension://{}/", ms.ext_id))));
                self.queue_sheet_fonts(self.nav_seq, sheet.as_ref());
                self.sheets.push((Some((ms.ext_id.clone(), "__manifest__".into())), sheet));
                self.sheets_version = self.sheets_version.wrapping_add(1);
            }
            if ms.js.is_empty() { continue; }
            if ms.world.eq_ignore_ascii_case("MAIN") {
                for j in ms.js { let _ = self.js.eval(&j); }
            } else {
                let before = self.snapshot_style_nodes_if_csp();
                let w = self.get_or_create_ext_world(&ms.ext_id, &ms.world);
                for j in ms.js { let _ = w.eval(&j); }
                self.record_new_ext_styles(before);
            }
        }
    }

    fn spawn_module_fetch(&mut self, seq: u64, url: String) {
        if !self.csp_allows_script_url(&url, None, false) {
            self.modules.mark_failed(url);
            return;
        }
        if !self.modules.try_start_fetch(&url, MAX_PAGE_MODULES) {
            return;
        }
        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = if self.private { None } else { Some(self.env.ext.clone()) };
        let tab_id = self.tab_id;
        let initiator = self.url.clone();
        let caller_ext_id = caller_ext_from_url(&self.url);
        let cache_mode = self.subresource_cache_mode;
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        let waker = self.env.net_waker();
        worker_pool::spawn_io(move || {
            let mut req = HttpRequest::get(&url);
            req.tab_id = Some(tab_id);
            req.cache_mode = cache_mode;
            req.caller_ext_id = caller_ext_id;
            let res = net::fetch(
                &req,
                &jar,
                ext.as_deref(),
                adblock,
                Some(&initiator),
                "script",
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); waker.wake(); },
            )
            .map(|r| if r.status < 400 { Ok(r.text()) } else { Err(format!("HTTP {}", r.status)) })
            .unwrap_or_else(|e| Err(format!("net error {}", e.code)));
            let (code, imports) = match res {
                Ok(src) => {
                    let imps = extract_module_imports(&src).unwrap_or_default();
                    (Ok(src), imps)
                }
                Err(e) => (Err(e), Vec::new()),
            };
            let _ = tx.send(NetEvent::ModuleDepLoaded { tab_id, seq, url, code, imports });
            waker.wake();
        });
    }

    fn on_page_loaded(
        &mut self,
        seq: u64,
        req_url: String,
        result: Result<HttpResponse, net::NetErr>,
        preparsed: Option<PreparsedPage>,
    ) {
        sync_adblock_flag();
        if seq != self.nav_seq { return; }
        let pending = self.pending_nav.take();
        let was_post = std::mem::take(&mut self.pending_nav_is_post);
        let replace = std::mem::take(&mut self.pending_replace);
        let hist_target = self.pending_hist_idx.take();
        let transition = std::mem::replace(&mut self.pending_transition, "link");
        let (push_hist, prev_referer) = pending.map(|(_, _, ph, r)| (ph, r)).unwrap_or((false, self.url.clone()));
        let resp = match result {
            Ok(r) => {
                self.record_net_log(r.status, &r.final_url, r.body.len());
                r
            }
            Err(e) => {
                self.record_net_log(0, &req_url, 0);
                if self.tab_id != POP_ID && !self.private {
                    let err_name = match e.code {
                        ERR_DNS => "net::ERR_NAME_NOT_RESOLVED",
                        ERR_TIMEOUT => "net::ERR_TIMED_OUT",
                        ERR_TLS => "net::ERR_CERT_AUTHORITY_INVALID",
                        ERR_BLOCKED => "net::ERR_BLOCKED_BY_CLIENT",
                        _ => "net::ERR_FAILED",
                    };
                    broadcast_bg_event(
                        &self.env,
                        "webNavigation.onErrorOccurred",
                        vec![json!({ "tabId": self.tab_id, "url": req_url, "frameId": 0, "parentFrameId": -1, "timeStamp": now_epoch_ms(), "error": err_name })],
                    );
                }
                post(Ev::Loaded(self.tab_id, false, e.code));
                return;
            }
        };

        let ct_base = base_mime(&resp.content_type);
        let cd = resp.content_disposition.to_ascii_lowercase();
        let suggested = net::parse_cd_name(&resp.content_disposition);
        if let Some(cid) = crate::crx::download_id(&resp.final_url, suggested.as_deref().unwrap_or("")) {
            post(Ev::InstallCrx(cid));
            post(Ev::Loaded(self.tab_id, true, 0));
            return;
        }
        classify_and_post_media(self.tab_id, &resp, &prev_referer, &self.jar);
        if net::is_likely_download_response(resp.status, &resp.content_type, &resp.content_disposition, &resp.final_url) {
            if was_post && !resp.body.is_empty() {
                let op = DlOp::start_bytes(&resp.final_url, suggested.as_deref(), resp.body);
                post(Ev::Download(self.tab_id, 1));
                post(Ev::DlNew(self.tab_id, op));
            } else {
                let ref_opt = (!prev_referer.is_empty()).then_some(prev_referer);
                let ext_opt = if self.private { None } else { Some(self.env.ext.clone()) };
                start_download(self.tab_id, &resp.final_url, suggested.as_deref(), Some(self.jar.clone()), ref_opt, ext_opt);
            }
            post(Ev::Loaded(self.tab_id, true, 0));
            return;
        }

        cleanup_tab_ext_state(&self.env, self.tab_id);
        self.base_url_override = None;
        self.pending_hash = None;
        self.ready_dispatched = false;
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
        self.sb_drag = false;
        self.selection = None;
        self.layout_bridge.borrow_mut().selection_text.clear();
        self.focused = None;
        self.focused_caret = 0;
        self.focused_sel = None;
        self.focused_initial_val.clear();
        self.ime_preedit.clear();
        self.ime_composing = false;
        self.pending_context_menu = None;
        self.pending_select_menu = None;
        self.active = None;
        self.mouse_down_node = None;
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
        self.media_fetch_retried.clear();
        self.select_defaults.clear();
        self.meta_refresh = None;
        self.reader_overlay = None;
        self.last_title.clear();
        self.seen_scripts.clear();
        self.subframes.clear();
        self.requested_iframes.clear();
        self.focused_subframe = None;
        self.focused_subframe_sel_all = false;
        self.sync_tab_frames();
        self.favicon_queue.clear();
        self.loaded_css.clear();
        self.inline_sheet_cache.clear();
        self.last_style_sig = 0;
        self.csp = CspPolicySet::default();
        self.reset_page_transient_state();

        self.doc_seq = self.doc_seq.wrapping_add(1);
        self.url = resp.final_url.clone();
        self.sync_page_meta();
        if let Some(hi) = hist_target {
            if !self.history.is_empty() {
                self.hist_idx = hi.min(self.history.len() - 1);
                self.history[self.hist_idx] = (resp.final_url.clone(), self.doc_seq);
            } else {
                self.history.push((resp.final_url.clone(), self.doc_seq));
                self.hist_idx = 0;
            }
        } else if push_hist || self.history.is_empty() {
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
                vec![json!({ "tabId": self.tab_id, "url": self.url, "frameId": 0, "parentFrameId": -1, "timeStamp": now_epoch_ms(), "transitionType": transition, "transitionQualifiers": [] })],
            );
        }

        let is_attachment = cd.contains("attachment");
        let is_plain_text = matches!(
            ct_base.as_str(),
            "text/plain"
                | "application/json"
                | "text/javascript"
                | "application/javascript"
                | "application/x-javascript"
                | "text/css"
        ) || ct_base.ends_with("+json");
        let is_inline_img = !is_attachment && ct_base.starts_with("image/") && !ct_base.contains("svg");
        let is_inline_video = !is_attachment && ct_base.starts_with("video/");
        let is_inline_audio = !is_attachment && ct_base.starts_with("audio/");

        let mut predecoded_inline_img: Option<(String, Image)> = None;
        let doc = if let Some(pp) = preparsed {
            self.raw_html = pp.raw_html;
            *pp.doc
        } else {
            let parsed_html = if is_plain_text {
                let raw_src = resp.text();
                self.raw_html = raw_src.clone();
                let esc = html_escape(&raw_src);
                format!(
                    "<!doctype html><html><head><meta charset=\"utf-8\"><style>body{{margin:8px;font:13px/1.45 Consolas,monospace;white-space:pre-wrap;word-break:break-word}}</style></head><body><pre>{esc}</pre></body></html>"
                )
            } else if is_inline_img {
                self.raw_html.clear();
                if !resp.body.is_empty() {
                    if let Some(img) = Image::from_web_bytes(&resp.body, &resp.content_type) {
                        predecoded_inline_img = Some((resp.final_url.clone(), img));
                    }
                }
                let esc_url = html_escape(&resp.final_url);
                format!(
                    "<!doctype html><html><head><meta charset=\"utf-8\"><style>html,body{{margin:0;min-height:100%;background:#111;display:flex;align-items:center;justify-content:center}}img{{max-width:100%;max-height:100vh;object-fit:contain}}</style></head><body><img src=\"{esc_url}\"></body></html>"
                )
            } else if is_inline_video {
                self.raw_html.clear();
                let esc_url = html_escape(&resp.final_url);
                format!(
                    "<!doctype html><html><head><meta charset=\"utf-8\"><style>html,body{{margin:0;min-height:100%;background:#111;display:flex;align-items:center;justify-content:center}}video{{max-width:100%;max-height:100vh}}</style></head><body><video controls autoplay src=\"{esc_url}\"></video></body></html>"
                )
            } else if is_inline_audio {
                self.raw_html.clear();
                let esc_url = html_escape(&resp.final_url);
                format!(
                    "<!doctype html><html><head><meta charset=\"utf-8\"><style>html,body{{margin:0;min-height:100%;background:#111;display:flex;align-items:center;justify-content:center}}audio{{width:min(520px,90vw)}}</style></head><body><audio controls autoplay src=\"{esc_url}\"></audio></body></html>"
                )
            } else {
                let raw_src = resp.text();
                self.raw_html = raw_src.clone();
                raw_src
            };
            html::parse_html(&parsed_html)
        };
        for (k, v) in &resp.headers {
            if k.eq_ignore_ascii_case("content-security-policy") {
                self.csp.add_header(v, false);
            } else if k.eq_ignore_ascii_case("content-security-policy-report-only") {
                self.csp.add_header(v, true);
            }
        }
        for id in doc.iter_elements(doc.root) {
            let Some(e) = doc.elem(id) else { continue };
            if e.tag == "meta"
                && e.get_attr("http-equiv")
                    .is_some_and(|hv| hv.trim().eq_ignore_ascii_case("content-security-policy"))
            {
                if let Some(content) = e.get_attr("content").filter(|c| !c.trim().is_empty()) {
                    self.csp.add_meta(content);
                }
            }
        }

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
        if let Some((delay_ms, target_opt)) = doc.meta_refresh_ms() {
            let next_url = match target_opt {
                Some(ref raw_t) => eff_base.as_ref().and_then(|b| b.resolve(raw_t)).map(|u| u.raw).unwrap_or_else(|| raw_t.clone()),
                None => self.url.clone(),
            };
            self.meta_refresh = Some((
                Instant::now() + Duration::from_millis(delay_ms.min(3_600_000)),
                next_url,
                delay_ms == 0,
            ));
        }
        let ext_css = eff_base.as_ref().map(|b| doc.stylesheet_urls(b)).unwrap_or_default();
        let favs = eff_base.as_ref().map(|b| doc.favicon_urls(b)).unwrap_or_default();
        let scripts = eff_base.as_ref().map(|b| doc.scripts(b)).unwrap_or_default();
        let script_nonces = eff_base
            .as_ref()
            .map(|b| collect_script_nonces(&doc, b))
            .unwrap_or_default();
        self.seen_scripts = doc
            .iter_elements(doc.root)
            .into_iter()
            .filter(|&id| doc.elem(id).is_some_and(|e| e.tag == "script"))
            .collect();

        let doc_rc = Rc::new(RefCell::new(doc));
        self.doc = doc_rc.clone();
        self.compiled_style_index = None;
        self.layout_cache.clear();
        self.prev_match_state = dom::MatchState::default();
        self.images.clear();
        self.image_order.clear();
        self.svg_scales.clear();
        self.img_version = self.img_version.wrapping_add(1);
        self.requested_images.clear();
        self.requested_css.clear();
        self.autoplay_started.clear();
        self.fonts.clear_all();
        self.requested_fonts.clear();
        self.ext_worlds.clear();
        self.ext_style_nodes.clear();
        self.modules = ModuleGraph::default();
        {
            let doc_base = self.base_url_override.as_deref().unwrap_or(&self.url);
            collect_doc_import_maps(&self.doc.borrow(), Some(doc_base), &mut self.modules);
        }
        self.pending_scripts.clear();
        self.waiting_script = None;
        self.defer_scripts.clear();
        self.sheets.clear();
        self.sheets_version = self.sheets_version.wrapping_add(1);
        self.sync_dynamic_inline_styles();
        self.apply_adclean_sheet();
        self.update_sync_layout_snap();
        self.install_sync_layout_hook();

        if let Some((img_url, img)) = predecoded_inline_img {
            self.requested_images.insert(img_url.clone());
            self.register_decoded_img(&img_url, img);
        }

        let ext_id_opt = page_base.as_ref().filter(|b| b.scheme == "chrome-extension").map(|b| b.host.clone());
        let ext_for_js = if self.private { None } else { Some(self.env.ext.clone()) };
        let mut js = JsEngine::new_with_session(
            Some(doc_rc),
            &self.url,
            ext_for_js,
            ext_id_opt,
            Some(self.local_storage.clone()),
            Some(self.session_storage.clone()),
            false,
        );
        if !self.private && !self.burn {
            js.set_indexed_db(self.env.indexed_db.clone());
            js.set_cache_storage(self.env.cache_storage.clone());
        }
        configure_js(
            &mut js,
            self.jar.clone(),
            self.local_storage.clone(),
            Some(self.layout_bridge.clone()),
            Some(self.media_states.clone()),
            ADBLOCK.get(),
            Some(PAGE_JS_EXEC_BUDGET_MS),
        );
        js.set_shared_mutation_pump(true);
        js.set_caller_tab_id(Some(self.tab_id));
        js.set_opened_by_script(self.opened_by_script);
        js.set_ready_state("loading");
        self.ready_state = "loading";
        if ADBLOCK.get() {
            if let Some(code) = page_base.as_ref().and_then(|b| adclean_js(&b.host)) {
                let _ = js.eval(code);
            }
        }
        if !self.csp.is_empty() {
            js.set_csp(self.csp.clone());
        }
        self.js = js;

        self.run_content_phase("document_start");

        let mut mod_idx = 0usize;
        for (idx, tag) in scripts.into_iter().enumerate() {
            let nonce = script_nonces.get(idx).and_then(|n| n.as_deref());
            if tag.is_module {
                if let Some(remote_url) = tag.src {
                    if !self.csp_allows_script_url(&remote_url, nonce, true) {
                        continue;
                    }
                    self.modules.entries.push(remote_url.clone());
                    if !self.modules.has_url(&remote_url)
                        && !self.modules.failed.contains(&remote_url)
                        && self.modules.requested.insert(remote_url.clone())
                    {
                        self.spawn_module_fetch(seq, remote_url);
                    }
                } else {
                    if !self.csp.is_empty() && !self.csp.allows_inline_script(nonce, &tag.code) {
                        continue;
                    }
                    mod_idx += 1;
                    let mod_url = format!("{}#inline-module-{mod_idx}", self.url);
                    self.modules.entries.push(mod_url.clone());
                    let deps = self.modules.register_source(mod_url, tag.code);
                    for dep in deps { self.spawn_module_fetch(seq, dep); }
                }
            } else if let Some(remote_url) = tag.src {
                if !self.csp_allows_script_url(&remote_url, nonce, true) {
                    continue;
                }
                let nonce_owned = nonce.map(str::to_string);
                if tag.is_async {
                    self.spawn_subresource(seq, remote_url, "script", String::new());
                } else if tag.is_defer {
                    self.defer_scripts.push((remote_url, nonce_owned));
                } else {
                    self.pending_scripts.push_back(PendingScript::External(remote_url, nonce_owned, true));
                }
            } else {
                if !self.csp.is_empty() && !self.csp.allows_inline_script(nonce, &tag.code) {
                    continue;
                }
                self.pending_scripts.push_back(PendingScript::Inline(tag.code));
            }
        }
        let _ = self.pump_scripts();
        if self.modules.eval_ready_sliced(&mut self.js, Duration::from_millis(TICK_ENGINE_BUDGET_MS), 2) {
            self.env.wake_net();
        }
        self.flush_js_all();
        self.maybe_finish_document_ready();
        if is_chrome_web_store(&self.url) {
            scrub_chrome_web_store(&mut self.doc.borrow_mut());
        }
        self.emit_media_dom();

        let new_title = self.doc.borrow().title();
        if !new_title.is_empty() && new_title != self.last_title {
            self.last_title = new_title.clone();
            post(Ev::Title(self.tab_id, new_title));
        }

        self.sync_iframes(seq);
        self.relayout();
        let cur_url = self.url.clone();
        self.scroll_to_hash(&cur_url);
        post(Ev::Loaded(self.tab_id, true, 0));

        for css_url in ext_css.into_iter().take(MAX_PAGE_STYLESHEETS) {
            if self.csp_allows_url(CspDirective::StyleSrcElem, &css_url)
                && self.requested_css.insert(css_url.clone())
            {
                self.spawn_subresource(seq, css_url, "stylesheet", String::new());
            }
        }
        self.queue_doc_images(seq);
        if !self.raw_html.is_empty() {
            let mut scanner = html::PreloadScanner::new();
            let mut hints = scanner.feed(&self.raw_html);
            hints.extend(scanner.finish());
            let scan_base = scanner
                .base_href()
                .and_then(|bh| page_base.as_ref().and_then(|pb| pb.resolve(bh)))
                .or_else(|| eff_base.clone());
            if let Some(ref sb) = scan_base {
                for hint in hints {
                    if hint
                        .media
                        .as_deref()
                        .is_some_and(|m| m.trim().eq_ignore_ascii_case("print"))
                    {
                        continue;
                    }
                    let Some(resolved) = sb.resolve(&hint.url).map(|u| u.raw) else {
                        continue;
                    };
                    match hint.kind {
                        html::PreloadKind::Stylesheet => {
                            if self.csp_allows_url(CspDirective::StyleSrcElem, &resolved)
                                && self.requested_css.len() < MAX_PAGE_STYLESHEETS
                                && self.requested_css.insert(resolved.clone())
                            {
                                self.spawn_subresource(seq, resolved, "stylesheet", String::new());
                            }
                        }
                        html::PreloadKind::Preload => match hint.as_type.as_deref() {
                            Some(t) if t.eq_ignore_ascii_case("style") => {
                                if self.csp_allows_url(CspDirective::StyleSrcElem, &resolved)
                                    && self.requested_css.len() < MAX_PAGE_STYLESHEETS
                                    && self.requested_css.insert(resolved.clone())
                                {
                                    self.spawn_subresource(seq, resolved, "stylesheet", String::new());
                                }
                            }
                            Some(t) if t.eq_ignore_ascii_case("image") => {
                                if self.csp_allows_url(CspDirective::ImgSrc, &resolved)
                                    && self.requested_images.len() < MAX_DOC_IMAGES
                                    && self.requested_images.insert(resolved.clone())
                                {
                                    self.spawn_subresource(seq, resolved.clone(), "image", resolved);
                                }
                            }
                            _ => {}
                        },
                        html::PreloadKind::Image | html::PreloadKind::Script => {}
                    }
                }
            }
        }
        self.raw_html.clear();
        self.raw_html.shrink_to_fit();

        let mut seen_fav = HashSet::new();
        for f in favs {
            if seen_fav.insert(f.clone()) {
                self.favicon_queue.push_back(f);
            }
        }
        if let Some(ref pb) = page_base {
            if matches!(pb.scheme.as_str(), "http" | "https") {
                let fallback = format!("{}/favicon.ico", pb.origin());
                if seen_fav.insert(fallback.clone()) {
                    self.favicon_queue.push_back(fallback);
                }
            }
        }
        if let Some(fav_url) = self.favicon_queue.pop_front() {
            self.spawn_subresource(seq, fav_url, "favicon", String::new());
        }
    }

    fn spawn_subresource(&self, seq: u64, url: String, kind: &'static str, orig_key: String) {
        sync_adblock_flag();
        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = if self.private { None } else { Some(self.env.ext.clone()) };
        let tab_id = self.tab_id;
        let initiator = self.url.clone();
        let caller_ext_id = caller_ext_from_url(&self.url);
        let cache_mode = self.subresource_cache_mode;
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        let net_kind = if kind == "favicon" { "image" } else { kind };
        let waker = self.env.net_waker();
        worker_pool::spawn_io(move || {
            let mut req = HttpRequest::get(&url);
            req.tab_id = Some(tab_id);
            req.cache_mode = cache_mode;
            req.caller_ext_id = caller_ext_id;
            let res = net::fetch(
                &req,
                &jar,
                ext.as_deref(),
                adblock,
                Some(&initiator),
                net_kind,
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); waker.wake(); },
            );
            let Ok(resp) = res else {
                let fail_ev = match kind {
                    "script" => Some(NetEvent::ScriptLoaded { tab_id, seq, url, code: String::new(), is_module: false, ok: false }),
                    "image" => Some(NetEvent::ImgLoaded {
                        tab_id,
                        seq,
                        src: orig_key,
                        ct: String::new(),
                        decoded: None,
                        bytes: Vec::new(),
                        byte_len: 0,
                        ok: false,
                    }),
                    "stylesheet" => Some(NetEvent::CssLoaded {
                        tab_id,
                        seq,
                        req_url: url.clone(),
                        base_url: url,
                        sheet: None,
                        byte_len: 0,
                        ok: false,
                    }),
                    "favicon" => Some(NetEvent::FaviconLoaded { tab_id, seq, url, bytes: Vec::new(), ct: String::new() }),
                    _ => None,
                };
                if let Some(ev) = fail_ev {
                    let _ = tx.send(ev);
                    waker.wake();
                }
                return;
            };
            if resp.status >= 400 {
                let fail_ev = match kind {
                    "script" => Some(NetEvent::ScriptLoaded { tab_id, seq, url, code: String::new(), is_module: false, ok: false }),
                    "image" => Some(NetEvent::ImgLoaded {
                        tab_id,
                        seq,
                        src: orig_key,
                        ct: String::new(),
                        decoded: None,
                        bytes: Vec::new(),
                        byte_len: 0,
                        ok: false,
                    }),
                    "stylesheet" => Some(NetEvent::CssLoaded {
                        tab_id,
                        seq,
                        req_url: url.clone(),
                        base_url: resp.final_url,
                        sheet: None,
                        byte_len: 0,
                        ok: false,
                    }),
                    "favicon" => Some(NetEvent::FaviconLoaded { tab_id, seq, url: resp.final_url, bytes: Vec::new(), ct: String::new() }),
                    _ => None,
                };
                if let Some(ev) = fail_ev {
                    let _ = tx.send(ev);
                    waker.wake();
                }
                return;
            }
            let ct = resp.content_type.to_ascii_lowercase();
            if ct.starts_with("video/") || ct.starts_with("audio/") || ct.contains("mpegurl") {
                let _ = tx.send(NetEvent::SubresourceMedia { tab_id, seq, resp });
                waker.wake();
                return;
            }
            let ev = match kind {
                "stylesheet" => {
                    let u = resp.final_url.clone();
                    let css_text = resp.text();
                    let byte_len = css_text.len();
                    let parsed_sheet = css::parse_css_with_base(&css_text, Some(u.clone()));
                    NetEvent::CssLoaded {
                        tab_id,
                        seq,
                        req_url: url,
                        base_url: u,
                        sheet: Some(Box::new(parsed_sheet)),
                        byte_len,
                        ok: true,
                    }
                }
                "image" => {
                    let byte_len = resp.body.len();
                    let decoded = decode_web_bytes_bg(&resp.body);
                    let bytes = if decoded.is_some() { Vec::new() } else { resp.body };
                    NetEvent::ImgLoaded {
                        tab_id,
                        seq,
                        src: orig_key,
                        ct,
                        decoded,
                        bytes,
                        byte_len,
                        ok: true,
                    }
                }
                "script" => NetEvent::ScriptLoaded { tab_id, seq, url, code: resp.text(), is_module: false, ok: true },
                "favicon" => NetEvent::FaviconLoaded { tab_id, seq, url: resp.final_url, bytes: resp.body, ct },
                _ => return,
            };
            let _ = tx.send(ev);
            waker.wake();
        });
    }

    fn submit_form(&mut self, form: NodeId, btn: Option<NodeId>) {
        sync_adblock_flag();
        let prevented = self.dispatch_event_all(form, "submit");
        if prevented {
            self.flush_js_all();
            self.relayout();
            return;
        }
        let (method, action, enctype) = {
            let d = self.doc.borrow();
            let m = btn
                .and_then(|b| d.get_attr(b, "formmethod").filter(|s| !s.is_empty()))
                .or_else(|| d.get_attr(form, "method"))
                .unwrap_or("get")
                .trim()
                .to_ascii_uppercase();
            let a = btn
                .and_then(|b| d.get_attr(b, "formaction").filter(|s| !s.is_empty()))
                .or_else(|| d.get_attr(form, "action"))
                .unwrap_or("")
                .to_string();
            let enc = btn
                .and_then(|b| d.get_attr(b, "formenctype").filter(|s| !s.is_empty()))
                .or_else(|| d.get_attr(form, "enctype"))
                .unwrap_or("application/x-www-form-urlencoded")
                .trim()
                .to_ascii_lowercase();
            (m, a, enc)
        };
        let fields = self.doc.borrow().collect_form_data(form, btn);
        let base_str = self.base_url_override.as_deref().unwrap_or(&self.url);
        let Some(base) = ParsedUrl::parse(base_str) else { return };
        let target = if action.is_empty() { base } else { let Some(r) = base.resolve(&action) else { return }; r };
        if method == "POST" {
            self.nav_seq += 1;
            let seq = self.nav_seq;
            let referer = self.url.clone();
            self.pending_nav = Some((seq, target.raw.clone(), true, referer.clone()));
            self.pending_nav_is_post = true;
            self.subresource_cache_mode = CacheMode::Default;
            self.pending_replace = false;
            self.pending_hist_idx = None;
            post(Ev::Loading(self.tab_id));
            if !self.private {
                self.env.ext.clear_tab_dnr_state(self.tab_id);
            }
            if self.tab_id != POP_ID && !self.private {
                broadcast_bg_event(
                    &self.env,
                    "webNavigation.onBeforeNavigate",
                    vec![json!({ "tabId": self.tab_id, "url": target.raw, "frameId": 0, "parentFrameId": -1, "timeStamp": now_epoch_ms() })],
                );
            }
            let (content_type, body_bytes) = if enctype == "multipart/form-data" {
                let h = fnv1a_bytes(&[target.raw.as_bytes(), &seq.to_le_bytes()]);
                let boundary = format!("----MadifyFormBoundary{h:016x}");
                let mut body = Vec::new();
                let d = self.doc.borrow();
                for id in d.iter_elements(d.root) {
                    let Some(e) = d.elem(id) else { continue };
                    if !matches!(e.tag.as_str(), "input" | "textarea" | "select" | "button") {
                        continue;
                    }
                    if d.form_owner(id) != Some(form) || d.is_control_disabled(id) {
                        continue;
                    }
                    let Some(name) = e.get_attr("name").filter(|n| !n.is_empty()) else { continue };
                    let safe_k = name.replace(['\r', '\n', '"'], "");
                    if e.tag == "input"
                        && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("file"))
                    {
                        let files = d.get_file_input(id);
                        if files.is_empty() {
                            body.extend_from_slice(
                                format!(
                                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{safe_k}\"; filename=\"\"\r\nContent-Type: application/octet-stream\r\n\r\n\r\n"
                                )
                                .as_bytes(),
                            );
                        } else {
                            for f in files {
                                let safe_fn = f.name.replace(['\r', '\n', '"'], "");
                                let mime = if f.mime.is_empty() {
                                    "application/octet-stream"
                                } else {
                                    f.mime.as_str()
                                };
                                body.extend_from_slice(
                                    format!(
                                        "--{boundary}\r\nContent-Disposition: form-data; name=\"{safe_k}\"; filename=\"{safe_fn}\"\r\nContent-Type: {mime}\r\n\r\n"
                                    )
                                    .as_bytes(),
                                );
                                body.extend_from_slice(&f.bytes);
                                body.extend_from_slice(b"\r\n");
                            }
                        }
                        continue;
                    }
                    let val_opt = match e.tag.as_str() {
                        "input" => {
                            let kind = e.get_attr("type").unwrap_or("text").to_ascii_lowercase();
                            match kind.as_str() {
                                "checkbox" | "radio" => e.checked.then(|| {
                                    if e.value.is_empty() {
                                        "on".to_string()
                                    } else {
                                        e.value.clone()
                                    }
                                }),
                                "submit" | "button" | "reset" | "image" => {
                                    (btn == Some(id)).then(|| e.value.clone())
                                }
                                _ => Some(e.value.clone()),
                            }
                        }
                        "textarea" => Some(e.value.clone()),
                        "button" => (btn == Some(id)).then(|| e.value.clone()),
                        "select" => d.selected_option_node(id).and_then(|oid| {
                            (!d.is_control_disabled(oid)).then(|| {
                                d.get_attr(oid, "value")
                                    .map(String::from)
                                    .unwrap_or_else(|| d.text_content(oid).trim().to_string())
                            })
                        }),
                        _ => None,
                    };
                    if let Some(v) = val_opt {
                        body.extend_from_slice(
                            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{safe_k}\"\r\n\r\n{v}\r\n").as_bytes(),
                        );
                    }
                }
                body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                (format!("multipart/form-data; boundary={boundary}"), body)
            } else if enctype == "text/plain" {
                let body = fields
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("\r\n")
                    .into_bytes();
                ("text/plain".to_string(), body)
            } else {
                let encoded = fields
                    .iter()
                    .map(|(k, v)| format!("{}={}", encode_form_component(k), encode_form_component(v)))
                    .collect::<Vec<_>>()
                    .join("&");
                ("application/x-www-form-urlencoded".to_string(), encoded.into_bytes())
            };
            let tx = self.env.net_tx.clone();
            let jar = self.jar.clone();
            let ext = if self.private { None } else { Some(self.env.ext.clone()) };
            let tab_id = self.tab_id;
            let url_owned = target.raw;
            let caller_ext_id = caller_ext_from_url(&url_owned).or_else(|| caller_ext_from_url(&self.url));
            let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
            let waker = self.env.net_waker();
            worker_pool::spawn_io(move || {
                let req = HttpRequest {
                    method: "POST".into(),
                    url: url_owned.clone(),
                    body: Some(body_bytes),
                    headers: vec![("Content-Type".into(), content_type)],
                    redirect: net::RedirectMode::Follow,
                    credentials: net::CredentialsMode::Include,
                    tab_id: Some(tab_id),
                    cache_mode: CacheMode::Default,
                    caller_ext_id,
                    stop_if_attachment: false,
                };
                let ref_opt = (!referer.is_empty()).then_some(referer.as_str());
                let res = net::fetch(&req, &jar, ext.as_deref(), adblock, ref_opt, "main_frame", &|| {
                    GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed);
                    waker.wake();
                });
                let preparsed = prepare_page_loaded_payload(&res);
                let _ = tx.send(NetEvent::PageLoaded {
                    tab_id,
                    seq,
                    url: url_owned,
                    result: res,
                    preparsed,
                });
                waker.wake();
            });
        } else {
            let encoded = fields
                .iter()
                .map(|(k, v)| format!("{}={}", encode_form_component(k), encode_form_component(v)))
                .collect::<Vec<_>>()
                .join("&");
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

fn push_css_with_imports(
    url: &str,
    loaded: &HashMap<String, Rc<CssSheet>>,
    visited: &mut HashSet<String>,
    out: &mut Vec<(Option<(String, String)>, Rc<CssSheet>)>,
) {
    if !visited.insert(url.to_string()) {
        return;
    }
    let Some(sheet) = loaded.get(url) else { return };
    if !sheet.imports.is_empty() {
        let base_str = sheet.base_url.as_deref().unwrap_or(url);
        if let Some(base) = ParsedUrl::parse(base_str) {
            for imp in &sheet.imports {
                if let Some(res) = base.resolve(imp) {
                    push_css_with_imports(&res.raw, loaded, visited, out);
                }
            }
        }
    }
    out.push((Some(("__page__".into(), "__link__".into())), Rc::clone(sheet)));
}

fn pick_font_urls(ff: &FontFaceRule, base: &ParsedUrl) -> Vec<String> {
    let mut scored: Vec<(u8, usize, String)> = Vec::new();
    for (idx, (raw, fmt)) in ff.src_urls.iter().enumerate() {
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
            scored.push((score, idx, resolved.raw));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, _, u) in scored {
        if seen.insert(u.clone()) {
            out.push(u);
        }
    }
    out
}

struct EngineOutputs {
    cmds: Vec<HostCmd>,
    fetches: Vec<crate::web::js::PendingFetch>,
    msgs: Vec<OutExtMsg>,
    dyn_imps: Vec<(String, Option<String>, PromiseHandle)>,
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
    exec_budget_ms: Option<u64>,
) {
    eng.set_cookie_jar(jar);
    eng.set_local_storage(ls);
    if let Some(b) = lb { eng.set_layout_bridge(b); }
    if let Some(m) = media_states { eng.set_media_states(m); }
    if let Some(ms) = exec_budget_ms { eng.set_exec_budget_ms(ms); }
    eng.ctx.adblock = adblock;
}

fn collect_node_rects(b: &LayoutBox, inv_scale: f32, out: &mut HashMap<NodeId, RectF>) {
    if b.node.0 != usize::MAX {
        out.entry(b.node).or_insert(RectF {
            x: b.rect.x * inv_scale,
            y: b.rect.y * inv_scale,
            w: b.rect.w * inv_scale,
            h: b.rect.h * inv_scale,
        });
    }
    for c in &b.children {
        collect_node_rects(c, inv_scale, out);
    }
}

fn collect_box_scrolls(b: &LayoutBox, inv_scale: f32, out: &mut HashMap<NodeId, (f32, f32)>) {
    if b.node.0 != usize::MAX && (b.scroll_x != 0.0 || b.scroll_y != 0.0) {
        out.entry(b.node)
            .or_insert((b.scroll_x * inv_scale, b.scroll_y * inv_scale));
    }
    for c in &b.children {
        collect_box_scrolls(c, inv_scale, out);
    }
}

fn collect_screen_rects(
    b: &LayoutBox,
    sx: f32,
    sy: f32,
    sticky_off: f32,
    has_tf_cb: bool,
    inv_scale: f32,
    out: &mut HashMap<NodeId, (f32, f32, f32, f32)>,
) {
    let (eff_sx, eff_sy, next_sticky) = if b.style.position == css::Position::Fixed && !has_tf_cb {
        (0.0, 0.0, 0.0)
    } else {
        (sx, sy, sticky_off + sticky_delta(b, sy))
    };
    if b.node.0 != usize::MAX {
        out.entry(b.node).or_insert((
            (b.rect.x - eff_sx) * inv_scale,
            (b.rect.y - eff_sy + next_sticky) * inv_scale,
            b.rect.w * inv_scale,
            b.rect.h * inv_scale,
        ));
    }
    let next_tf_cb = has_tf_cb || !b.style.transform.is_empty();
    let child_sx = eff_sx + b.scroll_x;
    let child_sy = eff_sy + b.scroll_y;
    for c in &b.children {
        collect_screen_rects(c, child_sx, child_sy, next_sticky, next_tf_cb, inv_scale, out);
    }
}

fn collect_video_screen_rects(
    b: &LayoutBox,
    sx: f32,
    sy: f32,
    sticky_off: f32,
    has_tf_cb: bool,
    out: &mut Vec<(NodeId, RectF)>,
) {
    let (eff_sx, eff_sy, next_sticky) = if b.style.position == css::Position::Fixed && !has_tf_cb {
        (0.0, 0.0, 0.0)
    } else {
        (sx, sy, sticky_off + sticky_delta(b, sy))
    };
    if let BoxKind::Video { node, .. } = &b.kind {
        out.push((
            *node,
            RectF {
                x: b.rect.x - eff_sx,
                y: b.rect.y - eff_sy + next_sticky,
                w: b.rect.w,
                h: b.rect.h,
            },
        ));
    }
    let next_tf_cb = has_tf_cb || !b.style.transform.is_empty();
    let child_sx = eff_sx + b.scroll_x;
    let child_sy = eff_sy + b.scroll_y;
    for c in &b.children {
        collect_video_screen_rects(c, child_sx, child_sy, next_sticky, next_tf_cb, out);
    }
}

fn collect_iframe_boxes(b: &LayoutBox, out: &mut Vec<(NodeId, i32, i32)>) {
    if let BoxKind::Iframe { node } = &b.kind {
        let bw = &b.style.border_width;
        let pad = &b.style.padding;
        let cw = (b.rect.w - bw.left - bw.right - pad.left - pad.right).round() as i32;
        let ch = (b.rect.h - bw.top - bw.bottom - pad.top - pad.bottom).round() as i32;
        if cw > 0 && ch > 0 {
            out.push((*node, cw, ch));
        }
    }
    for c in &b.children {
        collect_iframe_boxes(c, out);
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

#[allow(clippy::too_many_arguments)]
fn dispatch_ws_cmds(
    env: &EnvCore,
    jar: &Arc<CookieJar>,
    ext: Option<Arc<ExtRuntime>>,
    tab_id: Option<u64>,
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
                let waker = env.net_waker();
                let sender = net::spawn_websocket_with_ext(
                    &url,
                    &protocols,
                    origin.as_deref(),
                    cookie.as_deref(),
                    Box::new(move |ev| {
                        let _ = tx_net.send(NetEvent::WsEvent { target: target_c.clone(), seq, ws_id, ev });
                        waker.wake();
                    }),
                    ext.clone(),
                    tab_id,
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

fn dispatch_bg_ws_cmds(env: &EnvCore, ext_id: &str, cmds: Vec<OutWsCmd>) {
    if cmds.is_empty() { return; }
    let mut map = env.bg_ws_txs.borrow_mut();
    for cmd in cmds {
        match cmd {
            OutWsCmd::Connect { ws_id, url, protocols, origin } => {
                let cookie = ParsedUrl::parse(&url).map(|u| env.jar.header_for(&u)).filter(|s| !s.is_empty());
                let tx_net = env.net_tx.clone();
                let eid = ext_id.to_string();
                let waker = env.net_waker();
                let sender = net::spawn_websocket_with_ext(
                    &url,
                    &protocols,
                    origin.as_deref(),
                    cookie.as_deref(),
                    Box::new(move |ev| {
                        let _ = tx_net.send(NetEvent::WsEvent { target: JsTarget::Background(eid.clone()), seq: 0, ws_id, ev });
                        waker.wake();
                    }),
                    Some(env.ext.clone()),
                    None,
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

fn dispatch_offscreen_ws_cmds(env: &EnvCore, ext_id: &str, cmds: Vec<OutWsCmd>) {
    if cmds.is_empty() { return; }
    let mut map = env.offscreen_ws_txs.borrow_mut();
    for cmd in cmds {
        match cmd {
            OutWsCmd::Connect { ws_id, url, protocols, origin } => {
                let cookie = ParsedUrl::parse(&url).map(|u| env.jar.header_for(&u)).filter(|s| !s.is_empty());
                let tx_net = env.net_tx.clone();
                let eid = ext_id.to_string();
                let waker = env.net_waker();
                let sender = net::spawn_websocket_with_ext(
                    &url,
                    &protocols,
                    origin.as_deref(),
                    cookie.as_deref(),
                    Box::new(move |ev| {
                        let _ = tx_net.send(NetEvent::WsEvent { target: JsTarget::Offscreen(eid.clone()), seq: 0, ws_id, ev });
                        waker.wake();
                    }),
                    Some(env.ext.clone()),
                    None,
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
    env: &EnvCore,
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
    let waker = env.net_waker();
    worker_pool::spawn_io(move || {
        if adblock
            && ParsedUrl::parse(&init).is_some_and(|u| is_spotify_host(&u.host))
            && is_spotify_ad_url(&req.url)
        {
            GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed);
            waker.wake();
            let _ = tx.send(NetEvent::JsFetchDone {
                target,
                seq,
                fetch_id: req.fetch_id,
                result: Err(net::NetErr { code: ERR_BLOCKED }),
            });
            waker.wake();
            return;
        }
        let caller_ext_id = match &target {
            JsTarget::Background(eid) | JsTarget::Offscreen(eid) => Some(eid.clone()),
            JsTarget::ContentScript(_, (eid, _)) | JsTarget::SubFrameWorld(_, _, (eid, _)) => Some(eid.clone()),
            JsTarget::Page(_) | JsTarget::SubFrame(_, _) => caller_ext_from_url(&init),
        };
        let tab_id_opt = match &target {
            JsTarget::Page(tid)
            | JsTarget::ContentScript(tid, _)
            | JsTarget::SubFrame(tid, _)
            | JsTarget::SubFrameWorld(tid, _, _) => Some(*tid),
            JsTarget::Background(_) | JsTarget::Offscreen(_) => None,
        };
        let fetch_mode = if ParsedUrl::parse(&init).is_some_and(|u| u.scheme == "chrome-extension") {
            RequestMode::Navigate
        } else {
            req.mode
        };
        let hreq = HttpRequest {
            method: req.method,
            url: req.url,
            body: req.body,
            headers: req.headers,
            redirect: req.redirect,
            credentials: req.credentials,
            tab_id: tab_id_opt,
            cache_mode: CacheMode::Default,
            caller_ext_id,
            stop_if_attachment: false,
        };
        let result = net::fetch_with_mode(&hreq, fetch_mode, &jar_c, ext.as_deref(), adblock, Some(&init), "xmlhttprequest", &|| {
            GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed);
            waker.wake();
        });
        let _ = tx.send(NetEvent::JsFetchDone { target, seq, fetch_id: req.fetch_id, result });
        waker.wake();
    });
}

fn publish_blob_from_env(env: &EnvCore, url: &str) {
    let trimmed = url.trim_start();
    if !trimmed.as_bytes().get(..5).is_some_and(|p| p.eq_ignore_ascii_case(b"blob:")) {
        return;
    }
    if engine_bridge::get_shared_blob(trimmed).is_some() {
        return;
    }
    let from_bg = env
        .bg_engines
        .try_borrow()
        .ok()
        .and_then(|bm| bm.values().find_map(|bg| bg.resolve_blob_url(trimmed)));
    let from_off = from_bg.or_else(|| {
        env.offscreen_engines
            .try_borrow()
            .ok()
            .and_then(|om| om.values().find_map(|eng| eng.resolve_blob_url(trimmed)))
    });
    if let Some((bytes, mime)) = from_off {
        engine_bridge::set_shared_blob(trimmed.to_string(), bytes, mime);
        return;
    }
    PAGES.with(|map| {
        for p in map.borrow().values() {
            if let Ok(mut st) = p.try_borrow_mut() {
                st.publish_blob_if_present(trimmed);
                if engine_bridge::get_shared_blob(trimmed).is_some() {
                    break;
                }
            }
        }
    });
}

fn flush_bg_outputs(env: &EnvCore, eid: &str, out: EngineOutputs) {
    let bg_url = env
        .bg_engines
        .try_borrow()
        .ok()
        .and_then(|bm| bm.get(eid).map(|bg| bg.ctx.page_url.clone()))
        .unwrap_or_else(|| format!("chrome-extension://{eid}/"));
    register_host_rpc_waiters(env, &JsTarget::Background(eid.to_string()), &out.cmds);
    for cmd in out.cmds {
        if let HostCmd::Download { ref url, .. } = cmd {
            publish_blob_from_env(env, url);
        }
        post_cross(CrossEv::ExtRpc(cmd));
    }
    for req in out.fetches {
        spawn_js_fetch(
            env,
            &env.jar,
            true,
            JsTarget::Background(eid.to_string()),
            0,
            &bg_url,
            req,
        );
    }
    dispatch_bg_ws_cmds(env, eid, out.ws_cmds);
    if !out.dyn_imps.is_empty() {
        let mut follow_out = None;
        if let (Ok(mut bm), Ok(mut mm)) = (env.bg_engines.try_borrow_mut(), env.bg_modules.try_borrow_mut()) {
            if let Some(bg) = bm.get_mut(eid) {
                let mg = mm.entry(eid.to_string()).or_default();
                for (spec, referrer_url, prom) in out.dyn_imps {
                    let base_str = referrer_url
                        .as_deref()
                        .filter(|u| !u.is_empty())
                        .unwrap_or(&bg_url);
                    let resolved = mg
                        .resolve_specifier(&spec, base_str)
                        .or_else(|| ParsedUrl::parse(base_str).and_then(|b| b.resolve(&spec)).map(|u| u.raw))
                        .unwrap_or(spec);
                    mg.dyn_waiters.entry(resolved.clone()).or_default().push(prom);
                    if !mg.has_url(&resolved) && !mg.failed.contains(&resolved) && mg.requested.insert(resolved.clone()) {
                        let mut queue = vec![resolved];
                        while let Some(dep_url) = queue.pop() {
                            let loaded = ParsedUrl::parse(&dep_url)
                                .filter(|u| u.scheme == "chrome-extension")
                                .and_then(|p| {
                                    let rel = percent_decode(p.path.trim_start_matches('/'));
                                    env.ext.read_file(&p.host, &rel)
                                })
                                .and_then(|(bytes, _)| String::from_utf8(bytes).ok());
                            if let Some(code) = loaded {
                                queue.extend(mg.register_source(dep_url, code));
                            } else {
                                mg.failed.insert(dep_url);
                            }
                        }
                    }
                }
                mg.eval_ready(bg);
                follow_out = Some(drain_engine_outputs(bg));
            }
        }
        if let Some(o) = follow_out {
            if !o.cmds.is_empty() || !o.fetches.is_empty() || !o.msgs.is_empty() || !o.ws_cmds.is_empty() || !o.dyn_imps.is_empty() {
                flush_bg_outputs(env, eid, o);
            }
        }
    }
    if !out.msgs.is_empty() {
        route_ext_messages(env, out.msgs, None, Some(&bg_url), None, None, None, None);
    }
}

fn is_mv3_sw_ext(env: &EnvCore, ext_id: &str) -> bool {
    let Some(meta) = env.ext.meta(ext_id) else {
        return false;
    };
    let mv = meta
        .manifest
        .get("manifest_version")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if mv < 3 {
        return false;
    }
    meta.manifest
        .get("background")
        .and_then(|b| b.get("service_worker"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn sync_sw_bg_ports(env: &EnvCore, ext_id: &str, live_ports: usize) {
    let Ok(mut sw_hib) = env.sw_hibernation.try_borrow_mut() else {
        return;
    };
    let Some(mut tracked) = sw_hib.state(ext_id).map(|s| s.active_ports) else {
        return;
    };
    while tracked < live_ports {
        sw_hib.inc_ports(ext_id);
        tracked += 1;
    }
    while tracked > live_ports {
        sw_hib.dec_ports(ext_id);
        tracked -= 1;
    }
}

fn ensure_bg_awake(env: &EnvCore, ext_id: &str) -> bool {
    let already_live = env
        .bg_engines
        .try_borrow()
        .is_ok_and(|bm| bm.contains_key(ext_id));
    if already_live {
        if let Ok(mut sw_hib) = env.sw_hibernation.try_borrow_mut() {
            if sw_hib.state(ext_id).is_some() {
                sw_hib.touch(ext_id, Instant::now());
            }
        }
        return true;
    }
    let was_hibernated = env
        .sw_hibernation
        .try_borrow_mut()
        .is_ok_and(|mut sw_hib| {
            if sw_hib.is_hibernated(ext_id) {
                sw_hib.touch(ext_id, Instant::now())
            } else {
                false
            }
        });
    if !was_hibernated {
        return false;
    }
    let Some(spec) = env.ext.bg_load_spec(ext_id) else {
        if let Ok(mut sw_hib) = env.sw_hibernation.try_borrow_mut() {
            sw_hib.unregister(ext_id);
        }
        return false;
    };
    let (eng, mg_opt, boot_out) = start_bg_worker(env, ext_id, spec, None);
    let boot_ports = eng.ctx.ext_ports.len();
    if let Some(mg) = mg_opt {
        if let Ok(mut mm) = env.bg_modules.try_borrow_mut() {
            mm.insert(ext_id.to_string(), mg);
        }
    }
    if let Ok(mut bm) = env.bg_engines.try_borrow_mut() {
        bm.insert(ext_id.to_string(), eng);
    } else {
        return false;
    }
    sync_sw_bg_ports(env, ext_id, boot_ports);
    if !boot_out.cmds.is_empty()
        || !boot_out.fetches.is_empty()
        || !boot_out.msgs.is_empty()
        || !boot_out.ws_cmds.is_empty()
        || !boot_out.dyn_imps.is_empty()
    {
        flush_bg_outputs(env, ext_id, boot_out);
    }
    true
}

fn bg_has_active_work(env: &EnvCore, ext_id: &str, bg: &mut JsEngine) -> bool {
    bg.drain_microtasks();
    if bg.next_timer_deadline().is_some()
        || !bg.ctx.ext_ports.is_empty()
        || !bg.ctx.pending_host_rpcs.is_empty()
        || !bg.ctx.pending_fetches.is_empty()
        || !bg.ctx.host_cmds.is_empty()
        || !bg.ctx.out_ext_msgs.is_empty()
        || !bg.ctx.out_ws_cmds.is_empty()
        || !bg.ctx.pending_mod_imports.is_empty()
    {
        return true;
    }
    if env
        .bg_ws_txs
        .try_borrow()
        .is_ok_and(|ws| ws.keys().any(|(eid, _)| eid == ext_id))
    {
        return true;
    }
    if env.host_rpc_waiters.try_borrow().is_ok_and(|waiters| {
        waiters
            .values()
            .any(|t| matches!(t, JsTarget::Background(eid) if eid == ext_id))
    }) {
        return true;
    }
    if env.pending_async_replies.try_borrow().is_ok_and(|replies| {
        replies.values().any(|(tab, _, (eid, wk), _)| {
            tab.is_none() && eid == ext_id && wk != "__OFFSCREEN__"
        })
    }) {
        return true;
    }
    false
}

fn hibernate_idle_mv3_workers(env: &EnvCore, now: Instant) -> usize {
    let live_port_counts: Vec<(String, usize)> = match env.bg_engines.try_borrow() {
        Ok(bm) => bm
            .iter()
            .map(|(eid, bg)| (eid.clone(), bg.ctx.ext_ports.len()))
            .collect(),
        Err(_) => return 0,
    };
    for (eid, lp) in live_port_counts {
        sync_sw_bg_ports(env, &eid, lp);
    }
    let candidates = match env.sw_hibernation.try_borrow_mut() {
        Ok(mut sw_hib) => sw_hib.collect_idle_to_hibernate(now),
        Err(_) => return 0,
    };
    if candidates.is_empty() {
        return 0;
    }
    let mut hibernated = 0usize;
    for ext_id in candidates {
        let (keep_awake, pending_out) = {
            let Ok(mut bm) = env.bg_engines.try_borrow_mut() else {
                continue;
            };
            match bm.get_mut(&ext_id) {
                Some(bg) => {
                    let active = bg_has_active_work(env, &ext_id, bg);
                    let out = if active
                        && (!bg.ctx.host_cmds.is_empty()
                            || !bg.ctx.out_ext_msgs.is_empty()
                            || !bg.ctx.pending_fetches.is_empty()
                            || !bg.ctx.out_ws_cmds.is_empty()
                            || !bg.ctx.pending_mod_imports.is_empty())
                    {
                        Some(drain_engine_outputs(bg))
                    } else {
                        None
                    };
                    (active, out)
                }
                None => continue,
            }
        };
        if keep_awake {
            if let Ok(mut sw_hib) = env.sw_hibernation.try_borrow_mut() {
                sw_hib.touch(&ext_id, now);
            }
            if let Some(out) = pending_out {
                flush_bg_outputs(env, &ext_id, out);
            }
            continue;
        }
        let removed_eng = env
            .bg_engines
            .try_borrow_mut()
            .ok()
            .and_then(|mut bm| bm.remove(&ext_id));
        if let Ok(mut mm) = env.bg_modules.try_borrow_mut() {
            mm.remove(&ext_id);
        }
        if let Some(eng) = removed_eng {
            drop(eng);
            hibernated += 1;
        }
    }
    hibernated
}

fn record_tab_site_crash(env: &EnvCore, hwnd_key: isize, fallback_url: Option<&str>) -> usize {
    let Ok(mut sites) = env.site_instances.try_borrow_mut() else {
        return 0;
    };
    let site_key = sites
        .site_for_tab(hwnd_key)
        .cloned()
        .or_else(|| fallback_url.filter(|u| !u.is_empty()).map(SiteInstanceKey::from_url));
    let Some(site_key) = site_key else {
        return 0;
    };
    sites.record_site_crash(&site_key)
}

fn with_bg_if_live<R>(env: &EnvCore, ext_id: &str, f: impl FnOnce(&mut JsEngine) -> R) -> Option<R> {
    let (res, out, live_ports) = {
        let mut bm = env.bg_engines.try_borrow_mut().ok()?;
        let bg = bm.get_mut(ext_id)?;
        let r = f(bg);
        let o = drain_engine_outputs(bg);
        let lp = bg.ctx.ext_ports.len();
        (r, o, lp)
    };
    if let Ok(mut sw_hib) = env.sw_hibernation.try_borrow_mut() {
        if sw_hib.state(ext_id).is_some() {
            sw_hib.touch(ext_id, Instant::now());
        }
    }
    sync_sw_bg_ports(env, ext_id, live_ports);
    flush_bg_outputs(env, ext_id, out);
    Some(res)
}

fn with_bg<R>(env: &EnvCore, ext_id: &str, f: impl FnOnce(&mut JsEngine) -> R) -> Option<R> {
    if !ensure_bg_awake(env, ext_id) {
        return None;
    }
    let (res, out, live_ports) = {
        let mut bm = env.bg_engines.try_borrow_mut().ok()?;
        let bg = bm.get_mut(ext_id)?;
        let r = f(bg);
        let o = drain_engine_outputs(bg);
        let lp = bg.ctx.ext_ports.len();
        (r, o, lp)
    };
    sync_sw_bg_ports(env, ext_id, live_ports);
    flush_bg_outputs(env, ext_id, out);
    Some(res)
}

fn flush_offscreen_outputs(env: &EnvCore, eid: &str, out: EngineOutputs) {
    let off_url = env
        .offscreen_engines
        .try_borrow()
        .ok()
        .and_then(|om| om.get(eid).map(|eng| eng.ctx.page_url.clone()))
        .unwrap_or_else(|| format!("chrome-extension://{eid}/"));
    register_host_rpc_waiters(env, &JsTarget::Offscreen(eid.to_string()), &out.cmds);
    for cmd in out.cmds {
        if let HostCmd::Download { ref url, .. } = cmd {
            publish_blob_from_env(env, url);
        }
        post_cross(CrossEv::ExtRpc(cmd));
    }
    for req in out.fetches {
        spawn_js_fetch(
            env,
            &env.jar,
            true,
            JsTarget::Offscreen(eid.to_string()),
            0,
            &off_url,
            req,
        );
    }
    dispatch_offscreen_ws_cmds(env, eid, out.ws_cmds);
    if !out.dyn_imps.is_empty() {
        let mut follow_out = None;
        if let (Ok(mut om), Ok(mut mm)) = (env.offscreen_engines.try_borrow_mut(), env.offscreen_modules.try_borrow_mut()) {
            if let Some(eng) = om.get_mut(eid) {
                let mg = mm.entry(eid.to_string()).or_default();
                for (spec, referrer_url, prom) in out.dyn_imps {
                    let base_str = referrer_url
                        .as_deref()
                        .filter(|u| !u.is_empty())
                        .unwrap_or(&off_url);
                    let resolved = mg
                        .resolve_specifier(&spec, base_str)
                        .or_else(|| ParsedUrl::parse(base_str).and_then(|b| b.resolve(&spec)).map(|u| u.raw))
                        .unwrap_or(spec);
                    mg.dyn_waiters.entry(resolved.clone()).or_default().push(prom);
                    if !mg.has_url(&resolved) && !mg.failed.contains(&resolved) && mg.requested.insert(resolved.clone()) {
                        let mut queue = vec![resolved];
                        while let Some(dep_url) = queue.pop() {
                            let loaded = ParsedUrl::parse(&dep_url)
                                .filter(|u| u.scheme == "chrome-extension")
                                .and_then(|p| {
                                    let rel = percent_decode(p.path.trim_start_matches('/'));
                                    env.ext.read_file(&p.host, &rel)
                                })
                                .and_then(|(bytes, _)| String::from_utf8(bytes).ok());
                            if let Some(code) = loaded {
                                queue.extend(mg.register_source(dep_url, code));
                            } else {
                                mg.failed.insert(dep_url);
                            }
                        }
                    }
                }
                mg.eval_ready(eng);
                follow_out = Some(drain_engine_outputs(eng));
            }
        }
        if let Some(o) = follow_out {
            if !o.cmds.is_empty() || !o.fetches.is_empty() || !o.msgs.is_empty() || !o.ws_cmds.is_empty() || !o.dyn_imps.is_empty() {
                flush_offscreen_outputs(env, eid, o);
            }
        }
    }
    if !out.msgs.is_empty() {
        route_ext_messages(env, out.msgs, None, Some(&off_url), Some("__OFFSCREEN__"), None, None, None);
    }
}

fn with_offscreen<R>(env: &EnvCore, ext_id: &str, f: impl FnOnce(&mut JsEngine) -> R) -> Option<R> {
    let (res, out) = {
        let mut om = env.offscreen_engines.try_borrow_mut().ok()?;
        let eng = om.get_mut(ext_id)?;
        let r = f(eng);
        let o = drain_engine_outputs(eng);
        (r, o)
    };
    flush_offscreen_outputs(env, ext_id, out);
    Some(res)
}

pub fn create_offscreen_env(env: &Env, ext_id: String, url: String, reply_id: u64) {
    let _ = env.worker_tx.send(WorkerCmd::CreateOffscreen {
        ext_id,
        url,
        reason: reply_id.to_string(),
    });
}

fn create_offscreen_local(env: &EnvCore, ext_id: String, url: String, reply_id: u64) {
    let rel = ParsedUrl::parse(&url)
        .filter(|u| u.scheme == "chrome-extension")
        .map(|u| percent_decode(u.path.trim_start_matches('/')))
        .unwrap_or_else(|| url.trim_start_matches('/').to_string());
    let Some(html_src) = env
        .ext
        .read_file(&ext_id, &rel)
        .and_then(|(bytes, _)| String::from_utf8(bytes).ok())
    else {
        env.ext.clear_offscreen_doc(&ext_id);
        if reply_id != 0 {
            resolve_host_rpc_reply_env(env, reply_id, Err("Failed to load offscreen document".into()));
        }
        return;
    };
    let page_url = if url.starts_with("chrome-extension://") {
        url
    } else {
        format!("chrome-extension://{ext_id}/{}", rel.trim_start_matches('/'))
    };
    let doc = html::parse_html(&html_src);
    let base = ParsedUrl::parse(&page_url);
    let mut scripts: Vec<(String, String, bool)> = Vec::new();
    for id in doc.iter_elements(doc.root) {
        let Some(e) = doc.elem(id) else { continue };
        if e.tag != "script" {
            continue;
        }
        let kind = e.get_attr("type").unwrap_or("").trim().to_ascii_lowercase();
        let is_module = kind == "module";
        if !kind.is_empty()
            && !is_module
            && !matches!(kind.as_str(), "text/javascript" | "application/javascript" | "application/x-javascript")
        {
            continue;
        }
        if let Some(src) = e.get_attr("src").filter(|s| !s.trim().is_empty()) {
            if let Some(resolved) = base.as_ref().and_then(|b| b.resolve(src.trim())) {
                if resolved.scheme == "chrome-extension" {
                    let s_rel = percent_decode(resolved.path.trim_start_matches('/'));
                    if let Some((sb, _)) = env.ext.read_file(&resolved.host, &s_rel) {
                        if let Ok(code) = String::from_utf8(sb) {
                            scripts.push((code, resolved.raw, is_module));
                        }
                    }
                }
            }
        } else {
            let code = doc.text_content(id);
            if !code.trim().is_empty() {
                scripts.push((code, page_url.clone(), is_module));
            }
        }
    }
    let doc_rc = Rc::new(RefCell::new(doc));
    let mut eng = JsEngine::new(Some(doc_rc), &page_url, Some(env.ext.clone()), Some(&ext_id));
    if !env.private {
        eng.set_indexed_db(env.indexed_db.clone());
        eng.set_cache_storage(env.cache_storage.clone());
    }
    configure_js(
        &mut eng,
        env.jar.clone(),
        env.local_storage.clone(),
        None,
        None,
        GLOBAL_ADBLOCK.load(Ordering::Relaxed),
        None,
    );
    eng.set_ready_state("loading");
    let mut mg = ModuleGraph::default();
    let mut used_modules = false;
    for (code, script_url, is_module) in scripts {
        if is_module {
            used_modules = true;
            mg.entries.push(script_url.clone());
            let mut queue = mg.register_source(script_url, code);
            while let Some(dep_url) = queue.pop() {
                let loaded = ParsedUrl::parse(&dep_url)
                    .filter(|u| u.scheme == "chrome-extension")
                    .and_then(|p| {
                        let drel = percent_decode(p.path.trim_start_matches('/'));
                        env.ext.read_file(&p.host, &drel)
                    })
                    .and_then(|(db, _)| String::from_utf8(db).ok());
                if let Some(ds) = loaded {
                    queue.extend(mg.register_source(dep_url, ds));
                } else {
                    mg.failed.insert(dep_url);
                }
            }
            mg.eval_ready(&mut eng);
        } else {
            let _ = eng.eval(&code);
        }
    }
    eng.set_ready_state("interactive");
    eng.dispatch_window_event("DOMContentLoaded");
    eng.set_ready_state("complete");
    eng.dispatch_window_event("load");
    let out = drain_engine_outputs(&mut eng);
    close_offscreen_local(env, &ext_id, 0);
    if used_modules {
        env.offscreen_modules.borrow_mut().insert(ext_id.clone(), mg);
    }
    env.offscreen_engines.borrow_mut().insert(ext_id.clone(), eng);
    flush_offscreen_outputs(env, &ext_id, out);
    if reply_id != 0 {
        resolve_host_rpc_reply_env(env, reply_id, Ok(Value::Null));
    }
}

pub fn close_offscreen_env(env: &Env, ext_id: &str, reply_id: u64) {
    if let Ok(mut q) = PENDING_CLOSE_OFFSCREEN_REPLIES.lock() {
        q.push_back((ext_id.to_string(), reply_id));
    }
    let _ = env.worker_tx.send(WorkerCmd::CloseOffscreen(ext_id.to_string()));
}

fn close_offscreen_local(env: &EnvCore, ext_id: &str, reply_id: u64) {
    env.offscreen_engines.borrow_mut().remove(ext_id);
    env.offscreen_modules.borrow_mut().remove(ext_id);
    env.offscreen_ws_txs.borrow_mut().retain(|(eid, _), _| eid != ext_id);
    env.host_rpc_waiters
        .borrow_mut()
        .retain(|_, t| !matches!(t, JsTarget::Offscreen(eid) if eid == ext_id));
    env.pending_async_replies
        .borrow_mut()
        .retain(|_, (tab, _, (eid, wk), _)| !(tab.is_none() && eid == ext_id && wk == "__OFFSCREEN__"));
    let dead_ports: Vec<u64> = {
        let mut po = env.port_owners.borrow_mut();
        let mut pi = env.port_initiators.borrow_mut();
        let ids: Vec<u64> = po
            .iter()
            .filter_map(|(&pid, ((eid, wk), tid, _))| {
                (tid.is_none() && eid == ext_id && wk == "__OFFSCREEN__").then_some(pid)
            })
            .collect();
        for &pid in &ids {
            po.remove(&pid);
            pi.remove(&pid);
        }
        ids
    };
    let dead_init_ports: Vec<(u64, ((String, String), Option<u64>, bool))> = {
        let mut pi = env.port_initiators.borrow_mut();
        let mut po = env.port_owners.borrow_mut();
        let ids: Vec<u64> = pi
            .iter()
            .filter_map(|(&pid, ((eid, wk), tid, _))| {
                (tid.is_none() && eid == ext_id && wk == "__OFFSCREEN__").then_some(pid)
            })
            .collect();
        let mut out = Vec::new();
        for pid in ids {
            pi.remove(&pid);
            if let Some(receiver) = po.remove(&pid) {
                out.push((pid, receiver));
            }
        }
        out
    };
    if !dead_ports.is_empty() {
        for pid in dead_ports {
            let _ = with_bg_if_live(env, ext_id, |bg| bg.dispatch_port_disconnect(pid));
            notify_ext_pages_port_disconnect(env, ext_id, pid, None, "__OFFSCREEN__");
        }
    }
    for (pid, receiver) in dead_init_ports {
        dispatch_port_disconnect_to_endpoint(env, pid, receiver, None, None, None, None);
    }
    if reply_id != 0 {
        resolve_host_rpc_reply_env(env, reply_id, Ok(Value::Null));
    }
}

fn next_script_eval_token(env: &EnvCore) -> u64 {
    let tok = env.next_script_token.get();
    env.next_script_token.set(tok.wrapping_add(1).max(0x4000_0000_0000_0001));
    tok
}

fn with_subframe_ext_target(
    subframes: &mut HashMap<NodeId, SubFrame>,
    ext_id: &str,
    caller_wk: &str,
    f: impl FnOnce(&mut JsEngine),
) -> Option<NodeId> {
    let rest = caller_wk.strip_prefix("__SF__:")?;
    let (fid_s, inner_wk) = rest.split_once(':')?;
    let fid: i64 = fid_s.parse().ok()?;
    for (&nid, sf) in subframes.iter_mut() {
        if sf.frame_id != fid {
            continue;
        }
        if inner_wk == "PAGE" {
            let before_v = sf.doc.borrow().mutation_ver;
            f(&mut sf.js);
            if sf.doc.borrow().mutation_ver != before_v {
                sf.dirty = true;
            }
            return Some(nid);
        }
        if let Some(w) = sf.ext_worlds.get_mut(&(ext_id.to_string(), inner_wk.to_string())) {
            let before_v = sf.doc.borrow().mutation_ver;
            f(w);
            if sf.doc.borrow().mutation_ver != before_v {
                sf.dirty = true;
            }
            return Some(nid);
        }
        break;
    }
    None
}

fn resolve_subframe_ext_reply(
    subframes: &mut HashMap<NodeId, SubFrame>,
    ext_id: &str,
    caller_wk: &str,
    reply: PromiseHandle,
    res: Result<Value, String>,
) -> Option<NodeId> {
    with_subframe_ext_target(subframes, ext_id, caller_wk, |eng| {
        eng.resolve_ext_reply(reply, res);
    })
}

fn dispatch_subframe_port_message(
    subframes: &mut HashMap<NodeId, SubFrame>,
    ext_id: &str,
    caller_wk: &str,
    port_id: u64,
    message: &Value,
) -> Option<NodeId> {
    with_subframe_ext_target(subframes, ext_id, caller_wk, |eng| {
        eng.dispatch_port_message(port_id, message);
    })
}

fn dispatch_subframe_port_disconnect(
    subframes: &mut HashMap<NodeId, SubFrame>,
    ext_id: &str,
    caller_wk: &str,
    port_id: u64,
) -> Option<NodeId> {
    with_subframe_ext_target(subframes, ext_id, caller_wk, |eng| {
        eng.dispatch_port_disconnect(port_id);
    })
}

pub fn resolve_host_rpc_reply(reply_id: u64, res: Result<Value, String>) {
    if let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) {
        resolve_host_rpc_reply_env(&env, reply_id, res);
    } else {
        send_worker_cmd(WorkerCmd::HostRpcReply { reply_id, res });
    }
}

fn resolve_host_rpc_reply_env(env: &EnvCore, reply_id: u64, res: Result<Value, String>) {
    let Some(target) = env.host_rpc_waiters.borrow_mut().remove(&reply_id) else { return };
    let mut defer_target: Option<JsTarget> = None;
    let mut deferred_res: Option<Result<Value, String>> = None;
    match target {
        JsTarget::Page(tab_id) => {
            let mut delivered = false;
            let mut any_busy = false;
            let mut res_slot = Some(res);
            PAGES.with(|map| {
                let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                    map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                for (k, p) in entries {
                    match p.try_borrow_mut() {
                        Ok(mut st) => {
                            if st.tab_id == tab_id {
                                if let Some(r) = res_slot.take() {
                                    st.js.resolve_host_rpc(reply_id, r);
                                }
                                delivered = true;
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    st.relayout();
                                }
                                break;
                            }
                        }
                        Err(_) => {
                            let matches_tid = PAGE_META.with(|pm| {
                                pm.borrow().get(&k).is_none_or(|(pt, _)| *pt == tab_id)
                            });
                            if matches_tid {
                                any_busy = true;
                            }
                        }
                    }
                }
            });
            if !delivered && any_busy {
                defer_target = Some(JsTarget::Page(tab_id));
                deferred_res = res_slot;
            }
        }
        JsTarget::ContentScript(tab_id, wk) => {
            let mut delivered = false;
            let mut any_busy = false;
            let mut res_slot = Some(res);
            PAGES.with(|map| {
                let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                    map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                for (k, p) in entries {
                    match p.try_borrow_mut() {
                        Ok(mut st) => {
                            if st.tab_id == tab_id {
                                if st.ext_worlds.contains_key(&wk) {
                                    let before = st.snapshot_style_nodes_if_csp();
                                    if let Some(w) = st.ext_worlds.get_mut(&wk) {
                                        if let Some(r) = res_slot.take() {
                                            w.resolve_host_rpc(reply_id, r);
                                        }
                                    }
                                    st.record_new_ext_styles(before);
                                }
                                delivered = true;
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    st.relayout();
                                }
                                break;
                            }
                        }
                        Err(_) => {
                            let matches_tid = PAGE_META.with(|pm| {
                                pm.borrow().get(&k).is_none_or(|(pt, _)| *pt == tab_id)
                            });
                            if matches_tid {
                                any_busy = true;
                            }
                        }
                    }
                }
            });
            if !delivered && any_busy {
                defer_target = Some(JsTarget::ContentScript(tab_id, wk));
                deferred_res = res_slot;
            }
        }
        JsTarget::SubFrame(tab_id, sf_node) => {
            let mut delivered = false;
            let mut any_busy = false;
            let mut res_slot = Some(res);
            PAGES.with(|map| {
                let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                    map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                for (k, p) in entries {
                    match p.try_borrow_mut() {
                        Ok(mut st) => {
                            if st.tab_id == tab_id {
                                if let Some(sf) = st.subframes.get_mut(&sf_node) {
                                    if let Some(r) = res_slot.take() {
                                        sf.js.resolve_host_rpc(reply_id, r);
                                    }
                                    sf.dirty = true;
                                }
                                delivered = true;
                                st.flush_subframe_messages(sf_node);
                                st.flush_js_all();
                                break;
                            }
                        }
                        Err(_) => {
                            let matches_tid = PAGE_META.with(|pm| {
                                pm.borrow().get(&k).is_none_or(|(pt, _)| *pt == tab_id)
                            });
                            if matches_tid {
                                any_busy = true;
                            }
                        }
                    }
                }
            });
            if !delivered && any_busy {
                defer_target = Some(JsTarget::SubFrame(tab_id, sf_node));
                deferred_res = res_slot;
            }
        }
        JsTarget::SubFrameWorld(tab_id, sf_node, wk) => {
            let mut delivered = false;
            let mut any_busy = false;
            let mut res_slot = Some(res);
            PAGES.with(|map| {
                let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                    map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                for (k, p) in entries {
                    match p.try_borrow_mut() {
                        Ok(mut st) => {
                            if st.tab_id == tab_id {
                                if let Some(sf) = st.subframes.get_mut(&sf_node) {
                                    if let Some(w) = sf.ext_worlds.get_mut(&wk) {
                                        if let Some(r) = res_slot.take() {
                                            w.resolve_host_rpc(reply_id, r);
                                        }
                                        sf.dirty = true;
                                    }
                                }
                                delivered = true;
                                st.flush_subframe_messages(sf_node);
                                st.flush_js_all();
                                break;
                            }
                        }
                        Err(_) => {
                            let matches_tid = PAGE_META.with(|pm| {
                                pm.borrow().get(&k).is_none_or(|(pt, _)| *pt == tab_id)
                            });
                            if matches_tid {
                                any_busy = true;
                            }
                        }
                    }
                }
            });
            if !delivered && any_busy {
                defer_target = Some(JsTarget::SubFrameWorld(tab_id, sf_node, wk));
                deferred_res = res_slot;
            }
        }
        JsTarget::Background(eid) => {
            let _ = with_bg(env, &eid, |bg| bg.resolve_host_rpc(reply_id, res));
        }
        JsTarget::Offscreen(eid) => {
            let _ = with_offscreen(env, &eid, |eng| eng.resolve_host_rpc(reply_id, res));
        }
    }
    if let (Some(t), Some(r)) = (defer_target, deferred_res) {
        env.host_rpc_waiters.borrow_mut().insert(reply_id, t);
        env.deferred_host_replies.borrow_mut().push_back((reply_id, r));
        env.wake_net();
    }
}

const NO_RECEIVER_ERR: &str = "Could not establish connection. Receiving end does not exist.";

#[allow(clippy::too_many_arguments)]
fn deliver_reply_to_caller(
    env: &EnvCore,
    ext_id: &str,
    from_tab: Option<u64>,
    caller_wk: &str,
    caller_is_page: bool,
    caller_js: &mut Option<&mut JsEngine>,
    caller_worlds: &mut Option<&mut HashMap<(String, String), JsEngine>>,
    reply: PromiseHandle,
    res: Result<Value, String>,
) {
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
        let mut any_busy = false;
        PAGES.with(|map| {
            let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
            for (k, p) in entries {
                match p.try_borrow_mut() {
                    Ok(mut st) => {
                        if st.tab_id == tid {
                            if caller_wk.starts_with("__SF__:") {
                                if let Some(sf_nid) = resolve_subframe_ext_reply(
                                    &mut st.subframes,
                                    ext_id,
                                    caller_wk,
                                    reply.clone(),
                                    res.clone(),
                                ) {
                                    delivered = true;
                                    st.flush_subframe_messages(sf_nid);
                                }
                            } else if caller_is_page {
                                st.js.resolve_ext_reply(reply.clone(), res.clone());
                                delivered = true;
                            } else {
                                let ck = (ext_id.to_string(), caller_wk.to_string());
                                if st.ext_worlds.contains_key(&ck) {
                                    let before = st.snapshot_style_nodes_if_csp();
                                    if let Some(w) = st.ext_worlds.get_mut(&ck) {
                                        w.resolve_ext_reply(reply.clone(), res.clone());
                                        delivered = true;
                                    }
                                    st.record_new_ext_styles(before);
                                }
                            }
                            st.flush_js_all();
                            if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                st.relayout();
                            }
                            break;
                        }
                    }
                    Err(_) => {
                        let matches_tid = PAGE_META.with(|pm| {
                            pm.borrow().get(&k).is_none_or(|(pt, _)| *pt == tid)
                        });
                        if matches_tid {
                            any_busy = true;
                        }
                    }
                }
            }
        });
        if !delivered && any_busy {
            let rid = env.next_reply_id.get();
            env.next_reply_id.set(rid.wrapping_add(1));
            env.pending_async_replies.borrow_mut().insert(
                rid,
                (from_tab, caller_is_page, (ext_id.to_string(), caller_wk.to_string()), reply),
            );
            defer_ext_msg(
                env,
                from_tab,
                None,
                caller_is_page,
                caller_wk,
                OutExtMsg::AsyncReply { reply_id: rid, value: res },
            );
            return;
        }
        return;
    }
    if caller_wk == "__OFFSCREEN__" {
        let _ = with_offscreen(env, ext_id, |eng| eng.resolve_ext_reply(reply, res));
    } else {
        let _ = with_bg(env, ext_id, |bg| bg.resolve_ext_reply(reply, res));
    }
}

fn defer_ext_msg(
    env: &EnvCore,
    from_tab: Option<u64>,
    from_url: Option<&str>,
    caller_is_page: bool,
    caller_wk: &str,
    msg: OutExtMsg,
) {
    defer_ext_msg_ext(env, from_tab, from_url, caller_is_page, caller_wk, false, false, false, Vec::new(), msg);
}

#[allow(clippy::too_many_arguments)]
fn defer_ext_msg_ext(
    env: &EnvCore,
    from_tab: Option<u64>,
    from_url: Option<&str>,
    caller_is_page: bool,
    caller_wk: &str,
    pages_only: bool,
    had_listener: bool,
    had_deferred: bool,
    target_tabs: Vec<u64>,
    msg: OutExtMsg,
) {
    env.deferred_ext_msgs.borrow_mut().push_back(DeferredExtBatch {
        from_tab,
        from_url: from_url.map(String::from),
        caller_is_page,
        caller_wk: caller_wk.to_string(),
        pages_only,
        had_listener,
        had_deferred,
        target_tabs,
        msgs: vec![msg],
    });
    env.wake_net();
}

fn merge_runtime_msg_res(cur: &mut RuntimeMsgResult, next: RuntimeMsgResult) {
    let prev = std::mem::replace(cur, RuntimeMsgResult::NoListeners);
    *cur = match (prev, next) {
        (RuntimeMsgResult::Immediate(v), _) => RuntimeMsgResult::Immediate(v),
        (_, RuntimeMsgResult::Immediate(v)) => RuntimeMsgResult::Immediate(v),
        (RuntimeMsgResult::Rejected(e), _) => RuntimeMsgResult::Rejected(e),
        (_, RuntimeMsgResult::Rejected(e)) => RuntimeMsgResult::Rejected(e),
        (RuntimeMsgResult::Deferred, _) | (_, RuntimeMsgResult::Deferred) => RuntimeMsgResult::Deferred,
        (RuntimeMsgResult::NoReply, _) | (_, RuntimeMsgResult::NoReply) => RuntimeMsgResult::NoReply,
        (RuntimeMsgResult::NoListeners, RuntimeMsgResult::NoListeners) => RuntimeMsgResult::NoListeners,
    };
}

fn dispatch_tab_send_to_subframes(
    subframes: &mut HashMap<NodeId, SubFrame>,
    ext_id: &str,
    frame_id: Option<i64>,
    message: &Value,
    base_sender: &Value,
    rid: u64,
    agg_res: &mut RuntimeMsgResult,
) -> Vec<NodeId> {
    let ext_prefix = format!("chrome-extension://{ext_id}/");
    let iso_key = (ext_id.to_string(), "ISOLATED".to_string());
    let mut targets: Vec<(NodeId, i64)> = subframes
        .iter()
        .filter(|(_, sf)| match frame_id {
            Some(fid) if fid > 0 => sf.frame_id == fid,
            None => true,
            _ => false,
        })
        .map(|(&nid, sf)| (nid, sf.frame_id))
        .collect();
    targets.sort_by_key(|(_, fid)| *fid);
    let mut touched = Vec::new();
    for (nid, _) in targets {
        if matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_)) {
            break;
        }
        let Some(sf) = subframes.get_mut(&nid) else { continue };
        let mut sf_hit = false;
        if let Some(w) = sf.ext_worlds.get_mut(&iso_key) {
            let r = w.dispatch_runtime_message(message, base_sender, rid);
            merge_runtime_msg_res(agg_res, r);
            sf_hit = true;
        }
        if !matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_))
            && (sf.url.starts_with(&ext_prefix) || sf.js.ctx.ext_id.as_deref() == Some(ext_id))
        {
            let r = sf.js.dispatch_runtime_message(message, base_sender, rid);
            merge_runtime_msg_res(agg_res, r);
            sf_hit = true;
        }
        if sf_hit {
            sf.dirty = true;
            touched.push(nid);
        }
    }
    touched
}

fn drain_deferred_ext_msgs_for_tab(
    env: &EnvCore,
    active_tab_id: u64,
    active_js: &mut JsEngine,
    active_worlds: &mut HashMap<(String, String), JsEngine>,
    active_subframes: &mut HashMap<NodeId, SubFrame>,
) -> (bool, Vec<NodeId>) {
    let batch: Vec<DeferredExtBatch> = env.deferred_ext_msgs.borrow_mut().drain(..).collect();
    if batch.is_empty() {
        return (false, Vec::new());
    }
    let mut delivered = false;
    let mut touched_sfs: Vec<NodeId> = Vec::new();
    let mut remaining = VecDeque::new();
    for item in batch {
        let DeferredExtBatch {
            from_tab,
            from_url,
            caller_is_page,
            caller_wk,
            pages_only,
            had_listener,
            had_deferred,
            target_tabs,
            msgs,
        } = item;
        for m in msgs {
            let targets_active = if !target_tabs.is_empty() {
                target_tabs.contains(&active_tab_id)
            } else {
                match &m {
                    OutExtMsg::TabSend { tab_id, .. } | OutExtMsg::TabConnect { tab_id, .. } => *tab_id == active_tab_id,
                    OutExtMsg::RuntimeSend { ext_id, .. } | OutExtMsg::PortConnect { ext_id, .. } => {
                        from_tab != Some(active_tab_id)
                            && active_js.ctx.page_url.starts_with(&format!("chrome-extension://{ext_id}/"))
                    }
                    OutExtMsg::PortMessage { ext_id, port_id, from_bg, .. }
                    | OutExtMsg::PortDisconnect { ext_id, port_id, from_bg, .. } => {
                        if *from_bg {
                            env.port_owners.borrow().get(port_id).is_some_and(|(_, ot, _)| *ot == Some(active_tab_id))
                        } else {
                            from_tab != Some(active_tab_id)
                                && (env.port_owners.borrow().get(port_id).is_some_and(|(_, ot, _)| *ot == Some(active_tab_id))
                                    || active_js.ctx.page_url.starts_with(&format!("chrome-extension://{ext_id}/")))
                        }
                    }
                    OutExtMsg::AsyncReply { reply_id, .. } => {
                        env.pending_async_replies.borrow().get(reply_id).is_some_and(|(t, _, _, _)| *t == Some(active_tab_id))
                    }
                    _ => false,
                }
            };
            if targets_active {
                delivered = true;
                let remaining_tabs: Vec<u64> = target_tabs
                    .iter()
                    .copied()
                    .filter(|&tid| tid != active_tab_id)
                    .collect();
                match m {
                    OutExtMsg::RuntimeSend { ext_id, message, reply, from_user_script } => {
                        let sender = sender_json(env, &ext_id, from_tab, from_url.as_deref(), Some(&caller_wk));
                        let ext_prefix = format!("chrome-extension://{ext_id}/");
                        let rid = env.next_reply_id.get();
                        env.next_reply_id.set(rid.wrapping_add(1));
                        env.pending_async_replies.borrow_mut().insert(
                            rid,
                            (from_tab, caller_is_page, (ext_id.clone(), caller_wk.clone()), reply.clone()),
                        );
                        let mut agg_res = if had_deferred {
                            RuntimeMsgResult::Deferred
                        } else if had_listener {
                            RuntimeMsgResult::NoReply
                        } else {
                            RuntimeMsgResult::NoListeners
                        };
                        let mut this_rid_deferred = false;
                        if from_tab != Some(active_tab_id) && active_js.ctx.page_url.starts_with(&ext_prefix) {
                            let r = if from_user_script {
                                active_js.dispatch_user_script_message(&message, &sender, rid)
                            } else {
                                active_js.dispatch_runtime_message(&message, &sender, rid)
                            };
                            if matches!(r, RuntimeMsgResult::Deferred) {
                                this_rid_deferred = true;
                            }
                            merge_runtime_msg_res(&mut agg_res, r);
                        }
                        if !remaining_tabs.is_empty()
                            && !matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_))
                        {
                            if !this_rid_deferred {
                                env.pending_async_replies.borrow_mut().remove(&rid);
                            }
                            let next_had_listener = !matches!(agg_res, RuntimeMsgResult::NoListeners);
                            let next_had_deferred = matches!(agg_res, RuntimeMsgResult::Deferred);
                            remaining.push_back(DeferredExtBatch {
                                from_tab,
                                from_url: from_url.clone(),
                                caller_is_page,
                                caller_wk: caller_wk.clone(),
                                pages_only: true,
                                had_listener: next_had_listener,
                                had_deferred: next_had_deferred,
                                target_tabs: remaining_tabs,
                                msgs: vec![OutExtMsg::RuntimeSend { ext_id, message, reply, from_user_script }],
                            });
                        } else if matches!(agg_res, RuntimeMsgResult::Deferred) {
                            if !this_rid_deferred {
                                env.pending_async_replies.borrow_mut().remove(&rid);
                            }
                        } else {
                            let pending_opt = env.pending_async_replies.borrow_mut().remove(&rid);
                            if let Some((_, _, _, pending_reply)) = pending_opt {
                                let reply_res = match agg_res {
                                    RuntimeMsgResult::Immediate(v) => Ok(v),
                                    RuntimeMsgResult::Rejected(e) => Err(e),
                                    RuntimeMsgResult::NoReply => Ok(Value::Null),
                                    RuntimeMsgResult::NoListeners => Err(NO_RECEIVER_ERR.into()),
                                    RuntimeMsgResult::Deferred => unreachable!(),
                                };
                                deliver_reply_to_caller(env, &ext_id, from_tab, &caller_wk, caller_is_page, &mut None, &mut None, pending_reply, reply_res);
                            }
                        }
                    }
                    OutExtMsg::TabSend { ext_id, tab_id: _, frame_id, message, reply } => {
                        let sender = sender_json(env, &ext_id, from_tab, from_url.as_deref(), Some(&caller_wk));
                        let rid = env.next_reply_id.get();
                        env.next_reply_id.set(rid.wrapping_add(1));
                        env.pending_async_replies.borrow_mut().insert(
                            rid,
                            (from_tab, caller_is_page, (ext_id.clone(), caller_wk.clone()), reply),
                        );
                        let ext_prefix = format!("chrome-extension://{ext_id}/");
                        let iso_key = (ext_id.clone(), "ISOLATED".to_string());
                        let mut agg_res = RuntimeMsgResult::NoListeners;
                        if frame_id.is_none() || frame_id == Some(0) {
                            if let Some(w) = active_worlds.get_mut(&iso_key) {
                                let r = w.dispatch_runtime_message(&message, &sender, rid);
                                merge_runtime_msg_res(&mut agg_res, r);
                            }
                            if !matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_))
                                && active_js.ctx.page_url.starts_with(&ext_prefix)
                            {
                                let r = active_js.dispatch_runtime_message(&message, &sender, rid);
                                merge_runtime_msg_res(&mut agg_res, r);
                            }
                        }
                        if frame_id != Some(0)
                            && !matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_))
                        {
                            let sf_list = dispatch_tab_send_to_subframes(
                                active_subframes,
                                &ext_id,
                                frame_id,
                                &message,
                                &sender,
                                rid,
                                &mut agg_res,
                            );
                            for sf_nid in sf_list {
                                if !touched_sfs.contains(&sf_nid) {
                                    touched_sfs.push(sf_nid);
                                }
                            }
                        }
                        if !matches!(agg_res, RuntimeMsgResult::Deferred) {
                            let pending_opt = env.pending_async_replies.borrow_mut().remove(&rid);
                            if let Some((_, _, _, pending_reply)) = pending_opt {
                                let reply_res = match agg_res {
                                    RuntimeMsgResult::Immediate(v) => Ok(v),
                                    RuntimeMsgResult::Rejected(e) => Err(e),
                                    RuntimeMsgResult::NoReply => Ok(Value::Null),
                                    RuntimeMsgResult::NoListeners => Err(NO_RECEIVER_ERR.into()),
                                    RuntimeMsgResult::Deferred => unreachable!(),
                                };
                                if from_tab == Some(active_tab_id) && caller_wk.starts_with("__SF__:") {
                                    if let Some(sf_nid) = resolve_subframe_ext_reply(
                                        active_subframes,
                                        &ext_id,
                                        &caller_wk,
                                        pending_reply,
                                        reply_res,
                                    ) {
                                        if !touched_sfs.contains(&sf_nid) {
                                            touched_sfs.push(sf_nid);
                                        }
                                    }
                                } else {
                                    let mut js_opt = (from_tab == Some(active_tab_id)).then_some(&mut *active_js);
                                    let mut ws_opt = (from_tab == Some(active_tab_id)).then_some(&mut *active_worlds);
                                    deliver_reply_to_caller(env, &ext_id, from_tab, &caller_wk, caller_is_page, &mut js_opt, &mut ws_opt, pending_reply, reply_res);
                                }
                            }
                        }
                    }
                    OutExtMsg::TabConnect { ext_id, tab_id, name, port_id } => {
                        let sender = sender_json(env, &ext_id, from_tab, from_url.as_deref(), Some(&caller_wk));
                        let ext_prefix = format!("chrome-extension://{ext_id}/");
                        let iso_key = (ext_id.clone(), "ISOLATED".to_string());
                        let mut found = false;
                        if let Some(w) = active_worlds.get_mut(&iso_key) {
                            found = true;
                            env.port_owners.borrow_mut().insert(port_id, (iso_key.clone(), Some(tab_id), false));
                            env.port_initiators.borrow_mut().insert(port_id, ((ext_id.clone(), caller_wk.clone()), from_tab, caller_is_page));
                            w.dispatch_port_connect(&ext_id, port_id, &name, &sender, false);
                        } else if active_js.ctx.page_url.starts_with(&ext_prefix) {
                            found = true;
                            env.port_owners.borrow_mut().insert(port_id, (iso_key.clone(), Some(tab_id), true));
                            env.port_initiators.borrow_mut().insert(port_id, ((ext_id.clone(), caller_wk.clone()), from_tab, caller_is_page));
                            active_js.dispatch_port_connect(&ext_id, port_id, &name, &sender, false);
                        }
                        if !found {
                            if let Some(sf_nid) = dispatch_port_disconnect_to_endpoint(
                                env,
                                port_id,
                                ((ext_id, caller_wk.clone()), from_tab, caller_is_page),
                                Some(active_tab_id),
                                Some(&mut *active_js),
                                Some(&mut *active_worlds),
                                Some(&mut *active_subframes),
                            ) {
                                if !touched_sfs.contains(&sf_nid) {
                                    touched_sfs.push(sf_nid);
                                }
                            }
                        }
                    }
                    OutExtMsg::PortConnect { ext_id, port_id, name, from_user_script } => {
                        let ext_prefix = format!("chrome-extension://{ext_id}/");
                        if from_tab != Some(active_tab_id) && active_js.ctx.page_url.starts_with(&ext_prefix) {
                            let sender = sender_json(env, &ext_id, from_tab, from_url.as_deref(), Some(&caller_wk));
                            if from_user_script {
                                active_js.dispatch_user_script_port_connect(&ext_id, port_id, &name, &sender, true);
                            } else {
                                active_js.dispatch_port_connect(&ext_id, port_id, &name, &sender, true);
                            }
                        }
                        if !remaining_tabs.is_empty() {
                            remaining.push_back(DeferredExtBatch {
                                from_tab,
                                from_url: from_url.clone(),
                                caller_is_page,
                                caller_wk: caller_wk.clone(),
                                pages_only: true,
                                had_listener,
                                had_deferred,
                                target_tabs: remaining_tabs,
                                msgs: vec![OutExtMsg::PortConnect { ext_id, port_id, name, from_user_script }],
                            });
                        }
                    }
                    OutExtMsg::PortMessage { ext_id, port_id, message, from_bg } => {
                        if from_bg {
                            let owner = env.port_owners.borrow().get(&port_id).cloned();
                            if let Some((wk, _, is_page)) = owner {
                                if wk.1.starts_with("__SF__:") {
                                    if let Some(sf_nid) = dispatch_subframe_port_message(
                                        active_subframes,
                                        &wk.0,
                                        &wk.1,
                                        port_id,
                                        &message,
                                    ) {
                                        if !touched_sfs.contains(&sf_nid) {
                                            touched_sfs.push(sf_nid);
                                        }
                                    }
                                } else if is_page {
                                    active_js.dispatch_port_message(port_id, &message);
                                } else if let Some(w) = active_worlds.get_mut(&wk) {
                                    w.dispatch_port_message(port_id, &message);
                                }
                            }
                        } else {
                            let mut sent = false;
                            let owner = env.port_owners.borrow().get(&port_id).cloned();
                            if let Some((wk, ot, is_page)) = owner {
                                if ot == Some(active_tab_id) {
                                    if wk.1.starts_with("__SF__:") {
                                        if let Some(sf_nid) = dispatch_subframe_port_message(
                                            active_subframes,
                                            &wk.0,
                                            &wk.1,
                                            port_id,
                                            &message,
                                        ) {
                                            if !touched_sfs.contains(&sf_nid) {
                                                touched_sfs.push(sf_nid);
                                            }
                                            sent = true;
                                        }
                                    } else if is_page {
                                        active_js.dispatch_port_message(port_id, &message);
                                        sent = true;
                                    } else if let Some(w) = active_worlds.get_mut(&wk) {
                                        w.dispatch_port_message(port_id, &message);
                                        sent = true;
                                    }
                                }
                            }
                            if !sent && active_js.ctx.page_url.starts_with(&format!("chrome-extension://{ext_id}/")) {
                                active_js.dispatch_port_message(port_id, &message);
                            }
                        }
                        if !remaining_tabs.is_empty() {
                            remaining.push_back(DeferredExtBatch {
                                from_tab,
                                from_url: from_url.clone(),
                                caller_is_page,
                                caller_wk: caller_wk.clone(),
                                pages_only,
                                had_listener,
                                had_deferred,
                                target_tabs: remaining_tabs,
                                msgs: vec![OutExtMsg::PortMessage { ext_id, port_id, message, from_bg }],
                            });
                        }
                    }
                    OutExtMsg::PortDisconnect { ext_id, port_id, from_bg } => {
                        if from_bg {
                            let owner = env.port_owners.borrow_mut().remove(&port_id);
                            env.port_initiators.borrow_mut().remove(&port_id);
                            if let Some((wk, _, is_page)) = owner {
                                if wk.1.starts_with("__SF__:") {
                                    if let Some(sf_nid) = dispatch_subframe_port_disconnect(
                                        active_subframes,
                                        &wk.0,
                                        &wk.1,
                                        port_id,
                                    ) {
                                        if !touched_sfs.contains(&sf_nid) {
                                            touched_sfs.push(sf_nid);
                                        }
                                    }
                                } else if is_page {
                                    active_js.dispatch_port_disconnect(port_id);
                                } else if let Some(w) = active_worlds.get_mut(&wk) {
                                    w.dispatch_port_disconnect(port_id);
                                }
                            }
                        } else {
                            let mut sent = false;
                            let owner = {
                                let mut po = env.port_owners.borrow_mut();
                                let matches_active = po.get(&port_id).is_some_and(|(_, ot, _)| *ot == Some(active_tab_id));
                                if matches_active || remaining_tabs.is_empty() {
                                    po.remove(&port_id)
                                } else {
                                    None
                                }
                            };
                            if remaining_tabs.is_empty() {
                                env.port_initiators.borrow_mut().remove(&port_id);
                            }
                            if let Some((wk, ot, is_page)) = owner {
                                if ot == Some(active_tab_id) {
                                    if wk.1.starts_with("__SF__:") {
                                        if let Some(sf_nid) = dispatch_subframe_port_disconnect(
                                            active_subframes,
                                            &wk.0,
                                            &wk.1,
                                            port_id,
                                        ) {
                                            if !touched_sfs.contains(&sf_nid) {
                                                touched_sfs.push(sf_nid);
                                            }
                                            sent = true;
                                        }
                                    } else if is_page {
                                        active_js.dispatch_port_disconnect(port_id);
                                        sent = true;
                                    } else if let Some(w) = active_worlds.get_mut(&wk) {
                                        w.dispatch_port_disconnect(port_id);
                                        sent = true;
                                    }
                                }
                            }
                            if !sent && active_js.ctx.page_url.starts_with(&format!("chrome-extension://{ext_id}/")) {
                                active_js.dispatch_port_disconnect(port_id);
                            }
                            if !remaining_tabs.is_empty() {
                                remaining.push_back(DeferredExtBatch {
                                    from_tab,
                                    from_url: from_url.clone(),
                                    caller_is_page,
                                    caller_wk: caller_wk.clone(),
                                    pages_only,
                                    had_listener,
                                    had_deferred,
                                    target_tabs: remaining_tabs,
                                    msgs: vec![OutExtMsg::PortDisconnect { ext_id, port_id, from_bg }],
                                });
                            }
                        }
                    }
                    OutExtMsg::AsyncReply { reply_id, value } => {
                        let pending_opt = env.pending_async_replies.borrow_mut().remove(&reply_id);
                        if let Some((_, is_page, (eid, twk), reply)) = pending_opt {
                            if twk.starts_with("__SF__:") {
                                if let Some(sf_nid) = resolve_subframe_ext_reply(active_subframes, &eid, &twk, reply, value) {
                                    if !touched_sfs.contains(&sf_nid) {
                                        touched_sfs.push(sf_nid);
                                    }
                                }
                            } else if is_page {
                                active_js.resolve_ext_reply(reply, value);
                            } else if let Some(w) = active_worlds.get_mut(&(eid, twk)) {
                                w.resolve_ext_reply(reply, value);
                            }
                        }
                    }
                    other => remaining.push_back(DeferredExtBatch {
                        from_tab,
                        from_url: from_url.clone(),
                        caller_is_page,
                        caller_wk: caller_wk.clone(),
                        pages_only,
                        had_listener,
                        had_deferred,
                        target_tabs: target_tabs.clone(),
                        msgs: vec![other],
                    }),
                }
            } else {
                remaining.push_back(DeferredExtBatch {
                    from_tab,
                    from_url: from_url.clone(),
                    caller_is_page,
                    caller_wk: caller_wk.clone(),
                    pages_only,
                    had_listener,
                    had_deferred,
                    target_tabs: target_tabs.clone(),
                    msgs: vec![m],
                });
            }
        }
    }
    if !remaining.is_empty() {
        env.deferred_ext_msgs.borrow_mut().extend(remaining);
    }
    (delivered, touched_sfs)
}

fn drain_deferred_ext_msgs_global(env: &EnvCore) {
    let batch: Vec<DeferredExtBatch> = env.deferred_ext_msgs.borrow_mut().drain(..).collect();
    for item in batch {
        let wk_opt = if item.caller_is_page { None } else { Some(item.caller_wk.as_str()) };
        let _ = route_ext_messages_inner(
            env,
            item.msgs,
            item.from_tab,
            item.from_url.as_deref(),
            wk_opt,
            item.caller_is_page,
            item.pages_only,
            item.had_listener,
            item.had_deferred,
            &item.target_tabs,
            None,
            None,
            None,
        );
    }
    let replies: Vec<(u64, Result<Value, String>)> =
        env.deferred_host_replies.borrow_mut().drain(..).collect();
    for (reply_id, res) in replies {
        resolve_host_rpc_reply_env(env, reply_id, res);
    }
}

#[allow(clippy::too_many_arguments)]
fn route_ext_messages(
    env: &EnvCore,
    msgs: Vec<OutExtMsg>,
    from_tab: Option<u64>,
    from_url: Option<&str>,
    from_world_key: Option<&str>,
    caller_js: Option<&mut JsEngine>,
    caller_worlds: Option<&mut HashMap<(String, String), JsEngine>>,
    caller_subframes: Option<&mut HashMap<NodeId, SubFrame>>,
) -> Vec<NodeId> {
    let from_page_js = from_world_key.is_none() && caller_js.is_some();
    route_ext_messages_inner(
        env,
        msgs,
        from_tab,
        from_url,
        from_world_key,
        from_page_js,
        false,
        false,
        false,
        &[],
        caller_js,
        caller_worlds,
        caller_subframes,
    )
}

#[allow(clippy::too_many_arguments)]
fn route_ext_messages_inner(
    env: &EnvCore,
    msgs: Vec<OutExtMsg>,
    from_tab: Option<u64>,
    from_url: Option<&str>,
    from_world_key: Option<&str>,
    from_page_js: bool,
    pages_only: bool,
    initial_had_listener: bool,
    initial_had_deferred: bool,
    target_tabs: &[u64],
    mut caller_js: Option<&mut JsEngine>,
    mut caller_worlds: Option<&mut HashMap<(String, String), JsEngine>>,
    mut caller_subframes: Option<&mut HashMap<NodeId, SubFrame>>,
) -> Vec<NodeId> {
    let caller_wk = from_world_key.unwrap_or("ISOLATED").to_string();
    let from_offscreen = from_tab.is_none() && caller_wk == "__OFFSCREEN__";
    let mut touched_sfs: Vec<NodeId> = Vec::new();
    for m in msgs {
        match m {
            OutExtMsg::RuntimeSend { ext_id, message, reply, from_user_script } => {
                let sender = sender_json(env, &ext_id, from_tab, from_url, Some(&caller_wk));
                let rid = env.next_reply_id.get();
                env.next_reply_id.set(rid.wrapping_add(1));
                env.pending_async_replies
                    .borrow_mut()
                    .insert(rid, (from_tab, from_page_js, (ext_id.clone(), caller_wk.clone()), reply.clone()));
                let mut agg_res = if initial_had_deferred {
                    RuntimeMsgResult::Deferred
                } else if initial_had_listener {
                    RuntimeMsgResult::NoReply
                } else {
                    RuntimeMsgResult::NoListeners
                };
                let mut this_rid_deferred = false;
                if !pages_only {
                    if from_tab.is_some() || from_offscreen {
                        let r = with_bg(env, &ext_id, |bg| {
                            if from_user_script {
                                bg.dispatch_user_script_message(&message, &sender, rid)
                            } else {
                                bg.dispatch_runtime_message(&message, &sender, rid)
                            }
                        })
                        .unwrap_or(RuntimeMsgResult::NoListeners);
                        if matches!(r, RuntimeMsgResult::Deferred) {
                            this_rid_deferred = true;
                        }
                        merge_runtime_msg_res(&mut agg_res, r);
                    }
                    if !from_offscreen
                        && !matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_))
                    {
                        let r = with_offscreen(env, &ext_id, |eng| {
                            if from_user_script {
                                eng.dispatch_user_script_message(&message, &sender, rid)
                            } else {
                                eng.dispatch_runtime_message(&message, &sender, rid)
                            }
                        })
                        .unwrap_or(RuntimeMsgResult::NoListeners);
                        if matches!(r, RuntimeMsgResult::Deferred) {
                            this_rid_deferred = true;
                        }
                        merge_runtime_msg_res(&mut agg_res, r);
                    }
                }

                let mut busy_tabs: Vec<u64> = Vec::new();
                if !matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_)) {
                    let ext_prefix = format!("chrome-extension://{ext_id}/");
                    PAGES.with(|map| {
                        let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                            map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                        for (k, p) in entries {
                            match p.try_borrow_mut() {
                                Ok(mut st) => {
                                    if from_tab == Some(st.tab_id) || !st.url.starts_with(&ext_prefix) {
                                        continue;
                                    }
                                    if !target_tabs.is_empty() && !target_tabs.contains(&st.tab_id) {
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
                                    if matches!(r, RuntimeMsgResult::Deferred) {
                                        this_rid_deferred = true;
                                    }
                                    merge_runtime_msg_res(&mut agg_res, r);
                                    if matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_)) {
                                        break;
                                    }
                                }
                                Err(_) => {
                                    let busy_tid = PAGE_META.with(|pm| {
                                        pm.borrow().get(&k).and_then(|(pt, pe)| {
                                            (from_tab != Some(*pt)
                                                && pe.as_deref() == Some(ext_id.as_str())
                                                && (target_tabs.is_empty() || target_tabs.contains(pt)))
                                            .then_some(*pt)
                                        })
                                    });
                                    if let Some(tid) = busy_tid {
                                        if !busy_tabs.contains(&tid) {
                                            busy_tabs.push(tid);
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
                if !busy_tabs.is_empty() && !matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_)) {
                    let had_l = !matches!(agg_res, RuntimeMsgResult::NoListeners);
                    let had_d = matches!(agg_res, RuntimeMsgResult::Deferred);
                    if !this_rid_deferred {
                        env.pending_async_replies.borrow_mut().remove(&rid);
                    }
                    defer_ext_msg_ext(
                        env,
                        from_tab,
                        from_url,
                        from_page_js,
                        &caller_wk,
                        true,
                        had_l,
                        had_d,
                        busy_tabs,
                        OutExtMsg::RuntimeSend { ext_id, message, reply, from_user_script },
                    );
                    continue;
                }
                if matches!(agg_res, RuntimeMsgResult::Deferred) {
                    if !this_rid_deferred {
                        env.pending_async_replies.borrow_mut().remove(&rid);
                    }
                } else {
                    let pending_opt = env.pending_async_replies.borrow_mut().remove(&rid);
                    if let Some((_, _, _, pending_reply)) = pending_opt {
                        let reply_res = match agg_res {
                            RuntimeMsgResult::Immediate(v) => Ok(v),
                            RuntimeMsgResult::Rejected(e) => Err(e),
                            RuntimeMsgResult::NoReply => Ok(Value::Null),
                            RuntimeMsgResult::NoListeners => Err(NO_RECEIVER_ERR.into()),
                            RuntimeMsgResult::Deferred => unreachable!(),
                        };
                        deliver_reply_to_caller(env, &ext_id, from_tab, &caller_wk, from_page_js, &mut caller_js, &mut caller_worlds, pending_reply, reply_res);
                    }
                }
            }
            OutExtMsg::TabSend { ext_id, tab_id, frame_id, message, reply } => {
                let sender = sender_json(env, &ext_id, from_tab, from_url, Some(&caller_wk));
                let rid = env.next_reply_id.get();
                env.next_reply_id.set(rid.wrapping_add(1));
                env.pending_async_replies
                    .borrow_mut()
                    .insert(rid, (from_tab, from_page_js, (ext_id.clone(), caller_wk.clone()), reply.clone()));
                let ext_prefix = format!("chrome-extension://{ext_id}/");
                let mut agg_res = RuntimeMsgResult::NoListeners;
                let iso_key = (ext_id.clone(), "ISOLATED".to_string());
                let mut busy_target = false;
                if from_tab == Some(tab_id) && (caller_js.is_some() || caller_worlds.is_some()) {
                    if frame_id.is_none() || frame_id == Some(0) {
                        if let Some(ws) = caller_worlds.as_deref_mut() {
                            if let Some(w) = ws.get_mut(&iso_key) {
                                let r = w.dispatch_runtime_message(&message, &sender, rid);
                                merge_runtime_msg_res(&mut agg_res, r);
                            }
                        }
                        if !matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_)) {
                            if let Some(js) = caller_js.as_deref_mut() {
                                if js.ctx.page_url.starts_with(&ext_prefix) {
                                    let r = js.dispatch_runtime_message(&message, &sender, rid);
                                    merge_runtime_msg_res(&mut agg_res, r);
                                }
                            }
                        }
                    }
                    if frame_id != Some(0)
                        && !matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_))
                    {
                        if let Some(sfs) = caller_subframes.as_deref_mut() {
                            for sf_nid in dispatch_tab_send_to_subframes(
                                sfs,
                                &ext_id,
                                frame_id,
                                &message,
                                &sender,
                                rid,
                                &mut agg_res,
                            ) {
                                if !touched_sfs.contains(&sf_nid) {
                                    touched_sfs.push(sf_nid);
                                }
                            }
                        } else if frame_id.is_some_and(|fid| fid > 0) {
                            busy_target = true;
                        }
                    }
                } else {
                    PAGES.with(|map| {
                        let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                            map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                        let mut any_busy = false;
                        let mut found = false;
                        for (k, p) in entries {
                            match p.try_borrow_mut() {
                                Ok(mut st) => {
                                    if st.tab_id != tab_id { continue; }
                                    found = true;
                                    if frame_id.is_none() || frame_id == Some(0) {
                                        if st.ext_worlds.contains_key(&iso_key) {
                                            let before = st.snapshot_style_nodes_if_csp();
                                            if let Some(w) = st.ext_worlds.get_mut(&iso_key) {
                                                let r = w.dispatch_runtime_message(&message, &sender, rid);
                                                merge_runtime_msg_res(&mut agg_res, r);
                                            }
                                            st.record_new_ext_styles(before);
                                        }
                                        if !matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_)) && st.url.starts_with(&ext_prefix) {
                                            let r = st.js.dispatch_runtime_message(&message, &sender, rid);
                                            merge_runtime_msg_res(&mut agg_res, r);
                                        }
                                    }
                                    let mut touched_sfs = Vec::new();
                                    if frame_id != Some(0)
                                        && !matches!(agg_res, RuntimeMsgResult::Immediate(_) | RuntimeMsgResult::Rejected(_))
                                    {
                                        touched_sfs = dispatch_tab_send_to_subframes(
                                            &mut st.subframes,
                                            &ext_id,
                                            frame_id,
                                            &message,
                                            &sender,
                                            rid,
                                            &mut agg_res,
                                        );
                                    }
                                    for sf_nid in touched_sfs {
                                        st.flush_subframe_messages(sf_nid);
                                    }
                                    st.flush_js_all();
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        st.relayout();
                                    }
                                    break;
                                }
                                Err(_) => {
                                    let matches_tid = PAGE_META.with(|pm| {
                                        pm.borrow().get(&k).is_none_or(|(pt, _)| *pt == tab_id)
                                    });
                                    if matches_tid {
                                        any_busy = true;
                                    }
                                }
                            }
                        }
                        if !found && any_busy {
                            busy_target = true;
                        }
                    });
                }
                if busy_target {
                    env.pending_async_replies.borrow_mut().remove(&rid);
                    defer_ext_msg(env, from_tab, from_url, from_page_js, &caller_wk, OutExtMsg::TabSend { ext_id, tab_id, frame_id, message, reply });
                    continue;
                }
                if !matches!(agg_res, RuntimeMsgResult::Deferred) {
                    let pending_opt = env.pending_async_replies.borrow_mut().remove(&rid);
                    if let Some((_, _, _, pending_reply)) = pending_opt {
                        let reply_res = match agg_res {
                            RuntimeMsgResult::Immediate(v) => Ok(v),
                            RuntimeMsgResult::Rejected(e) => Err(e),
                            RuntimeMsgResult::NoReply => Ok(Value::Null),
                            RuntimeMsgResult::NoListeners => Err(NO_RECEIVER_ERR.into()),
                            RuntimeMsgResult::Deferred => unreachable!(),
                        };
                        deliver_reply_to_caller(env, &ext_id, from_tab, &caller_wk, from_page_js, &mut caller_js, &mut caller_worlds, pending_reply, reply_res);
                    }
                }
            }
            OutExtMsg::TabConnect { ext_id, tab_id, name, port_id } => {
                let sender = sender_json(env, &ext_id, from_tab, from_url, Some(&caller_wk));
                let ext_prefix = format!("chrome-extension://{ext_id}/");
                let iso_key = (ext_id.clone(), "ISOLATED".to_string());
                let mut found = false;
                let mut busy_target = false;
                if from_tab == Some(tab_id) && (caller_js.is_some() || caller_worlds.is_some()) {
                    if let Some(ws) = caller_worlds.as_deref_mut() {
                        if let Some(w) = ws.get_mut(&iso_key) {
                            found = true;
                            env.port_owners.borrow_mut().insert(port_id, (iso_key.clone(), Some(tab_id), false));
                            env.port_initiators.borrow_mut().insert(port_id, ((ext_id.clone(), caller_wk.clone()), from_tab, from_page_js));
                            w.dispatch_port_connect(&ext_id, port_id, &name, &sender, false);
                        }
                    }
                    if !found {
                        if let Some(js) = caller_js.as_deref_mut() {
                            if js.ctx.page_url.starts_with(&ext_prefix) {
                                found = true;
                                env.port_owners.borrow_mut().insert(port_id, (iso_key.clone(), Some(tab_id), true));
                                env.port_initiators.borrow_mut().insert(port_id, ((ext_id.clone(), caller_wk.clone()), from_tab, from_page_js));
                                js.dispatch_port_connect(&ext_id, port_id, &name, &sender, false);
                            }
                        }
                    }
                } else {
                    PAGES.with(|map| {
                        let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                            map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                        let mut any_busy = false;
                        for (k, p) in entries {
                            match p.try_borrow_mut() {
                                Ok(mut st) => {
                                    if st.tab_id != tab_id { continue; }
                                    if st.ext_worlds.contains_key(&iso_key) {
                                        found = true;
                                        env.port_owners.borrow_mut().insert(port_id, (iso_key.clone(), Some(tab_id), false));
                                        env.port_initiators.borrow_mut().insert(port_id, ((ext_id.clone(), caller_wk.clone()), from_tab, from_page_js));
                                        let before = st.snapshot_style_nodes_if_csp();
                                        if let Some(w) = st.ext_worlds.get_mut(&iso_key) {
                                            w.dispatch_port_connect(&ext_id, port_id, &name, &sender, false);
                                        }
                                        st.record_new_ext_styles(before);
                                    } else if st.url.starts_with(&ext_prefix) {
                                        found = true;
                                        env.port_owners.borrow_mut().insert(port_id, (iso_key.clone(), Some(tab_id), true));
                                        env.port_initiators.borrow_mut().insert(port_id, ((ext_id.clone(), caller_wk.clone()), from_tab, from_page_js));
                                        st.js.dispatch_port_connect(&ext_id, port_id, &name, &sender, false);
                                    }
                                    if found {
                                        st.flush_js_all();
                                        if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                            st.relayout();
                                        }
                                    }
                                    break;
                                }
                                Err(_) => {
                                    let matches_tid = PAGE_META.with(|pm| {
                                        pm.borrow().get(&k).is_none_or(|(pt, _)| *pt == tab_id)
                                    });
                                    if matches_tid {
                                        any_busy = true;
                                    }
                                }
                            }
                        }
                        if !found && any_busy {
                            busy_target = true;
                        }
                    });
                }
                if busy_target {
                    defer_ext_msg(env, from_tab, from_url, from_page_js, &caller_wk, OutExtMsg::TabConnect { ext_id, tab_id, name, port_id });
                    continue;
                }
                if !found {
                    if let Some(sf_nid) = dispatch_port_disconnect_to_endpoint(
                        env,
                        port_id,
                        ((ext_id, caller_wk.clone()), from_tab, from_page_js),
                        from_tab,
                        caller_js.as_deref_mut(),
                        caller_worlds.as_deref_mut(),
                        caller_subframes.as_deref_mut(),
                    ) {
                        if !touched_sfs.contains(&sf_nid) {
                            touched_sfs.push(sf_nid);
                        }
                    }
                }
            }
            OutExtMsg::AsyncReply { reply_id, value } => {
                let Some((target_tab, is_page_js, (ext_id, target_wk), reply)) =
                    env.pending_async_replies.borrow_mut().remove(&reply_id)
                else {
                    continue;
                };
                if target_tab == from_tab && target_tab.is_some() && !target_wk.starts_with("__SF__:") {
                    deliver_reply_to_caller(env, &ext_id, from_tab, &target_wk, is_page_js, &mut caller_js, &mut caller_worlds, reply, value);
                    continue;
                }
                if let Some(tid) = target_tab {
                    let mut delivered = false;
                    let mut any_busy = false;
                    PAGES.with(|map| {
                        let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                            map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                        for (k, p) in entries {
                            match p.try_borrow_mut() {
                                Ok(mut st) => {
                                    if st.tab_id == tid {
                                        if target_wk.starts_with("__SF__:") {
                                            if let Some(sf_nid) = resolve_subframe_ext_reply(
                                                &mut st.subframes,
                                                &ext_id,
                                                &target_wk,
                                                reply.clone(),
                                                value.clone(),
                                            ) {
                                                delivered = true;
                                                st.flush_subframe_messages(sf_nid);
                                            }
                                        } else if is_page_js {
                                            st.js.resolve_ext_reply(reply.clone(), value.clone());
                                            delivered = true;
                                        } else {
                                            let tk = (ext_id.clone(), target_wk.clone());
                                            if st.ext_worlds.contains_key(&tk) {
                                                let before = st.snapshot_style_nodes_if_csp();
                                                if let Some(w) = st.ext_worlds.get_mut(&tk) {
                                                    w.resolve_ext_reply(reply.clone(), value.clone());
                                                    delivered = true;
                                                }
                                                st.record_new_ext_styles(before);
                                            }
                                        }
                                        st.flush_js_all();
                                        if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                            st.relayout();
                                        }
                                        break;
                                    }
                                }
                                Err(_) => {
                                    let matches_tid = PAGE_META.with(|pm| {
                                        pm.borrow().get(&k).is_none_or(|(pt, _)| *pt == tid)
                                    });
                                    if matches_tid {
                                        any_busy = true;
                                    }
                                }
                            }
                        }
                    });
                    if !delivered && any_busy {
                        env.pending_async_replies
                            .borrow_mut()
                            .insert(reply_id, (target_tab, is_page_js, (ext_id, target_wk), reply));
                        defer_ext_msg(env, from_tab, from_url, from_page_js, &caller_wk, OutExtMsg::AsyncReply { reply_id, value });
                        continue;
                    }
                    continue;
                }
                deliver_reply_to_caller(env, &ext_id, target_tab, &target_wk, is_page_js, &mut None, &mut None, reply, value);
            }
            OutExtMsg::PortConnect { ext_id, port_id, name, from_user_script } => {
                let sender = sender_json(env, &ext_id, from_tab, from_url, Some(&caller_wk));
                if !pages_only {
                    env.port_owners
                        .borrow_mut()
                        .insert(port_id, ((ext_id.clone(), caller_wk.clone()), from_tab, from_page_js));
                    if from_tab.is_some() || from_offscreen {
                        let _ = with_bg(env, &ext_id, |bg| {
                            if from_user_script {
                                bg.dispatch_user_script_port_connect(&ext_id, port_id, &name, &sender, true);
                            } else {
                                bg.dispatch_port_connect(&ext_id, port_id, &name, &sender, true);
                            }
                        });
                    }
                    if !from_offscreen {
                        let _ = with_offscreen(env, &ext_id, |eng| {
                            if from_user_script {
                                eng.dispatch_user_script_port_connect(&ext_id, port_id, &name, &sender, true);
                            } else {
                                eng.dispatch_port_connect(&ext_id, port_id, &name, &sender, true);
                            }
                        });
                    }
                }
                let ext_prefix = format!("chrome-extension://{ext_id}/");
                let mut busy_tabs: Vec<u64> = Vec::new();
                PAGES.with(|map| {
                    let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                        map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                    for (k, p) in entries {
                        match p.try_borrow_mut() {
                            Ok(mut st) => {
                                if from_tab == Some(st.tab_id) || !st.url.starts_with(&ext_prefix) {
                                    continue;
                                }
                                if !target_tabs.is_empty() && !target_tabs.contains(&st.tab_id) {
                                    continue;
                                }
                                if from_user_script {
                                    st.js.dispatch_user_script_port_connect(&ext_id, port_id, &name, &sender, true);
                                } else {
                                    st.js.dispatch_port_connect(&ext_id, port_id, &name, &sender, true);
                                }
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    st.relayout();
                                }
                            }
                            Err(_) => {
                                let busy_tid = PAGE_META.with(|pm| {
                                    pm.borrow().get(&k).and_then(|(pt, pe)| {
                                        (from_tab != Some(*pt)
                                            && pe.as_deref() == Some(ext_id.as_str())
                                            && (target_tabs.is_empty() || target_tabs.contains(pt)))
                                        .then_some(*pt)
                                    })
                                });
                                if let Some(tid) = busy_tid {
                                    if !busy_tabs.contains(&tid) {
                                        busy_tabs.push(tid);
                                    }
                                }
                            }
                        }
                    }
                });
                if !busy_tabs.is_empty() {
                    defer_ext_msg_ext(
                        env,
                        from_tab,
                        from_url,
                        from_page_js,
                        &caller_wk,
                        true,
                        false,
                        false,
                        busy_tabs,
                        OutExtMsg::PortConnect { ext_id, port_id, name, from_user_script },
                    );
                }
            }
            OutExtMsg::PortMessage { ext_id, port_id, message, from_bg } => {
                let owner = env.port_owners.borrow().get(&port_id).cloned();
                if from_bg {
                    if let Some((wk, ot, is_page_js)) = owner {
                        if let Some(tid) = ot {
                            if from_tab == Some(tid)
                                && !wk.1.starts_with("__SF__:")
                                && (caller_js.is_some() || caller_worlds.is_some())
                            {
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
                                let mut delivered = false;
                                let mut any_busy = false;
                                PAGES.with(|map| {
                                    let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                                        map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                                    for (k, p) in entries {
                                        match p.try_borrow_mut() {
                                            Ok(mut st) => {
                                                if st.tab_id == tid {
                                                    if wk.1.starts_with("__SF__:") {
                                                        if let Some(sf_nid) = dispatch_subframe_port_message(
                                                            &mut st.subframes,
                                                            &wk.0,
                                                            &wk.1,
                                                            port_id,
                                                            &message,
                                                        ) {
                                                            st.flush_subframe_messages(sf_nid);
                                                        }
                                                    } else if is_page_js {
                                                        st.js.dispatch_port_message(port_id, &message);
                                                    } else if st.ext_worlds.contains_key(&wk) {
                                                        let before = st.snapshot_style_nodes_if_csp();
                                                        if let Some(w) = st.ext_worlds.get_mut(&wk) {
                                                            w.dispatch_port_message(port_id, &message);
                                                        }
                                                        st.record_new_ext_styles(before);
                                                    }
                                                    delivered = true;
                                                    st.flush_js_all();
                                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                                        st.relayout();
                                                    }
                                                    break;
                                                }
                                            }
                                            Err(_) => {
                                                let matches_tid = PAGE_META.with(|pm| {
                                                    pm.borrow().get(&k).is_none_or(|(pt, _)| *pt == tid)
                                                });
                                                if matches_tid {
                                                    any_busy = true;
                                                }
                                            }
                                        }
                                    }
                                });
                                if !delivered && any_busy {
                                    defer_ext_msg(env, from_tab, from_url, from_page_js, &caller_wk, OutExtMsg::PortMessage { ext_id, port_id, message, from_bg });
                                }
                            }
                        } else if wk.1 == "__OFFSCREEN__" {
                            let _ = with_offscreen(env, &wk.0, |eng| eng.dispatch_port_message(port_id, &message));
                        } else {
                            let _ = with_bg(env, &wk.0, |bg| bg.dispatch_port_message(port_id, &message));
                        }
                    }
                } else {
                    if !pages_only {
                        if from_tab.is_some() || from_offscreen {
                            let _ = with_bg(env, &ext_id, |bg| bg.dispatch_port_message(port_id, &message));
                        }
                        if !from_offscreen {
                            let _ = with_offscreen(env, &ext_id, |eng| eng.dispatch_port_message(port_id, &message));
                        }
                    }
                    let ext_prefix = format!("chrome-extension://{ext_id}/");
                    let mut busy_tabs: Vec<u64> = Vec::new();
                    PAGES.with(|map| {
                        let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                            map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                        for (k, p) in entries {
                            match p.try_borrow_mut() {
                                Ok(mut st) => {
                                    if from_tab == Some(st.tab_id) { continue; }
                                    if !target_tabs.is_empty() && !target_tabs.contains(&st.tab_id) {
                                        continue;
                                    }
                                    let mut delivered = false;
                                    if let Some((ref wk, Some(ot), is_page)) = owner {
                                        if ot == st.tab_id {
                                            if wk.1.starts_with("__SF__:") {
                                                if let Some(sf_nid) = dispatch_subframe_port_message(
                                                    &mut st.subframes,
                                                    &wk.0,
                                                    &wk.1,
                                                    port_id,
                                                    &message,
                                                ) {
                                                    st.flush_subframe_messages(sf_nid);
                                                    delivered = true;
                                                }
                                            } else if is_page {
                                                st.js.dispatch_port_message(port_id, &message);
                                                delivered = true;
                                            } else if st.ext_worlds.contains_key(wk) {
                                                let before = st.snapshot_style_nodes_if_csp();
                                                if let Some(w) = st.ext_worlds.get_mut(wk) {
                                                    w.dispatch_port_message(port_id, &message);
                                                    delivered = true;
                                                }
                                                st.record_new_ext_styles(before);
                                            }
                                        }
                                    }
                                    if !delivered && st.url.starts_with(&ext_prefix) {
                                        st.js.dispatch_port_message(port_id, &message);
                                        delivered = true;
                                    }
                                    if delivered {
                                        st.flush_js_all();
                                        if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                            st.relayout();
                                        }
                                    }
                                }
                                Err(_) => {
                                    let busy_tid = PAGE_META.with(|pm| {
                                        pm.borrow().get(&k).and_then(|(pt, pe)| {
                                            (from_tab != Some(*pt)
                                                && (owner.as_ref().is_some_and(|(_, ot, _)| *ot == Some(*pt))
                                                    || pe.as_deref() == Some(ext_id.as_str()))
                                                && (target_tabs.is_empty() || target_tabs.contains(pt)))
                                            .then_some(*pt)
                                        })
                                    });
                                    if let Some(tid) = busy_tid {
                                        if !busy_tabs.contains(&tid) {
                                            busy_tabs.push(tid);
                                        }
                                    }
                                }
                            }
                        }
                    });
                    if !busy_tabs.is_empty() {
                        defer_ext_msg_ext(
                            env,
                            from_tab,
                            from_url,
                            from_page_js,
                            &caller_wk,
                            true,
                            false,
                            false,
                            busy_tabs,
                            OutExtMsg::PortMessage { ext_id, port_id, message, from_bg },
                        );
                    }
                }
            }
            OutExtMsg::PortDisconnect { ext_id, port_id, from_bg } => {
                let owner = env.port_owners.borrow_mut().remove(&port_id);
                env.port_initiators.borrow_mut().remove(&port_id);
                if from_bg {
                    if let Some(ep) = owner {
                        if let Some(sf_nid) = dispatch_port_disconnect_to_endpoint(
                            env,
                            port_id,
                            ep,
                            from_tab,
                            caller_js.as_deref_mut(),
                            caller_worlds.as_deref_mut(),
                            caller_subframes.as_deref_mut(),
                        ) {
                            if !touched_sfs.contains(&sf_nid) {
                                touched_sfs.push(sf_nid);
                            }
                        }
                    }
                } else {
                    if !pages_only {
                        if from_tab.is_some() || from_offscreen {
                            let _ = with_bg_if_live(env, &ext_id, |bg| bg.dispatch_port_disconnect(port_id));
                        }
                        if !from_offscreen {
                            let _ = with_offscreen(env, &ext_id, |eng| eng.dispatch_port_disconnect(port_id));
                        }
                    }
                    let ext_prefix = format!("chrome-extension://{ext_id}/");
                    let mut busy_tabs: Vec<u64> = Vec::new();
                    PAGES.with(|map| {
                        let entries: Vec<(isize, Rc<RefCell<PageState>>)> =
                            map.borrow().iter().map(|(&k, p)| (k, p.clone())).collect();
                        for (k, p) in entries {
                            match p.try_borrow_mut() {
                                Ok(mut st) => {
                                    if from_tab == Some(st.tab_id) { continue; }
                                    if !target_tabs.is_empty() && !target_tabs.contains(&st.tab_id) {
                                        continue;
                                    }
                                    let mut delivered = false;
                                    if let Some((ref wk, Some(ot), is_page)) = owner {
                                        if ot == st.tab_id {
                                            if wk.1.starts_with("__SF__:") {
                                                if let Some(sf_nid) = dispatch_subframe_port_disconnect(
                                                    &mut st.subframes,
                                                    &wk.0,
                                                    &wk.1,
                                                    port_id,
                                                ) {
                                                    st.flush_subframe_messages(sf_nid);
                                                    delivered = true;
                                                }
                                            } else if is_page {
                                                st.js.dispatch_port_disconnect(port_id);
                                                delivered = true;
                                            } else if st.ext_worlds.contains_key(wk) {
                                                let before = st.snapshot_style_nodes_if_csp();
                                                if let Some(w) = st.ext_worlds.get_mut(wk) {
                                                    w.dispatch_port_disconnect(port_id);
                                                    delivered = true;
                                                }
                                                st.record_new_ext_styles(before);
                                            }
                                        }
                                    }
                                    if !delivered && st.url.starts_with(&ext_prefix) {
                                        st.js.dispatch_port_disconnect(port_id);
                                        delivered = true;
                                    }
                                    if delivered {
                                        st.flush_js_all();
                                        if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                            st.relayout();
                                        }
                                    }
                                }
                                Err(_) => {
                                    let busy_tid = PAGE_META.with(|pm| {
                                        pm.borrow().get(&k).and_then(|(pt, pe)| {
                                            (from_tab != Some(*pt)
                                                && (owner.as_ref().is_some_and(|(_, ot, _)| *ot == Some(*pt))
                                                    || pe.as_deref() == Some(ext_id.as_str()))
                                                && (target_tabs.is_empty() || target_tabs.contains(pt)))
                                            .then_some(*pt)
                                        })
                                    });
                                    if let Some(tid) = busy_tid {
                                        if !busy_tabs.contains(&tid) {
                                            busy_tabs.push(tid);
                                        }
                                    }
                                }
                            }
                        }
                    });
                    if !busy_tabs.is_empty() {
                        if let Some(ow) = owner {
                            if ow.1.is_some_and(|tid| busy_tabs.contains(&tid)) {
                                env.port_owners.borrow_mut().insert(port_id, ow);
                            }
                        }
                        defer_ext_msg_ext(
                            env,
                            from_tab,
                            from_url,
                            from_page_js,
                            &caller_wk,
                            true,
                            false,
                            false,
                            busy_tabs,
                            OutExtMsg::PortDisconnect { ext_id, port_id, from_bg },
                        );
                    }
                }
            }
            OutExtMsg::ScriptEvalDone { reply_id, res } => {
                let tok_opt = env.script_eval_tokens.borrow_mut().remove(&reply_id);
                let resolved_pair = if let Some((outer_rid, fid)) = tok_opt {
                    let mut evals = env.pending_script_evals.borrow_mut();
                    let done = if let Some(entry) = evals.get_mut(&outer_rid) {
                        match res {
                            Ok(v) => entry.results.push((fid, v)),
                            Err(e) => {
                                if entry.first_err.is_none() {
                                    entry.first_err = Some(e);
                                }
                            }
                        }
                        entry.remaining = entry.remaining.saturating_sub(1);
                        entry.remaining == 0
                    } else {
                        false
                    };
                    if done {
                        let mut entry = evals.remove(&outer_rid).unwrap();
                        entry.results.sort_by_key(|(f, _)| *f);
                        let final_res = if entry.results.is_empty() {
                            if let Some(e) = entry.first_err {
                                Err(e)
                            } else {
                                Ok(Value::Array(Vec::new()))
                            }
                        } else {
                            let arr = entry
                                .results
                                .into_iter()
                                .map(|(f, v)| json!({ "frameId": f, "result": v }))
                                .collect();
                            Ok(Value::Array(arr))
                        };
                        Some((outer_rid, final_res))
                    } else {
                        None
                    }
                } else {
                    Some((reply_id, res.map(|v| json!([{ "frameId": 0, "result": v }]))))
                };
                let Some((final_reply_id, wrapped)) = resolved_pair else {
                    continue;
                };
                let same_tab_target = {
                    let mut waiters = env.host_rpc_waiters.borrow_mut();
                    let can_deliver_inline = waiters.get(&final_reply_id).is_some_and(|t| match t {
                        JsTarget::Page(tid) => Some(*tid) == from_tab && caller_js.is_some(),
                        JsTarget::ContentScript(tid, wk) => {
                            Some(*tid) == from_tab
                                && caller_worlds.as_deref().is_some_and(|ws| ws.contains_key(wk))
                        }
                        JsTarget::Background(_)
                        | JsTarget::Offscreen(_)
                        | JsTarget::SubFrame(_, _)
                        | JsTarget::SubFrameWorld(_, _, _) => false,
                    });
                    if can_deliver_inline { waiters.remove(&final_reply_id) } else { None }
                };
                match same_tab_target {
                    Some(JsTarget::Page(_)) => {
                        if let Some(js) = caller_js.as_deref_mut() {
                            js.resolve_host_rpc(final_reply_id, wrapped);
                        }
                    }
                    Some(JsTarget::ContentScript(_, wk)) => {
                        if let Some(ws) = caller_worlds.as_deref_mut() {
                            if let Some(w) = ws.get_mut(&wk) {
                                w.resolve_host_rpc(final_reply_id, wrapped);
                            }
                        }
                    }
                    _ => resolve_host_rpc_reply_env(env, final_reply_id, wrapped),
                }
            }
        }
    }
    touched_sfs
}

fn broadcast_storage_changed_local(env: &EnvCore, ext_id: &str, area: &str, changes: &Value) {
    let args = vec![changes.clone(), Value::String(area.to_string())];
    let _ = with_bg(env, ext_id, |bg| bg.dispatch_ext_event("storage.onChanged", args.clone()));
    let _ = with_offscreen(env, ext_id, |eng| eng.dispatch_ext_event("storage.onChanged", args.clone()));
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
                if st.ext_worlds.contains_key(&iso_key) {
                    let before = st.snapshot_style_nodes_if_csp();
                    if let Some(w) = st.ext_worlds.get_mut(&iso_key) {
                        w.dispatch_ext_event("storage.onChanged", args.clone());
                        touched = true;
                    }
                    st.record_new_ext_styles(before);
                }
                if touched {
                    st.flush_js_all();
                    if st.doc.borrow().mutation_ver != st.last_dom_ver { st.relayout(); }
                }
            }
        }
    });
}

pub fn broadcast_storage_changed(ext_id: &str, area: &str, changes: &Value) {
    if let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) {
        broadcast_storage_changed_local(&env, ext_id, area, changes);
    } else {
        send_worker_cmd(WorkerCmd::BroadcastStorage {
            ext_id: ext_id.to_string(),
            area: area.to_string(),
            changes: changes.clone(),
        });
    }
}

fn broadcast_bg_event(env: &EnvCore, event: &str, args: Vec<Value>) {
    let mut bg_ids: Vec<String> = match env.bg_engines.try_borrow() {
        Ok(bm) => bm.keys().cloned().collect(),
        Err(_) => return,
    };
    if let Ok(sw_hib) = env.sw_hibernation.try_borrow() {
        for eid in env.ext.ext_ids_enabled() {
            if sw_hib.is_hibernated(&eid) && !bg_ids.contains(&eid) {
                bg_ids.push(eid);
            }
        }
    }
    bg_ids.sort();
    for eid in bg_ids {
        let _ = with_bg(env, &eid, |bg| bg.dispatch_ext_event(event, args.clone()));
    }
    let off_ids: Vec<String> = match env.offscreen_engines.try_borrow() {
        Ok(om) => om.keys().cloned().collect(),
        Err(_) => Vec::new(),
    };
    for eid in off_ids {
        let _ = with_offscreen(env, &eid, |eng| eng.dispatch_ext_event(event, args.clone()));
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
}

pub fn sync_tabs_and_events(env: &Env, next: Vec<crate::web::ext_runtime::TabSnap>) {
    let _ = env.worker_tx.send(WorkerCmd::SyncTabs(next));
}

fn sync_tabs_and_events_local(env: &EnvCore, next: Vec<crate::web::ext_runtime::TabSnap>) {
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
            if old.fav_icon_url != t.fav_icon_url { change.insert("favIconUrl".into(), json!(t.fav_icon_url)); }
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

fn broadcast_permissions_changed_local(env: &EnvCore, ext_id: &str, added: bool, permissions: &Value) {
    let event = if added { "permissions.onAdded" } else { "permissions.onRemoved" };
    let args = vec![permissions.clone()];
    let _ = with_bg(env, ext_id, |bg| bg.dispatch_ext_event(event, args.clone()));
    let _ = with_offscreen(env, ext_id, |eng| eng.dispatch_ext_event(event, args.clone()));
    let ext_prefix = format!("chrome-extension://{ext_id}/");
    PAGES.with(|map| {
        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
        for p in pages {
            if let Ok(mut st) = p.try_borrow_mut() {
                if st.url.starts_with(&ext_prefix) {
                    st.js.dispatch_ext_event(event, args.clone());
                    st.flush_js_all();
                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                        st.relayout();
                    }
                }
            }
        }
    });
}

pub fn broadcast_permissions_changed(ext_id: &str, added: bool, permissions: &Value) {
    if let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) {
        broadcast_permissions_changed_local(&env, ext_id, added, permissions);
    } else {
        send_worker_cmd(WorkerCmd::BroadcastPermissions {
            ext_id: ext_id.to_string(),
            added,
            perms: permissions.clone(),
        });
    }
}

fn broadcast_tab_moved_local(env: &EnvCore, tab_id: u64, from_index: usize, to_index: usize) {
    broadcast_bg_event(
        env,
        "tabs.onMoved",
        vec![json!(tab_id), json!({ "windowId": 1, "fromIndex": from_index, "toIndex": to_index })],
    );
}

pub fn broadcast_tab_moved(tab_id: u64, from_index: usize, to_index: usize) {
    if let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) {
        broadcast_tab_moved_local(&env, tab_id, from_index, to_index);
    } else {
        send_worker_cmd(WorkerCmd::BroadcastTabMoved {
            tab_id,
            from: from_index,
            to: to_index,
        });
    }
}

fn broadcast_tab_zoom_local(env: &EnvCore, tab_id: u64, old_zoom: f64, new_zoom: f64) {
    broadcast_bg_event(
        env,
        "tabs.onZoomChange",
        vec![json!({ "tabId": tab_id, "oldZoomFactor": old_zoom, "newZoomFactor": new_zoom })],
    );
}

pub fn broadcast_tab_zoom(tab_id: u64, old_zoom: f64, new_zoom: f64) {
    if let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) {
        broadcast_tab_zoom_local(&env, tab_id, old_zoom, new_zoom);
    } else {
        send_worker_cmd(WorkerCmd::BroadcastTabZoom {
            tab_id,
            old: old_zoom,
            new: new_zoom,
        });
    }
}

fn dispatch_ext_event_to_ext(env: &EnvCore, ext_id: &str, event: &str, args: Vec<Value>) {
    let _ = with_bg(env, ext_id, |bg| bg.dispatch_ext_event(event, args.clone()));
    let _ = with_offscreen(env, ext_id, |eng| eng.dispatch_ext_event(event, args.clone()));
    let ext_prefix = format!("chrome-extension://{ext_id}/");
    PAGES.with(|map| {
        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
        for p in pages {
            if let Ok(mut st) = p.try_borrow_mut() {
                if st.url.starts_with(&ext_prefix) {
                    st.js.dispatch_ext_event(event, args.clone());
                    st.flush_js_all();
                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                        st.relayout();
                    }
                }
            }
        }
    });
}

pub fn sync_exts_env(env: &Env, want: Vec<(String, PathBuf, bool, bool)>) {
    if let Ok(mut q) = PENDING_SYNC_EXTS.lock() {
        q.push_back(want);
    }
    let _ = env.worker_tx.send(WorkerCmd::SyncExts);
}

fn sync_exts_local(env: &EnvCore, want: Vec<(String, PathBuf, bool, bool)>) {
    let first_sync = !env.ext_initialized.replace(true);
    let events = env.ext.sync_with_events(want.clone());
    let event_map: HashMap<String, (String, Option<String>)> = events
        .into_iter()
        .map(|(id, reason, prev)| (id, (reason, prev)))
        .collect();
    {
        let mut known = env.known_ext_ids.borrow_mut();
        for (id, _dir, on, gone) in &want {
            if *gone {
                known.remove(id);
                post(Ev::Ext(ExtEv::Gone(id.clone())));
            } else if known.insert(id.clone()) && !first_sync {
                if env.ext.meta(id).is_some() {
                    post(Ev::Ext(ExtEv::Added(id.clone(), Ok(*on))));
                } else {
                    known.remove(id);
                    post(Ev::Ext(ExtEv::Added(
                        id.clone(),
                        Err(windows::core::Error::new(E_FAIL, "Failed to load extension")),
                    )));
                }
            }
        }
    }
    let enabled = env.ext.ext_ids_enabled();
    let mut enabled_sorted: Vec<String> = enabled.iter().cloned().collect();
    enabled_sorted.sort();
    let mut pending_side_effects = Vec::new();
    {
        let mut bg_map = env.bg_engines.borrow_mut();
        let mut mod_map = env.bg_modules.borrow_mut();
        let mut sw_hib = env.sw_hibernation.borrow_mut();
        let removed_ids: Vec<String> = bg_map
            .keys()
            .filter(|id| !enabled.contains(*id))
            .cloned()
            .collect();
        bg_map.retain(|id, _| enabled.contains(id));
        mod_map.retain(|id, _| enabled.contains(id));
        for id in &removed_ids {
            sw_hib.unregister(id);
        }
        for (id, _, on, gone) in &want {
            if *gone || !*on {
                sw_hib.unregister(id);
            }
        }
        for id in enabled_sorted {
            let already_live = bg_map.contains_key(&id);
            let already_hibernated = sw_hib.is_hibernated(&id);
            if !already_live && (!already_hibernated || event_map.contains_key(&id)) {
                if let Some(spec) = env.ext.bg_load_spec(&id) {
                    let is_mv3_sw = spec.is_sw && is_mv3_sw_ext(env, &id);
                    let lifecycle = event_map
                        .get(&id)
                        .map(|(r, p)| (r.as_str(), p.as_deref()));
                    let (eng, mg_opt, out) = start_bg_worker(env, &id, spec, lifecycle);
                    let boot_ports = eng.ctx.ext_ports.len();
                    pending_side_effects.push((id.clone(), out));
                    if let Some(mg) = mg_opt {
                        mod_map.insert(id.clone(), mg);
                    }
                    bg_map.insert(id.clone(), eng);
                    if is_mv3_sw {
                        sw_hib.register(&id, Instant::now());
                        for _ in 0..boot_ports {
                            sw_hib.inc_ports(&id);
                        }
                    }
                }
            }
        }
    }
    env.bg_ws_txs.borrow_mut().retain(|(eid, _), _| enabled.contains(eid));
    env.offscreen_engines.borrow_mut().retain(|id, _| enabled.contains(id));
    env.offscreen_modules.borrow_mut().retain(|id, _| enabled.contains(id));
    env.offscreen_ws_txs.borrow_mut().retain(|(eid, _), _| enabled.contains(eid));
    env.port_owners.borrow_mut().retain(|_, ((eid, _), _, _)| enabled.contains(eid));
    env.port_initiators.borrow_mut().retain(|_, ((eid, _), _, _)| enabled.contains(eid));
    env.pending_async_replies.borrow_mut().retain(|_, (_, _, (eid, _), _)| enabled.contains(eid));
    env.host_rpc_waiters.borrow_mut().retain(|_, t| match t {
        JsTarget::Background(eid)
        | JsTarget::Offscreen(eid)
        | JsTarget::ContentScript(_, (eid, _))
        | JsTarget::SubFrameWorld(_, _, (eid, _)) => enabled.contains(eid),
        JsTarget::Page(_) | JsTarget::SubFrame(_, _) => true,
    });
    let disabled_ext_ids: Vec<String> = {
        let mut ids: HashSet<String> = env
            .pending_script_evals
            .borrow()
            .values()
            .filter(|e| !enabled.contains(&e.ext_id))
            .map(|e| e.ext_id.clone())
            .collect();
        for (id, _, on, gone) in &want {
            if *gone || !*on {
                ids.insert(id.clone());
            }
        }
        ids.into_iter().collect()
    };
    for eid in &disabled_ext_ids {
        cancel_pending_script_evals(env, None, None, Some(eid));
    }
    PAGES.with(|map| {
        let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
        for p in pages {
            if let Ok(mut st) = p.try_borrow_mut() {
                st.ext_worlds.retain(|(eid, _), _| enabled.contains(eid));
                let mut any_sf_sheet_rm = false;
                for sf in st.subframes.values_mut() {
                    sf.ext_worlds.retain(|(eid, _), _| enabled.contains(eid));
                    let sf_before = sf.injected_ext_sheets.len();
                    sf.injected_ext_sheets.retain(|((oid, _), _)| enabled.contains(oid));
                    if sf.injected_ext_sheets.len() != sf_before {
                        let mut merged: Vec<Rc<CssSheet>> = sf
                            .doc
                            .borrow()
                            .inline_styles()
                            .into_iter()
                            .map(|s| Rc::new(css::parse_css_with_base(&s, Some(sf.url.clone()))))
                            .collect();
                        merged.extend(sf.ext_sheets.iter().cloned());
                        merged.extend(sf.injected_ext_sheets.iter().map(|(_, s)| Rc::clone(s)));
                        sf.sheets = merged;
                        sf.dirty = true;
                        any_sf_sheet_rm = true;
                    }
                }
                let before = st.sheets.len();
                st.sheets.retain(|(owner, _)| !matches!(owner, Some((oid, _)) if oid != "__page__" && oid != "__madify__" && !enabled.contains(oid)));
                if st.sheets.len() != before {
                    st.sheets_version = st.sheets_version.wrapping_add(1);
                    if !st.suspended {
                        st.relayout();
                    }
                } else if any_sf_sheet_rm && !st.suspended {
                    st.mark_dirty();
                }
            }
        }
    });
    for (id, out) in pending_side_effects {
        flush_bg_outputs(env, &id, out);
    }
}

pub fn reload_ext_env(env: &Env, id: String, dir: &Path, on: bool, quiet: bool) {
    if let Ok(mut q) = PENDING_RELOAD_EXTS.lock() {
        q.push_back((id.clone(), dir.to_path_buf(), on, quiet));
    }
    let _ = env.worker_tx.send(WorkerCmd::ReloadExt(id));
}

fn reload_ext_local(env: &EnvCore, id: String, dir: &Path, on: bool, quiet: bool) {
    let ev_opt = env.ext.reload_ext_with_event(id.clone(), dir, on, false);
    let ok = if on { ev_opt.is_some() } else { env.ext.meta(&id).is_some() };
    if ok {
        env.bg_engines.borrow_mut().remove(&id);
        env.bg_modules.borrow_mut().remove(&id);
        env.sw_hibernation.borrow_mut().unregister(&id);
        env.bg_ws_txs.borrow_mut().retain(|(eid, _), _| eid != &id);
        env.offscreen_engines.borrow_mut().remove(&id);
        env.offscreen_modules.borrow_mut().remove(&id);
        env.offscreen_ws_txs.borrow_mut().retain(|(eid, _), _| eid != &id);
        env.port_owners.borrow_mut().retain(|_, ((eid, _), _, _)| eid != &id);
        env.port_initiators.borrow_mut().retain(|_, ((eid, _), _, _)| eid != &id);
        env.pending_async_replies.borrow_mut().retain(|_, (_, _, (eid, _), _)| eid != &id);
        env.host_rpc_waiters.borrow_mut().retain(|_, t| match t {
            JsTarget::Background(eid)
            | JsTarget::Offscreen(eid)
            | JsTarget::ContentScript(_, (eid, _))
            | JsTarget::SubFrameWorld(_, _, (eid, _)) => eid != &id,
            JsTarget::Page(_) | JsTarget::SubFrame(_, _) => true,
        });
        cancel_pending_script_evals(env, None, None, Some(&id));
        PAGES.with(|map| {
            let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
            for p in pages {
                if let Ok(mut st) = p.try_borrow_mut() {
                    st.ext_worlds.retain(|(eid, _), _| eid != &id);
                    let mut any_sf_sheet_rm = false;
                    for sf in st.subframes.values_mut() {
                        sf.ext_worlds.retain(|(eid, _), _| eid != &id);
                        let sf_before = sf.injected_ext_sheets.len();
                        sf.injected_ext_sheets.retain(|((oid, _), _)| oid != &id);
                        if sf.injected_ext_sheets.len() != sf_before {
                            let mut merged: Vec<Rc<CssSheet>> = sf
                                .doc
                                .borrow()
                                .inline_styles()
                                .into_iter()
                                .map(|s| Rc::new(css::parse_css_with_base(&s, Some(sf.url.clone()))))
                                .collect();
                            merged.extend(sf.ext_sheets.iter().cloned());
                            merged.extend(sf.injected_ext_sheets.iter().map(|(_, s)| Rc::clone(s)));
                            sf.sheets = merged;
                            sf.dirty = true;
                            any_sf_sheet_rm = true;
                        }
                    }
                    let before = st.sheets.len();
                    st.sheets.retain(|(owner, _)| !matches!(owner, Some((oid, _)) if oid == &id));
                    if st.sheets.len() != before {
                        st.sheets_version = st.sheets_version.wrapping_add(1);
                        if !st.suspended {
                            st.relayout();
                        }
                    } else if any_sf_sheet_rm && !st.suspended {
                        st.mark_dirty();
                    }
                }
            }
        });
        if on {
            if let Some(spec) = env.ext.bg_load_spec(&id) {
                let is_mv3_sw = spec.is_sw && is_mv3_sw_ext(env, &id);
                let lifecycle = ev_opt
                    .as_ref()
                    .map(|(r, p)| (r.as_str(), p.as_deref()));
                let (eng, mg_opt, out) = start_bg_worker(env, &id, spec, lifecycle);
                let boot_ports = eng.ctx.ext_ports.len();
                if let Some(mg) = mg_opt {
                    env.bg_modules.borrow_mut().insert(id.clone(), mg);
                }
                env.bg_engines.borrow_mut().insert(id.clone(), eng);
                if is_mv3_sw {
                    env.sw_hibernation.borrow_mut().register(&id, Instant::now());
                    sync_sw_bg_ports(env, &id, boot_ports);
                }
                flush_bg_outputs(env, &id, out);
            }
        }
        if !quiet { post(Ev::Ext(ExtEv::Reloaded(id, Ok(())))); }
    } else {
        post(Ev::Ext(ExtEv::Reloaded(id, Err(windows::core::Error::from(E_FAIL)))));
    }
}

fn dispatch_action_click_local(env: &EnvCore, ext_id: &str, tab_id: u64) {
    let tab_obj = env.ext.tab_json_by_id(tab_id).unwrap_or_else(|| json!({ "id": tab_id }));
    dispatch_ext_event_to_ext(env, ext_id, "action.onClicked", vec![tab_obj]);
}

pub fn dispatch_action_click(ext_id: &str, tab_id: u64) {
    if let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) {
        dispatch_action_click_local(&env, ext_id, tab_id);
    } else {
        send_worker_cmd(WorkerCmd::ActionClick {
            ext_id: ext_id.to_string(),
            tab_id,
        });
    }
}

pub fn dispatch_ext_command(
    ctrl: bool,
    alt: bool,
    shift: bool,
    vk: u32,
    active_tab_id: Option<u64>,
) -> Option<String> {
    if let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) {
        if env.private {
            return None;
        }
        let matches = env.ext.match_command(ctrl, alt, shift, vk);
        if matches.is_empty() {
            return None;
        }
        for (ext_id, cmd_name) in &matches {
            if matches!(
                cmd_name.as_str(),
                "_execute_action" | "_execute_browser_action" | "_execute_page_action"
            ) {
                return Some(ext_id.clone());
            }
        }
        let tab_arg = active_tab_id.and_then(|tid| env.ext.tab_json_by_id(tid));
        for (ext_id, cmd_name) in matches {
            let mut args = vec![json!(cmd_name)];
            if let Some(ref tab_json) = tab_arg {
                args.push(tab_json.clone());
            }
            dispatch_ext_event_to_ext(&env, &ext_id, "commands.onCommand", args);
        }
        return Some(String::new());
    }
    let (ext, private, tx) = WORKER_RUNTIME
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|rt| (rt.ext.clone(), rt.private, rt.tx.clone())))?;
    if private {
        return None;
    }
    let matches = ext.match_command(ctrl, alt, shift, vk);
    if matches.is_empty() {
        return None;
    }
    for (ext_id, cmd_name) in &matches {
        if matches!(
            cmd_name.as_str(),
            "_execute_action" | "_execute_browser_action" | "_execute_page_action"
        ) {
            return Some(ext_id.clone());
        }
    }
    let tid = active_tab_id.unwrap_or(0);
    for (ext_id, cmd_name) in matches {
        let _ = tx.send(WorkerCmd::DispatchExtCommand {
            ext_id,
            cmd_name,
            tab_id: tid,
        });
    }
    Some(String::new())
}

fn dispatch_context_menu_click(env: &EnvCore, ext_id: &str, menu_id: &str, tab_id: u64, info: Value) {
    let mut payload = info;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("menuItemId".into(), json!(menu_id));
    }
    let tab_obj = env.ext.tab_json_by_id(tab_id).unwrap_or_else(|| json!({ "id": tab_id }));
    dispatch_ext_event_to_ext(env, ext_id, "contextMenus.onClicked", vec![payload, tab_obj]);
}

fn start_bg_worker(
    env: &EnvCore,
    id: &str,
    spec: BgLoadSpec,
    lifecycle: Option<(&str, Option<&str>)>,
) -> (JsEngine, Option<ModuleGraph>, EngineOutputs) {
    let (doc_opt, bg_url) = if let Some((ref page_html, ref page_url)) = spec.page_html {
        let doc = html::parse_html(page_html);
        (Some(Rc::new(RefCell::new(doc))), page_url.clone())
    } else {
        let u = spec
            .entries
            .first()
            .map(|e| e.url.clone())
            .unwrap_or_else(|| format!("chrome-extension://{id}/"));
        (None, u)
    };
    let mut eng = JsEngine::new(doc_opt, &bg_url, Some(env.ext.clone()), Some(id));
    if !env.private {
        eng.set_indexed_db(env.indexed_db.clone());
        eng.set_cache_storage(env.cache_storage.clone());
    }
    configure_js(
        &mut eng,
        env.jar.clone(),
        env.local_storage.clone(),
        None,
        None,
        GLOBAL_ADBLOCK.load(Ordering::Relaxed),
        None,
    );
    let mut mg = ModuleGraph::default();
    let mut used_modules = false;
    for entry in spec.entries {
        if entry.code.trim().is_empty() {
            continue;
        }
        if entry.is_module {
            used_modules = true;
            mg.entries.push(entry.url.clone());
            let mut queue = mg.register_source(entry.url, entry.code);
            while let Some(dep_url) = queue.pop() {
                let loaded = ParsedUrl::parse(&dep_url)
                    .filter(|u| u.scheme == "chrome-extension")
                    .and_then(|p| {
                        let rel = percent_decode(p.path.trim_start_matches('/'));
                        env.ext.read_file(&p.host, &rel)
                    })
                    .and_then(|(db, _)| String::from_utf8(db).ok());
                if let Some(ds) = loaded {
                    queue.extend(mg.register_source(dep_url, ds));
                } else {
                    mg.failed.insert(dep_url);
                }
            }
            mg.eval_ready(&mut eng);
        } else {
            let _ = eng.eval(&entry.code);
        }
    }
    if spec.is_sw {
        eng.dispatch_window_event("install");
        eng.dispatch_window_event("activate");
    }
    match lifecycle {
        Some(("install", _)) => {
            eng.dispatch_ext_event("runtime.onInstalled", vec![json!({ "reason": "install" })]);
        }
        Some(("update", prev)) => {
            eng.dispatch_ext_event(
                "runtime.onInstalled",
                vec![json!({ "reason": "update", "previousVersion": prev.unwrap_or("") })],
            );
        }
        Some(("startup", _)) => {
            eng.dispatch_ext_event("runtime.onStartup", Vec::new());
        }
        _ => {}
    }
    let out = drain_engine_outputs(&mut eng);
    (eng, used_modules.then_some(mg), out)
}

pub fn ext_badge(ext_id: &str, tab_id: Option<u64>) -> Option<(String, u32, u32)> {
    with_active_ext(|ext| ext.badge_for(ext_id, tab_id)).flatten()
}

pub fn ext_popup(ext_id: &str, tab_id: Option<u64>) -> Option<String> {
    with_active_ext(|ext| ext.popup_for(ext_id, tab_id)).flatten()
}

pub fn ext_title(ext_id: &str, tab_id: Option<u64>) -> Option<String> {
    with_active_ext(|ext| ext.title_for(ext_id, tab_id)).flatten()
}

pub fn ext_has_bg_action(id: &str) -> bool {
    with_active_ext(|ext| ext.has_bg_action(id)).unwrap_or(false)
}

pub fn shutdown() {
    UI_MEDIA_TIMER_ARMED.store(false, Ordering::Release);
    let raw = main_hwnd_raw();
    if raw != 0 {
        unsafe { let _ = KillTimer(Some(HWND(raw as _)), TIMER_LOOP_ID); }
    }
    shutdown_worker_only();
    engine_bridge::clear_ui_tabs();
    clear_local_engine_state();
    gpu::shutdown_gpu_tls();
    os_d2d::shutdown_d2d_tls();
}

fn clear_local_engine_state() {
    PAGES.with(|m| {
        for (&hwnd_key, p) in m.borrow().iter() {
            os_uia::remove_uia_snapshot(hwnd_key);
            if let Ok(mut st) = p.try_borrow_mut() {
                st.clear_published_blobs();
                st.media_nodes.clear();
                st.media_snaps.clear();
                st.media_meta_emitted.clear();
                st.pending_media_ops.clear();
                st.ws_txs.clear();
                st.subframes.clear();
            }
        }
        m.borrow_mut().clear();
    });
    PAGE_META.with(|m| m.borrow_mut().clear());
    ACTIVE_ENV.with(|e| {
        if let Some(env) = e.borrow().as_ref() {
            env.bg_engines.borrow_mut().clear();
            env.bg_modules.borrow_mut().clear();
            env.bg_ws_txs.borrow_mut().clear();
            env.offscreen_engines.borrow_mut().clear();
            env.offscreen_modules.borrow_mut().clear();
            env.offscreen_ws_txs.borrow_mut().clear();
            env.deferred_ext_msgs.borrow_mut().clear();
            env.deferred_host_replies.borrow_mut().clear();
            env.host_rpc_waiters.borrow_mut().clear();
            env.pending_script_evals.borrow_mut().clear();
            env.script_eval_tokens.borrow_mut().clear();
            env.pending_async_replies.borrow_mut().clear();
            env.port_owners.borrow_mut().clear();
            env.port_initiators.borrow_mut().clear();
            *env.site_instances.borrow_mut() = SiteInstanceManager::default();
            *env.sw_hibernation.borrow_mut() = SwHibernationTracker::default();
            env.pending_net_events.borrow_mut().clear();
        }
        *e.borrow_mut() = None;
    });
}

fn compute_next_worker_timeout(env: &EnvCore) -> Duration {
    if !env.pending_net_events.borrow().is_empty() {
        return Duration::ZERO;
    }
    let mut earliest = env.ext.next_alarm_deadline();
    for bg in env.bg_engines.borrow().values() {
        if let Some(d) = bg.next_timer_deadline() {
            earliest = Some(earliest.map_or(d, |cur| cur.min(d)));
        }
    }
    for eng in env.offscreen_engines.borrow().values() {
        if let Some(d) = eng.next_timer_deadline() {
            earliest = Some(earliest.map_or(d, |cur| cur.min(d)));
        }
    }
    let now = Instant::now();
    let mut has_immediate = false;
    PAGES.with(|map| {
        for p in map.borrow().values() {
            if let Ok(st) = p.try_borrow() {
                if st.suspended { continue; }
                let bg_floor = if st.tab_visible {
                    None
                } else {
                    Some(st.last_bg_tick.map_or(now, |t| t + BG_TAB_TIMER_CADENCE))
                };
                if st.modules.has_deferred_evals {
                    if let Some(floor) = bg_floor {
                        earliest = Some(earliest.map_or(floor, |cur| cur.min(floor)));
                    } else {
                        has_immediate = true;
                        break;
                    }
                }
                if let Some((due, _, _)) = st.meta_refresh {
                    earliest = Some(earliest.map_or(due, |cur| cur.min(due)));
                }
                for &due in &st.measure_deadlines {
                    earliest = Some(earliest.map_or(due, |cur| cur.min(due)));
                }
                if let Some(d) = st.js.next_timer_deadline() {
                    let eff = bg_floor.map_or(d, |floor| d.max(floor));
                    earliest = Some(earliest.map_or(eff, |cur| cur.min(eff)));
                }
                for w in st.ext_worlds.values() {
                    if let Some(d) = w.next_timer_deadline() {
                        let eff = bg_floor.map_or(d, |floor| d.max(floor));
                        earliest = Some(earliest.map_or(eff, |cur| cur.min(eff)));
                    }
                }
                for sf in st.subframes.values() {
                    if let Some(d) = sf.js.next_timer_deadline() {
                        let eff = bg_floor.map_or(d, |floor| d.max(floor));
                        earliest = Some(earliest.map_or(eff, |cur| cur.min(eff)));
                    }
                    for w in sf.ext_worlds.values() {
                        if let Some(d) = w.next_timer_deadline() {
                            let eff = bg_floor.map_or(d, |floor| d.max(floor));
                            earliest = Some(earliest.map_or(eff, |cur| cur.min(eff)));
                        }
                    }
                }
            }
        }
    });
    if has_immediate {
        return Duration::ZERO;
    }
    let cap = Duration::from_millis(2000);
    match earliest {
        Some(due) => due.saturating_duration_since(now).min(cap),
        None => cap,
    }
}

fn flush_dirty_frames() {
    let pages: Vec<Rc<RefCell<PageState>>> = PAGES.with(|map| map.borrow().values().cloned().collect());
    for p in pages {
        let Ok(mut st) = p.try_borrow_mut() else { continue };
        st.flush_media_ops();
        if st.frame_dirty && st.tab_visible && !st.suspended {
            st.frame_dirty = false;
            let (frame, ime_rect) = st.build_committed_frame();
            let cursor = to_bridge_cursor(st.cursor);
            let hwnd_key = st.hwnd_key;
            let url = Some(st.url.clone());
            let zoom = Some(st.zoom as f64);
            engine_bridge::post_ui_msg(UiMsg::CommitFrame {
                hwnd_key,
                frame,
                cursor,
                ime_rect,
                url,
                zoom,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn create_page_local(
    env: &EnvCore,
    hwnd_key: isize,
    tab_id: u64,
    private: bool,
    burn: bool,
    w: i32,
    h: i32,
    dpi: u32,
    jar: Arc<CookieJar>,
) {
    let local_storage = if burn { OriginStorage::new(None) } else { env.local_storage.clone() };
    let session_storage = OriginStorage::new(None);
    let layout_bridge = Rc::new(RefCell::new(LayoutBridge::default()));
    let media_states = Rc::new(RefCell::new(HashMap::new()));
    let doc = Rc::new(RefCell::new(Document::new()));
    let ext_opt = if private { None } else { Some(env.ext.clone()) };
    let mut js = JsEngine::new_with_session(
        Some(doc.clone()),
        "about:blank",
        ext_opt,
        None,
        Some(local_storage.clone()),
        Some(session_storage.clone()),
        false,
    );
    if !private && !burn {
        js.set_indexed_db(env.indexed_db.clone());
        js.set_cache_storage(env.cache_storage.clone());
    }
    configure_js(
        &mut js,
        jar.clone(),
        local_storage.clone(),
        Some(layout_bridge.clone()),
        Some(media_states.clone()),
        ADBLOCK.get(),
        Some(PAGE_JS_EXEC_BUDGET_MS),
    );
    js.set_shared_mutation_pump(true);
    js.set_caller_tab_id(Some(tab_id));
    let (dark, paper_rgb) = LOOK.get();
    let eff_dpi = dpi.max(96);
    let init_scale = (eff_dpi as f32 / 96.0).max(1.0);
    let sync_layout_snap = Rc::new(RefCell::new(SyncLayoutSnap::new(
        dark,
        w.max(1) as f32,
        h.max(1) as f32,
        init_scale,
    )));
    let sync_fonts = Rc::new(RefCell::new(FontCache::default()));
    let state = Rc::new(RefCell::new(PageState {
        tab_id,
        hwnd_key,
        env: env.clone(),
        burn,
        private,
        tab_visible: true,
        paper_rgb,
        dpi: eff_dpi,
        frame_dirty: false,
        jar,
        local_storage,
        session_storage,
        layout_bridge,
        sync_layout_snap,
        sync_fonts,
        media_states,
        media_nodes: HashSet::new(),
        media_snaps: HashMap::new(),
        media_meta_emitted: HashSet::new(),
        pending_media_ops: Vec::new(),
        media_fetch_retried: HashSet::new(),
        select_defaults: HashMap::new(),
        autoplay_started: HashSet::new(),
        last_audio_playing: false,
        tab_muted: false,
        pip_node: None,
        fullscreen_node: None,
        box_scrolls: HashMap::new(),
        ws_txs: HashMap::new(),
        doc,
        raw_html: String::new(),
        sheets: Vec::new(),
        sheets_version: 0,
        compiled_style_index: None,
        style_index_key: (0, false, 0, 0),
        prev_match_state: dom::MatchState::default(),
        layout_cache: layout::LayoutCache::new(),
        img_version: 0,
        last_layout_key: (0, 0, 0, None, 0, 0),
        relayout_count: 0,
        loaded_css: HashMap::new(),
        inline_sheet_cache: HashMap::new(),
        last_style_sig: 0,
        layout: None,
        total_w: 0.0,
        total_h: 0.0,
        images: HashMap::new(),
        image_order: VecDeque::new(),
        svg_scales: HashMap::new(),
        requested_images: HashSet::new(),
        requested_css: HashSet::new(),
        favicon_queue: VecDeque::new(),
        seen_scripts: HashSet::new(),
        last_title: String::new(),
        in_observer_flush: false,
        csp: CspPolicySet::default(),
        ext_style_nodes: HashSet::new(),
        js,
        ext_worlds: HashMap::new(),
        ready_state: "complete",
        subframes: HashMap::new(),
        next_frame_id: 1,
        requested_iframes: HashMap::new(),
        focused_subframe: None,
        focused_subframe_sel_all: false,
        requested_fonts: HashSet::new(),
        modules: ModuleGraph::default(),
        pending_scripts: VecDeque::new(),
        waiting_script: None,
        defer_scripts: Vec::new(),
        base_url_override: None,
        last_dom_ver: 0,
        doc_seq: 0,
        pending_nav: None,
        pending_nav_is_post: false,
        subresource_cache_mode: CacheMode::Default,
        pending_replace: false,
        pending_hist_idx: None,
        pending_transition: "link",
        ready_dispatched: false,
        pending_hash: None,
        opened_by_script: false,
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
        vw: w.max(1),
        vh: h.max(1),
        hovered: None,
        focused: None,
        focused_caret: 0,
        focused_sel: None,
        focused_initial_val: String::new(),
        active: None,
        mouse_down_node: None,
        mouse_down_pos: (0.0, 0.0),
        cursor: CursorKind::Default,
        drag_start: None,
        selection: None,
        last_mouse: (0, 0),
        find_open: false,
        find_focused: false,
        find_sel_all: false,
        find_query: String::new(),
        find_matches: Vec::new(),
        find_idx: 0,
        ime_preedit: String::new(),
        ime_composing: false,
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
        pending_context_menu: None,
        pending_select_menu: None,
        measure_deadlines: Vec::new(),
        published_blobs: Vec::new(),
        last_bg_tick: None,
        suspended: false,
    }));
    state.borrow().install_sync_layout_hook();
    PAGES.with(|m| { m.borrow_mut().insert(hwnd_key, state); });
    PAGE_META.with(|m| { m.borrow_mut().insert(hwnd_key, (tab_id, None)); });
}

fn close_page_local(hwnd_key: isize) {
    let page_opt = PAGES.with(|p| p.borrow_mut().remove(&hwnd_key));
    PAGE_META.with(|p| { p.borrow_mut().remove(&hwnd_key); });
    os_uia::remove_uia_snapshot(hwnd_key);
    let Some(state) = page_opt else {
        ACTIVE_ENV.with(|e| {
            if let Some(env) = e.borrow().as_ref() {
                if let Ok(mut sites) = env.site_instances.try_borrow_mut() {
                    sites.remove_tab(hwnd_key);
                }
            }
        });
        return;
    };
    let (env, tab_id, burn, jar, ls, ss, had_audio, had_fs) = {
        let mut st = state.borrow_mut();
        st.clear_published_blobs();
        st.media_nodes.clear();
        st.media_snaps.clear();
        st.media_meta_emitted.clear();
        st.pending_media_ops.clear();
        st.media_states.borrow_mut().clear();
        st.pip_node = None;
        st.ws_txs.clear();
        st.subframes.clear();
        st.requested_iframes.clear();
        let ha = st.last_audio_playing;
        st.last_audio_playing = false;
        let hf = st.fullscreen_node.take().is_some();
        (
            st.env.clone(),
            st.tab_id,
            st.burn,
            st.jar.clone(),
            st.local_storage.clone(),
            st.session_storage.clone(),
            ha,
            hf,
        )
    };
    cleanup_tab_ext_state(&env, tab_id);
    if had_audio { post(Ev::Audio(tab_id, false)); }
    if had_fs { post(Ev::PageFullscreen(tab_id, false)); }
    ss.clear();
    if burn {
        jar.clear();
        ls.clear();
    }
    if let Ok(mut sites) = env.site_instances.try_borrow_mut() {
        sites.remove_tab(hwnd_key);
    }
    env.ext.clear_tab_action_state(tab_id);
    env.ext.clear_tab_dnr_state(tab_id);
    env.ext.remove_tab_frames(tab_id);
}

#[allow(clippy::too_many_arguments)]
fn run_engine_worker_loop(
    ext: Arc<ExtRuntime>,
    jar: Arc<CookieJar>,
    local_storage: Arc<OriginStorage>,
    indexed_db: Arc<IndexedDbStore>,
    cache_storage: Arc<CacheStorageDb>,
    private: bool,
    init_adblock: bool,
    init_look: (bool, u32),
    init_tr_cfg: (String, bool),
    init_dns: String,
    cmd_rx: mpsc::Receiver<WorkerCmd>,
    cmd_tx: mpsc::Sender<WorkerCmd>,
    register_global_net_hooks: bool,
    tid_out: Option<mpsc::Sender<std::thread::ThreadId>>,
) {
    if let Some(tx) = tid_out {
        let _ = tx.send(std::thread::current().id());
    }
    ADBLOCK.set(init_adblock);
    LOOK.set(init_look);
    TR_CFG.with(|c| *c.borrow_mut() = init_tr_cfg);
    DNS_ON.with(|d| *d.borrow_mut() = init_dns);
    let (net_tx, net_rx) = mpsc::channel();
    let wake_pending = Arc::new(AtomicBool::new(false));
    let waker = NetWaker {
        tx: Some(cmd_tx.clone()),
        pending: wake_pending.clone(),
    };
    if register_global_net_hooks && !private {
        let tx_cookie = net_tx.clone();
        let wk_cookie = waker.clone();
        jar.set_on_change(Arc::new(move |info| {
            let _ = tx_cookie.send(NetEvent::CookieChanged(info));
            wk_cookie.wake();
        }));
        let tx_wr = net_tx.clone();
        let wk_wr = waker.clone();
        net::set_web_request_sink(Some(Arc::new(move |ev, details| {
            let _ = tx_wr.send(NetEvent::WebRequest { event: ev.to_string(), details });
            wk_wr.wake();
        })));
        let worker_tid = std::thread::current().id();
        let tx_block = net_tx.clone();
        let wk_block = waker.clone();
        net::set_web_request_blocking_hook(Some(Arc::new(move |ev, details| {
            if std::thread::current().id() == worker_tid {
                return None;
            }
            let (rtx, rrx) = mpsc::sync_channel::<Option<Value>>(1);
            if tx_block
                .send(NetEvent::WebRequestBlocking {
                    event: ev.to_string(),
                    details,
                    reply_tx: rtx,
                })
                .is_err()
            {
                return None;
            }
            wk_block.wake();
            rrx.recv_timeout(Duration::from_millis(500)).ok().flatten()
        })));
    }
    let env: EnvCore = Rc::new(EngineEnvCore {
        ext,
        jar,
        local_storage,
        indexed_db,
        cache_storage,
        private,
        ext_initialized: Cell::new(false),
        known_ext_ids: RefCell::new(HashSet::new()),
        bg_engines: RefCell::new(HashMap::new()),
        bg_modules: RefCell::new(HashMap::new()),
        bg_ws_txs: RefCell::new(HashMap::new()),
        offscreen_engines: RefCell::new(HashMap::new()),
        offscreen_modules: RefCell::new(HashMap::new()),
        offscreen_ws_txs: RefCell::new(HashMap::new()),
        pending_async_replies: RefCell::new(HashMap::new()),
        deferred_ext_msgs: RefCell::new(VecDeque::new()),
        deferred_host_replies: RefCell::new(VecDeque::new()),
        host_rpc_waiters: RefCell::new(HashMap::new()),
        pending_script_evals: RefCell::new(HashMap::new()),
        script_eval_tokens: RefCell::new(HashMap::new()),
        next_script_token: Cell::new(0x4000_0000_0000_0001),
        next_reply_id: Cell::new(1),
        port_owners: RefCell::new(HashMap::new()),
        port_initiators: RefCell::new(HashMap::new()),
        site_instances: RefCell::new(SiteInstanceManager::default()),
        sw_hibernation: RefCell::new(SwHibernationTracker::default()),
        pending_net_events: RefCell::new(VecDeque::new()),
        net_rx: RefCell::new(net_rx),
        net_tx,
        wake_tx: Some(cmd_tx),
        wake_pending: wake_pending.clone(),
    });
    ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
    refresh_shared_memory_report(&env);

    let mut last_mem_refresh = Instant::now();
    let mut cmds: Vec<WorkerCmd> = Vec::with_capacity(32);
    let mut running = true;

    while running {
        let timeout = compute_next_worker_timeout(&env);
        if timeout.is_zero() {
            if let Ok(c) = cmd_rx.try_recv() {
                cmds.push(c);
            }
        } else {
            match cmd_rx.recv_timeout(timeout) {
                Ok(c) => cmds.push(c),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        while cmds.len() < 256 {
            match cmd_rx.try_recv() {
                Ok(c) => cmds.push(c),
                Err(_) => break,
            }
        }
        engine_bridge::coalesce_worker_cmds(&mut cmds);

        for cmd in cmds.drain(..) {
            match cmd {
                WorkerCmd::Shutdown => {
                    running = false;
                    break;
                }
                WorkerCmd::WakeNet => {}
                WorkerCmd::CreatePage {
                    hwnd_key,
                    tab_id,
                    private,
                    burn,
                    w,
                    h,
                    dpi,
                    jar,
                } => {
                    create_page_local(&env, hwnd_key, tab_id, private, burn, w, h, dpi, jar);
                    refresh_shared_memory_report(&env);
                    last_mem_refresh = Instant::now();
                }
                WorkerCmd::ClosePage { hwnd_key } => {
                    close_page_local(hwnd_key);
                    refresh_shared_memory_report(&env);
                    last_mem_refresh = Instant::now();
                }
                WorkerCmd::Input { hwnd_key, ev } => {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        handle_worker_input(&env, hwnd_key, ev);
                    }))
                    .is_err()
                    {
                        record_tab_site_crash(&env, hwnd_key, None);
                    }
                }
                WorkerCmd::PageOp { hwnd_key, cmd } => {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        handle_page_cmd(&env, hwnd_key, cmd);
                    }))
                    .is_err()
                    {
                        record_tab_site_crash(&env, hwnd_key, None);
                    }
                }
                WorkerCmd::MediaSnaps { hwnd_key, snaps } => {
                    if let Some(p) = PAGES.with(|m| m.borrow().get(&hwnd_key).cloned()) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            st.handle_media_snaps(snaps);
                        }
                    }
                }
                WorkerCmd::SetAdblock(on) => {
                    ADBLOCK.set(on);
                    sync_adblock_local();
                }
                WorkerCmd::SetLook(dark, paper_rgb) => {
                    LOOK.set((dark, paper_rgb));
                }
                WorkerCmd::SetTranslateCfg(lang, quick) => {
                    TR_CFG.with(|c| *c.borrow_mut() = (lang, quick));
                }
                WorkerCmd::SetDns(dns) => {
                    DNS_ON.with(|d| *d.borrow_mut() = dns.clone());
                    let _ = net::configure_doh(&dns);
                }
                WorkerCmd::SyncTabs(snaps) => {
                    sync_tabs_and_events_local(&env, snaps);
                }
                WorkerCmd::SyncExts => {
                    let want_opt = PENDING_SYNC_EXTS.lock().ok().and_then(|mut q| q.pop_front());
                    if let Some(want) = want_opt {
                        sync_exts_local(&env, want);
                    }
                }
                WorkerCmd::ReloadExt(id) => {
                    let spec_opt = PENDING_RELOAD_EXTS.lock().ok().and_then(|mut q| {
                        let pos = q.iter().position(|(qid, _, _, _)| qid == &id)?;
                        q.remove(pos)
                    });
                    if let Some((rid, dir, on, quiet)) = spec_opt {
                        reload_ext_local(&env, rid, &dir, on, quiet);
                    }
                }
                WorkerCmd::CreateOffscreen { ext_id, url, reason } => {
                    let reply_id = reason.parse::<u64>().unwrap_or(0);
                    create_offscreen_local(&env, ext_id, url, reply_id);
                }
                WorkerCmd::CloseOffscreen(ext_id) => {
                    let reply_id = PENDING_CLOSE_OFFSCREEN_REPLIES
                        .lock()
                        .ok()
                        .and_then(|mut q| {
                            let pos = q.iter().position(|(qid, _)| qid == &ext_id)?;
                            q.remove(pos).map(|(_, rid)| rid)
                        })
                        .unwrap_or(0);
                    close_offscreen_local(&env, &ext_id, reply_id);
                }
                WorkerCmd::HostRpcReply { reply_id, res } => {
                    resolve_host_rpc_reply_env(&env, reply_id, res);
                }
                WorkerCmd::BroadcastStorage { ext_id, area, changes } => {
                    broadcast_storage_changed_local(&env, &ext_id, &area, &changes);
                }
                WorkerCmd::BroadcastPermissions { ext_id, added, perms } => {
                    broadcast_permissions_changed_local(&env, &ext_id, added, &perms);
                }
                WorkerCmd::BroadcastTabMoved { tab_id, from, to } => {
                    broadcast_tab_moved_local(&env, tab_id, from, to);
                }
                WorkerCmd::BroadcastTabZoom { tab_id, old, new } => {
                    broadcast_tab_zoom_local(&env, tab_id, old, new);
                }
                WorkerCmd::ActionClick { ext_id, tab_id } => {
                    dispatch_action_click_local(&env, &ext_id, tab_id);
                }
                WorkerCmd::DispatchExtCommand { ext_id, cmd_name, tab_id } => {
                    let mut args = vec![json!(cmd_name)];
                    if tab_id != 0 {
                        if let Some(tab_json) = env.ext.tab_json_by_id(tab_id) {
                            args.push(tab_json);
                        }
                    }
                    dispatch_ext_event_to_ext(&env, &ext_id, "commands.onCommand", args);
                }
            }
        }
        if !running {
            break;
        }

        wake_pending.store(false, Ordering::SeqCst);
        tick_engine_local();
        flush_dirty_frames();

        if last_mem_refresh.elapsed() >= Duration::from_secs(2) {
            refresh_shared_memory_report(&env);
            last_mem_refresh = Instant::now();
        }
    }

    if register_global_net_hooks {
        net::set_web_request_sink(None);
        net::set_web_request_blocking_hook(None);
    }
    clear_local_engine_state();
    gpu::shutdown_gpu_tls();
    os_d2d::shutdown_d2d_tls();
}

pub fn tick_engine() {
    let prev_blocked = BLOCK_COUNT.get();
    let cur_blocked = GLOBAL_BLOCK_COUNT.load(Ordering::Relaxed) + net::blocked_total();
    BLOCK_COUNT.set(cur_blocked);
    if cur_blocked != prev_blocked {
        let raw = main_hwnd_raw();
        if raw != 0 {
            unsafe { let _ = InvalidateRect(Some(HWND(raw as _)), None, false); }
        }
    }
    let tx_opt = WORKER_RUNTIME
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|rt| rt.tx.clone()));
    engine_bridge::drain_ui_msgs(tx_opt.as_ref());
    let any_media = if let Some(ref tx) = tx_opt {
        engine_bridge::poll_ui_media(tx)
    } else {
        false
    };
    let raw = main_hwnd_raw();
    if raw != 0 {
        unsafe {
            let hwnd = Some(HWND(raw as _));
            if any_media {
                if !UI_MEDIA_TIMER_ARMED.swap(true, Ordering::AcqRel) {
                    SetTimer(hwnd, TIMER_LOOP_ID, 250, None);
                }
            } else if UI_MEDIA_TIMER_ARMED.swap(false, Ordering::AcqRel) {
                let _ = KillTimer(hwnd, TIMER_LOOP_ID);
            }
        }
    }
}

fn pump_page_timers(
    st: &mut PageState,
    now: Instant,
    tick_start: Instant,
    tick_budget: Duration,
    has_more_work: &mut bool,
    dirty_relayout_hwnds: &mut Vec<isize>,
) {
    if !st.measure_deadlines.is_empty() {
        let prev_len = st.measure_deadlines.len();
        st.measure_deadlines.retain(|&due| due > now);
        if st.measure_deadlines.len() < prev_len {
            let (w, h) = measure_popup_size(st);
            post(Ev::Ext(ExtEv::Size(w, h)));
        }
    }
    if st.modules.has_deferred_evals {
        let rem = tick_budget.saturating_sub(tick_start.elapsed());
        let prev_ns = st.modules.namespaces.len();
        let prev_fail = st.modules.failed.len();
        let more = {
            let s = &mut *st;
            s.modules.eval_ready_sliced(&mut s.js, rem.max(Duration::from_millis(1)), 2)
        };
        if more {
            *has_more_work = true;
        }
        if st.modules.namespaces.len() != prev_ns || st.modules.failed.len() != prev_fail || !more {
            st.flush_js_all();
            st.maybe_finish_document_ready();
            if st.doc.borrow().mutation_ver != st.last_dom_ver {
                if is_chrome_web_store(&st.url) {
                    scrub_chrome_web_store(&mut st.doc.borrow_mut());
                }
                st.emit_media_dom();
                mark_unique_hwnd(dirty_relayout_hwnds, st.hwnd_key);
                st.maybe_translate_dynamic_nodes();
            }
        }
    }
    let due_refresh = st
        .meta_refresh
        .as_ref()
        .is_some_and(|(due, _, _)| now >= *due)
        .then(|| st.meta_refresh.take().map(|(_, u, rep)| (u, rep)))
        .flatten();
    if let Some((target_url, replace)) = due_refresh {
        if target_url == st.url {
            st.start_http_nav(&target_url, false, replace);
        } else {
            st.navigate_opt(&target_url, !replace, replace);
        }
        return;
    }
    let mut ticked = st.js.tick_timers(now);
    if !st.ext_worlds.is_empty() {
        let before = st.snapshot_style_nodes_if_csp();
        for w in st.ext_worlds.values_mut() {
            if w.tick_timers(now) {
                ticked = true;
            }
        }
        st.record_new_ext_styles(before);
    }
    let sf_nodes: Vec<NodeId> = st.subframes.keys().copied().collect();
    let mut any_sf_dirty = false;
    for sf_nid in sf_nodes {
        let sf_ticked = st.subframes.get_mut(&sf_nid).is_some_and(|sf| {
            let before_v = sf.doc.borrow().mutation_ver;
            let mut t = sf.js.tick_timers(now);
            for w in sf.ext_worlds.values_mut() {
                if w.tick_timers(now) {
                    t = true;
                }
            }
            if t && sf.doc.borrow().mutation_ver != before_v {
                sf.dirty = true;
            }
            t
        });
        if sf_ticked {
            st.flush_subframe_messages(sf_nid);
            any_sf_dirty = true;
            ticked = true;
        }
    }
    let mut ext_dirty = false;
    for w in st.ext_worlds.values_mut() {
        ext_dirty |= w.take_canvas_dirty();
    }
    let canvas_dirty = st.js.take_canvas_dirty() || ext_dirty;
    if ticked {
        st.flush_js_all();
        if st.doc.borrow().mutation_ver != st.last_dom_ver {
            if is_chrome_web_store(&st.url) {
                scrub_chrome_web_store(&mut st.doc.borrow_mut());
            }
            st.emit_media_dom();
            mark_unique_hwnd(dirty_relayout_hwnds, st.hwnd_key);
        } else if canvas_dirty || any_sf_dirty {
            st.mark_dirty();
        }
    } else if canvas_dirty {
        st.mark_dirty();
    }
}

fn tick_engine_local() {
    let prev_blocked = BLOCK_COUNT.get();
    sync_adblock_flag();
    if BLOCK_COUNT.get() != prev_blocked {
        let raw = main_hwnd_raw();
        if raw != 0 {
            unsafe { let _ = PostMessageW(Some(HWND(raw as _)), WM_ENGINE, WPARAM(0), LPARAM(0)); }
        }
    }
    let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) else { return };
    let tick_start = Instant::now();
    let tick_budget = Duration::from_millis(TICK_ENGINE_BUDGET_MS);
    let mut processed_events = 0usize;
    let mut has_more_work = false;
    let mut dirty_relayout_hwnds: Vec<isize> = Vec::new();
    let mut dirty_hash_hwnds: Vec<isize> = Vec::new();
    let mut pages_cache: Option<Vec<Rc<RefCell<PageState>>>> = None;

    {
        let mut q = env.pending_net_events.borrow_mut();
        let rx = env.net_rx.borrow();
        let mut drained = 0usize;
        while drained < 256 {
            match rx.try_recv() {
                Ok(ev) => {
                    q.push_back(ev);
                    drained += 1;
                }
                Err(_) => break,
            }
        }
        if q.len() > 1 {
            let visible_tabs: HashSet<u64> = PAGES.with(|map| {
                map.borrow()
                    .values()
                    .filter_map(|p| {
                        p.try_borrow()
                            .ok()
                            .filter(|s| s.tab_visible && !s.suspended)
                            .map(|s| s.tab_id)
                    })
                    .collect()
            });
            if !visible_tabs.is_empty() {
                let mut priority = VecDeque::with_capacity(q.len());
                let mut background = VecDeque::new();
                while let Some(ev) = q.pop_front() {
                    let is_prio = ev
                        .target_tab_id()
                        .is_none_or(|tid| visible_tabs.contains(&tid));
                    if is_prio {
                        priority.push_back(ev);
                    } else {
                        background.push_back(ev);
                    }
                }
                priority.extend(background);
                *q = priority;
            }
        }
    }

    loop {
        let next_ev = {
            let from_pending = env.pending_net_events.borrow_mut().pop_front();
            from_pending.or_else(|| env.net_rx.borrow().try_recv().ok())
        };
        let Some(ev) = next_ev else { break };
        if processed_events > 0 && tick_start.elapsed() >= tick_budget {
            env.pending_net_events.borrow_mut().push_front(ev);
            has_more_work = true;
            break;
        }
        processed_events += 1;
        let pages = pages_cache.get_or_insert_with(|| {
            PAGES.with(|map| map.borrow().values().cloned().collect())
        });
        match ev {
            NetEvent::PageLoaded { tab_id, seq, url, result, preparsed } => {
                if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        let h = st.hwnd_key;
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            st.on_page_loaded(seq, url, result, preparsed);
                        }))
                        .is_err()
                        {
                            record_tab_site_crash(&env, h, Some(&st.url));
                        }
                        dirty_relayout_hwnds.retain(|&x| x != h);
                        dirty_hash_hwnds.retain(|&x| x != h);
                    }
                }
            }
            NetEvent::CssLoaded { tab_id, seq, req_url, base_url, sheet, byte_len, ok } => {
                if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.nav_seq == seq {
                            st.record_net_log(if ok { 200 } else { 0 }, &base_url, byte_len);
                            if ok {
                                if let Some(boxed_sheet) = sheet {
                                    let sheet = Rc::new(*boxed_sheet);
                                    st.queue_sheet_imports(seq, sheet.as_ref());
                                    st.queue_sheet_fonts(seq, sheet.as_ref());
                                    if base_url != req_url {
                                        st.loaded_css.insert(req_url.clone(), Rc::clone(&sheet));
                                        st.loaded_css.insert(base_url, sheet);
                                    } else {
                                        st.loaded_css.insert(req_url.clone(), sheet);
                                    }
                                    st.last_style_sig = 0;
                                    st.sync_dynamic_inline_styles();
                                    st.update_sync_layout_snap();
                                    mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                    if st.pending_hash.is_some() {
                                        mark_unique_hwnd(&mut dirty_hash_hwnds, st.hwnd_key);
                                    }
                                }
                            }
                            st.dispatch_subresource_ev("link", "href", &req_url, if ok { "load" } else { "error" });
                            st.flush_js_all();
                            if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                            }
                        }
                    }
                }
            }
            NetEvent::FontLoaded { tab_id, seq, family, weight, italic, unicode_range, bytes, fallback_urls } => {
                if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.nav_seq == seq {
                            if st.fonts.webfonts.register_ext(&family, weight, italic, unicode_range.as_deref(), &bytes).is_ok() {
                                st.fonts.clear_hfonts();
                                st.layout_cache.clear();
                                let root_id = st.doc.borrow().root;
                                st.doc.borrow_mut().mark_layout_dirty(root_id);
                                mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                            } else if !fallback_urls.is_empty() {
                                st.spawn_font_fetch(seq, family, weight, italic, unicode_range, fallback_urls);
                            }
                        }
                    }
                }
            }
            NetEvent::ImgLoaded { tab_id, seq, src, ct, decoded, bytes, byte_len, ok } => {
                if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.nav_seq == seq {
                            st.record_net_log(if ok { 200 } else { 0 }, &src, byte_len);
                            let (img_opt, svg_s) = if let Some(d) = decoded {
                                (Image::from_pbgra_owned(d.w, d.h, d.pbgra), None)
                            } else if ok && !bytes.is_empty() {
                                let scale = st.effective_scale();
                                decode_web_image(&bytes, &ct, scale)
                            } else {
                                (None, None)
                            };
                            if let Some(img) = img_opt {
                                let matched = st.register_decoded_img_with_svg_scale(&src, img, svg_s);
                                mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                for nid in matched {
                                    st.js.dispatch_event(nid, "load");
                                }
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                }
                            } else {
                                let matched = st.matching_img_nodes(&src);
                                if !matched.is_empty() {
                                    for nid in matched {
                                        st.js.dispatch_event(nid, "error");
                                    }
                                    st.flush_js_all();
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            NetEvent::ScriptLoaded { tab_id, seq, url, code, is_module, ok } => {
                if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.nav_seq == seq {
                            st.record_net_log(if ok { 200 } else { 0 }, &url, code.len());
                            if is_module {
                                let deps = st.modules.register_source(url.clone(), code);
                                for dep in deps { st.spawn_module_fetch(seq, dep); }
                                if !st.modules.has_deferred_evals {
                                    let rem = tick_budget.saturating_sub(tick_start.elapsed());
                                    let s = &mut *st;
                                    if s.modules.eval_ready_sliced(&mut s.js, rem.max(Duration::from_millis(1)), 2) {
                                        has_more_work = true;
                                    }
                                } else {
                                    has_more_work = true;
                                }
                            } else {
                                if ok && !code.is_empty() {
                                    let _ = st.js.eval(&code);
                                }
                                if st.waiting_script.as_deref() == Some(url.as_str()) {
                                    st.waiting_script = None;
                                    let _ = st.pump_scripts();
                                }
                            }
                            st.dispatch_subresource_ev("script", "src", &url, if ok { "load" } else { "error" });
                            st.flush_js_all();
                            st.maybe_finish_document_ready();
                            if is_chrome_web_store(&st.url) {
                                scrub_chrome_web_store(&mut st.doc.borrow_mut());
                            }
                            st.emit_media_dom();
                            mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                            st.maybe_translate_dynamic_nodes();
                        }
                    }
                }
            }
            NetEvent::ModuleDepLoaded { tab_id, seq, url, code, imports } => {
                if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.nav_seq == seq {
                            let ok = code.is_ok();
                            match code {
                                Ok(src) => {
                                    st.record_net_log(200, &url, src.len());
                                    let deps = st.modules.register_source_with_imports(url.clone(), src, imports);
                                    for dep in deps { st.spawn_module_fetch(seq, dep); }
                                }
                                Err(_) => {
                                    st.record_net_log(0, &url, 0);
                                    st.modules.mark_failed(url.clone());
                                }
                            }
                            if !st.modules.has_deferred_evals {
                                let rem = tick_budget.saturating_sub(tick_start.elapsed());
                                let s = &mut *st;
                                if s.modules.eval_ready_sliced(&mut s.js, rem.max(Duration::from_millis(1)), 2) {
                                    has_more_work = true;
                                }
                            } else {
                                has_more_work = true;
                            }
                            st.dispatch_subresource_ev("script", "src", &url, if ok { "load" } else { "error" });
                            st.flush_js_all();
                            st.maybe_finish_document_ready();
                            if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                st.emit_media_dom();
                                mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                st.maybe_translate_dynamic_nodes();
                            }
                        }
                    }
                }
            }
            NetEvent::IframeLoaded { tab_id, seq, node, url, html, parsed_doc, headers, ok } => {
                if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.on_iframe_loaded(seq, node, url, html, parsed_doc, headers, ok) {
                            st.flush_js_all();
                            if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                            } else {
                                st.mark_dirty();
                            }
                        }
                    }
                }
            }
            NetEvent::IframeCssLoaded { tab_id, seq, node, sheet, ok } => {
                if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.nav_seq == seq && ok {
                            if let (Some(boxed_sheet), Some(sf)) = (sheet, st.subframes.get_mut(&node)) {
                                let sheet = Rc::new(*boxed_sheet);
                                sf.ext_sheets.push(Rc::clone(&sheet));
                                sf.sheets.push(sheet);
                                sf.dirty = true;
                                st.mark_dirty();
                            }
                        }
                    }
                }
            }
            NetEvent::IframeImgLoaded { tab_id, seq, node, src, resolved, ct, decoded, bytes, ok } => {
                if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.nav_seq == seq && ok && (decoded.is_some() || !bytes.is_empty()) {
                            let scale = st.effective_scale();
                            let (img_opt, svg_s) = if let Some(d) = decoded {
                                (Image::from_pbgra_owned(d.w, d.h, d.pbgra), None)
                            } else {
                                decode_web_image(&bytes, &ct, scale)
                            };
                            if let Some(img) = img_opt {
                                if let Some(sf) = st.subframes.get_mut(&node) {
                                    let rc_img = Rc::new(img);
                                    if let Some(s) = svg_s {
                                        sf.svg_scales.insert(src.clone(), s);
                                    }
                                    sf.images.insert(src.clone(), rc_img.clone());
                                    if !resolved.is_empty() {
                                        if let Some(s) = svg_s {
                                            sf.svg_scales.entry(resolved.clone()).or_insert(s);
                                        }
                                        sf.images.entry(resolved).or_insert_with(|| rc_img.clone());
                                    }
                                    let aliases: Vec<String> = {
                                        let d = sf.doc.borrow();
                                        let mut out = Vec::new();
                                        for id in d.iter_elements(d.root) {
                                            if d.elem(id).is_some_and(|e| e.tag == "img")
                                                && (d.effective_img_src_with_density(id, scale).map(|(s, _)| s).as_deref() == Some(src.as_str())
                                                    || d.get_attr(id, "src") == Some(src.as_str()))
                                            {
                                                if let Some(s1) = d.effective_img_src(id, 1.0) { out.push(s1); }
                                                if let Some(a) = d.get_attr(id, "src") { out.push(a.to_string()); }
                                            }
                                        }
                                        out
                                    };
                                    for alias in aliases {
                                        if let Some(s) = svg_s {
                                            sf.svg_scales.entry(alias.clone()).or_insert(s);
                                        }
                                        sf.images.entry(alias).or_insert_with(|| rc_img.clone());
                                    }
                                    sf.dirty = true;
                                    st.mark_dirty();
                                }
                            }
                        }
                    }
                }
            }
            NetEvent::IframeScriptLoaded { tab_id, seq, node, code, ok } => {
                if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.nav_seq == seq && ok && !code.is_empty() {
                            let ran = if let Some(sf) = st.subframes.get_mut(&node) {
                                if sf.sandbox.scripts_allowed() {
                                    let _ = sf.js.eval(&code);
                                    sf.dirty = true;
                                    true
                                } else {
                                    false
                                }
                            } else {
                                false
                            };
                            if ran {
                                st.queue_subframe_resources(seq, node);
                                st.flush_subframe_messages(node);
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                } else {
                                    st.mark_dirty();
                                }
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
                                    mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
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
                                if st.ext_worlds.contains_key(&wk) {
                                    let before = st.snapshot_style_nodes_if_csp();
                                    if let Some(w) = st.ext_worlds.get_mut(&wk) {
                                        w.resolve_fetch(fetch_id, result);
                                    }
                                    st.record_new_ext_styles(before);
                                }
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    if is_chrome_web_store(&st.url) {
                                        scrub_chrome_web_store(&mut st.doc.borrow_mut());
                                    }
                                    st.emit_media_dom();
                                    mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                    st.maybe_translate_dynamic_nodes();
                                }
                            }
                        }
                    }
                }
                JsTarget::SubFrame(tab_id, sf_node) => {
                    if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if st.nav_seq == seq {
                                if let Ok(ref resp) = result {
                                    if let Some(sf) = st.subframes.get(&sf_node) {
                                        classify_and_post_media(tab_id, resp, &sf.url, &sf.jar);
                                    }
                                }
                                let resolved = if let Some(sf) = st.subframes.get_mut(&sf_node) {
                                    let before_v = sf.doc.borrow().mutation_ver;
                                    sf.js.resolve_fetch(fetch_id, result);
                                    if sf.doc.borrow().mutation_ver != before_v {
                                        sf.dirty = true;
                                    }
                                    true
                                } else {
                                    false
                                };
                                if resolved {
                                    st.queue_subframe_resources(seq, sf_node);
                                    st.flush_subframe_messages(sf_node);
                                    st.flush_js_all();
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                    } else {
                                        st.mark_dirty();
                                    }
                                }
                            }
                        }
                    }
                }
                JsTarget::SubFrameWorld(tab_id, sf_node, wk) => {
                    if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if st.nav_seq == seq {
                                if let Ok(ref resp) = result {
                                    if let Some(sf) = st.subframes.get(&sf_node) {
                                        classify_and_post_media(tab_id, resp, &sf.url, &sf.jar);
                                    }
                                }
                                let resolved = if let Some(sf) = st.subframes.get_mut(&sf_node) {
                                    let before_v = sf.doc.borrow().mutation_ver;
                                    if let Some(w) = sf.ext_worlds.get_mut(&wk) {
                                        w.resolve_fetch(fetch_id, result);
                                    }
                                    if sf.doc.borrow().mutation_ver != before_v {
                                        sf.dirty = true;
                                    }
                                    true
                                } else {
                                    false
                                };
                                if resolved {
                                    st.queue_subframe_resources(seq, sf_node);
                                    st.flush_subframe_messages(sf_node);
                                    st.flush_js_all();
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                    } else {
                                        st.mark_dirty();
                                    }
                                }
                            }
                        }
                    }
                }
                JsTarget::Background(eid) => {
                    let _ = with_bg(&env, &eid, |bg| bg.resolve_fetch(fetch_id, result));
                }
                JsTarget::Offscreen(eid) => {
                    let _ = with_offscreen(&env, &eid, |eng| eng.resolve_fetch(fetch_id, result));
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
            NetEvent::MediaFetched { tab_id, seq, node, is_video, autoplay, ext_hint, bytes } => {
                if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        if st.nav_seq == seq {
                            if bytes.is_empty() {
                                st.mark_media_error(node);
                            } else {
                                st.open_media_bytes(node, bytes, ext_hint, is_video, autoplay);
                            }
                        }
                    }
                }
            }
            NetEvent::FaviconLoaded { tab_id, seq, url: fav_url, bytes, ct } => {
                let mut decoded_ok = false;
                if !bytes.is_empty() {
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
                    });
                    if let Some(png_bytes) = png.filter(|b| !b.is_empty()) {
                        let same_seq = pages
                            .iter()
                            .find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id))
                            .is_none_or(|p| p.try_borrow().is_ok_and(|s| s.nav_seq == seq));
                        if same_seq {
                            post(Ev::Favicon(tab_id, png_bytes));
                            if !fav_url.is_empty() {
                                post(Ev::FaviconUrl(tab_id, fav_url));
                            }
                        }
                        decoded_ok = true;
                    }
                }
                if !decoded_ok {
                    if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if st.nav_seq == seq {
                                if let Some(next_fav) = st.favicon_queue.pop_front() {
                                    st.spawn_subresource(seq, next_fav, "favicon", String::new());
                                }
                            }
                        }
                    }
                }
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
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        st.emit_media_dom();
                                        mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                    }
                                }
                            }
                        }
                    }
                    JsTarget::ContentScript(tab_id, wk) => {
                        if let Some(p) = pages.iter().find(|p| p.try_borrow().is_ok_and(|s| s.tab_id == tab_id)) {
                            if let Ok(mut st) = p.try_borrow_mut() {
                                if st.nav_seq == seq {
                                    if is_close { st.ws_txs.remove(&ws_id); }
                                    if st.ext_worlds.contains_key(&wk) {
                                        let before = st.snapshot_style_nodes_if_csp();
                                        if let Some(w) = st.ext_worlds.get_mut(&wk) {
                                            w.on_ws_event(ws_id, wsev);
                                        }
                                        st.record_new_ext_styles(before);
                                    }
                                    st.flush_js_all();
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        st.emit_media_dom();
                                        mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                    }
                                }
                            }
                        }
                    }
                    JsTarget::SubFrame(_, _) | JsTarget::SubFrameWorld(_, _, _) => {}
                    JsTarget::Background(eid) => {
                        if is_close { env.bg_ws_txs.borrow_mut().remove(&(eid.clone(), ws_id)); }
                        let _ = with_bg(&env, &eid, |bg| bg.on_ws_event(ws_id, wsev));
                    }
                    JsTarget::Offscreen(eid) => {
                        if is_close { env.offscreen_ws_txs.borrow_mut().remove(&(eid.clone(), ws_id)); }
                        let _ = with_offscreen(&env, &eid, |eng| eng.on_ws_event(ws_id, wsev));
                    }
                }
            }
            NetEvent::CookieChanged(info) => {
                broadcast_bg_event(&env, "cookies.onChanged", vec![info]);
            }
            NetEvent::WebRequest { event, details } => {
                let url = details.get("url").and_then(Value::as_str).unwrap_or("");
                let rtype = details.get("type").and_then(Value::as_str).unwrap_or("");
                let tab_id = details.get("tabId").and_then(Value::as_u64);
                let has_blocking_phase = matches!(
                    event.as_str(),
                    "onBeforeRequest" | "onBeforeSendHeaders" | "onHeadersReceived"
                );
                let listeners = env.ext.matching_web_request_listeners(&event, url, rtype, tab_id);
                for (eid, lid, blocking) in listeners {
                    if blocking && has_blocking_phase {
                        continue;
                    }
                    let _ = with_bg(&env, &eid, |bg| bg.dispatch_web_request_listener(lid, &details));
                    let ext_prefix = format!("chrome-extension://{eid}/");
                    for p in pages.iter() {
                        if let Ok(mut st) = p.try_borrow_mut() {
                            if st.url.starts_with(&ext_prefix) {
                                let _ = st.js.dispatch_web_request_listener(lid, &details);
                                st.flush_js_all();
                                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                }
                            }
                        }
                    }
                }
            }
            NetEvent::WebRequestBlocking { event, mut details, reply_tx } => {
                let url = details.get("url").and_then(Value::as_str).unwrap_or("").to_string();
                let rtype = details.get("type").and_then(Value::as_str).unwrap_or("").to_string();
                let tab_id = details.get("tabId").and_then(Value::as_u64);
                let listeners = env.ext.matching_web_request_listeners(&event, &url, &rtype, tab_id);
                let mut final_action: Option<Value> = None;
                for (eid, lid, blocking) in listeners {
                    if !blocking {
                        continue;
                    }
                    let mut act = with_bg(&env, &eid, |bg| bg.dispatch_web_request_listener(lid, &details)).flatten();
                    if act.is_none() {
                        let ext_prefix = format!("chrome-extension://{eid}/");
                        for p in pages.iter() {
                            if let Ok(mut st) = p.try_borrow_mut() {
                                if st.url.starts_with(&ext_prefix) {
                                    act = st.js.dispatch_web_request_listener(lid, &details);
                                    st.flush_js_all();
                                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                                        mark_unique_hwnd(&mut dirty_relayout_hwnds, st.hwnd_key);
                                    }
                                    if act.is_some() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if let Some(a) = act {
                        if a.get("cancel").and_then(Value::as_bool) == Some(true) {
                            final_action = Some(a);
                            break;
                        }
                        if a.get("redirectUrl").and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
                            final_action = Some(a);
                            break;
                        }
                        if let Some(rh) = a.get("requestHeaders").cloned() {
                            if let Some(obj) = details.as_object_mut() {
                                obj.insert("requestHeaders".into(), rh);
                            }
                            final_action = Some(a);
                        } else if let Some(rh) = a.get("responseHeaders").cloned() {
                            if let Some(obj) = details.as_object_mut() {
                                obj.insert("responseHeaders".into(), rh);
                            }
                            final_action = Some(a);
                        }
                    }
                }
                let _ = reply_tx.try_send(final_action);
            }
        }
    }
    drain_deferred_ext_msgs_global(&env);

    let now = Instant::now();
    let (visible_pages, hidden_pages): (Vec<Rc<RefCell<PageState>>>, Vec<Rc<RefCell<PageState>>>) =
        PAGES.with(|map| {
            let mut vis = Vec::new();
            let mut hid = Vec::new();
            for p in map.borrow().values() {
                if let Ok(st) = p.try_borrow() {
                    if st.suspended {
                        continue;
                    }
                    if st.tab_visible {
                        vis.push(Rc::clone(p));
                    } else {
                        hid.push(Rc::clone(p));
                    }
                }
            }
            (vis, hid)
        });
    for p in visible_pages {
        let Ok(mut st) = p.try_borrow_mut() else { continue };
        if st.suspended {
            continue;
        }
        pump_page_timers(
            &mut st,
            now,
            tick_start,
            tick_budget,
            &mut has_more_work,
            &mut dirty_relayout_hwnds,
        );
    }

    if !has_more_work {
        for p in hidden_pages {
            if tick_start.elapsed() >= tick_budget {
                break;
            }
            let Ok(mut st) = p.try_borrow_mut() else { continue };
            if st.suspended {
                continue;
            }
            if st
                .last_bg_tick
                .is_some_and(|t| now.saturating_duration_since(t) < BG_TAB_TIMER_CADENCE)
            {
                continue;
            }
            st.last_bg_tick = Some(now);
            let mut bg_more_work = false;
            pump_page_timers(
                &mut st,
                now,
                tick_start,
                tick_budget,
                &mut bg_more_work,
                &mut dirty_relayout_hwnds,
            );
            let _ = bg_more_work;
        }

        let bg_ids: Vec<String> = env.bg_engines.borrow().keys().cloned().collect();
        for eid in bg_ids {
            let out_opt = {
                let Ok(mut bm) = env.bg_engines.try_borrow_mut() else { continue };
                bm.get_mut(&eid).and_then(|bg| {
                    bg.tick_timers(now)
                        .then(|| (drain_engine_outputs(bg), bg.ctx.ext_ports.len()))
                })
            };
            if let Some((out, live_ports)) = out_opt {
                if let Ok(mut sw_hib) = env.sw_hibernation.try_borrow_mut() {
                    if sw_hib.state(&eid).is_some() {
                        sw_hib.touch(&eid, now);
                    }
                }
                sync_sw_bg_ports(&env, &eid, live_ports);
                flush_bg_outputs(&env, &eid, out);
            }
        }
        let off_ids: Vec<String> = env.offscreen_engines.borrow().keys().cloned().collect();
        for eid in off_ids {
            let out_opt = {
                let Ok(mut om) = env.offscreen_engines.try_borrow_mut() else { continue };
                om.get_mut(&eid).and_then(|eng| eng.tick_timers(now).then(|| drain_engine_outputs(eng)))
            };
            if let Some(out) = out_opt {
                flush_offscreen_outputs(&env, &eid, out);
            }
        }

        for (eid, alarm) in env.ext.tick_alarms() {
            dispatch_ext_event_to_ext(&env, &eid, "alarms.onAlarm", vec![alarm]);
        }
        drain_deferred_ext_msgs_global(&env);
        let _ = hibernate_idle_mv3_workers(&env, Instant::now());
    }

    if dirty_relayout_hwnds.len() > 1 {
        dirty_relayout_hwnds.sort_by_key(|hwnd_raw| {
            PAGES.with(|map| {
                map.borrow()
                    .get(hwnd_raw)
                    .and_then(|p| p.try_borrow().ok())
                    .map_or(true, |s| !s.tab_visible)
            })
        });
    }
    for hwnd_raw in dirty_relayout_hwnds {
        let page_opt = PAGES.with(|map| map.borrow().get(&hwnd_raw).cloned());
        if let Some(p) = page_opt {
            if let Ok(mut st) = p.try_borrow_mut() {
                if !st.suspended {
                    st.relayout();
                    if dirty_hash_hwnds.contains(&hwnd_raw) {
                        if let Some(frag) = st.pending_hash.clone() {
                            let hash_url = format!("#{frag}");
                            st.scroll_to_hash(&hash_url);
                        }
                    }
                }
            }
        }
    }

    if has_more_work {
        env.wake_net();
    }
}

pub fn create_view(env: &Env, parent: HWND, id: u64, burn: bool) -> windows::core::Result<()> {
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
    let mut rc = RECT::default();
    let _ = unsafe { GetClientRect(child, &mut rc) };
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);
    let dpi = unsafe { GetDpiForWindow(child) }.max(96);
    let (_, paper_rgb) = LOOK.get();
    engine_bridge::register_ui_tab(child, id, paper_rgb);
    let private = env.private || burn;
    let jar = if burn { CookieJar::new(None) } else { env.jar.clone() };
    let hwnd_raw = child.0 as isize;
    let _ = env.worker_tx.send(WorkerCmd::CreatePage {
        hwnd_key: hwnd_raw,
        tab_id: id,
        private,
        burn,
        w,
        h,
        dpi,
        jar: jar.clone(),
    });
    post(Ev::ViewReady(
        id,
        Ok(ViewHandle {
            hwnd_raw,
            jar,
            worker_tx: env.worker_tx.clone(),
        }),
    ));
    Ok(())
}

fn eval_ext_js_async_frames_local(
    page: &Rc<RefCell<PageState>>,
    ext_id: &str,
    js: &str,
    world: &str,
    reply_id: u64,
    all_frames: bool,
    frame_ids: Option<Vec<i64>>,
) {
    let (immediate_final, env) = {
        let mut st = page.borrow_mut();
        let env_c = st.env.clone();
        let run_main = frame_ids.as_ref().is_none_or(|ids| ids.contains(&0));
        let mut sub_targets: Vec<(NodeId, i64)> = if let Some(ref ids) = frame_ids {
            st.subframes
                .iter()
                .filter(|(_, sf)| ids.contains(&sf.frame_id))
                .map(|(&nid, sf)| (nid, sf.frame_id))
                .collect()
        } else if all_frames {
            st.subframes
                .iter()
                .map(|(&nid, sf)| (nid, sf.frame_id))
                .collect()
        } else {
            Vec::new()
        };
        sub_targets.sort_by_key(|(_, fid)| *fid);
        let is_main_world = world.eq_ignore_ascii_case("MAIN");
        let mut imm_results: Vec<(i64, Value)> = Vec::new();
        let mut first_err: Option<String> = None;
        let mut pending_tokens: Vec<(u64, i64)> = Vec::new();
        if run_main {
            let tok = next_script_eval_token(&env_c);
            let eval_res = if is_main_world {
                st.js.eval_ext_script_async(js, tok)
            } else {
                let before = st.snapshot_style_nodes_if_csp();
                let res = st.get_or_create_ext_world(ext_id, world).eval_ext_script_async(js, tok);
                st.record_new_ext_styles(before);
                res
            };
            match eval_res {
                Some(Ok(v)) => imm_results.push((0, v)),
                Some(Err(e)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                None => pending_tokens.push((tok, 0)),
            }
        }
        let mut flushed_sfs: Vec<NodeId> = Vec::new();
        for (sf_nid, fid) in sub_targets {
            let before_v = {
                let Some(sf) = st.subframes.get(&sf_nid) else { continue };
                sf.doc.borrow().mutation_ver
            };
            let tok = next_script_eval_token(&env_c);
            let eval_res = if is_main_world {
                let Some(sf) = st.subframes.get_mut(&sf_nid) else { continue };
                sf.js.eval_ext_script_async(js, tok)
            } else {
                let Some(w) = st.get_or_create_subframe_ext_world(sf_nid, ext_id, world) else { continue };
                w.eval_ext_script_async(js, tok)
            };
            if let Some(sf) = st.subframes.get_mut(&sf_nid) {
                if sf.doc.borrow().mutation_ver != before_v {
                    sf.dirty = true;
                }
            }
            match eval_res {
                Some(Ok(v)) => imm_results.push((fid, v)),
                Some(Err(e)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                None => pending_tokens.push((tok, fid)),
            }
            flushed_sfs.push(sf_nid);
        }
        let final_opt = if !pending_tokens.is_empty() {
            if reply_id != 0 {
                env_c.pending_script_evals.borrow_mut().insert(
                    reply_id,
                    PendingScriptEval {
                        tab_id: st.tab_id,
                        ext_id: ext_id.to_string(),
                        remaining: pending_tokens.len(),
                        results: imm_results,
                        first_err,
                    },
                );
                let mut toks = env_c.script_eval_tokens.borrow_mut();
                for (tok, fid) in pending_tokens {
                    toks.insert(tok, (reply_id, fid));
                }
            }
            None
        } else if reply_id != 0 {
            imm_results.sort_by_key(|(f, _)| *f);
            if imm_results.is_empty() {
                if let Some(e) = first_err {
                    Some(Err(e))
                } else {
                    Some(Ok(Value::Array(Vec::new())))
                }
            } else {
                let arr = imm_results
                    .into_iter()
                    .map(|(f, v)| json!({ "frameId": f, "result": v }))
                    .collect();
                Some(Ok(Value::Array(arr)))
            }
        } else {
            None
        };
        for sf_nid in flushed_sfs {
            st.flush_subframe_messages(sf_nid);
        }
        st.flush_js_all();
        st.relayout();
        (final_opt, env_c)
    };
    if let Some(res) = immediate_final {
        resolve_host_rpc_reply_env(&env, reply_id, res);
    }
}

fn handle_page_cmd(_env: &EnvCore, hwnd_key: isize, cmd: PageCmd) {
    let Some(page) = PAGES.with(|m| m.borrow().get(&hwnd_key).cloned()) else {
        if let PageCmd::EvalExtJsAsyncFrames { reply_id, .. } = cmd {
            if let Ok(mut q) = PENDING_EVAL_FRAME_IDS.lock() {
                if let Some(pos) = q.iter().position(|(hk, rid, _)| *hk == hwnd_key && *rid == reply_id) {
                    q.remove(pos);
                }
            }
            if reply_id != 0 {
                resolve_host_rpc_reply_env(_env, reply_id, Err("tab view not ready".into()));
            }
        }
        return;
    };
    match cmd {
        PageCmd::Navigate(url) => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.pending_transition = "typed";
                st.navigate(&url, true);
            }
        }
        PageCmd::Back => {
            if let Ok(mut st) = page.try_borrow_mut() {
                if st.hist_idx > 0 {
                    let next = st.hist_idx - 1;
                    st.navigate_history_index(next);
                }
            }
        }
        PageCmd::Forward => {
            if let Ok(mut st) = page.try_borrow_mut() {
                if st.hist_idx + 1 < st.history.len() {
                    let next = st.hist_idx + 1;
                    st.navigate_history_index(next);
                }
            }
        }
        PageCmd::Reload => {
            if let Ok(mut st) = page.try_borrow_mut() {
                let u = st.url.clone();
                if !u.is_empty() {
                    st.pending_transition = "reload";
                    st.start_http_nav_mode(&u, false, false, CacheMode::Revalidate);
                }
            }
        }
        PageCmd::HardReload => {
            if let Ok(mut st) = page.try_borrow_mut() {
                let u = st.url.clone();
                if !u.is_empty() {
                    st.pending_transition = "reload";
                    st.start_http_nav_mode(&u, false, false, CacheMode::Bypass);
                }
            }
        }
        PageCmd::Stop => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.nav_seq += 1;
                st.pending_nav = None;
                st.pending_replace = false;
                st.pending_hist_idx = None;
                post(Ev::Loaded(st.tab_id, true, 0));
            }
        }
        PageCmd::PostMsg(json_str) => {
            let Ok(v) = serde_json::from_str::<Value>(&json_str) else { return };
            if v["__madify_tr"] == true {
                let Ok(mut st) = page.try_borrow_mut() else { return };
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
                            st.mark_dirty();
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
                            st.mark_dirty();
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
                                let mut updated = false;
                                if let Some(dom::NodeKind::Text(node_txt)) = d.nodes.get_mut(id.0).map(|n| &mut n.kind) {
                                    *node_txt = repl;
                                    updated = true;
                                }
                                if updated {
                                    d.mark_layout_dirty(id);
                                    if let Some(p) = d.parent_of(id) {
                                        d.mark_layout_dirty(p);
                                    }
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
                    st.mark_dirty();
                    post(Ev::TrReq(tab_id, json!({ "__madify_tr": true, "kind": "state", "on": was_on, "busy": false }).to_string()));
                }
            }
        }
        PageCmd::EvalExtJsAsyncFrames { ext_id, code, all_frames, world, reply_id } => {
            let frame_ids = PENDING_EVAL_FRAME_IDS
                .lock()
                .ok()
                .and_then(|mut q| {
                    let pos = q.iter().position(|(hk, rid, _)| *hk == hwnd_key && *rid == reply_id)?;
                    q.remove(pos).map(|(_, _, fids)| fids)
                })
                .flatten();
            eval_ext_js_async_frames_local(&page, &ext_id, &code, &world, reply_id, all_frames, frame_ids);
        }
        PageCmd::SetOpenedByScript(on) => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.opened_by_script = on;
                st.js.set_opened_by_script(on);
            }
        }
        PageCmd::InjectExtCss { ext_id, key, css } => {
            if let Ok(mut st) = page.try_borrow_mut() {
                let (clean_key, all_frames, frame_ids) = parse_ext_css_target(&key);
                st.inject_ext_css_in_frames(&ext_id, clean_key, &css, all_frames, frame_ids.as_deref());
            }
        }
        PageCmd::RemoveExtCss { ext_id, key } => {
            if let Ok(mut st) = page.try_borrow_mut() {
                let (clean_key, all_frames, frame_ids) = parse_ext_css_target(&key);
                st.remove_ext_css_in_frames(&ext_id, clean_key, all_frames, frame_ids.as_deref());
            }
        }
        PageCmd::TranslatePage(target) => {
            let tl = crate::translate::valid_target(&target).to_string();
            let Ok(mut st) = page.try_borrow_mut() else { return };
            st.tr_node_ids.clear();
            st.tr_batch_texts.clear();
            st.tr_batch_is_title = false;
            st.tr_queue.clear();
            st.tr_gen = st.tr_gen.wrapping_add(1);
            st.tr_tl = tl.clone();
            let scale = st.effective_scale();
            let raw_nodes = st.doc.borrow().collect_text_nodes();
            let mut nodes: Vec<(usize, u8, NodeId, String)> = {
                let lb = st.layout_bridge.borrow();
                let vp_top = st.scroll_y / scale;
                let vp_bot = (st.scroll_y + st.vh.max(1) as f32) / scale;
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
        PageCmd::TranslateRestore => {
            let Ok(mut st) = page.try_borrow_mut() else { return };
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
                    let mut updated = false;
                    if let Some(dom::NodeKind::Text(t)) = d.nodes.get_mut(id.0).map(|n| &mut n.kind) {
                        *t = text;
                        updated = true;
                    }
                    if updated {
                        d.mark_layout_dirty(id);
                        if let Some(p) = d.parent_of(id) {
                            d.mark_layout_dirty(p);
                        }
                    }
                }
                d.mutation_ver = d.mutation_ver.wrapping_add(1);
            }
            st.tr_active = false;
            if changed {
                st.relayout();
            }
            post(Ev::TrReq(tab_id, json!({ "__madify_tr": true, "kind": "state", "on": false, "busy": false }).to_string()));
        }
        PageCmd::TranslateCfg => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.quick_on = TR_CFG.with(|c| c.borrow().1);
                if !st.quick_on {
                    st.quick_tip = None;
                    st.mark_dirty();
                }
            }
        }
        PageCmd::FindToggle => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.find_open = !st.find_open;
                st.find_sel_all = false;
                if st.find_open {
                    st.find_focused = true;
                    st.focused = None;
                    st.focused_subframe = None;
                    st.update_find_matches();
                    engine_bridge::post_ui_msg(UiMsg::RequestFocus { hwnd_key: st.hwnd_key });
                } else {
                    st.find_focused = false;
                    st.find_matches.clear();
                    st.find_idx = 0;
                    st.mark_dirty();
                }
            }
        }
        PageCmd::Scheme => {
            if let Ok(mut st) = page.try_borrow_mut() {
                let dark = LOOK.get().0;
                st.dark = dark;
                if let Some(old_ov) = st.reader_overlay.take() {
                    let reader_html = st.doc.borrow().extract_reader_html(dark);
                    if let Some(reader_html) = reader_html {
                        let doc = html::parse_html(&reader_html);
                        let sheets: Vec<CssSheet> = doc.inline_styles().into_iter().map(|s| css::parse_css(&s)).collect();
                        let paper_rgb = if dark { 0x16161a } else { 0xfaf9f6 };
                        st.reader_overlay = Some(ReaderOverlay {
                            doc,
                            sheets,
                            layout: old_ov.layout,
                            total_w: old_ov.total_w,
                            total_h: old_ov.total_h,
                            scroll_y: old_ov.scroll_y,
                            paper_rgb,
                        });
                    }
                }
                st.relayout();
                st.update_media_queries_all();
                st.flush_js_all();
            }
        }
        PageCmd::OnDpiChanged(dpi) => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.dpi = dpi.max(96);
                st.selection = None;
                st.drag_start = None;
                if !st.suspended {
                    st.relayout();
                    st.update_media_queries_all();
                    st.flush_js_all();
                    st.sync_media_bounds();
                    st.mark_dirty();
                } else {
                    st.update_sync_layout_snap();
                    st.sync_page_selection_text();
                }
            }
        }
        PageCmd::Paper(rgb) => {
            if let Ok(mut st) = page.try_borrow_mut() {
                if st.paper_rgb != rgb {
                    st.paper_rgb = rgb;
                    st.mark_dirty();
                }
            }
        }
        PageCmd::ExitFullscreen => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.set_fullscreen_state(None, false, false);
                st.flush_js_all();
            }
        }
        PageCmd::SetVisible(on) => {
            if let Ok(mut st) = page.try_borrow_mut() {
                if on && st.suspended {
                    st.suspended = false;
                    st.tab_visible = true;
                    st.last_bg_tick = None;
                    if st.images.is_empty() && !st.url.is_empty() {
                        let seq = st.nav_seq;
                        st.queue_doc_images(seq);
                    }
                    if !st.subframes.is_empty() {
                        let seq = st.nav_seq;
                        let sf_nodes: Vec<NodeId> = st.subframes.keys().copied().collect();
                        for nid in sf_nodes {
                            st.queue_subframe_resources(seq, nid);
                        }
                    }
                    if !st.url.is_empty() {
                        st.relayout();
                    }
                    st.sync_media_bounds();
                    st.mark_dirty();
                } else {
                    st.tab_visible = on;
                    st.last_bg_tick = if on { None } else { Some(Instant::now()) };
                    st.sync_media_bounds();
                    if on {
                        st.mark_dirty();
                    }
                }
            }
        }
        PageCmd::Suspend => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.suspended = true;
                let non_pip_bounds: Vec<(NodeId, i32, i32, i32, i32, bool)> = st
                    .media_nodes
                    .iter()
                    .copied()
                    .filter(|nid| st.pip_node != Some(*nid))
                    .map(|nid| (nid, 0, 0, 1, 1, false))
                    .collect();
                let nodes: Vec<NodeId> = st.media_nodes.iter().copied().collect();
                for nid in nodes {
                    st.queue_media_op(MediaUiOp::Pause(nid));
                }
                if !non_pip_bounds.is_empty() {
                    st.queue_media_op(MediaUiOp::SyncBounds(non_pip_bounds));
                }
                for s in st.media_states.borrow_mut().values_mut() {
                    s.paused = true;
                }
                for sn in st.media_snaps.values_mut() {
                    sn.playing = false;
                    sn.paused = true;
                }
                if st.last_audio_playing {
                    st.last_audio_playing = false;
                    post(Ev::Audio(st.tab_id, false));
                }
                st.layout = None;
                st.compiled_style_index = None;
                st.layout_cache.clear();
                st.images.clear();
                st.images.shrink_to_fit();
                st.image_order.clear();
                st.svg_scales.clear();
                st.img_version = st.img_version.wrapping_add(1);
                st.requested_images.clear();
                st.update_sync_layout_snap();
                {
                    let mut lb = st.layout_bridge.borrow_mut();
                    lb.image_bitmaps.clear();
                    lb.image_bitmaps.shrink_to_fit();
                    lb.image_sizes.clear();
                    lb.styles.clear();
                    lb.pseudo_before.clear();
                    lb.pseudo_after.clear();
                    lb.node_rects.clear();
                    lb.screen_rects.clear();
                }
                for sf in st.subframes.values_mut() {
                    sf.images.clear();
                    sf.images.shrink_to_fit();
                    sf.svg_scales.clear();
                    sf.requested_images.clear();
                    sf.display_list = None;
                    sf.layout = None;
                    sf.dirty = true;
                }
                st.fonts.clear_hfonts();
                st.js.ctx.logs.clear();
                for w in st.ext_worlds.values_mut() {
                    w.ctx.logs.clear();
                }
            }
        }
        PageCmd::Tidy => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.js.ctx.logs.clear();
                for w in st.ext_worlds.values_mut() {
                    w.ctx.logs.clear();
                }
                let dpr = st.effective_scale();
                let base_str = st.base_url_override.as_deref().unwrap_or(&st.url).to_string();
                let base = ParsedUrl::parse(&base_str);
                let mut active_srcs: HashSet<String> = {
                    let doc = st.doc.borrow();
                    let mut set = HashSet::new();
                    for id in doc.iter_elements(doc.root) {
                        let Some(e) = doc.elem(id) else { continue };
                        if e.tag == "img" {
                            for cand in [
                                doc.effective_img_src_with_density(id, dpr).map(|(s, _)| s),
                                doc.effective_img_src_with_density(id, 1.0).map(|(s, _)| s),
                                e.get_attr("src").map(String::from),
                            ] {
                                if let Some(s) = cand.filter(|s| !s.is_empty()) {
                                    if let Some(res) = base.as_ref().and_then(|b| b.resolve(&s)).map(|u| u.raw) {
                                        set.insert(res);
                                    }
                                    set.insert(s);
                                }
                            }
                        } else if e.tag == "video" {
                            if let Some(s) = e.get_attr("poster") { set.insert(s.to_string()); }
                        }
                    }
                    set
                };
                {
                    let lb = st.layout_bridge.borrow();
                    for style in lb
                        .styles
                        .iter()
                        .chain(lb.pseudo_before.values())
                        .chain(lb.pseudo_after.values())
                    {
                        if let BackgroundImage::Url(ref u) = style.background_image {
                            if !u.is_empty() { active_srcs.insert(u.clone()); }
                        }
                        if let Some(ref u) = style.mask_image {
                            if !u.is_empty() { active_srcs.insert(u.clone()); }
                        }
                    }
                }
                let imgs_before = st.images.len();
                let svgs_before = st.svg_scales.len();
                st.images.retain(|k, _| active_srcs.contains(k));
                st.images.shrink_to_fit();
                {
                    let page = &mut *st;
                    let imgs = &page.images;
                    page.image_order.retain(|k| imgs.contains_key(k));
                }
                st.svg_scales.retain(|k, _| active_srcs.contains(k));
                if st.images.len() != imgs_before || st.svg_scales.len() != svgs_before {
                    st.img_version = st.img_version.wrapping_add(1);
                }
                st.requested_images.retain(|u| active_srcs.contains(u));
                {
                    let mut lb = st.layout_bridge.borrow_mut();
                    lb.image_bitmaps.retain(|k, _| active_srcs.contains(k));
                    lb.image_bitmaps.shrink_to_fit();
                    lb.image_sizes.retain(|k, _| active_srcs.contains(k));
                }
                if st.fonts.hfont_count() > 32 {
                    st.fonts.clear_hfonts();
                }
            }
        }
        PageCmd::ToggleInspector => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.inspector_open = !st.inspector_open;
                if st.inspector_open {
                    engine_bridge::post_ui_msg(UiMsg::RequestFocus { hwnd_key: st.hwnd_key });
                }
                st.sync_media_bounds();
                st.mark_dirty();
            }
        }
        PageCmd::Mute(on) => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.tab_muted = on;
                let ops: Vec<MediaUiOp> = {
                    let ms = st.media_states.borrow();
                    st.media_nodes
                        .iter()
                        .map(|&nid| {
                            let elem_muted = ms.get(&nid).is_some_and(|s| s.muted);
                            MediaUiOp::SetMute(nid, elem_muted || on)
                        })
                        .collect()
                };
                for op in ops {
                    st.queue_media_op(op);
                }
                st.update_audio_indicator();
            }
        }
        PageCmd::ClearData => {
            if let Ok(st) = page.try_borrow() {
                st.jar.clear();
                st.local_storage.clear();
                st.env.local_storage.clear();
                net::clear_http_cache();
            }
        }
        PageCmd::Measure(wait) => {
            if let Ok(mut st) = page.try_borrow_mut() {
                if wait == 0 {
                    let (w, h) = measure_popup_size(&st);
                    post(Ev::Ext(ExtEv::Size(w, h)));
                } else {
                    let due = Instant::now() + Duration::from_millis(wait.clamp(16, 5_000) as u64);
                    st.measure_deadlines.push(due);
                }
            }
        }
        PageCmd::Pip(id) => {
            if let Ok(mut st) = page.try_borrow_mut() {
                let (on, off) = st.toggle_pip_node(None);
                post(Ev::Pip(id, on, off));
            }
        }
        PageCmd::Reader(dark) => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.quick_tip = None;
                if st.reader_overlay.take().is_some() {
                    st.sync_media_bounds();
                    st.mark_dirty();
                    return;
                }
                let Some(reader_html) = st.doc.borrow().extract_reader_html(dark) else { return };
                let doc = html::parse_html(&reader_html);
                let sheets: Vec<CssSheet> = doc.inline_styles().into_iter().map(|s| css::parse_css(&s)).collect();
                let scale = st.effective_scale();
                let eff_vw = (st.vw.max(1) as f32 / scale).max(1.0);
                let eff_vh = (st.vh.max(1) as f32 / scale).max(1.0);
                let styles = css::compute_styles(&doc, &sheets, dark, eff_vw, eff_vh, None, None);
                let empty_imgs = HashMap::new();
                let (layout, total_h) = {
                    let metrics = st.fonts.metrics();
                    layout::build_layout(
                        &doc,
                        &styles,
                        st.vw.max(1) as f32,
                        st.vh.max(1) as f32,
                        scale,
                        None,
                        &metrics,
                        &empty_imgs,
                    )
                };
                let total_w = max_content_width(&layout);
                let paper_rgb = if dark { 0x16161a } else { 0xfaf9f6 };
                st.reader_overlay = Some(ReaderOverlay { doc, sheets, layout, total_w, total_h, scroll_y: 0.0, paper_rgb });
                st.sync_media_bounds();
                st.mark_dirty();
            }
        }
        PageCmd::Zoom(step) => {
            if let Ok(mut st) = page.try_borrow_mut() {
                st.zoom = if step == 0.0 { 1.0 } else { (st.zoom + step as f32).clamp(0.3, 4.0) };
                st.selection = None;
                st.drag_start = None;
                st.relayout();
                st.update_media_queries_all();
                st.flush_js_all();
            }
        }
        PageCmd::ViewSource => {
            if let Ok(st) = page.try_borrow() {
                let src = if !st.raw_html.is_empty() {
                    st.raw_html.clone()
                } else {
                    let d = st.doc.borrow();
                    d.outer_html(d.root)
                };
                let data_url = format!("data:text/plain;charset=utf-8,{}", encode_uri_component(&src));
                post(Ev::OpenTab(st.tab_id, data_url));
            }
        }
        PageCmd::RequestSavePage => {
            if let Ok(st) = page.try_borrow() {
                let src = if !st.raw_html.is_empty() {
                    st.raw_html.clone()
                } else {
                    let d = st.doc.borrow();
                    d.outer_html(d.root)
                };
                let title = st.doc.borrow().title();
                let raw_name = if !title.trim().is_empty() {
                    title
                } else {
                    ParsedUrl::parse(&st.url)
                        .filter(|u| !u.host.is_empty())
                        .map(|u| u.host)
                        .unwrap_or_else(|| "page".into())
                };
                let mut clean: String = raw_name
                    .chars()
                    .map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c })
                    .take(80)
                    .collect();
                clean = clean.trim().trim_matches('.').to_string();
                if clean.is_empty() {
                    clean = "page".into();
                }
                if !clean.to_ascii_lowercase().ends_with(".html") && !clean.to_ascii_lowercase().ends_with(".htm") {
                    clean.push_str(".html");
                }
                engine_bridge::post_ui_msg(UiMsg::SavePageDialog {
                    hwnd_key: st.hwnd_key,
                    suggested_name: clean,
                    html: src,
                });
            }
        }
        PageCmd::RequestPrintPages => {
            if let Ok(mut st) = page.try_borrow_mut() {
                let (vw, vh) = (st.vw.max(1), st.vh.max(1));
                let total_h = st.total_h.max(vh as f32);
                let num_pages = ((total_h / vh as f32).ceil() as i32).clamp(1, 50);
                st.prepare_subframes();
                if let Some(root) = st.layout.clone() {
                    let imgs = st.images.clone();
                    let tw = st.total_w;
                    let th = st.total_h;
                    let p_media = st.paint_media_map();
                    let canvases_opt = st.doc.borrow().canvases.clone();
                    let paper = st.paper_rgb;
                    let hwnd_key = st.hwnd_key;
                    let s = &mut *st;
                    let iframe_map: HashMap<NodeId, (Arc<DisplayList>, i32, i32)> = s
                        .subframes
                        .iter()
                        .filter_map(|(&nid, sf)| sf.display_list.as_ref().map(|d| (nid, (Arc::clone(d), sf.last_w, sf.last_h))))
                        .collect();
                    let po = PaintOverlay {
                        selection_2d: None,
                        find_matches: &[],
                        find_cur: 0,
                        caret: None,
                        ime_preedit: None,
                        iframes: &iframe_map,
                    };
                    let mut pages = Vec::with_capacity(num_pages as usize);
                    for p in 0..num_pages {
                        let sy = (p * vh) as f32;
                        let dl = record_page_v2(
                            &root,
                            &imgs,
                            vw,
                            vh,
                            0.0,
                            sy,
                            tw,
                            th,
                            &po,
                            None,
                            None,
                            paper,
                            &mut s.fonts,
                            Some(&canvases_opt),
                            Some(&p_media),
                        );
                        pages.push(dl);
                    }
                    let (wf_gen, wf_blobs) = s.fonts.webfonts.sfnt_blobs();
                    engine_bridge::post_ui_msg(UiMsg::PrintDialog {
                        hwnd_key,
                        pages,
                        webfonts: (wf_gen, Arc::from(wf_blobs)),
                    });
                }
            }
        }
    }
}

pub struct View {
    handle: ViewHandle,
    #[allow(dead_code)]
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

    fn send_op(&self, cmd: PageCmd) {
        let _ = self.handle.worker_tx.send(WorkerCmd::PageOp {
            hwnd_key: self.handle.hwnd_raw,
            cmd,
        });
    }

    pub fn post_msg(&self, json_str: &str) {
        self.send_op(PageCmd::PostMsg(json_str.to_string()));
    }

    pub fn eval_ext_js_async_frames(
        &self,
        ext_id: &str,
        js: &str,
        world: &str,
        reply_id: u64,
        all_frames: bool,
        frame_ids: Option<Vec<i64>>,
    ) {
        if let Ok(mut q) = PENDING_EVAL_FRAME_IDS.lock() {
            q.push_back((self.handle.hwnd_raw, reply_id, frame_ids));
        }
        self.send_op(PageCmd::EvalExtJsAsyncFrames {
            ext_id: ext_id.to_string(),
            code: js.to_string(),
            all_frames,
            world: world.to_string(),
            reply_id,
        });
    }

    pub fn set_opened_by_script(&self, on: bool) {
        self.send_op(PageCmd::SetOpenedByScript(on));
    }

    pub fn resolve_blob(&self, url: &str) -> Option<(Vec<u8>, String)> {
        engine_bridge::get_shared_blob(url)
    }

    pub fn inject_ext_css(&self, ext_id: &str, css: &str, css_key: &str) {
        self.send_op(PageCmd::InjectExtCss {
            ext_id: ext_id.to_string(),
            key: css_key.to_string(),
            css: css.to_string(),
        });
    }

    pub fn remove_ext_css(&self, ext_id: &str, css_key: Option<&str>) {
        let key = match css_key {
            Some(k) if k.is_empty() => "__inject__".to_string(),
            Some(k) => k.to_string(),
            None => String::new(),
        };
        self.send_op(PageCmd::RemoveExtCss {
            ext_id: ext_id.to_string(),
            key,
        });
    }

    pub fn cookie_jar(&self) -> Arc<CookieJar> {
        self.handle.jar.clone()
    }

    pub fn capture_visible_png(&self, format: &str) -> Option<String> {
        let frame_opt = engine_bridge::with_ui_tab(self.handle.hwnd_raw, |t| t.committed.clone()).flatten();
        let (dl, wf_storage) = match frame_opt {
            Some(f) => (f.display_list, Some(f.webfonts)),
            None => {
                let mut rc = RECT::default();
                let _ = unsafe { GetClientRect(HWND(self.handle.hwnd_raw as _), &mut rc) };
                let w = (rc.right - rc.left).max(1);
                let h = (rc.bottom - rc.top).max(1);
                let paper = engine_bridge::with_ui_tab(self.handle.hwnd_raw, |t| t.paper_rgb).unwrap_or(0x00ff_ffff);
                (Arc::new(DisplayList::empty(w, h, argb_from_rgb(paper))), None)
            }
        };
        let wf = wf_storage.as_ref().map(|(g, b)| (*g, b.as_ref()));
        let (pw, ph, pbgra) = gpu::render_display_list_to_pbgra(&dl, wf)?;
        let is_jpeg = format.eq_ignore_ascii_case("jpeg") || format.eq_ignore_ascii_case("jpg");
        let bytes = encode_bgra_image(pw as i32, ph as i32, &pbgra, is_jpeg)?;
        let mime = if is_jpeg { "image/jpeg" } else { "image/png" };
        Some(format!("data:{mime};base64,{}", b64_encode(&bytes)))
    }

    pub fn translate_page(&self, target: &str) {
        self.send_op(PageCmd::TranslatePage(target.to_string()));
    }

    pub fn translate_restore(&self) {
        self.send_op(PageCmd::TranslateRestore);
    }

    pub fn translate_cfg(&self) {
        self.send_op(PageCmd::TranslateCfg);
    }

    pub fn find_toggle(&self) {
        self.send_op(PageCmd::FindToggle);
    }

    pub fn scheme(&self) {
        let (dark, paper_rgb) = LOOK.get();
        let _ = self.handle.worker_tx.send(WorkerCmd::SetLook(dark, paper_rgb));
        self.send_op(PageCmd::Scheme);
    }

    pub fn on_dpi_changed(&self) {
        let dpi = if self.handle.hwnd_raw != 0 {
            unsafe { GetDpiForWindow(HWND(self.handle.hwnd_raw as _)) }.max(96)
        } else {
            96
        };
        self.send_op(PageCmd::OnDpiChanged(dpi));
    }

    pub fn paper(&self, rgb: u32) {
        let needs_present = engine_bridge::with_ui_tab_mut(self.handle.hwnd_raw, |t| {
            let changed = t.paper_rgb != rgb;
            t.paper_rgb = rgb;
            changed && t.committed.is_none()
        })
        .unwrap_or(false);
        if needs_present && self.handle.hwnd_raw != 0 {
            unsafe { let _ = InvalidateRect(Some(HWND(self.handle.hwnd_raw as _)), None, false); }
        }
        self.send_op(PageCmd::Paper(rgb));
    }

    pub fn process(&self) -> u32 { 0 }

    pub fn source(&self) -> String {
        engine_bridge::with_ui_tab(self.handle.hwnd_raw, |t| t.url.clone()).unwrap_or_default()
    }

    pub fn cookies_for(&self, url: &str, done: impl FnOnce(String) + 'static) {
        let hdr = ParsedUrl::parse(url).map(|u| self.handle.jar.header_for(&u)).unwrap_or_default();
        done(hdr);
    }

    pub fn go(&self, url: &str) -> bool {
        if ParsedUrl::parse(url).is_none() { return false; }
        engine_bridge::with_ui_tab_mut(self.handle.hwnd_raw, |t| t.url = url.to_string());
        self.send_op(PageCmd::Navigate(url.to_string()));
        true
    }

    pub fn back(&self) { self.send_op(PageCmd::Back); }
    pub fn forward(&self) { self.send_op(PageCmd::Forward); }
    pub fn reload(&self) { self.send_op(PageCmd::Reload); }
    pub fn hard_reload(&self) { self.send_op(PageCmd::HardReload); }
    pub fn save_page(&self) { self.send_op(PageCmd::RequestSavePage); }
    pub fn view_source(&self) { self.send_op(PageCmd::ViewSource); }
    pub fn exit_fullscreen(&self) { self.send_op(PageCmd::ExitFullscreen); }
    pub fn stop(&self) { self.send_op(PageCmd::Stop); }

    pub fn bounds(&self, r: RECT) {
        let w = (r.right - r.left).max(1);
        let h = (r.bottom - r.top).max(1);
        let hwnd = HWND(self.handle.hwnd_raw as _);
        let dpi = if self.handle.hwnd_raw != 0 {
            unsafe {
                let _ = MoveWindow(hwnd, r.left, r.top, w, h, true);
                GetDpiForWindow(hwnd).max(96)
            }
        } else {
            96
        };
        let _ = self.handle.worker_tx.send(WorkerCmd::Input {
            hwnd_key: self.handle.hwnd_raw,
            ev: InputEvent::Resize { w, h, dpi },
        });
    }

    pub fn moved(&self) {}

    pub fn focus(&self) {
        if self.handle.hwnd_raw != 0 {
            unsafe { let _ = SetFocus(Some(HWND(self.handle.hwnd_raw as _))); }
        }
    }

    pub fn show(&mut self, on: bool) {
        if on && self.suspended {
            self.suspended = false;
        }
        self.send_op(PageCmd::SetVisible(on));
        if self.handle.hwnd_raw != 0 {
            let hwnd = HWND(self.handle.hwnd_raw as _);
            unsafe {
                let _ = ShowWindow(hwnd, if on { SW_SHOW } else { SW_HIDE });
                if on {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }
    }

    pub fn suspend(&mut self) {
        self.suspended = true;
        engine_bridge::with_ui_tab_mut(self.handle.hwnd_raw, |t| {
            t.gpu_surface = None;
            t.committed = None;
        });
        self.send_op(PageCmd::Suspend);
    }

    pub fn tidy(&self) { self.send_op(PageCmd::Tidy); }
    pub fn toggle_inspector(&self) { self.send_op(PageCmd::ToggleInspector); }
    pub fn mute(&self, on: bool) { self.send_op(PageCmd::Mute(on)); }
    pub fn clear_data(&self) { self.send_op(PageCmd::ClearData); }
    pub fn print(&self) { self.send_op(PageCmd::RequestPrintPages); }
    pub fn arm_scripts(&self, _names: &[String]) {}
    pub fn measure(&self, wait: u32) { self.send_op(PageCmd::Measure(wait)); }
    pub fn pip(&self, id: u64) { self.send_op(PageCmd::Pip(id)); }
    pub fn reader(&self, dark: bool) { self.send_op(PageCmd::Reader(dark)); }

    pub fn zoom_now(&self) -> f64 {
        engine_bridge::with_ui_tab(self.handle.hwnd_raw, |t| t.zoom).unwrap_or(1.0)
    }

    pub fn zoom(&self, step: f64) {
        engine_bridge::with_ui_tab_mut(self.handle.hwnd_raw, |t| {
            t.zoom = if step == 0.0 {
                1.0
            } else {
                ((t.zoom as f32) + step as f32).clamp(0.3, 4.0) as f64
            };
        });
        self.send_op(PageCmd::Zoom(step));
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

fn start_download(
    tab_id: u64,
    url: &str,
    suggested: Option<&str>,
    jar: Option<Arc<CookieJar>>,
    referer: Option<String>,
    ext: Option<Arc<ExtRuntime>>,
) {
    let op = DlOp::start_with_ext(url, suggested, jar, referer, ext, Some(tab_id));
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

fn measure_popup_size(st: &PageState) -> (i32, i32) {
    let scale = st.effective_scale();
    fn walk(b: &LayoutBox, clip_r: Option<f32>, max_r: &mut f32, max_b: &mut f32) {
        if b.style.position == css::Position::Fixed {
            return;
        }
        let raw_r = b.rect.x + b.rect.w;
        let raw_b = b.rect.y + b.rect.h;
        let eff_r = clip_r.map_or(raw_r, |cr| raw_r.min(cr));
        let is_auto_container = matches!(b.kind, BoxKind::Container)
            && matches!(b.style.width, css::SizeVal::Auto)
            && b.style.width_calc.is_none();
        if !is_auto_container && eff_r > *max_r {
            *max_r = eff_r;
        }
        if (!matches!(b.kind, BoxKind::Container) || b.children.is_empty() || !matches!(b.style.height, css::SizeVal::Auto)) && raw_b > *max_b {
            *max_b = raw_b;
        }
        let next_clip = if b.style.clips_overflow() {
            Some(clip_r.map_or(raw_r, |cr| cr.min(raw_r)))
        } else {
            clip_r
        };
        for c in &b.children {
            walk(c, next_clip, max_r, max_b);
        }
    }
    let (raw_w, raw_h) = if let Some(root) = st.layout.as_ref() {
        let mut max_r = 0.0f32;
        let mut max_b = 0.0f32;
        walk(root, None, &mut max_r, &mut max_b);
        let w = if max_r > 1.0 { max_r } else { 360.0 * scale };
        let h = if max_b > 1.0 { max_b.max(st.total_h) } else { st.total_h };
        (w, h)
    } else {
        (360.0 * scale, st.total_h)
    };
    let w = (raw_w / scale).ceil() as i32;
    let h = (raw_h / scale).ceil() as i32;
    (w.clamp(240, 800), h.clamp(80, 600))
}

#[allow(clippy::too_many_arguments)]
fn make_mouse_init(
    st: &PageState,
    x: f32,
    y: f32,
    box_rect: Option<RectF>,
    button: i32,
    buttons: i32,
    detail: i32,
    related: Option<NodeId>,
    mods: InputMods,
) -> MouseEvInit {
    let inv_scale = 1.0 / st.effective_scale();
    let cx = x * inv_scale;
    let cy = y * inv_scale;
    let (ox, oy) = match box_rect {
        Some(r) => ((x - r.x) * inv_scale, (y - r.y) * inv_scale),
        None => (cx, cy),
    };
    MouseEvInit {
        client_x: cx,
        client_y: cy,
        page_x: (x + st.scroll_x) * inv_scale,
        page_y: (y + st.scroll_y) * inv_scale,
        offset_x: ox,
        offset_y: oy,
        button,
        buttons,
        detail,
        ctrl: mods.ctrl,
        shift: mods.shift,
        alt: mods.alt,
        meta: mods.meta,
        related_target: related,
    }
}

fn clear_subframe_focus(st: &mut PageState) {
    st.focused_subframe_sel_all = false;
    if let Some((sf_nid, sf_inp)) = st.focused_subframe.take() {
        let flushed = if let Some(sf) = st.subframes.get_mut(&sf_nid) {
            sf.js.dispatch_event(sf_inp, "change");
            sf.js.dispatch_focus_event(sf_inp, "blur", None);
            sf.js.dispatch_focus_event(sf_inp, "focusout", None);
            sf.dirty = true;
            true
        } else {
            false
        };
        if flushed {
            st.flush_subframe_messages(sf_nid);
        }
    }
}

fn set_focus_node(st: &mut PageState, next: Option<NodeId>) {
    if next.is_some() {
        clear_subframe_focus(st);
    }
    let prev = st.focused;
    if prev == next {
        return;
    }
    st.ime_preedit.clear();
    if let Some(old) = prev {
        let changed_val = {
            let d = st.doc.borrow();
            d.elem(old)
                .filter(|e| matches!(e.tag.as_str(), "input" | "textarea"))
                .is_some_and(|e| e.value != st.focused_initial_val)
        };
        if changed_val {
            st.dispatch_event_all(old, "change");
        }
        st.dispatch_focus_event_all(old, "blur", next);
        st.dispatch_focus_event_all(old, "focusout", next);
    }
    st.focused = next;
    if let Some(nid) = next {
        let val = st.doc.borrow().elem(nid).map(|e| e.value.clone()).unwrap_or_default();
        let char_len = val.chars().count();
        st.focused_caret = char_len;
        st.focused_sel = None;
        st.focused_initial_val = val;
        let mut lb = st.layout_bridge.borrow_mut();
        lb.focused_node = Some(nid);
        lb.input_selection.insert(nid, (char_len, char_len));
    } else {
        st.focused_caret = 0;
        st.focused_sel = None;
        st.focused_initial_val.clear();
        st.layout_bridge.borrow_mut().focused_node = None;
    }
    if let Some(nid) = next {
        st.dispatch_focus_event_all(nid, "focus", prev);
        st.dispatch_focus_event_all(nid, "focusin", prev);
    }
}

fn is_text_input_elem(d: &Document, fid: NodeId) -> bool {
    d.elem(fid).is_some_and(|e| {
        let it = e.get_attr("type").unwrap_or("").to_ascii_lowercase();
        e.tag == "textarea"
            || (e.tag == "input"
                && !matches!(
                    it.as_str(),
                    "checkbox" | "radio" | "submit" | "button" | "reset" | "image" | "hidden" | "range" | "color" | "file"
                ))
    })
}

fn is_editable_input(d: &Document, fid: NodeId) -> bool {
    is_text_input_elem(d, fid) && !d.is_control_disabled(fid) && !is_control_readonly(d, fid)
}

fn is_range_input(d: &Document, id: NodeId) -> bool {
    d.elem(id).is_some_and(|e| {
        e.tag == "input" && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("range"))
    })
}

fn is_file_input(d: &Document, id: NodeId) -> bool {
    d.elem(id).is_some_and(|e| {
        e.tag == "input" && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("file"))
    })
}

fn is_color_input(d: &Document, id: NodeId) -> bool {
    d.elem(id).is_some_and(|e| {
        e.tag == "input" && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("color"))
    })
}

fn input_style_and_box(st: &PageState, node: NodeId) -> (f32, bool, bool, bool, Vec<String>, f32, f32) {
    let scale = st.effective_scale();
    let lb = st.layout_bridge.borrow();
    let (font_px, bold, italic, mono, families) = lb
        .styles
        .get(node.0)
        .map(|s| (s.font_size * scale, s.font_bold, s.font_italic, s.font_mono, s.font_family.clone()))
        .unwrap_or_else(|| (14.0 * scale, false, false, false, Vec::new()));
    let (bw, bh) = lb
        .screen_rects
        .get(&node)
        .map(|&(_, _, sw, sh)| (sw * scale, sh * scale))
        .unwrap_or((300.0 * scale, 100.0 * scale));
    (font_px, bold, italic, mono, families, bw, bh)
}

#[allow(clippy::too_many_arguments)]
fn textarea_line_bounds(
    val: &str,
    font_px: f32,
    bold: bool,
    italic: bool,
    mono: bool,
    families: &[String],
    box_w: f32,
    caret: usize,
) -> (usize, usize) {
    textarea_visual_line_bounds(val, font_px, bold, italic, mono, families, box_w, caret)
}

#[allow(clippy::too_many_arguments)]
fn textarea_move_vert(
    val: &str,
    font_px: f32,
    bold: bool,
    italic: bool,
    mono: bool,
    families: &[String],
    box_w: f32,
    caret: usize,
    up: bool,
) -> usize {
    textarea_visual_move_vert(val, font_px, bold, italic, mono, families, box_w, caret, if up { -1 } else { 1 })
}

fn insert_committed_text(st: &mut PageState, text: &str) {
    if text.is_empty() {
        return;
    }
    if st.find_open && st.find_focused {
        if st.find_sel_all {
            st.find_query.clear();
            st.find_sel_all = false;
        }
        st.find_query.push_str(&text.replace(['\r', '\n'], ""));
        st.update_find_matches();
    } else if st.inspector_open && st.focused.is_none() && st.focused_subframe.is_none() {
        st.inspector_repl.push_str(&text.replace(['\r', '\n'], ""));
        st.mark_dirty();
    } else if let Some(fid) = st.focused {
        let (editable, is_single_line) = {
            let d = st.doc.borrow();
            (
                is_editable_input(&d, fid),
                d.elem(fid).is_some_and(|e| e.tag == "input"),
            )
        };
        if editable {
            let ins = if is_single_line {
                text.replace(['\r', '\n'], "")
            } else {
                text.replace("\r\n", "\n").replace('\r', "\n")
            };
            if ins.is_empty() {
                return;
            }
            let new_pos = {
                let mut d = st.doc.borrow_mut();
                let max_len = control_maxlength(&d, fid);
                let res = d.elem_mut(fid).and_then(|e| {
                    let len = e.value.chars().count();
                    let c = st.focused_caret.min(len);
                    let (lo, hi) = match st.focused_sel.map(|a| a.min(len)).filter(|&a| a != c) {
                        Some(a) => (a.min(c), a.max(c)),
                        None => (c, c),
                    };
                    let before_len = e.value.len();
                    let pos = replace_char_range(&mut e.value, lo, hi, &ins, max_len);
                    (e.value.len() != before_len || lo != hi).then_some(pos)
                });
                if res.is_some() {
                    d.mark_style_dirty(fid);
                    d.mark_layout_dirty(fid);
                }
                res
            };
            if let Some(pos) = new_pos {
                st.focused_caret = pos;
                st.focused_sel = None;
                st.sync_selection_to_bridge();
                st.dispatch_event_all(fid, "input");
                st.flush_js_all();
                st.relayout();
            }
        }
    } else if let Some((sf_nid, sf_inp)) = st.focused_subframe {
        let replace_all = st.focused_subframe_sel_all;
        let updated = if let Some(sf) = st.subframes.get_mut(&sf_nid) {
            let (editable, is_single_line) = {
                let d = sf.doc.borrow();
                (is_editable_input(&d, sf_inp), d.elem(sf_inp).is_some_and(|e| e.tag == "input"))
            };
            if editable {
                let ins = if is_single_line {
                    text.replace(['\r', '\n'], "")
                } else {
                    text.replace("\r\n", "\n").replace('\r', "\n")
                };
                if !ins.is_empty() || replace_all {
                    let changed = {
                        let mut d = sf.doc.borrow_mut();
                        let max_len = control_maxlength(&d, sf_inp);
                        let ok = d.elem_mut(sf_inp).is_some_and(|e| {
                            let prev = e.value.clone();
                            let len = e.value.chars().count();
                            let lo = if replace_all { 0 } else { len };
                            replace_char_range(&mut e.value, lo, len, &ins, max_len);
                            e.value != prev
                        });
                        if ok {
                            d.mark_style_dirty(sf_inp);
                            d.mark_layout_dirty(sf_inp);
                            d.mutation_ver = d.mutation_ver.wrapping_add(1);
                        }
                        ok
                    };
                    if changed {
                        sf.js.dispatch_event(sf_inp, "input");
                        sf.dirty = true;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };
        st.focused_subframe_sel_all = false;
        if updated {
            st.flush_subframe_messages(sf_nid);
            st.flush_js_all();
            st.mark_dirty();
        }
    }
}

fn estimate_input_caret(
    st: &mut PageState,
    node: NodeId,
    box_rect: RectF,
    cur_caret: usize,
    x: f32,
    y: f32,
) -> usize {
    let (val, multiline, password) = {
        let d = st.doc.borrow();
        let Some(e) = d.elem(node) else { return 0 };
        let ml = e.tag == "textarea";
        let pw = e.tag == "input" && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password"));
        (e.value.clone(), ml, pw)
    };
    let (font_px, bold, italic, mono, families, _, _) = input_style_and_box(st, node);
    let disp = if password { "•".repeat(val.chars().count()) } else { val };
    measure_input_caret_for_click(
        &disp,
        font_px,
        bold,
        italic,
        mono,
        &families,
        box_rect.w,
        box_rect.h,
        multiline,
        cur_caret,
        x - box_rect.x,
        y - box_rect.y,
    )
}

fn update_range_from_x(st: &mut PageState, node: NodeId, box_rect: RectF, x: f32) -> bool {
    let mut d = st.doc.borrow_mut();
    if d.is_control_disabled(node) {
        return false;
    }
    let Some(e) = d.elem_mut(node) else { return false };
    let min_v = e.get_attr("min").and_then(|s| s.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(0.0);
    let max_v = e.get_attr("max").and_then(|s| s.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(100.0);
    let (min_v, max_v) = if max_v > min_v { (min_v, max_v) } else { (0.0, 100.0) };
    let step_attr = e.get_attr("step").map(|s| s.trim().to_ascii_lowercase());
    let step_opt = match step_attr.as_deref() {
        Some("any") => None,
        Some(s) => s.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).or(Some(1.0)),
        None => Some(1.0),
    };
    let thumb_r = (((box_rect.h.round() as i32 - 8).clamp(12, 18)) / 2) as f32;
    let track_l = box_rect.x + thumb_r;
    let track_r = (box_rect.x + box_rect.w - thumb_r).max(track_l + 4.0);
    let ratio = ((x - track_l) / (track_r - track_l)).clamp(0.0, 1.0);
    let mut v = min_v + ratio * (max_v - min_v);
    if let Some(step) = step_opt {
        v = min_v + ((v - min_v) / step).round() * step;
    }
    v = v.clamp(min_v, max_v);
    let next_str = if (v - v.round()).abs() < 1e-4 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    if e.value == next_str {
        return false;
    }
    e.value = next_str;
    d.mark_style_dirty(node);
    d.mark_layout_dirty(node);
    d.mutation_ver = d.mutation_ver.wrapping_add(1);
    true
}

enum SelectMenuEntry {
    Header(String),
    Option { node: NodeId, label: String, value: String, disabled: bool, selected: bool },
}

fn collect_select_menu(d: &Document, sel_id: NodeId) -> Vec<SelectMenuEntry> {
    let selected_node = d.selected_option_node(sel_id);

    let mut entries = Vec::new();
    let push_opt = |entries: &mut Vec<SelectMenuEntry>, oid: NodeId, indent: bool| {
        let Some(oe) = d.elem(oid).filter(|e| e.tag == "option") else { return };
        let text = d.text_content(oid).trim().to_string();
        let value = oe.get_attr("value").map(String::from).unwrap_or_else(|| text.clone());
        let label = if indent { format!("  {text}") } else { text };
        entries.push(SelectMenuEntry::Option {
            node: oid,
            label,
            value,
            disabled: d.is_control_disabled(oid),
            selected: selected_node == Some(oid),
        });
    };
    for cid in d.element_children_of(sel_id) {
        let Some(ce) = d.elem(cid) else { continue };
        if ce.tag == "optgroup" {
            let hdr = ce.get_attr("label").unwrap_or("").trim().to_string();
            if !hdr.is_empty() {
                entries.push(SelectMenuEntry::Header(hdr));
            }
            for oid in d.element_children_of(cid) {
                push_opt(&mut entries, oid, true);
            }
        } else if ce.tag == "option" {
            push_opt(&mut entries, cid, false);
        }
    }
    entries
}

fn apply_select_option(st: &mut PageState, sel_id: NodeId, opt_id: NodeId, next_val: String) {
    {
        let mut d = st.doc.borrow_mut();
        let opt_idx = d
            .iter_elements(sel_id)
            .into_iter()
            .filter(|&oid| oid != sel_id && d.elem(oid).is_some_and(|e| e.tag == "option"))
            .position(|oid| oid == opt_id);
        let applied = opt_idx.is_some_and(|i| d.set_select_index(sel_id, i));
        if !applied {
            if !d.set_select_value(sel_id, &next_val) {
                if let Some(se) = d.elem_mut(sel_id) {
                    se.value = next_val;
                    se.selected_option = Some(opt_id);
                    d.mark_style_dirty(sel_id);
                    d.mark_layout_dirty(sel_id);
                }
                d.mutation_ver = d.mutation_ver.wrapping_add(1);
            }
        }
    }
    st.dispatch_event_all(sel_id, "input");
    st.dispatch_event_all(sel_id, "change");
    st.flush_js_all();
    st.relayout();
}

fn resolve_click_target(d: &Document, h: &layout::HitInfo) -> (NodeId, bool, bool, bool, bool, bool) {
    if d.elem(h.node).is_some_and(|e| {
        e.tag == "input"
            && e.get_attr("type")
                .is_some_and(|t| t.eq_ignore_ascii_case("image"))
    }) {
        return (h.node, false, false, false, true, false);
    }
    let direct_ctrl = h.is_input || h.is_select || h.is_checkbox || h.is_button || h.link_href.is_some();
    if !direct_ctrl {
        if let Some(btn_id) = d.closest_tag(h.node, "button") {
            return (btn_id, false, false, false, true, false);
        }
        let label_target = d.closest_tag(h.node, "label").and_then(|lid| {
            if let Some(fid) = d.get_attr(lid, "for").filter(|s| !s.is_empty()) {
                d.get_element_by_id(fid)
            } else {
                d.iter_elements(lid).into_iter().find(|&cid| {
                    d.elem(cid).is_some_and(|e| matches!(e.tag.as_str(), "input" | "textarea" | "select" | "button"))
                })
            }
        });
        if let Some(target) = label_target {
            if let Some(e) = d.elem(target) {
                let it = e.get_attr("type").unwrap_or("").to_ascii_lowercase();
                let chk = e.tag == "input" && matches!(it.as_str(), "checkbox" | "radio");
                let btn = e.tag == "button"
                    || (e.tag == "input" && matches!(it.as_str(), "submit" | "button" | "reset" | "image"));
                let sel = e.tag == "select";
                let inp = e.tag == "textarea" || (e.tag == "input" && !chk && !btn && it != "hidden");
                return (target, inp, sel, chk, btn, true);
            }
        }
    }
    (h.node, h.is_input, h.is_select, h.is_checkbox, h.is_button, false)
}

fn reset_form_controls(st: &mut PageState, form: NodeId) {
    let prevented = st.dispatch_event_all(form, "reset");
    if prevented {
        st.flush_js_all();
        return;
    }
    let mut d = st.doc.borrow_mut();
    let fields: Vec<NodeId> = d
        .iter_elements(d.root)
        .into_iter()
        .filter(|&fid| d.form_owner(fid) == Some(form))
        .collect();
    for fid in fields {
        let tag = d.elem(fid).map(|e| e.tag.clone()).unwrap_or_default();
        match tag.as_str() {
            "input" => {
                let is_file = d
                    .get_attr(fid, "type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("file"));
                if is_file {
                    d.set_file_input(fid, Vec::new());
                } else if let Some(e) = d.elem_mut(fid) {
                    let init_val = e.get_attr("value").unwrap_or("").to_string();
                    let init_chk = e.get_attr("checked").is_some();
                    e.value = init_val;
                    e.checked = init_chk;
                    d.mark_style_dirty(fid);
                    d.mark_layout_dirty(fid);
                }
            }
            "textarea" => {
                let init_val = d.text_content(fid);
                if let Some(e) = d.elem_mut(fid) {
                    e.value = init_val;
                    d.mark_style_dirty(fid);
                    d.mark_layout_dirty(fid);
                }
            }
            "select" => {
                if let Some(se) = d.elem_mut(fid) {
                    se.value.clear();
                    se.selected_option = None;
                    d.mark_style_dirty(fid);
                    d.mark_layout_dirty(fid);
                }
            }
            _ => {}
        }
    }
    d.mutation_ver = d.mutation_ver.wrapping_add(1);
}

#[allow(clippy::too_many_arguments)]
fn activate_click_default(
    st: &mut PageState,
    h: &layout::HitInfo,
    x: f32,
    y: f32,
    eff_node: NodeId,
    is_checkbox: bool,
    is_button: bool,
) {
    if is_checkbox {
        {
            let mut d = st.doc.borrow_mut();
            let input_type = d.get_attr(eff_node, "type").unwrap_or("").to_ascii_lowercase();
            if input_type == "radio" {
                d.set_radio_checked(eff_node, true);
            } else if let Some(e) = d.elem_mut(eff_node) {
                e.checked = !e.checked;
                d.mark_style_dirty(eff_node);
                d.mark_layout_dirty(eff_node);
                d.mutation_ver = d.mutation_ver.wrapping_add(1);
            }
        }
        st.dispatch_event_all(eff_node, "input");
        st.dispatch_event_all(eff_node, "change");
        st.flush_js_all();
        st.relayout();
    } else if is_button {
        let (tag, btn_type, form) = {
            let d = st.doc.borrow();
            let tag = d.elem(eff_node).map(|e| e.tag.clone()).unwrap_or_default();
            let bt = d.get_attr(eff_node, "type").unwrap_or("").to_ascii_lowercase();
            let f = d.form_owner(eff_node);
            (tag, bt, f)
        };
        if btn_type == "button" {
            st.relayout();
        } else if btn_type == "reset" {
            if let Some(form) = form {
                reset_form_controls(st, form);
            }
            st.relayout();
        } else if let Some(form) = form {
            let is_submit = tag == "button" || matches!(btn_type.as_str(), "" | "submit" | "image");
            if is_submit {
                st.submit_form(form, Some(eff_node));
            } else {
                st.relayout();
            }
        } else {
            st.relayout();
        }
    } else if let Some(ref href) = h.link_href {
        let base_str = st.base_url_override.as_deref().unwrap_or(&st.url);
        let base = ParsedUrl::parse(base_str);
        if let Some(resolved) = base.and_then(|b| b.resolve(href)) {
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
                    let ext_opt = if st.private { None } else { Some(st.env.ext.clone()) };
                    start_download(st.tab_id, &resolved.raw, suggested, Some(st.jar.clone()), ref_opt, ext_opt);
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
        let media_info = st.doc.borrow().elem(h.node).and_then(|e| {
            if e.tag == "video" || e.tag == "audio" {
                Some((e.tag == "video", e.get_attr("controls").is_some()))
            } else {
                None
            }
        });
        if let Some((is_video, has_controls)) = media_info {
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
                    st.start_or_toggle_media(h.node, None, true, true);
                } else if bw >= 180 && rx >= (bw - 28) as f32 {
                    let next_fs = if st.fullscreen_node == Some(h.node) { None } else { Some(h.node) };
                    st.set_fullscreen_state(next_fs, true, false);
                    st.flush_js_all();
                } else if rx >= (bw - right_icons_w) as f32 {
                    let next_mute = {
                        let mut ms = st.media_states.borrow_mut();
                        let entry = ms.entry(h.node).or_insert_with(default_media_snapshot);
                        entry.muted = !entry.muted;
                        entry.muted
                    };
                    if st.media_nodes.contains(&h.node) {
                        st.queue_media_op(MediaUiOp::SetMute(h.node, next_mute || st.tab_muted));
                    }
                    st.dispatch_media_event_all(h.node, "volumechange");
                    st.update_audio_indicator();
                    st.mark_dirty();
                } else if rx >= track_l && rx <= track_r {
                    let dur = st.media_states.borrow().get(&h.node).map_or(0.0, |s| s.duration);
                    if dur > 0.0 {
                        let target_t = (((rx - track_l) / (track_r - track_l).max(1.0)).clamp(0.0, 1.0) as f64) * dur;
                        if st.media_nodes.contains(&h.node) {
                            st.queue_media_op(MediaUiOp::Seek(h.node, target_t));
                        }
                        if let Some(s) = st.media_states.borrow_mut().get_mut(&h.node) { s.current_time = target_t; }
                        st.dispatch_media_event_all(h.node, "timeupdate");
                        st.mark_dirty();
                    }
                }
            } else if !is_video {
                let time_w = if bw >= 200 { 80 } else { 0 };
                let track_l = 38.0;
                let track_r = (bw - 34 - time_w).max(38 + 12) as f32;
                if rx < 38.0 {
                    st.start_or_toggle_media(h.node, None, true, true);
                } else if rx >= (bw - 32) as f32 {
                    let next_mute = {
                        let mut ms = st.media_states.borrow_mut();
                        let entry = ms.entry(h.node).or_insert_with(default_media_snapshot);
                        entry.muted = !entry.muted;
                        entry.muted
                    };
                    if st.media_nodes.contains(&h.node) {
                        st.queue_media_op(MediaUiOp::SetMute(h.node, next_mute || st.tab_muted));
                    }
                    st.dispatch_media_event_all(h.node, "volumechange");
                    st.update_audio_indicator();
                    st.mark_dirty();
                } else if bw >= 80 && rx >= track_l && rx <= track_r {
                    let dur = st.media_states.borrow().get(&h.node).map_or(0.0, |s| s.duration);
                    if dur > 0.0 {
                        let target_t = (((rx - track_l) / (track_r - track_l).max(1.0)).clamp(0.0, 1.0) as f64) * dur;
                        if st.media_nodes.contains(&h.node) {
                            st.queue_media_op(MediaUiOp::Seek(h.node, target_t));
                        }
                        if let Some(s) = st.media_states.borrow_mut().get_mut(&h.node) { s.current_time = target_t; }
                        st.dispatch_media_event_all(h.node, "timeupdate");
                        st.mark_dirty();
                    }
                } else {
                    st.start_or_toggle_media(h.node, None, true, true);
                }
            } else {
                st.start_or_toggle_media(h.node, None, true, true);
            }
        } else {
            st.relayout();
        }
    }
}

enum IframeNavTarget {
    SelfFrame,
    ParentPage,
    NewTab,
}

fn format_fs_media_time(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "0:00".to_string();
    }
    let total = secs.floor() as u64;
    let m = total / 60;
    let s = total % 60;
    if m >= 60 {
        format!("{}:{:02}:{:02}", m / 60, m % 60, s)
    } else {
        format!("{}:{:02}", m, s)
    }
}

fn fullscreen_bar_layout(w: i32, scale: f32) -> (i32, i32, i32, i32, i32) {
    let play_w = (36.0 * scale).round() as i32;
    let has_fs_btn = w >= (180.0 * scale).round() as i32;
    let right_icons_w = if has_fs_btn { (56.0 * scale).round() as i32 } else { (28.0 * scale).round() as i32 };
    let fs_w = if has_fs_btn { (28.0 * scale).round() as i32 } else { 0 };
    let time_w = if w >= (260.0 * scale).round() as i32 { (92.0 * scale).round() as i32 } else { 0 };
    let track_l = play_w;
    let track_r = (w - right_icons_w - time_w - 8).max(track_l + 16);
    (play_w, track_l, track_r, right_icons_w, fs_w)
}

fn record_fullscreen_video_bar(
    w: i32,
    h: i32,
    bar_h: i32,
    scale: f32,
    state: (bool, f64, f64, bool),
) -> DisplayList {
    let mut rec = DisplayRecorder::new(w, h, 0xFF00_0000);
    if bar_h <= 0 {
        return rec.finish();
    }
    let (playing, pos, dur, muted) = state;
    let bar_top = h - bar_h;
    rec.fill_rect(0.0, bar_top as f32, w as f32, bar_h as f32, 0xe614_141a);
    let cy = (bar_top + h) / 2;
    let (play_w, track_l, track_r, right_icons_w, fs_w) = fullscreen_bar_layout(w, scale);
    let px = play_w / 2;
    if playing {
        rec.fill_rect((px - 5) as f32, (cy - 6) as f32, 3.0, 12.0, 0xffff_ffff);
        rec.fill_rect((px + 2) as f32, (cy - 6) as f32, 3.0, 12.0, 0xffff_ffff);
    } else {
        for col in 0..9 {
            let half = (8 - col) / 2;
            rec.fill_rect(
                (px - 4 + col) as f32,
                (cy - half) as f32,
                1.0,
                (2 * half + 1) as f32,
                0xffff_ffff,
            );
        }
    }
    let track_w = (track_r - track_l).max(0);
    rec.fill_rounded_rect(track_l as f32, (cy - 2) as f32, track_w as f32, 4.0, 2.0, 0x66ff_ffff);
    let frac = if dur > 0.0 { (pos / dur).clamp(0.0, 1.0) } else { 0.0 };
    let fill_w = (track_w as f64 * frac).round() as i32;
    if fill_w > 0 {
        rec.fill_rounded_rect(
            track_l as f32,
            (cy - 2) as f32,
            fill_w.min(track_w) as f32,
            4.0,
            2.0,
            0xff4f_8cff,
        );
    }
    if w >= (260.0 * scale).round() as i32 {
        let label = format!("{} / {}", format_fs_media_time(pos), format_fs_media_time(dur));
        let tx = (track_r + 6) as f32;
        let tw = ((w - right_icons_w - 4) - (track_r + 6)).max(0) as f32;
        let font = TextFontSpec {
            family: "Segoe UI".to_string(),
            fallbacks: Vec::new(),
            size: 11.5 * scale,
            weight: 400,
            italic: false,
            mono: false,
            underline: false,
            line_through: false,
        };
        rec.draw_text(
            label,
            tx,
            bar_top as f32,
            tw,
            bar_h as f32,
            0xffdc_dce6,
            font,
            TextAlign::Right,
            false,
            false,
            true,
        );
    }
    let mx = w - if fs_w > 0 { fs_w + (right_icons_w - fs_w) / 2 } else { right_icons_w / 2 };
    rec.fill_rect((mx - 6) as f32, (cy - 3) as f32, 4.0, 6.0, 0xffe8_e8f0);
    rec.fill_rect((mx - 2) as f32, (cy - 5) as f32, 2.0, 10.0, 0xffe8_e8f0);
    if muted {
        rec.fill_rect((mx + 2) as f32, (cy - 3) as f32, 2.0, 6.0, 0xffff_6b6b);
    } else {
        rec.fill_rect((mx + 2) as f32, (cy - 3) as f32, 1.0, 6.0, 0xffe8_e8f0);
        rec.fill_rect((mx + 4) as f32, (cy - 5) as f32, 1.0, 10.0, 0xffe8_e8f0);
    }
    if fs_w > 0 {
        let fx = w - fs_w / 2;
        rec.stroke_rounded_rect((fx - 6) as f32, (cy - 4) as f32, 12.0, 8.0, 1.0, 1.0, 0xffe8_e8f0);
        rec.fill_rect((fx - 2) as f32, (cy - 1) as f32, 4.0, 2.0, 0xffe8_e8f0);
    }
    rec.finish()
}

fn handle_fullscreen_bar_click(st: &mut PageState, vid_nid: NodeId, x: f32) {
    let w = st.vw.max(1);
    let scale = st.effective_scale();
    let (play_w, track_l, track_r, right_icons_w, fs_w) = fullscreen_bar_layout(w, scale);
    if x < play_w as f32 {
        st.start_or_toggle_media(vid_nid, None, true, true);
    } else if fs_w > 0 && x >= (w - fs_w) as f32 {
        st.set_fullscreen_state(None, true, false);
        st.flush_js_all();
    } else if x >= (w - right_icons_w) as f32 {
        let next_mute = {
            let mut ms = st.media_states.borrow_mut();
            let entry = ms.entry(vid_nid).or_insert_with(default_media_snapshot);
            entry.muted = !entry.muted;
            entry.muted
        };
        if st.media_nodes.contains(&vid_nid) {
            st.queue_media_op(MediaUiOp::SetMute(vid_nid, next_mute || st.tab_muted));
        }
        st.dispatch_media_event_all(vid_nid, "volumechange");
        st.update_audio_indicator();
        st.mark_dirty();
    } else if x >= track_l as f32 && x <= track_r as f32 {
        let dur = st.media_states.borrow().get(&vid_nid).map_or(0.0, |s| s.duration);
        if dur > 0.0 {
            let target_t = (((x - track_l as f32) / (track_r - track_l).max(1) as f32).clamp(0.0, 1.0) as f64) * dur;
            if st.media_nodes.contains(&vid_nid) {
                st.queue_media_op(MediaUiOp::Seek(vid_nid, target_t));
            }
            if let Some(s) = st.media_states.borrow_mut().get_mut(&vid_nid) { s.current_time = target_t; }
            st.dispatch_media_event_all(vid_nid, "timeupdate");
            st.mark_dirty();
        }
    }
}

enum IframeClickAction {
    None,
    Nav(String, IframeNavTarget),
    SubmitForm(NodeId, Option<NodeId>),
}

fn reset_subframe_form(sf: &mut SubFrame, form: NodeId) {
    sf.js.dispatch_event(form, "reset");
    if sf.js.was_prevented() {
        sf.dirty = true;
        return;
    }
    let mut d = sf.doc.borrow_mut();
    let fields: Vec<NodeId> = d
        .iter_elements(d.root)
        .into_iter()
        .filter(|&fid| d.form_owner(fid) == Some(form))
        .collect();
    for fid in fields {
        let tag = d.elem(fid).map(|e| e.tag.clone()).unwrap_or_default();
        match tag.as_str() {
            "input" => {
                let is_file = d
                    .get_attr(fid, "type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("file"));
                if is_file {
                    d.set_file_input(fid, Vec::new());
                } else if let Some(e) = d.elem_mut(fid) {
                    let init_val = e.get_attr("value").unwrap_or("").to_string();
                    let init_chk = e.get_attr("checked").is_some();
                    e.value = init_val;
                    e.checked = init_chk;
                    d.mark_style_dirty(fid);
                    d.mark_layout_dirty(fid);
                }
            }
            "textarea" => {
                let init_val = d.text_content(fid);
                if let Some(e) = d.elem_mut(fid) {
                    e.value = init_val;
                    d.mark_style_dirty(fid);
                    d.mark_layout_dirty(fid);
                }
            }
            "select" => {
                if let Some(se) = d.elem_mut(fid) {
                    se.value.clear();
                    se.selected_option = None;
                    d.mark_style_dirty(fid);
                    d.mark_layout_dirty(fid);
                }
            }
            _ => {}
        }
    }
    d.mutation_ver = d.mutation_ver.wrapping_add(1);
    sf.dirty = true;
}

fn handle_iframe_click(st: &mut PageState, iframe_node: NodeId, box_rect: RectF, x: f32, y: f32) -> bool {
    let scale = st.effective_scale();
    let (pad_l, pad_t) = st
        .layout_bridge
        .borrow()
        .styles
        .get(iframe_node.0)
        .map(|s| {
            (
                (s.border_width.left + s.padding.left) * scale,
                (s.border_width.top + s.padding.top) * scale,
            )
        })
        .unwrap_or((0.0, 0.0));
    let lx = x - box_rect.x - pad_l;
    let ly = y - box_rect.y - pad_t;
    let (click_action, focus_input): (IframeClickAction, Option<NodeId>) = {
        let Some(sf) = st.subframes.get_mut(&iframe_node) else {
            return false;
        };
        let Some(sub_root) = sf.layout.as_ref() else {
            return false;
        };
        let sub_vh = sf.last_h.max(1) as f32;
        let Some(sub_hit) = hit_test(sub_root, lx, ly, sf.scroll_x, sf.scroll_y, sub_vh) else {
            return true;
        };
        let (eff_node, is_input, is_select, is_checkbox, is_button, via_label) = {
            let d = sf.doc.borrow();
            resolve_click_target(&d, &sub_hit)
        };
        let ctrl_disabled = (is_input || is_select || is_checkbox || is_button)
            && sf.doc.borrow().is_control_disabled(eff_node);
        let inv_scale = 1.0 / scale;
        let minit = MouseEvInit {
            client_x: lx * inv_scale,
            client_y: ly * inv_scale,
            page_x: (lx + sf.scroll_x) * inv_scale,
            page_y: (ly + sf.scroll_y) * inv_scale,
            offset_x: (lx - sub_hit.box_rect.x) * inv_scale,
            offset_y: (ly - sub_hit.box_rect.y) * inv_scale,
            button: 0,
            buttons: 0,
            detail: 1,
            ctrl: false,
            shift: false,
            alt: false,
            meta: false,
            related_target: None,
        };
        let before_v = sf.doc.borrow().mutation_ver;
        let mut act = IframeClickAction::None;
        let mut hit_editable = None;
        if !ctrl_disabled {
            let click_target = if is_button && !via_label {
                sub_hit.node
            } else if is_input || is_select || is_checkbox || is_button {
                eff_node
            } else if let Some(ln) = sub_hit.link_node {
                ln
            } else {
                sub_hit.node
            };
            let prevented = if via_label {
                sf.js.dispatch_mouse_event(sub_hit.node, "click", &minit);
                if sf.js.was_prevented() {
                    true
                } else {
                    sf.js.dispatch_mouse_event(eff_node, "click", &minit);
                    sf.js.was_prevented()
                }
            } else {
                sf.js.dispatch_mouse_event(click_target, "click", &minit);
                sf.js.was_prevented()
            };
            if is_input && is_editable_input(&sf.doc.borrow(), eff_node) {
                hit_editable = Some(eff_node);
            }
            if !prevented {
                if is_checkbox {
                    {
                        let mut d = sf.doc.borrow_mut();
                        let input_type = d.get_attr(eff_node, "type").unwrap_or("").to_ascii_lowercase();
                        if input_type == "radio" {
                            d.set_radio_checked(eff_node, true);
                        } else if let Some(e) = d.elem_mut(eff_node) {
                            e.checked = !e.checked;
                            d.mark_style_dirty(eff_node);
                            d.mark_layout_dirty(eff_node);
                            d.mutation_ver = d.mutation_ver.wrapping_add(1);
                        }
                    }
                    sf.js.dispatch_event(eff_node, "input");
                    sf.js.dispatch_event(eff_node, "change");
                    sf.dirty = true;
                } else if is_button {
                    let (tag, btn_type, form) = {
                        let d = sf.doc.borrow();
                        let tag = d.elem(eff_node).map(|e| e.tag.clone()).unwrap_or_default();
                        let bt = d.get_attr(eff_node, "type").unwrap_or("").to_ascii_lowercase();
                        let f = d.form_owner(eff_node);
                        (tag, bt, f)
                    };
                    if btn_type == "reset" {
                        if let Some(form) = form {
                            reset_subframe_form(sf, form);
                        }
                    } else if btn_type != "button" {
                        let is_submit = tag == "button" || matches!(btn_type.as_str(), "" | "submit" | "image");
                        if is_submit && sf.sandbox.forms_allowed() {
                            if let Some(form) = form {
                                act = IframeClickAction::SubmitForm(form, Some(eff_node));
                            }
                        }
                    }
                } else if let Some(ref href) = sub_hit.link_href {
                    let target = sub_hit
                        .link_node
                        .and_then(|ln| sf.doc.borrow().get_attr(ln, "target").map(|t| t.trim().to_ascii_lowercase()));
                    let nav_t = match target.as_deref() {
                        Some("_blank") => sf.sandbox.popups_allowed().then_some(IframeNavTarget::NewTab),
                        Some("_top") | Some("_parent") => sf.sandbox.top_nav_allowed().then_some(IframeNavTarget::ParentPage),
                        _ => Some(IframeNavTarget::SelfFrame),
                    };
                    if let Some(nt) = nav_t {
                        if let Some(u) = ParsedUrl::parse(&sf.url).and_then(|b| b.resolve(href)) {
                            act = IframeClickAction::Nav(u.raw, nt);
                        }
                    }
                }
            }
        }
        if sf.doc.borrow().mutation_ver != before_v {
            sf.dirty = true;
        }
        (act, hit_editable)
    };
    if let Some(inp) = focus_input {
        set_focus_node(st, None);
        if st.focused_subframe != Some((iframe_node, inp)) {
            clear_subframe_focus(st);
            st.focused_subframe = Some((iframe_node, inp));
            st.focused_subframe_sel_all = false;
            if let Some(sf) = st.subframes.get_mut(&iframe_node) {
                sf.js.dispatch_focus_event(inp, "focus", None);
                sf.js.dispatch_focus_event(inp, "focusin", None);
                sf.dirty = true;
            }
        } else {
            st.focused_subframe_sel_all = false;
            if let Some(sf) = st.subframes.get_mut(&iframe_node) {
                sf.dirty = true;
            }
        }
    } else {
        clear_subframe_focus(st);
    }
    st.flush_subframe_messages(iframe_node);
    st.flush_js_all();
    match click_action {
        IframeClickAction::None => {}
        IframeClickAction::Nav(next_url, nav_t) => match nav_t {
            IframeNavTarget::NewTab => post(Ev::OpenTab(st.tab_id, next_url)),
            IframeNavTarget::ParentPage => st.navigate_opt(&next_url, true, false),
            IframeNavTarget::SelfFrame => {
                let seq = st.nav_seq;
                st.requested_iframes.insert(iframe_node, next_url.clone());
                st.spawn_iframe_fetch(seq, iframe_node, next_url);
            }
        },
        IframeClickAction::SubmitForm(form, btn) => {
            st.submit_subframe_form(iframe_node, form, btn);
        }
    }
    st.mark_dirty();
    true
}

fn handle_iframe_wheel(st: &mut PageState, iframe_node: NodeId, delta: f32, shift: bool) -> bool {
    let scrolled = if let Some(sf) = st.subframes.get_mut(&iframe_node) {
        if shift {
            let max_sx = (sf.total_w - sf.last_w.max(1) as f32).max(0.0);
            if max_sx > 0.5 {
                let next = (sf.scroll_x - delta * 0.65).clamp(0.0, max_sx);
                if (next - sf.scroll_x).abs() > 0.1 {
                    sf.scroll_x = next;
                    sf.dirty = true;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            let max_sy = (sf.total_h - sf.last_h.max(1) as f32).max(0.0);
            if max_sy > 0.5 {
                let next = (sf.scroll_y - delta * 0.65).clamp(0.0, max_sy);
                if (next - sf.scroll_y).abs() > 0.1 {
                    sf.scroll_y = next;
                    sf.dirty = true;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        }
    } else {
        false
    };
    if scrolled {
        st.mark_dirty();
    }
    scrolled
}

fn vk_to_key_code(vk: u16, shift: bool) -> (&'static str, &'static str) {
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
        VK_MENU => ("Alt", "AltLeft"),
        VK_LWIN => ("Meta", "MetaLeft"),
        VK_RWIN => ("Meta", "MetaRight"),
        _ => match vk {
            0x14 => ("CapsLock", "CapsLock"),
            0x2D => ("Insert", "Insert"),
            0x41..=0x5A => {
                const LOW: [&str; 26] = ["a","b","c","d","e","f","g","h","i","j","k","l","m","n","o","p","q","r","s","t","u","v","w","x","y","z"];
                const HIGH: [&str; 26] = ["A","B","C","D","E","F","G","H","I","J","K","L","M","N","O","P","Q","R","S","T","U","V","W","X","Y","Z"];
                const CODES: [&str; 26] = ["KeyA","KeyB","KeyC","KeyD","KeyE","KeyF","KeyG","KeyH","KeyI","KeyJ","KeyK","KeyL","KeyM","KeyN","KeyO","KeyP","KeyQ","KeyR","KeyS","KeyT","KeyU","KeyV","KeyW","KeyX","KeyY","KeyZ"];
                let i = (vk - 0x41) as usize;
                (if shift { HIGH[i] } else { LOW[i] }, CODES[i])
            }
            0x30..=0x39 => {
                const DIGITS: [&str; 10] = ["0","1","2","3","4","5","6","7","8","9"];
                const SHIFTED: [&str; 10] = [")","!","@","#","$","%","^","&","*","("];
                const CODES: [&str; 10] = ["Digit0","Digit1","Digit2","Digit3","Digit4","Digit5","Digit6","Digit7","Digit8","Digit9"];
                let i = (vk - 0x30) as usize;
                (if shift { SHIFTED[i] } else { DIGITS[i] }, CODES[i])
            }
            0x70..=0x7B => {
                const FKEYS: [&str; 12] = ["F1","F2","F3","F4","F5","F6","F7","F8","F9","F10","F11","F12"];
                let i = (vk - 0x70) as usize;
                (FKEYS[i], FKEYS[i])
            }
            0xBA => (if shift { ":" } else { ";" }, "Semicolon"),
            0xBB => (if shift { "+" } else { "=" }, "Equal"),
            0xBC => (if shift { "<" } else { "," }, "Comma"),
            0xBD => (if shift { "_" } else { "-" }, "Minus"),
            0xBE => (if shift { ">" } else { "." }, "Period"),
            0xBF => (if shift { "?" } else { "/" }, "Slash"),
            0xC0 => (if shift { "~" } else { "`" }, "Backquote"),
            0xDB => (if shift { "{" } else { "[" }, "BracketLeft"),
            0xDC => (if shift { "|" } else { "\\" }, "Backslash"),
            0xDD => (if shift { "}" } else { "]" }, "BracketRight"),
            0xDE => (if shift { "\"" } else { "'" }, "Quote"),
            _ => ("Unidentified", "Unidentified"),
        },
    }
}

fn menu_item(id: usize, label: &str, enabled: bool) -> MenuEntry {
    MenuEntry {
        id,
        label: label.to_string(),
        enabled,
        checked: false,
        separator: false,
    }
}

fn menu_sep() -> MenuEntry {
    MenuEntry {
        id: 0,
        label: String::new(),
        enabled: false,
        checked: false,
        separator: true,
    }
}

fn handle_worker_input(env: &EnvCore, hwnd_key: isize, ev: InputEvent) {
    let Some(st_rc) = PAGES.with(|m| m.borrow().get(&hwnd_key).cloned()) else { return };
    match ev {
        InputEvent::Resize { w, h, dpi } => {
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                let nw = w.max(1);
                let nh = h.max(1);
                let ndpi = dpi.max(96);
                let dpi_changed = st.dpi != ndpi;
                st.dpi = ndpi;
                if nw != st.vw || nh != st.vh || dpi_changed {
                    st.vw = nw;
                    st.vh = nh;
                    if !st.suspended {
                        st.relayout();
                        st.update_media_queries_all();
                        st.dispatch_window_event_all("resize");
                        st.flush_observers_and_outputs();
                    } else {
                        st.update_sync_layout_snap();
                    }
                }
            }
        }
        InputEvent::CaptureChanged => {
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                st.sb_drag = false;
                st.drag_start = None;
                st.mouse_down_node = None;
                if st.active.take().is_some() {
                    st.relayout();
                }
            }
        }
        InputEvent::SetFocus => {
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                st.dispatch_window_event_all("focus");
                st.flush_js_all();
                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                    st.relayout();
                }
            }
        }
        InputEvent::KillFocus => {
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                st.ime_preedit.clear();
                st.ime_composing = false;
                st.dispatch_window_event_all("blur");
                st.flush_js_all();
                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                    st.relayout();
                }
            }
        }
        InputEvent::MouseMove { x, y, lbutton, mods, dpi } => {
            let Ok(mut st) = st_rc.try_borrow_mut() else { return };
            st.dpi = dpi.max(96);
            let xf = x as f32;
            let yf = y as f32;
            st.last_mouse = (x, y);
            let px = xf + st.scroll_x;
            let py = yf + st.scroll_y;
            if st.sb_drag {
                st.pending_hash = None;
                let vh = st.vh.max(1) as f32;
                let thumb_h = (vh * vh / st.total_h.max(vh)).max(24.0);
                let track = (vh - thumb_h).max(1.0);
                let frac = ((yf - st.sb_drag_off) / track).clamp(0.0, 1.0);
                st.scroll_y = frac * (st.total_h - vh).max(0.0);
                st.on_root_scroll_changed();
                st.mark_dirty();
                return;
            }
            if let Some(md_id) = st.mouse_down_node {
                if is_range_input(&st.doc.borrow(), md_id) {
                    let scale = st.effective_scale();
                    let sr_opt = {
                        let lb = st.layout_bridge.borrow();
                        lb.screen_rects
                            .get(&md_id)
                            .map(|&(sx, sy, sw, sh)| RectF {
                                x: sx * scale,
                                y: sy * scale,
                                w: sw * scale,
                                h: sh * scale,
                            })
                            .or_else(|| {
                                lb.node_rects.get(&md_id).map(|r| RectF {
                                    x: r.x * scale - st.scroll_x,
                                    y: r.y * scale - st.scroll_y,
                                    w: r.w * scale,
                                    h: r.h * scale,
                                })
                            })
                    };
                    if let Some(sr) = sr_opt {
                        if update_range_from_x(&mut st, md_id, sr, xf) {
                            st.dispatch_event_all(md_id, "input");
                            st.flush_js_all();
                            st.relayout();
                        }
                    }
                    return;
                }
            }
            if let Some((sx0, sy0)) = st.drag_start {
                st.selection = Some(TextSel { x0: sx0, y0: sy0, x1: px, y1: py });
                st.sync_page_selection_text();
                st.mark_dirty();
            } else {
                let hit = st.layout.as_ref().and_then(|root| {
                    hit_test(root, xf, yf, st.scroll_x, st.scroll_y, st.vh.max(1) as f32)
                });
                let next_cur = hit.as_ref().map_or(CursorKind::Default, |h| h.cursor);
                let next_hov = hit.as_ref().map(|h| h.node);
                let buttons = if lbutton || st.mouse_down_node.is_some() { 1 } else { 0 };
                let prev_cur = st.cursor;
                st.cursor = next_cur;
                if next_cur != prev_cur {
                    engine_bridge::post_ui_msg(UiMsg::MetaUpdate {
                        hwnd_key: st.hwnd_key,
                        url: None,
                        zoom: None,
                        paper_rgb: None,
                        cursor: Some(to_bridge_cursor(next_cur)),
                        ime_rect: None,
                    });
                }
                let prev_hov = st.hovered;
                if next_hov != prev_hov {
                    let (left_nodes, entered_nodes) = {
                        let d = st.doc.borrow();
                        let old_anc = prev_hov.map(|id| ancestor_chain(&d, id)).unwrap_or_default();
                        let new_anc = next_hov.map(|id| ancestor_chain(&d, id)).unwrap_or_default();
                        let old_set: HashSet<NodeId> = old_anc.iter().copied().collect();
                        let new_set: HashSet<NodeId> = new_anc.iter().copied().collect();
                        let left: Vec<NodeId> = old_anc.into_iter().filter(|id| !new_set.contains(id)).collect();
                        let mut entered: Vec<NodeId> = new_anc.into_iter().filter(|id| !old_set.contains(id)).collect();
                        entered.reverse();
                        (left, entered)
                    };
                    if let Some(old) = prev_hov {
                        let out_init = make_mouse_init(&st, xf, yf, None, 0, buttons, 0, next_hov, mods);
                        st.dispatch_mouse_event_all(old, "mouseout", &out_init);
                        for anc in left_nodes {
                            st.dispatch_mouse_event_all(anc, "mouseleave", &out_init);
                        }
                    }
                    st.hovered = next_hov;
                    if let Some(new_id) = next_hov {
                        let over_init = make_mouse_init(&st, xf, yf, hit.as_ref().map(|h| h.box_rect), 0, buttons, 0, prev_hov, mods);
                        st.dispatch_mouse_event_all(new_id, "mouseover", &over_init);
                        for anc in entered_nodes {
                            st.dispatch_mouse_event_all(anc, "mouseenter", &over_init);
                        }
                    }
                    st.flush_js_all();
                    st.relayout();
                }
                if let Some(ref h) = hit {
                    let mv_init = make_mouse_init(&st, xf, yf, Some(h.box_rect), 0, buttons, 0, None, mods);
                    st.dispatch_mouse_event_all(h.node, "mousemove", &mv_init);
                    st.flush_js_all();
                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                        st.relayout();
                    }
                }
            }
        }
        InputEvent::MouseLeave { mods, dpi } => {
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                st.dpi = dpi.max(96);
                let prev_hov = st.hovered.take();
                let had_active = st.active.take().is_some();
                if let Some(old) = prev_hov {
                    let (mx, my) = (st.last_mouse.0 as f32, st.last_mouse.1 as f32);
                    let out_init = make_mouse_init(&st, mx, my, None, 0, 0, 0, None, mods);
                    let chain = ancestor_chain(&st.doc.borrow(), old);
                    st.dispatch_mouse_event_all(old, "mouseout", &out_init);
                    for anc in chain {
                        st.dispatch_mouse_event_all(anc, "mouseleave", &out_init);
                    }
                    st.flush_js_all();
                }
                if prev_hov.is_some() || had_active {
                    st.relayout();
                }
            }
        }
        InputEvent::LButtonDblClk { x, y, mods, dpi } => {
            let Ok(mut st) = st_rc.try_borrow_mut() else { return };
            st.dpi = dpi.max(96);
            let xf = x as f32;
            let yf = y as f32;
            st.js.set_user_gesture(true);
            st.active = None;
            st.mouse_down_node = None;
            let hit = st.layout.as_ref().and_then(|r| hit_test(r, xf, yf, st.scroll_x, st.scroll_y, st.vh.max(1) as f32));
            if let Some(h) = hit {
                let md_init = make_mouse_init(&st, xf, yf, Some(h.box_rect), 0, 1, 2, None, mods);
                st.dispatch_mouse_event_all(h.node, "pointerdown", &md_init);
                st.dispatch_mouse_event_all(h.node, "mousedown", &md_init);
                st.flush_js_all();
                let (eff_node, is_input, is_select, is_checkbox, is_button, via_label) = {
                    let d = st.doc.borrow();
                    resolve_click_target(&d, &h)
                };
                let ctrl_disabled = (is_input || is_select || is_checkbox || is_button)
                    && st.doc.borrow().is_control_disabled(eff_node);
                let up_init = make_mouse_init(&st, xf, yf, Some(h.box_rect), 0, 0, 2, None, mods);
                st.dispatch_mouse_event_all(h.node, "pointerup", &up_init);
                st.dispatch_mouse_event_all(h.node, "mouseup", &up_init);
                st.flush_js_all();
                if !ctrl_disabled {
                    let click_target = if is_button && !via_label {
                        h.node
                    } else if is_input || is_select || is_checkbox || is_button {
                        eff_node
                    } else if let Some(ln) = h.link_node {
                        ln
                    } else {
                        h.node
                    };
                    let prevented = if via_label {
                        let lp_prev = st.dispatch_mouse_event_all(h.node, "click", &up_init);
                        st.flush_js_all();
                        if lp_prev {
                            true
                        } else {
                            let cp = st.dispatch_mouse_event_all(eff_node, "click", &up_init);
                            st.flush_js_all();
                            cp
                        }
                    } else {
                        let cp = st.dispatch_mouse_event_all(click_target, "click", &up_init);
                        st.flush_js_all();
                        cp
                    };
                    if !prevented {
                        if is_input && is_file_input(&st.doc.borrow(), eff_node) {
                            let multiple = st.doc.borrow().get_attr(eff_node, "multiple").is_some();
                            engine_bridge::post_ui_msg(UiMsg::OpenFileDialog {
                                hwnd_key: st.hwnd_key,
                                node: eff_node,
                                multiple,
                            });
                        } else if is_input && is_color_input(&st.doc.borrow(), eff_node) {
                            let cur = st.doc.borrow().elem(eff_node).map(|e| e.value.clone()).unwrap_or_default();
                            engine_bridge::post_ui_msg(UiMsg::OpenColorDialog {
                                hwnd_key: st.hwnd_key,
                                node: eff_node,
                                current_rgb: parse_hex_rgb_u32(&cur),
                            });
                        } else if !is_input && !is_select {
                            activate_click_default(&mut st, &h, xf, yf, eff_node, is_checkbox, is_button);
                        }
                    }
                    st.dispatch_mouse_event_all(click_target, "dblclick", &up_init);
                    st.flush_js_all();
                    if st.doc.borrow().mutation_ver != st.last_dom_ver {
                        st.relayout();
                    }
                }
            }
            if st.tab_id != POP_ID && st.quick_on && st.reader_overlay.is_none() {
                if let Some(word) = st.layout.as_ref().and_then(|r| word_at_point(r, xf, yf, st.scroll_x, st.scroll_y, st.vh.max(1) as f32)) {
                    st.quick_rid = st.quick_rid.wrapping_add(1);
                    let rid = st.quick_rid;
                    let tab_id = st.tab_id;
                    st.quick_pos = (x, y);
                    let tl = TR_CFG.with(|c| crate::translate::valid_target(&c.borrow().0).to_string());
                    let req = json!({ "__madify_tr": true, "kind": "quick", "rid": rid, "tl": tl, "text": word, "auto": true }).to_string();
                    post_cross(CrossEv::TrReq(tab_id, req));
                }
            }
            st.js.set_user_gesture(false);
        }
        InputEvent::LButtonDown { x, y, mods, dpi } => {
            let Ok(mut st) = st_rc.try_borrow_mut() else { return };
            st.dpi = dpi.max(96);
            let xf = x as f32;
            let yf = y as f32;
            if st.find_open {
                let has_v = st.total_h > st.vh as f32;
                let bar_w = 280.min((st.vw - 24).max(120));
                let right_pad = if has_v { 16 } else { 10 };
                let bar_l = (st.vw - right_pad - bar_w) as f32;
                let bar_r = (st.vw - right_pad) as f32;
                if xf >= bar_l && xf <= bar_r && yf >= 10.0 && yf <= 42.0 {
                    st.find_focused = true;
                    engine_bridge::post_ui_msg(UiMsg::ReleaseCapture);
                    return;
                }
                st.find_focused = false;
                st.find_sel_all = false;
            }
            st.js.set_user_gesture(true);
            st.quick_tip = None;
            if st.reader_overlay.is_none() {
                if let Some((vid_nid, bar_h)) = st.fullscreen_video_and_bar_h() {
                    if bar_h > 0 && yf >= (st.vh - bar_h) as f32 {
                        st.mouse_down_node = Some(vid_nid);
                        st.mouse_down_pos = (xf, yf);
                        st.js.set_user_gesture(false);
                        return;
                    }
                }
            }
            let px = xf + st.scroll_x;
            let py = yf + st.scroll_y;
            st.selection = None;
            st.sync_page_selection_text();
            if xf >= (st.vw - 12).max(0) as f32 && st.total_h > st.vh as f32 + 1.0 {
                st.pending_hash = None;
                let vh = st.vh.max(1) as f32;
                let thumb_h = (vh * vh / st.total_h.max(vh)).max(24.0);
                let max_sy = (st.total_h - vh).max(1.0);
                let thumb_y = (st.scroll_y / max_sy) * (vh - thumb_h);
                st.sb_drag = true;
                st.sb_drag_off = if yf >= thumb_y && yf <= thumb_y + thumb_h { yf - thumb_y } else { thumb_h * 0.5 };
                st.js.set_user_gesture(false);
                return;
            }
            let hit = st.layout.as_ref().and_then(|r| hit_test(r, xf, yf, st.scroll_x, st.scroll_y, st.vh.max(1) as f32));
            if let Some(h) = hit {
                let md_init = make_mouse_init(&st, xf, yf, Some(h.box_rect), 0, 1, 1, None, mods);
                st.dispatch_mouse_event_all(h.node, "pointerdown", &md_init);
                let md_prevented = st.dispatch_mouse_event_all(h.node, "mousedown", &md_init);
                st.flush_js_all();
                st.active = Some(h.node);
                st.mouse_down_node = Some(h.node);
                st.mouse_down_pos = (xf, yf);
                if let Some(ext_id) = crate::crx::store_id(&st.url).map(String::from) {
                    if closest_store_install_button(&st.doc.borrow(), h.node) {
                        st.active = None;
                        st.mouse_down_node = None;
                        st.js.set_user_gesture(false);
                        engine_bridge::post_ui_msg(UiMsg::ReleaseCapture);
                        post(Ev::InstallCrx(ext_id));
                        return;
                    }
                }
                let (eff_node, is_input, is_select, is_checkbox, is_button, via_label) = {
                    let d = st.doc.borrow();
                    resolve_click_target(&d, &h)
                };
                let ctrl_disabled = st.doc.borrow().is_control_disabled(eff_node);
                if !st.subframes.contains_key(&h.node) {
                    clear_subframe_focus(&mut st);
                }
                if !md_prevented {
                    if is_input {
                        if !ctrl_disabled {
                            let was_focused = st.focused == Some(eff_node);
                            let prev_caret = if was_focused { st.focused_caret } else { 0 };
                            set_focus_node(&mut st, Some(eff_node));
                            let (is_rng, is_file, is_clr) = {
                                let d = st.doc.borrow();
                                (is_range_input(&d, eff_node), is_file_input(&d, eff_node), is_color_input(&d, eff_node))
                            };
                            if !via_label {
                                if is_rng {
                                    st.mouse_down_node = Some(eff_node);
                                    if update_range_from_x(&mut st, eff_node, h.box_rect, xf) {
                                        st.dispatch_event_all(eff_node, "input");
                                        st.dispatch_event_all(eff_node, "change");
                                    }
                                } else if !is_file && !is_clr {
                                    let caret = estimate_input_caret(&mut st, eff_node, h.box_rect, prev_caret, xf, yf);
                                    st.focused_caret = caret;
                                    st.focused_sel = None;
                                    st.sync_selection_to_bridge();
                                }
                            }
                        }
                        st.flush_js_all();
                        st.relayout();
                    } else if is_select {
                        if !ctrl_disabled {
                            set_focus_node(&mut st, Some(eff_node));
                            st.flush_js_all();
                            st.relayout();
                            let entries = collect_select_menu(&st.doc.borrow(), eff_node);
                            if !entries.is_empty() {
                                let scale = st.effective_scale();
                                let anchor_rect = if via_label {
                                    st.layout_bridge
                                        .borrow()
                                        .screen_rects
                                        .get(&eff_node)
                                        .map(|&(sx, sy, sw, sh)| RectF {
                                            x: sx * scale,
                                            y: sy * scale,
                                            w: sw * scale,
                                            h: sh * scale,
                                        })
                                        .unwrap_or(h.box_rect)
                                } else {
                                    h.box_rect
                                };
                                let mut pt = POINT {
                                    x: anchor_rect.x.round() as i32,
                                    y: (anchor_rect.y + anchor_rect.h).round() as i32,
                                };
                                if st.hwnd_key != 0 {
                                    unsafe { let _ = ClientToScreen(HWND(st.hwnd_key as _), &mut pt); }
                                }
                                let mut options: Vec<(String, bool)> = Vec::with_capacity(entries.len());
                                let mut mapping: Vec<Option<(NodeId, String)>> = Vec::with_capacity(entries.len());
                                let mut selected = usize::MAX;
                                for (idx, entry) in entries.into_iter().enumerate() {
                                    match entry {
                                        SelectMenuEntry::Header(lbl) => {
                                            options.push((lbl, true));
                                            mapping.push(None);
                                        }
                                        SelectMenuEntry::Option { node, label, value, disabled, selected: is_sel } => {
                                            if is_sel {
                                                selected = idx;
                                            }
                                            options.push((label, disabled));
                                            mapping.push((!disabled).then_some((node, value)));
                                        }
                                    }
                                }
                                st.pending_select_menu = Some((eff_node, mapping));
                                st.active = None;
                                st.mouse_down_node = None;
                                engine_bridge::post_ui_msg(UiMsg::ShowSelectMenu {
                                    hwnd_key: st.hwnd_key,
                                    node: eff_node,
                                    screen_x: pt.x,
                                    screen_y: pt.y,
                                    options,
                                    selected,
                                });
                            }
                        } else {
                            st.relayout();
                        }
                    } else if is_checkbox || is_button {
                        if !ctrl_disabled {
                            set_focus_node(&mut st, Some(eff_node));
                        }
                        st.flush_js_all();
                        st.relayout();
                    } else {
                        let focus_target = {
                            let d = st.doc.borrow();
                            let mut cur = Some(h.node);
                            let mut found = None;
                            while let Some(nid) = cur {
                                if is_focusable_element(&d, nid)
                                    || (d.get_attr(nid, "tabindex").is_some() && !d.is_control_disabled(nid))
                                {
                                    found = Some(nid);
                                    break;
                                }
                                cur = d.parent_of(nid);
                            }
                            found
                        };
                        set_focus_node(&mut st, focus_target);
                        st.flush_js_all();
                        let is_media_or_frame = st.doc.borrow().elem(h.node).is_some_and(|e| {
                            matches!(e.tag.as_str(), "video" | "audio" | "iframe")
                        });
                        if h.link_href.is_none() && !is_media_or_frame {
                            st.drag_start = Some((px, py));
                        }
                        st.relayout();
                    }
                } else {
                    st.relayout();
                }
            } else {
                clear_subframe_focus(&mut st);
                set_focus_node(&mut st, None);
                st.flush_js_all();
                st.relayout();
            }
            st.js.set_user_gesture(false);
        }
        InputEvent::LButtonUp { x, y, mods, dpi } => {
            let Ok(mut st) = st_rc.try_borrow_mut() else { return };
            st.dpi = dpi.max(96);
            let xf = x as f32;
            let yf = y as f32;
            st.js.set_user_gesture(true);
            let was_sb_drag = st.sb_drag;
            st.sb_drag = false;
            st.drag_start = None;
            let md_node = st.mouse_down_node.take();
            let md_pos = st.mouse_down_pos;
            let had_active = st.active.take().is_some();
            let mut is_text_drag = false;
            if let Some(sel) = st.selection {
                let dx = sel.x1 - sel.x0;
                let dy = sel.y1 - sel.y0;
                if dx.hypot(dy) < 4.0 {
                    st.selection = None;
                    st.sync_page_selection_text();
                    st.mark_dirty();
                } else {
                    is_text_drag = true;
                    st.sync_page_selection_text();
                    if st.tab_id != POP_ID && st.quick_on {
                        let txt = st.layout_bridge.borrow().selection_text.clone();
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
            if !was_sb_drag {
                if st.reader_overlay.is_none() {
                    if let Some((vid_nid, bar_h)) = st.fullscreen_video_and_bar_h() {
                        if bar_h > 0 && yf >= (st.vh - bar_h) as f32 {
                            handle_fullscreen_bar_click(&mut st, vid_nid, xf);
                            st.js.set_user_gesture(false);
                            return;
                        }
                    }
                }
                let hit = st.layout.as_ref().and_then(|r| hit_test(r, xf, yf, st.scroll_x, st.scroll_y, st.vh.max(1) as f32));
                if let Some(h) = hit {
                    let up_init = make_mouse_init(&st, xf, yf, Some(h.box_rect), 0, 0, 1, None, mods);
                    st.dispatch_mouse_event_all(h.node, "pointerup", &up_init);
                    st.dispatch_mouse_event_all(h.node, "mouseup", &up_init);
                    st.flush_js_all();
                    let was_range_drag = md_node.is_some_and(|nid| {
                        is_range_input(&st.doc.borrow(), nid) && (xf - md_pos.0).abs() > 1.0
                    });
                    if was_range_drag {
                        if let Some(nid) = md_node {
                            st.dispatch_event_all(nid, "change");
                            st.flush_js_all();
                            st.relayout();
                        }
                    } else if !is_text_drag && md_node.is_some() {
                        if st.subframes.contains_key(&h.node)
                            && handle_iframe_click(&mut st, h.node, h.box_rect, xf, yf)
                        {
                            st.js.set_user_gesture(false);
                            return;
                        }
                        let (eff_node, is_input, is_select, is_checkbox, is_button, via_label) = {
                            let d = st.doc.borrow();
                            resolve_click_target(&d, &h)
                        };
                        let ctrl_disabled = (is_input || is_select || is_checkbox || is_button)
                            && st.doc.borrow().is_control_disabled(eff_node);
                        if !ctrl_disabled {
                            let click_target = if is_button && !via_label {
                                h.node
                            } else if is_input || is_select || is_checkbox || is_button {
                                eff_node
                            } else if let Some(ln) = h.link_node {
                                ln
                            } else {
                                h.node
                            };
                            let prevented = if via_label {
                                let lp_prev = st.dispatch_mouse_event_all(h.node, "click", &up_init);
                                st.flush_js_all();
                                if lp_prev {
                                    true
                                } else {
                                    let cp = st.dispatch_mouse_event_all(eff_node, "click", &up_init);
                                    st.flush_js_all();
                                    cp
                                }
                            } else {
                                let cp = st.dispatch_mouse_event_all(click_target, "click", &up_init);
                                st.flush_js_all();
                                cp
                            };
                            if !prevented {
                                if is_input && is_file_input(&st.doc.borrow(), eff_node) {
                                    let multiple = st.doc.borrow().get_attr(eff_node, "multiple").is_some();
                                    engine_bridge::post_ui_msg(UiMsg::OpenFileDialog {
                                        hwnd_key: st.hwnd_key,
                                        node: eff_node,
                                        multiple,
                                    });
                                    if had_active { st.relayout(); }
                                } else if is_input && is_color_input(&st.doc.borrow(), eff_node) {
                                    let cur = st.doc.borrow().elem(eff_node).map(|e| e.value.clone()).unwrap_or_default();
                                    engine_bridge::post_ui_msg(UiMsg::OpenColorDialog {
                                        hwnd_key: st.hwnd_key,
                                        node: eff_node,
                                        current_rgb: parse_hex_rgb_u32(&cur),
                                    });
                                    if had_active { st.relayout(); }
                                } else if !is_input && !is_select {
                                    activate_click_default(&mut st, &h, xf, yf, eff_node, is_checkbox, is_button);
                                } else if had_active || st.doc.borrow().mutation_ver != st.last_dom_ver {
                                    st.relayout();
                                }
                            } else if had_active || st.doc.borrow().mutation_ver != st.last_dom_ver {
                                st.relayout();
                            }
                        } else if had_active {
                            st.relayout();
                        }
                    } else if had_active {
                        st.relayout();
                    }
                } else if had_active {
                    st.relayout();
                }
            } else if had_active {
                st.relayout();
            }
            st.js.set_user_gesture(false);
        }
        InputEvent::MButtonUp { x, y } => {
            if let Ok(st) = st_rc.try_borrow() {
                if let Some(href) = st
                    .layout
                    .as_ref()
                    .and_then(|r| hit_test(r, x as f32, y as f32, st.scroll_x, st.scroll_y, st.vh.max(1) as f32))
                    .and_then(|h| h.link_href)
                {
                    let base_str = st.base_url_override.as_deref().unwrap_or(&st.url);
                    if let Some(resolved) = ParsedUrl::parse(base_str).and_then(|b| b.resolve(&href)) {
                        post(Ev::OpenTab(st.tab_id, resolved.raw));
                    }
                }
            }
        }
        InputEvent::XButtonUp { back } => {
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                if back && st.hist_idx > 0 {
                    let next = st.hist_idx - 1;
                    st.navigate_history_index(next);
                } else if !back && st.hist_idx + 1 < st.history.len() {
                    let next = st.hist_idx + 1;
                    st.navigate_history_index(next);
                }
            }
        }
        InputEvent::Wheel { x, y, delta, mods, dpi } => {
            let mut zoom_change: Option<(u64, f64, f64)> = None;
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                st.dpi = dpi.max(96);
                let delta_f = delta as f32;
                let xf = x as f32;
                let yf = y as f32;
                st.quick_tip = None;
                let vh = st.vh.max(1) as f32;
                if let Some(ov) = st.reader_overlay.as_mut() {
                    let max_scroll = (ov.total_h - vh).max(0.0);
                    ov.scroll_y = (ov.scroll_y - delta_f * 0.65).clamp(0.0, max_scroll);
                    st.mark_dirty();
                    return;
                }
                let hit = st.layout.as_ref().and_then(|r| hit_test(r, xf, yf, st.scroll_x, st.scroll_y, vh));
                let target = hit.as_ref().map(|h| h.node).unwrap_or_else(|| {
                    let d = st.doc.borrow();
                    d.body().unwrap_or(d.root)
                });
                let (dx, dy) = if mods.shift { (-delta_f * 0.65, 0.0) } else { (0.0, -delta_f * 0.65) };
                let winit = make_mouse_init(&st, xf, yf, hit.as_ref().map(|h| h.box_rect), 0, 0, 0, None, mods);
                let prevented = st.dispatch_wheel_event_all(target, &winit, dx, dy);
                st.flush_js_all();
                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                    st.relayout();
                }
                if !prevented {
                    if mods.ctrl {
                        let old = st.zoom as f64;
                        let step = if delta_f > 0.0 { 0.1f32 } else { -0.1f32 };
                        st.zoom = (st.zoom + step).clamp(0.3, 4.0);
                        let new_z = st.zoom as f64;
                        st.selection = None;
                        st.drag_start = None;
                        st.relayout();
                        st.update_media_queries_all();
                        st.flush_js_all();
                        if (new_z - old).abs() > 1e-6 {
                            engine_bridge::post_ui_msg(UiMsg::MetaUpdate {
                                hwnd_key: st.hwnd_key,
                                url: None,
                                zoom: Some(new_z),
                                paper_rgb: None,
                                cursor: None,
                                ime_rect: None,
                            });
                            zoom_change = Some((st.tab_id, old, new_z));
                        }
                    } else if hit
                        .as_ref()
                        .is_some_and(|h| st.subframes.contains_key(&h.node) && handle_iframe_wheel(&mut st, h.node, delta_f, mods.shift))
                    {
                        return;
                    } else {
                        let scale = st.effective_scale();
                        let mut scrolled_box: Option<(NodeId, f32, f32)> = None;
                        if let Some(root) = st.layout.as_ref() {
                            if let Some((nid, max_sx, max_sy, cur_sx, cur_sy)) = find_scrollable_at(root, xf, yf, st.scroll_x, st.scroll_y, vh) {
                                if mods.shift && max_sx > 0.5 {
                                    let next_sx = (cur_sx - delta_f * 0.65).clamp(0.0, max_sx);
                                    if (next_sx - cur_sx).abs() > 0.1 {
                                        scrolled_box = Some((nid, next_sx / scale, cur_sy / scale));
                                    }
                                } else if !mods.shift && max_sy > 0.5 {
                                    let next_sy = (cur_sy - delta_f * 0.65).clamp(0.0, max_sy);
                                    if (next_sy - cur_sy).abs() > 0.1 {
                                        scrolled_box = Some((nid, cur_sx / scale, next_sy / scale));
                                    }
                                }
                            }
                        }
                        if let Some((nid, css_sx, css_sy)) = scrolled_box {
                            if !st.apply_box_scroll_in_place(nid, css_sx, css_sy) {
                                st.box_scrolls.insert(nid, (css_sx, css_sy));
                                st.relayout();
                            }
                            st.dispatch_event_all(nid, "scroll");
                            st.flush_observers_and_outputs();
                        } else if mods.shift {
                            let max_sx = (st.total_w - st.vw.max(1) as f32).max(0.0);
                            st.scroll_x = (st.scroll_x - delta_f * 0.65).clamp(0.0, max_sx);
                            st.on_root_scroll_changed();
                            st.mark_dirty();
                        } else {
                            st.pending_hash = None;
                            let max_scroll = (st.total_h - vh).max(0.0);
                            st.scroll_y = (st.scroll_y - delta_f * 0.65).clamp(0.0, max_scroll);
                            st.on_root_scroll_changed();
                            st.mark_dirty();
                        }
                    }
                }
            }
            if let Some((tid, old, new_z)) = zoom_change {
                broadcast_tab_zoom_local(env, tid, old, new_z);
            }
        }
        InputEvent::HWheel { x, y, delta, mods, dpi } => {
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                st.dpi = dpi.max(96);
                if st.reader_overlay.is_some() { return; }
                let delta_f = delta as f32;
                let xf = x as f32;
                let yf = y as f32;
                st.quick_tip = None;
                let vh = st.vh.max(1) as f32;
                let dx = delta_f * 0.65;
                let hit = st.layout.as_ref().and_then(|r| hit_test(r, xf, yf, st.scroll_x, st.scroll_y, vh));
                let target = hit.as_ref().map(|h| h.node).unwrap_or_else(|| {
                    let d = st.doc.borrow();
                    d.body().unwrap_or(d.root)
                });
                let winit = make_mouse_init(&st, xf, yf, hit.as_ref().map(|h| h.box_rect), 0, 0, 0, None, mods);
                let prevented = st.dispatch_wheel_event_all(target, &winit, dx, 0.0);
                st.flush_js_all();
                if st.doc.borrow().mutation_ver != st.last_dom_ver {
                    st.relayout();
                }
                if !prevented {
                    if hit
                        .as_ref()
                        .is_some_and(|h| st.subframes.contains_key(&h.node) && handle_iframe_wheel(&mut st, h.node, -delta_f, true))
                    {
                        return;
                    }
                    let scale = st.effective_scale();
                    let mut scrolled_box: Option<(NodeId, f32, f32)> = None;
                    if let Some(root) = st.layout.as_ref() {
                        if let Some((nid, max_sx, _max_sy, cur_sx, cur_sy)) = find_scrollable_at(root, xf, yf, st.scroll_x, st.scroll_y, vh) {
                            if max_sx > 0.5 {
                                let next_sx = (cur_sx + dx).clamp(0.0, max_sx);
                                if (next_sx - cur_sx).abs() > 0.1 {
                                    scrolled_box = Some((nid, next_sx / scale, cur_sy / scale));
                                }
                            }
                        }
                    }
                    if let Some((nid, css_sx, css_sy)) = scrolled_box {
                        if !st.apply_box_scroll_in_place(nid, css_sx, css_sy) {
                            st.box_scrolls.insert(nid, (css_sx, css_sy));
                            st.relayout();
                        }
                        st.dispatch_event_all(nid, "scroll");
                        st.flush_observers_and_outputs();
                    } else {
                        let max_sx = (st.total_w - st.vw.max(1) as f32).max(0.0);
                        st.scroll_x = (st.scroll_x + dx).clamp(0.0, max_sx);
                        st.on_root_scroll_changed();
                        st.mark_dirty();
                    }
                }
            }
        }
        InputEvent::ImeUpdate { preedit, commit, ended } => {
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                if let Some(comp) = preedit {
                    let was_composing = st.ime_composing;
                    st.ime_composing = true;
                    st.ime_preedit = comp;
                    if let Some(fid) = st.focused {
                        if is_editable_input(&st.doc.borrow(), fid) {
                            let ev_name = if !was_composing { "compositionstart" } else { "compositionupdate" };
                            st.dispatch_event_all(fid, ev_name);
                            st.flush_js_all();
                        }
                    }
                    st.mark_dirty();
                }
                if let Some(committed) = commit {
                    st.ime_preedit.clear();
                    insert_committed_text(&mut st, &committed);
                    if let Some(fid) = st.focused {
                        if is_editable_input(&st.doc.borrow(), fid) {
                            st.dispatch_event_all(fid, "compositionend");
                            st.flush_js_all();
                        }
                    }
                    st.ime_composing = false;
                    st.mark_dirty();
                } else if ended {
                    let had_pre = !st.ime_preedit.is_empty();
                    st.ime_preedit.clear();
                    if std::mem::take(&mut st.ime_composing) {
                        if let Some(fid) = st.focused {
                            if is_editable_input(&st.doc.borrow(), fid) {
                                st.dispatch_event_all(fid, "compositionend");
                                st.flush_js_all();
                            }
                        }
                    }
                    if had_pre {
                        st.mark_dirty();
                    }
                }
            }
        }
        InputEvent::KeyDown { vk, lparam: _, mods, dpi, paste_text } => {
            let Ok(mut st) = st_rc.try_borrow_mut() else { return };
            st.dpi = dpi.max(96);
            let ctrl = mods.ctrl;
            let shift = mods.shift;
            let alt = mods.alt;
            if VIRTUAL_KEY(vk) == VK_ESCAPE {
                if st.fullscreen_node.is_some() {
                    st.set_fullscreen_state(None, true, false);
                    st.flush_js_all();
                    return;
                }
                if st.reader_overlay.take().is_some() {
                    st.sync_media_bounds();
                    st.mark_dirty();
                    return;
                }
                if st.find_open {
                    st.find_open = false;
                    st.find_focused = false;
                    st.find_sel_all = false;
                    st.find_matches.clear();
                    st.find_idx = 0;
                    st.mark_dirty();
                    return;
                }
                if st.quick_tip.take().is_some() {
                    st.mark_dirty();
                    return;
                }
                if st.inspector_open {
                    st.inspector_open = false;
                    st.sync_media_bounds();
                    st.mark_dirty();
                    return;
                }
                if st.tab_id == POP_ID {
                    post(Ev::CloseTab(POP_ID));
                    return;
                }
            }
            st.js.set_user_gesture(true);
            let mut early = false;
            let is_mod_key = matches!(
                VIRTUAL_KEY(vk),
                VK_CONTROL | VK_SHIFT | VK_MENU | VK_LWIN | VK_RWIN
            );
            let edit_shortcut = ctrl && !alt && !shift && matches!(VIRTUAL_KEY(vk), VK_A | VK_C | VK_X | VK_V);
            if VIRTUAL_KEY(vk) == VK_F3 && !st.find_query.trim().is_empty() {
                st.find_open = true;
                st.find_focused = true;
                if st.find_matches.is_empty() {
                    st.update_find_matches();
                } else if shift {
                    st.find_idx = (st.find_idx + st.find_matches.len() - 1) % st.find_matches.len();
                    st.scroll_to_active_match();
                    st.mark_dirty();
                } else {
                    st.find_idx = (st.find_idx + 1) % st.find_matches.len();
                    st.scroll_to_active_match();
                    st.mark_dirty();
                }
                early = true;
            } else if st.find_open && st.find_focused {
                if ctrl && !alt && !shift && VIRTUAL_KEY(vk) == VK_A {
                    st.find_sel_all = !st.find_query.is_empty();
                    early = true;
                } else if ctrl && !alt && !shift && VIRTUAL_KEY(vk) == VK_C {
                    if !st.find_query.is_empty() {
                        engine_bridge::post_ui_msg(UiMsg::SetClipboard {
                            hwnd_key: st.hwnd_key,
                            text: st.find_query.clone(),
                        });
                    }
                    early = true;
                } else if ctrl && !alt && !shift && VIRTUAL_KEY(vk) == VK_X {
                    if !st.find_query.is_empty() {
                        engine_bridge::post_ui_msg(UiMsg::SetClipboard {
                            hwnd_key: st.hwnd_key,
                            text: st.find_query.clone(),
                        });
                        st.find_query.clear();
                        st.find_sel_all = false;
                        st.update_find_matches();
                    }
                    early = true;
                } else if ctrl && !alt && !shift && VIRTUAL_KEY(vk) == VK_V {
                    let pasted = paste_text.unwrap_or_default().replace(['\r', '\n'], "");
                    if !pasted.is_empty() {
                        if st.find_sel_all {
                            st.find_query.clear();
                            st.find_sel_all = false;
                        }
                        st.find_query.push_str(&pasted);
                        st.update_find_matches();
                    }
                    early = true;
                } else {
                    match VIRTUAL_KEY(vk) {
                        VK_BACK => {
                            if st.find_sel_all {
                                st.find_query.clear();
                                st.find_sel_all = false;
                            } else {
                                st.find_query.pop();
                            }
                            st.update_find_matches();
                            early = true;
                        }
                        VK_DELETE => {
                            st.find_query.clear();
                            st.find_sel_all = false;
                            st.update_find_matches();
                            early = true;
                        }
                        VK_RETURN => {
                            st.find_sel_all = false;
                            if !st.find_matches.is_empty() {
                                st.find_idx = if shift {
                                    (st.find_idx + st.find_matches.len() - 1) % st.find_matches.len()
                                } else {
                                    (st.find_idx + 1) % st.find_matches.len()
                                };
                                st.scroll_to_active_match();
                                st.mark_dirty();
                            }
                            early = true;
                        }
                        VK_SPACE | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT => {
                            st.find_sel_all = false;
                            early = true;
                        }
                        _ => {}
                    }
                }
            } else if st.inspector_open && st.focused.is_none() && st.focused_subframe.is_none() {
                match VIRTUAL_KEY(vk) {
                    VK_BACK => {
                        st.inspector_repl.pop();
                        st.mark_dirty();
                        early = true;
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
                        st.mark_dirty();
                        early = true;
                    }
                    VK_SPACE => { early = true; }
                    _ => {}
                }
            } else if (ctrl || alt)
                && !is_mod_key
                && !edit_shortcut
                && !st.private
                && !st.focused.is_some_and(|fid| is_text_input_elem(&st.doc.borrow(), fid))
                && !st.focused_subframe.is_some_and(|(sf_nid, sf_inp)| {
                    st.subframes
                        .get(&sf_nid)
                        .is_some_and(|sf| is_text_input_elem(&sf.doc.borrow(), sf_inp))
                })
                && !st.env.ext.match_command(ctrl, alt, shift, vk as u32).is_empty()
            {
                post(Ev::ExtCommand(ctrl, alt, shift, vk as u32));
                early = true;
            } else if ctrl && !alt && !shift && VIRTUAL_KEY(vk) == VK_A {
                if let Some(fid) = st.focused {
                    let len_opt = {
                        let d = st.doc.borrow();
                        is_text_input_elem(&d, fid)
                            .then(|| d.elem(fid).map(|e| e.value.chars().count()).unwrap_or(0))
                    };
                    if let Some(len) = len_opt {
                        st.focused_sel = (len > 0).then_some(0);
                        st.focused_caret = len;
                        st.sync_selection_to_bridge();
                        st.mark_dirty();
                    }
                } else if let Some((if_nid, sf_inp)) = st.focused_subframe {
                    let has_txt = st.subframes.get(&if_nid).is_some_and(|sf| {
                        let d = sf.doc.borrow();
                        is_text_input_elem(&d, sf_inp)
                            && d.elem(sf_inp).is_some_and(|e| !e.value.is_empty())
                    });
                    st.focused_subframe_sel_all = has_txt;
                    if let Some(sf) = st.subframes.get_mut(&if_nid) {
                        sf.dirty = true;
                    }
                    st.mark_dirty();
                } else {
                    st.selection = Some(TextSel {
                        x0: 0.0,
                        y0: 0.0,
                        x1: st.total_w.max(st.vw.max(1) as f32),
                        y1: st.total_h.max(1.0),
                    });
                    st.sync_page_selection_text();
                    st.mark_dirty();
                }
                early = true;
            } else if ctrl && !alt && !shift && VIRTUAL_KEY(vk) == VK_C {
                if let Some(fid) = st.focused {
                    let copy_txt = {
                        let d = st.doc.borrow();
                        d.elem(fid)
                            .filter(|e| {
                                is_text_input_elem(&d, fid)
                                    && !(e.tag == "input"
                                        && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password")))
                            })
                            .map(|e| {
                                let len = e.value.chars().count();
                                let c = st.focused_caret.min(len);
                                if let Some(a) = st.focused_sel.map(|a| a.min(len)).filter(|&a| a != c) {
                                    let b_lo = char_to_byte(&e.value, a.min(c));
                                    let b_hi = char_to_byte(&e.value, a.max(c));
                                    e.value[b_lo..b_hi].to_string()
                                } else {
                                    e.value.clone()
                                }
                            })
                    };
                    if let Some(text) = copy_txt {
                        engine_bridge::post_ui_msg(UiMsg::SetClipboard { hwnd_key: st.hwnd_key, text });
                    }
                } else if let Some((if_nid, sf_inp)) = st.focused_subframe {
                    let copy_txt = st.subframes.get(&if_nid).and_then(|sf| {
                        let d = sf.doc.borrow();
                        d.elem(sf_inp)
                            .filter(|e| {
                                is_text_input_elem(&d, sf_inp)
                                    && !(e.tag == "input"
                                        && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password")))
                            })
                            .map(|e| e.value.clone())
                    });
                    if let Some(text) = copy_txt {
                        engine_bridge::post_ui_msg(UiMsg::SetClipboard { hwnd_key: st.hwnd_key, text });
                    }
                } else if let (Some(sel), Some(root)) = (st.selection, st.layout.as_ref()) {
                    let text = extract_selected_text_2d_scrolled(root, sel, st.scroll_x, st.scroll_y, &HashMap::new());
                    engine_bridge::post_ui_msg(UiMsg::SetClipboard { hwnd_key: st.hwnd_key, text });
                }
                early = true;
            } else if ctrl && !alt && !shift && VIRTUAL_KEY(vk) == VK_X {
                if let Some(fid) = st.focused {
                    let editable_non_pw = {
                        let d = st.doc.borrow();
                        is_editable_input(&d, fid)
                            && !d.elem(fid).is_some_and(|e| {
                                e.tag == "input"
                                    && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password"))
                            })
                    };
                    if editable_non_pw {
                        let cut_info = {
                            let mut d = st.doc.borrow_mut();
                            let res = d.elem_mut(fid).map(|e| {
                                let len = e.value.chars().count();
                                let c = st.focused_caret.min(len);
                                let (lo, hi) = match st.focused_sel.map(|a| a.min(len)).filter(|&a| a != c) {
                                    Some(a) => (a.min(c), a.max(c)),
                                    None => (0, len),
                                };
                                let b_lo = char_to_byte(&e.value, lo);
                                let b_hi = char_to_byte(&e.value, hi);
                                let slice = e.value[b_lo..b_hi].to_string();
                                e.value.replace_range(b_lo..b_hi, "");
                                (slice, lo)
                            });
                            if res.is_some() {
                                d.mark_style_dirty(fid);
                                d.mark_layout_dirty(fid);
                            }
                            res
                        };
                        if let Some((slice, lo)) = cut_info {
                            if !slice.is_empty() {
                                engine_bridge::post_ui_msg(UiMsg::SetClipboard { hwnd_key: st.hwnd_key, text: slice });
                            }
                            st.focused_caret = lo;
                            st.focused_sel = None;
                            st.sync_selection_to_bridge();
                            st.dispatch_event_all(fid, "input");
                            st.flush_js_all();
                            st.relayout();
                        }
                    }
                } else if let Some((if_nid, sf_inp)) = st.focused_subframe {
                    let cut_txt = st.subframes.get_mut(&if_nid).and_then(|sf| {
                        let editable_non_pw = {
                            let d = sf.doc.borrow();
                            is_editable_input(&d, sf_inp)
                                && !d.elem(sf_inp).is_some_and(|e| {
                                    e.tag == "input"
                                        && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password"))
                                })
                        };
                        if !editable_non_pw {
                            return None;
                        }
                        let slice = {
                            let mut d = sf.doc.borrow_mut();
                            let s = d.elem_mut(sf_inp).map(|e| std::mem::take(&mut e.value));
                            if s.as_deref().is_some_and(|v| !v.is_empty()) {
                                d.mark_style_dirty(sf_inp);
                                d.mark_layout_dirty(sf_inp);
                                d.mutation_ver = d.mutation_ver.wrapping_add(1);
                            }
                            s
                        }?;
                        if !slice.is_empty() {
                            sf.js.dispatch_event(sf_inp, "input");
                            sf.dirty = true;
                        }
                        Some(slice)
                    });
                    st.focused_subframe_sel_all = false;
                    if let Some(text) = cut_txt {
                        if !text.is_empty() {
                            engine_bridge::post_ui_msg(UiMsg::SetClipboard { hwnd_key: st.hwnd_key, text });
                            st.flush_subframe_messages(if_nid);
                            st.flush_js_all();
                            st.mark_dirty();
                        }
                    }
                }
                early = true;
            } else if ctrl && !alt && !shift && VIRTUAL_KEY(vk) == VK_V {
                let raw_paste = paste_text.unwrap_or_default();
                if let Some(fid) = st.focused {
                    let (editable, is_single_line) = {
                        let d = st.doc.borrow();
                        (is_editable_input(&d, fid), d.elem(fid).is_some_and(|e| e.tag == "input"))
                    };
                    if editable {
                        let pasted = if is_single_line {
                            raw_paste.replace(['\r', '\n'], "")
                        } else {
                            raw_paste.replace("\r\n", "\n").replace('\r', "\n")
                        };
                        let new_pos = {
                            let mut d = st.doc.borrow_mut();
                            let max_len = control_maxlength(&d, fid);
                            let res = d.elem_mut(fid).map(|e| {
                                let len = e.value.chars().count();
                                let c = st.focused_caret.min(len);
                                let (lo, hi) = match st.focused_sel.map(|a| a.min(len)).filter(|&a| a != c) {
                                    Some(a) => (a.min(c), a.max(c)),
                                    None => (c, c),
                                };
                                replace_char_range(&mut e.value, lo, hi, &pasted, max_len)
                            });
                            if res.is_some() {
                                d.mark_style_dirty(fid);
                                d.mark_layout_dirty(fid);
                            }
                            res
                        };
                        if let Some(pos) = new_pos {
                            st.focused_caret = pos;
                            st.focused_sel = None;
                            st.sync_selection_to_bridge();
                            st.dispatch_event_all(fid, "input");
                            st.flush_js_all();
                            st.relayout();
                        }
                    }
                } else if let Some((if_nid, sf_inp)) = st.focused_subframe {
                    let replace_all = st.focused_subframe_sel_all;
                    let updated = st.subframes.get_mut(&if_nid).is_some_and(|sf| {
                        let (editable, is_single_line) = {
                            let d = sf.doc.borrow();
                            (is_editable_input(&d, sf_inp), d.elem(sf_inp).is_some_and(|e| e.tag == "input"))
                        };
                        if !editable {
                            return false;
                        }
                        let pasted = if is_single_line {
                            raw_paste.replace(['\r', '\n'], "")
                        } else {
                            raw_paste.replace("\r\n", "\n").replace('\r', "\n")
                        };
                        if pasted.is_empty() && !replace_all {
                            return false;
                        }
                        let changed = {
                            let mut d = sf.doc.borrow_mut();
                            let max_len = control_maxlength(&d, sf_inp);
                            let ok = d.elem_mut(sf_inp).is_some_and(|e| {
                                let prev = e.value.clone();
                                let len = e.value.chars().count();
                                let lo = if replace_all { 0 } else { len };
                                replace_char_range(&mut e.value, lo, len, &pasted, max_len);
                                e.value != prev
                            });
                            if ok {
                                d.mark_style_dirty(sf_inp);
                                d.mark_layout_dirty(sf_inp);
                                d.mutation_ver = d.mutation_ver.wrapping_add(1);
                            }
                            ok
                        };
                        if changed {
                            sf.js.dispatch_event(sf_inp, "input");
                            sf.dirty = true;
                            true
                        } else {
                            false
                        }
                    });
                    st.focused_subframe_sel_all = false;
                    if updated {
                        st.flush_subframe_messages(if_nid);
                        st.flush_js_all();
                        st.mark_dirty();
                    }
                }
                early = true;
            } else if VIRTUAL_KEY(vk) == VK_TAB && !ctrl {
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
                    set_focus_node(&mut st, Some(next_node));
                    st.flush_js_all();
                    let scale = st.effective_scale();
                    let rect_opt = st.layout_bridge.borrow().node_rects.get(&next_node).copied();
                    if let Some(r) = rect_opt {
                        let ry = r.y * scale;
                        let rh = r.h * scale;
                        let vh = st.vh.max(1) as f32;
                        let max_sy = (st.total_h - vh).max(0.0);
                        if ry < st.scroll_y || ry + rh > st.scroll_y + vh {
                            st.scroll_y = ry.clamp(0.0, max_sy);
                            st.on_root_scroll_changed();
                        }
                    }
                    st.relayout();
                }
                early = true;
            }
            let vh = st.vh.max(1) as f32;
            if !early {
                if let Some(ov) = st.reader_overlay.as_mut() {
                    let max_s = (ov.total_h - vh).max(0.0);
                    match VIRTUAL_KEY(vk) {
                        VK_DOWN => { ov.scroll_y = (ov.scroll_y + 48.0).clamp(0.0, max_s); st.mark_dirty(); early = true; }
                        VK_UP => { ov.scroll_y = (ov.scroll_y - 48.0).max(0.0); st.mark_dirty(); early = true; }
                        VK_NEXT | VK_SPACE => { ov.scroll_y = (ov.scroll_y + vh * 0.85).clamp(0.0, max_s); st.mark_dirty(); early = true; }
                        VK_PRIOR => { ov.scroll_y = (ov.scroll_y - vh * 0.85).max(0.0); st.mark_dirty(); early = true; }
                        _ => {}
                    }
                }
            }
            if !early && st.focused.is_none() {
                if let Some((sf_nid, sf_inp)) = st.focused_subframe {
                    let (kname, kcode) = vk_to_key_code(vk, shift);
                    let sel_all = st.focused_subframe_sel_all;
                    let mut submit_form_id: Option<NodeId> = None;
                    let handled_sf = if let Some(sf) = st.subframes.get_mut(&sf_nid) {
                        sf.js.dispatch_keyboard_event(sf_inp, "keydown", kname, kcode, ctrl, shift, alt);
                        let sf_prev = sf.js.was_prevented();
                        if !sf_prev {
                            match VIRTUAL_KEY(vk) {
                                VK_BACK => {
                                    if is_editable_input(&sf.doc.borrow(), sf_inp) {
                                        let changed = {
                                            let mut d = sf.doc.borrow_mut();
                                            let ok = d.elem_mut(sf_inp).is_some_and(|e| {
                                                if sel_all {
                                                    let had = !e.value.is_empty();
                                                    e.value.clear();
                                                    had
                                                } else {
                                                    e.value.pop().is_some()
                                                }
                                            });
                                            if ok {
                                                d.mark_style_dirty(sf_inp);
                                                d.mark_layout_dirty(sf_inp);
                                                d.mutation_ver = d.mutation_ver.wrapping_add(1);
                                            }
                                            ok
                                        };
                                        if changed {
                                            sf.js.dispatch_event(sf_inp, "input");
                                            sf.dirty = true;
                                        }
                                    }
                                }
                                VK_DELETE => {
                                    if sel_all && is_editable_input(&sf.doc.borrow(), sf_inp) {
                                        let changed = {
                                            let mut d = sf.doc.borrow_mut();
                                            let ok = d.elem_mut(sf_inp).is_some_and(|e| {
                                                let had = !e.value.is_empty();
                                                e.value.clear();
                                                had
                                            });
                                            if ok {
                                                d.mark_style_dirty(sf_inp);
                                                d.mark_layout_dirty(sf_inp);
                                                d.mutation_ver = d.mutation_ver.wrapping_add(1);
                                            }
                                            ok
                                        };
                                        if changed {
                                            sf.js.dispatch_event(sf_inp, "input");
                                            sf.dirty = true;
                                        }
                                    }
                                }
                                VK_RETURN => {
                                    let (is_ta, editable, owner_form) = {
                                        let d = sf.doc.borrow();
                                        (
                                            d.elem(sf_inp).is_some_and(|e| e.tag == "textarea"),
                                            is_editable_input(&d, sf_inp),
                                            d.form_owner(sf_inp),
                                        )
                                    };
                                    if is_ta && editable {
                                        let mut d = sf.doc.borrow_mut();
                                        let max_len = control_maxlength(&d, sf_inp);
                                        if let Some(e) = d.elem_mut(sf_inp) {
                                            let len = e.value.chars().count();
                                            let lo = if sel_all { 0 } else { len };
                                            replace_char_range(&mut e.value, lo, len, "\n", max_len);
                                            d.mark_style_dirty(sf_inp);
                                            d.mark_layout_dirty(sf_inp);
                                        }
                                        d.mutation_ver = d.mutation_ver.wrapping_add(1);
                                        drop(d);
                                        sf.js.dispatch_event(sf_inp, "input");
                                        sf.dirty = true;
                                    } else {
                                        sf.js.dispatch_event(sf_inp, "change");
                                        sf.dirty = true;
                                        if sf.sandbox.forms_allowed() {
                                            submit_form_id = owner_form;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        true
                    } else {
                        false
                    };
                    if !handled_sf
                        || matches!(
                            VIRTUAL_KEY(vk),
                            VK_LEFT
                                | VK_RIGHT
                                | VK_UP
                                | VK_DOWN
                                | VK_HOME
                                | VK_END
                                | VK_ESCAPE
                                | VK_RETURN
                                | VK_BACK
                                | VK_DELETE
                        )
                    {
                        if st.focused_subframe_sel_all {
                            st.focused_subframe_sel_all = false;
                            if let Some(sf) = st.subframes.get_mut(&sf_nid) {
                                sf.dirty = true;
                            }
                        }
                    }
                    if handled_sf {
                        st.flush_subframe_messages(sf_nid);
                        if let Some(form) = submit_form_id {
                            st.submit_subframe_form(sf_nid, form, None);
                        }
                        st.flush_js_all();
                        st.mark_dirty();
                        early = true;
                    }
                }
            }
            if !early {
                let target = st.focused.unwrap_or_else(|| {
                    let d = st.doc.borrow();
                    d.body().unwrap_or(d.root)
                });
                let (kname, kcode) = vk_to_key_code(vk, shift);
                let key_prevented = st.dispatch_keyboard_event_all(target, "keydown", kname, kcode, ctrl, shift, alt);
                st.flush_js_all();
                if !key_prevented {
                    match VIRTUAL_KEY(vk) {
                        VK_LEFT => {
                            if let Some(fid) = st.focused {
                                let len_opt = {
                                    let d = st.doc.borrow();
                                    is_text_input_elem(&d, fid).then(|| d.elem(fid).map(|e| e.value.chars().count()).unwrap_or(0))
                                };
                                if let Some(len) = len_opt {
                                    let c = st.focused_caret.min(len);
                                    if shift {
                                        if st.focused_sel.is_none() { st.focused_sel = Some(c); }
                                        st.focused_caret = c.saturating_sub(1);
                                    } else if let Some(a) = st.focused_sel.take().map(|a| a.min(len)).filter(|&a| a != c) {
                                        st.focused_caret = a.min(c);
                                    } else {
                                        st.focused_caret = c.saturating_sub(1);
                                    }
                                    st.sync_selection_to_bridge();
                                    st.mark_dirty();
                                }
                            }
                        }
                        VK_RIGHT => {
                            if let Some(fid) = st.focused {
                                let len_opt = {
                                    let d = st.doc.borrow();
                                    is_text_input_elem(&d, fid).then(|| d.elem(fid).map(|e| e.value.chars().count()).unwrap_or(0))
                                };
                                if let Some(len) = len_opt {
                                    let c = st.focused_caret.min(len);
                                    if shift {
                                        if st.focused_sel.is_none() { st.focused_sel = Some(c); }
                                        st.focused_caret = (c + 1).min(len);
                                    } else if let Some(a) = st.focused_sel.take().map(|a| a.min(len)).filter(|&a| a != c) {
                                        st.focused_caret = a.max(c);
                                    } else {
                                        st.focused_caret = (c + 1).min(len);
                                    }
                                    st.sync_selection_to_bridge();
                                    st.mark_dirty();
                                }
                            }
                        }
                        VK_HOME => {
                            if let Some(fid) = st.focused {
                                let info_opt = {
                                    let d = st.doc.borrow();
                                    is_text_input_elem(&d, fid).then(|| {
                                        let is_ta = d.elem(fid).is_some_and(|e| e.tag == "textarea");
                                        let val = d.elem(fid).map(|e| e.value.clone()).unwrap_or_default();
                                        (is_ta, val)
                                    })
                                };
                                if let Some((is_ta, val)) = info_opt {
                                    let len = val.chars().count();
                                    let c = st.focused_caret.min(len);
                                    if shift {
                                        if st.focused_sel.is_none() { st.focused_sel = Some(c); }
                                    } else {
                                        st.focused_sel = None;
                                    }
                                    st.focused_caret = if is_ta && !ctrl {
                                        let (font_px, bold, italic, mono, families, bw, _) = input_style_and_box(&st, fid);
                                        textarea_line_bounds(&val, font_px, bold, italic, mono, &families, bw, c).0
                                    } else {
                                        0
                                    };
                                    st.sync_selection_to_bridge();
                                    st.mark_dirty();
                                }
                            } else {
                                st.pending_hash = None;
                                st.scroll_y = 0.0;
                                st.on_root_scroll_changed();
                                st.mark_dirty();
                            }
                        }
                        VK_END => {
                            if let Some(fid) = st.focused {
                                let info_opt = {
                                    let d = st.doc.borrow();
                                    is_text_input_elem(&d, fid).then(|| {
                                        let is_ta = d.elem(fid).is_some_and(|e| e.tag == "textarea");
                                        let val = d.elem(fid).map(|e| e.value.clone()).unwrap_or_default();
                                        (is_ta, val)
                                    })
                                };
                                if let Some((is_ta, val)) = info_opt {
                                    let len = val.chars().count();
                                    let c = st.focused_caret.min(len);
                                    if shift {
                                        if st.focused_sel.is_none() { st.focused_sel = Some(c); }
                                    } else {
                                        st.focused_sel = None;
                                    }
                                    st.focused_caret = if is_ta && !ctrl {
                                        let (font_px, bold, italic, mono, families, bw, _) = input_style_and_box(&st, fid);
                                        textarea_line_bounds(&val, font_px, bold, italic, mono, &families, bw, c).1
                                    } else {
                                        len
                                    };
                                    st.sync_selection_to_bridge();
                                    st.mark_dirty();
                                }
                            } else {
                                st.pending_hash = None;
                                st.scroll_y = (st.total_h - vh).max(0.0);
                                st.on_root_scroll_changed();
                                st.mark_dirty();
                            }
                        }
                        VK_BACK => {
                            if let Some(fid) = st.focused {
                                if is_editable_input(&st.doc.borrow(), fid) {
                                    let changed = {
                                        let mut d = st.doc.borrow_mut();
                                        let res = d.elem_mut(fid).and_then(|e| {
                                            let len = e.value.chars().count();
                                            let c = st.focused_caret.min(len);
                                            let (lo, hi) = match st.focused_sel.map(|a| a.min(len)).filter(|&a| a != c) {
                                                Some(a) => (a.min(c), a.max(c)),
                                                None if c > 0 => (c - 1, c),
                                                None => return None,
                                            };
                                            Some(replace_char_range(&mut e.value, lo, hi, "", None))
                                        });
                                        if res.is_some() {
                                            d.mark_style_dirty(fid);
                                            d.mark_layout_dirty(fid);
                                        }
                                        res
                                    };
                                    if let Some(pos) = changed {
                                        st.focused_caret = pos;
                                        st.focused_sel = None;
                                        st.sync_selection_to_bridge();
                                        st.dispatch_event_all(fid, "input");
                                        st.flush_js_all();
                                        st.relayout();
                                    }
                                }
                            }
                        }
                        VK_DELETE => {
                            if let Some(fid) = st.focused {
                                if is_editable_input(&st.doc.borrow(), fid) {
                                    let changed = {
                                        let mut d = st.doc.borrow_mut();
                                        let res = d.elem_mut(fid).and_then(|e| {
                                            let len = e.value.chars().count();
                                            let c = st.focused_caret.min(len);
                                            let (lo, hi) = match st.focused_sel.map(|a| a.min(len)).filter(|&a| a != c) {
                                                Some(a) => (a.min(c), a.max(c)),
                                                None if c < len => (c, c + 1),
                                                None => return None,
                                            };
                                            Some(replace_char_range(&mut e.value, lo, hi, "", None))
                                        });
                                        if res.is_some() {
                                            d.mark_style_dirty(fid);
                                            d.mark_layout_dirty(fid);
                                        }
                                        res
                                    };
                                    if let Some(pos) = changed {
                                        st.focused_caret = pos;
                                        st.focused_sel = None;
                                        st.sync_selection_to_bridge();
                                        st.dispatch_event_all(fid, "input");
                                        st.flush_js_all();
                                        st.relayout();
                                    }
                                }
                            }
                        }
                        VK_SPACE if st.focused.is_some() => {
                            if let Some(fid) = st.focused {
                                let kind_opt = {
                                    let d = st.doc.borrow();
                                    if d.is_control_disabled(fid) {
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
                                            d.set_radio_checked(fid, true);
                                        } else if let Some(e) = d.elem_mut(fid) {
                                            e.checked = !e.checked;
                                            d.mark_style_dirty(fid);
                                            d.mark_layout_dirty(fid);
                                            d.mutation_ver = d.mutation_ver.wrapping_add(1);
                                        }
                                    }
                                    st.dispatch_event_all(fid, "input");
                                    st.dispatch_event_all(fid, "change");
                                    st.flush_js_all();
                                    st.relayout();
                                }
                            }
                        }
                        VK_RETURN => {
                            if let Some(fid) = st.focused {
                                let (is_ta, is_inp, cur_val, disabled, readonly) = {
                                    let d = st.doc.borrow();
                                    (
                                        d.elem(fid).is_some_and(|e| e.tag == "textarea"),
                                        d.elem(fid).is_some_and(|e| e.tag == "input"),
                                        d.elem(fid).map(|e| e.value.clone()).unwrap_or_default(),
                                        d.is_control_disabled(fid),
                                        is_control_readonly(&d, fid),
                                    )
                                };
                                if is_ta {
                                    if !disabled && !readonly {
                                        let new_pos = {
                                            let mut d = st.doc.borrow_mut();
                                            let max_len = control_maxlength(&d, fid);
                                            let res = d.elem_mut(fid).map(|e| {
                                                let len = e.value.chars().count();
                                                let c = st.focused_caret.min(len);
                                                let (lo, hi) = match st.focused_sel.map(|a| a.min(len)).filter(|&a| a != c) {
                                                    Some(a) => (a.min(c), a.max(c)),
                                                    None => (c, c),
                                                };
                                                replace_char_range(&mut e.value, lo, hi, "\n", max_len)
                                            });
                                            if res.is_some() {
                                                d.mark_style_dirty(fid);
                                                d.mark_layout_dirty(fid);
                                            }
                                            res
                                        };
                                        if let Some(pos) = new_pos {
                                            st.focused_caret = pos;
                                            st.focused_sel = None;
                                            st.sync_selection_to_bridge();
                                            st.dispatch_event_all(fid, "input");
                                            st.flush_js_all();
                                            st.relayout();
                                        }
                                    }
                                } else if !disabled {
                                    if is_inp && cur_val != st.focused_initial_val {
                                        st.focused_initial_val = cur_val;
                                        st.dispatch_event_all(fid, "change");
                                        st.flush_js_all();
                                    }
                                    let form = st.doc.borrow().form_owner(fid);
                                    if let Some(form) = form { st.submit_form(form, None); }
                                }
                            }
                        }
                        VK_UP | VK_DOWN if st.focused.is_some() => {
                            if let Some(fid) = st.focused {
                                let ta_val_opt = {
                                    let d = st.doc.borrow();
                                    d.elem(fid)
                                        .filter(|e| e.tag == "textarea")
                                        .map(|e| e.value.clone())
                                };
                                if let Some(val) = ta_val_opt {
                                    let len = val.chars().count();
                                    let c = st.focused_caret.min(len);
                                    if shift {
                                        if st.focused_sel.is_none() { st.focused_sel = Some(c); }
                                    } else {
                                        st.focused_sel = None;
                                    }
                                    let (font_px, bold, italic, mono, families, bw, _) = input_style_and_box(&st, fid);
                                    st.focused_caret = textarea_move_vert(&val, font_px, bold, italic, mono, &families, bw, c, VIRTUAL_KEY(vk) == VK_UP);
                                    st.sync_selection_to_bridge();
                                    st.mark_dirty();
                                } else {
                                    let next_opt = {
                                        let d = st.doc.borrow();
                                        if d.elem(fid).is_some_and(|e| e.tag == "select") && !d.is_control_disabled(fid) {
                                            let cur_sel = d.selected_option_node(fid);
                                            let enabled_opts: Vec<(NodeId, String)> = d
                                                .iter_elements(fid)
                                                .into_iter()
                                                .filter(|&oid| oid != fid && d.elem(oid).is_some_and(|e| e.tag == "option") && !d.is_control_disabled(oid))
                                                .map(|oid| {
                                                    let val = d
                                                        .get_attr(oid, "value")
                                                        .map(String::from)
                                                        .unwrap_or_else(|| d.text_content(oid).trim().to_string());
                                                    (oid, val)
                                                })
                                                .collect();
                                            if !enabled_opts.is_empty() {
                                                let cur_i = cur_sel
                                                    .and_then(|cs| enabled_opts.iter().position(|(oid, _)| *oid == cs))
                                                    .unwrap_or(0);
                                                let next_i = if VIRTUAL_KEY(vk) == VK_UP {
                                                    cur_i.saturating_sub(1)
                                                } else {
                                                    (cur_i + 1).min(enabled_opts.len() - 1)
                                                };
                                                (next_i != cur_i).then(|| enabled_opts[next_i].clone())
                                            } else {
                                                None
                                            }
                                        } else {
                                            None
                                        }
                                    };
                                    if let Some((oid, val)) = next_opt {
                                        apply_select_option(&mut st, fid, oid, val);
                                    }
                                }
                            }
                        }
                        VK_DOWN if st.focused.is_none() => {
                            st.pending_hash = None;
                            let max_s = (st.total_h - vh).max(0.0);
                            st.scroll_y = (st.scroll_y + 48.0).clamp(0.0, max_s);
                            st.on_root_scroll_changed();
                            st.mark_dirty();
                        }
                        VK_UP if st.focused.is_none() => {
                            st.pending_hash = None;
                            st.scroll_y = (st.scroll_y - 48.0).max(0.0);
                            st.on_root_scroll_changed();
                            st.mark_dirty();
                        }
                        VK_NEXT | VK_SPACE if st.focused.is_none() => {
                            st.pending_hash = None;
                            let max_s = (st.total_h - vh).max(0.0);
                            st.scroll_y = (st.scroll_y + vh * 0.85).clamp(0.0, max_s);
                            st.on_root_scroll_changed();
                            st.mark_dirty();
                        }
                        VK_PRIOR if st.focused.is_none() => {
                            st.pending_hash = None;
                            st.scroll_y = (st.scroll_y - vh * 0.85).max(0.0);
                            st.on_root_scroll_changed();
                            st.mark_dirty();
                        }
                        _ => {}
                    }
                }
            }
            st.js.set_user_gesture(false);
        }
        InputEvent::KeyUp { vk, lparam: _, mods } => {
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                let (kname, kcode) = vk_to_key_code(vk, mods.shift);
                if st.focused.is_none() && st.focused_subframe.is_some() {
                    if let Some((sf_nid, sf_inp)) = st.focused_subframe {
                        if let Some(sf) = st.subframes.get_mut(&sf_nid) {
                            sf.js.dispatch_keyboard_event(sf_inp, "keyup", kname, kcode, mods.ctrl, mods.shift, mods.alt);
                        }
                        st.flush_subframe_messages(sf_nid);
                        st.flush_js_all();
                    }
                } else {
                    let target = st.focused.unwrap_or_else(|| {
                        let d = st.doc.borrow();
                        d.body().unwrap_or(d.root)
                    });
                    st.dispatch_keyboard_event_all(target, "keyup", kname, kcode, mods.ctrl, mods.shift, mods.alt);
                    st.flush_js_all();
                }
            }
        }
        InputEvent::Char { ch } => {
            if !ch.is_control() {
                if let Ok(mut st) = st_rc.try_borrow_mut() {
                    let mut buf = [0u8; 4];
                    let s = ch.encode_utf8(&mut buf);
                    insert_committed_text(&mut st, s);
                }
            }
        }
        InputEvent::ContextMenuReq { x, y, screen_x, screen_y, has_clip_text, mods, dpi } => {
            let Ok(mut st) = st_rc.try_borrow_mut() else { return };
            st.dpi = dpi.max(96);
            if st.reader_overlay.is_some() {
                return;
            }
            let cx = x as f32;
            let cy = y as f32;
            let hit = st.layout.as_ref().and_then(|r| {
                hit_test(r, cx, cy, st.scroll_x, st.scroll_y, st.vh.max(1) as f32)
            });
            let target = hit.as_ref().map(|h| h.node).unwrap_or_else(|| {
                let d = st.doc.borrow();
                d.body().unwrap_or(d.root)
            });
            let cm_init = make_mouse_init(&st, cx, cy, hit.as_ref().map(|h| h.box_rect), 2, 2, 1, None, mods);
            let prevented = st.dispatch_mouse_event_all(target, "contextmenu", &cm_init);
            st.flush_js_all();
            if st.doc.borrow().mutation_ver != st.last_dom_ver {
                st.relayout();
            }
            if prevented {
                return;
            }
            let base_str = st.base_url_override.as_deref().unwrap_or(&st.url);
            let base = ParsedUrl::parse(base_str);
            let link_url = hit
                .as_ref()
                .and_then(|h| h.link_href.as_ref())
                .and_then(|href| base.as_ref().and_then(|b| b.resolve(href)))
                .map(|u| u.raw);
            let img_url = hit
                .as_ref()
                .and_then(|h| h.image_src.as_ref())
                .and_then(|src| base.as_ref().and_then(|b| b.resolve(src)))
                .map(|u| u.raw);
            let editable_node = hit.as_ref().map(|h| h.node).filter(|&nid| is_editable_input(&st.doc.borrow(), nid));
            if let Some(en) = editable_node {
                if st.focused != Some(en) {
                    set_focus_node(&mut st, Some(en));
                    st.flush_js_all();
                    st.relayout();
                }
            }
            let editable = editable_node.is_some();
            let (media_type, media_src): (Option<&'static str>, Option<String>) = if img_url.is_some() {
                (Some("image"), img_url.clone())
            } else if let Some(h) = hit.as_ref() {
                let d = st.doc.borrow();
                match resolve_media_url(&d, h.node) {
                    Some((raw, true)) => {
                        let u = base.as_ref().and_then(|b| b.resolve(&raw)).map(|r| r.raw).unwrap_or(raw);
                        (Some("video"), Some(u))
                    }
                    Some((raw, false)) => {
                        let u = base.as_ref().and_then(|b| b.resolve(&raw)).map(|r| r.raw).unwrap_or(raw);
                        (Some("audio"), Some(u))
                    }
                    None => (None, None),
                }
            } else {
                (None, None)
            };
            let sel_text = if let Some(en) = editable_node {
                let d = st.doc.borrow();
                d.elem(en)
                    .filter(|e| !(e.tag == "input" && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password"))))
                    .and_then(|e| {
                        let len = e.value.chars().count();
                        let c = st.focused_caret.min(len);
                        let a = st.focused_sel.map(|a| a.min(len)).filter(|&a| a != c)?;
                        let b_lo = char_to_byte(&e.value, a.min(c));
                        let b_hi = char_to_byte(&e.value, a.max(c));
                        let s = e.value[b_lo..b_hi].to_string();
                        (!s.is_empty()).then_some(s)
                    })
            } else {
                st.selection
                    .and_then(|sel| st.layout.as_ref().map(|r| extract_selected_text_2d_scrolled(r, sel, st.scroll_x, st.scroll_y, &HashMap::new())))
                    .filter(|s| !s.trim().is_empty())
            };
            let ext_items = if st.private {
                Vec::new()
            } else {
                st.env.ext.context_menus_for_ext(
                    &st.url,
                    sel_text.is_some(),
                    link_url.as_deref(),
                    img_url.as_deref(),
                    media_type,
                    editable,
                )
            };
            let can_back = st.hist_idx > 0;
            let can_fwd = st.hist_idx + 1 < st.history.len();
            let tab_id = st.tab_id;
            let mut items = Vec::new();
            if editable {
                items.push(menu_item(10, crate::lang::tr("Potong"), true));
                items.push(menu_item(4, crate::lang::tr("Salin"), true));
                items.push(menu_item(11, crate::lang::tr("Tempel"), has_clip_text));
                items.push(menu_item(12, crate::lang::tr("Pilih semua"), true));
                items.push(menu_sep());
            }
            items.push(menu_item(1, crate::lang::tr("Kembali"), can_back));
            items.push(menu_item(2, crate::lang::tr("Maju"), can_fwd));
            items.push(menu_item(3, crate::lang::tr("Muat ulang"), true));
            if !editable && sel_text.is_some() {
                items.push(menu_sep());
                items.push(menu_item(4, crate::lang::tr("Salin"), true));
            }
            if link_url.is_some() {
                items.push(menu_sep());
                items.push(menu_item(5, crate::lang::tr("Buka tautan di tab baru"), true));
                items.push(menu_item(13, crate::lang::tr("Salin alamat tautan"), true));
                items.push(menu_item(6, crate::lang::tr("Simpan tautan sebagai..."), true));
            }
            if img_url.is_some() {
                items.push(menu_sep());
                items.push(menu_item(14, crate::lang::tr("Salin alamat gambar"), true));
                items.push(menu_item(7, crate::lang::tr("Simpan gambar sebagai..."), true));
            }
            items.push(menu_sep());
            if tab_id != POP_ID {
                items.push(menu_item(15, crate::lang::tr("Terjemahkan halaman"), true));
            }
            items.push(menu_item(8, crate::lang::tr("Lihat sumber halaman"), true));
            items.push(menu_item(9, crate::lang::tr("Inspeksi"), true));
            if !ext_items.is_empty() {
                items.push(menu_sep());
                for (i, (_, _, title)) in ext_items.iter().enumerate() {
                    let formatted = format_context_menu_title(title, sel_text.as_deref());
                    items.push(menu_item(100 + i, &formatted, true));
                }
            }
            let page_url = st.url.clone();
            st.pending_context_menu = Some(ContextMenuState {
                tab_id,
                page_url,
                link_url,
                img_url,
                media_type,
                media_src,
                editable_node,
                sel_text,
                ext_items,
            });
            engine_bridge::post_ui_msg(UiMsg::ShowContextMenu {
                hwnd_key: st.hwnd_key,
                screen_x,
                screen_y,
                items,
                paste_cmd_id: editable.then_some(11),
            });
        }
        InputEvent::ContextMenuChoice { cmd_id, clip_text } => {
            let ctx_opt = st_rc.try_borrow_mut().ok().and_then(|mut st| st.pending_context_menu.take());
            let Some(ctx) = ctx_opt else { return };
            let editable = ctx.editable_node.is_some();
            match cmd_id {
                1 => {
                    if let Ok(mut st) = st_rc.try_borrow_mut() {
                        if st.hist_idx > 0 {
                            let next = st.hist_idx - 1;
                            st.navigate_history_index(next);
                        }
                    }
                }
                2 => {
                    if let Ok(mut st) = st_rc.try_borrow_mut() {
                        if st.hist_idx + 1 < st.history.len() {
                            let next = st.hist_idx + 1;
                            st.navigate_history_index(next);
                        }
                    }
                }
                3 => {
                    if let Ok(mut st) = st_rc.try_borrow_mut() {
                        let u = st.url.clone();
                        if !u.is_empty() {
                            st.start_http_nav_mode(&u, false, false, CacheMode::Revalidate);
                        }
                    }
                }
                4 => {
                    if let Some(text) = ctx.sel_text {
                        engine_bridge::post_ui_msg(UiMsg::SetClipboard { hwnd_key, text });
                    } else if let Some(en) = ctx.editable_node {
                        let val_opt = st_rc.try_borrow().ok().and_then(|st| {
                            let d = st.doc.borrow();
                            d.elem(en)
                                .filter(|e| !(e.tag == "input" && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password"))))
                                .map(|e| e.value.clone())
                        });
                        if let Some(text) = val_opt {
                            engine_bridge::post_ui_msg(UiMsg::SetClipboard { hwnd_key, text });
                        }
                    }
                }
                5 => {
                    if let Some(u) = ctx.link_url { post(Ev::OpenTab(ctx.tab_id, u)); }
                }
                6 => {
                    if let Some(u) = ctx.link_url {
                        if let Ok(s) = st_rc.try_borrow() {
                            let (jar, ext) = (s.jar.clone(), (!s.private).then(|| s.env.ext.clone()));
                            start_download(ctx.tab_id, &u, None, Some(jar), Some(ctx.page_url), ext);
                        }
                    }
                }
                7 => {
                    if let Some(u) = ctx.img_url {
                        if let Ok(s) = st_rc.try_borrow() {
                            let (jar, ext) = (s.jar.clone(), (!s.private).then(|| s.env.ext.clone()));
                            start_download(ctx.tab_id, &u, None, Some(jar), Some(ctx.page_url), ext);
                        }
                    }
                }
                8 => {
                    if let Ok(st) = st_rc.try_borrow() {
                        let src = if !st.raw_html.is_empty() {
                            st.raw_html.clone()
                        } else {
                            let d = st.doc.borrow();
                            d.outer_html(d.root)
                        };
                        let data_url = format!("data:text/plain;charset=utf-8,{}", encode_uri_component(&src));
                        post(Ev::OpenTab(ctx.tab_id, data_url));
                    }
                }
                9 => {
                    if let Ok(mut st) = st_rc.try_borrow_mut() {
                        st.inspector_open = !st.inspector_open;
                        if st.inspector_open {
                            engine_bridge::post_ui_msg(UiMsg::RequestFocus { hwnd_key: st.hwnd_key });
                        }
                        st.sync_media_bounds();
                        st.mark_dirty();
                    }
                }
                10 => {
                    if let (Some(fid), Ok(mut st)) = (ctx.editable_node, st_rc.try_borrow_mut()) {
                        let editable_non_pw = {
                            let d = st.doc.borrow();
                            is_editable_input(&d, fid)
                                && !d.elem(fid).is_some_and(|e| {
                                    e.tag == "input"
                                        && e.get_attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password"))
                                })
                        };
                        if editable_non_pw {
                            let cut_info = {
                                let mut d = st.doc.borrow_mut();
                                let res = d.elem_mut(fid).map(|e| {
                                    let len = e.value.chars().count();
                                    let c = st.focused_caret.min(len);
                                    let (lo, hi) = match st.focused_sel.map(|a| a.min(len)).filter(|&a| a != c) {
                                        Some(a) => (a.min(c), a.max(c)),
                                        None => (0, len),
                                    };
                                    let b_lo = char_to_byte(&e.value, lo);
                                    let b_hi = char_to_byte(&e.value, hi);
                                    let slice = e.value[b_lo..b_hi].to_string();
                                    e.value.replace_range(b_lo..b_hi, "");
                                    (slice, lo)
                                });
                                if res.is_some() {
                                    d.mark_style_dirty(fid);
                                    d.mark_layout_dirty(fid);
                                }
                                res
                            };
                            if let Some((slice, lo)) = cut_info {
                                if !slice.is_empty() {
                                    engine_bridge::post_ui_msg(UiMsg::SetClipboard { hwnd_key: st.hwnd_key, text: slice });
                                }
                                st.focused_caret = lo;
                                st.focused_sel = None;
                                st.sync_selection_to_bridge();
                                st.dispatch_event_all(fid, "input");
                                st.flush_js_all();
                                st.relayout();
                            }
                        }
                    }
                }
                11 => {
                    if let (Some(raw_paste), Ok(mut st)) = (clip_text, st_rc.try_borrow_mut()) {
                        insert_committed_text(&mut st, &raw_paste);
                    }
                }
                12 => {
                    if let (Some(fid), Ok(mut st)) = (ctx.editable_node, st_rc.try_borrow_mut()) {
                        let len = st.doc.borrow().elem(fid).map(|e| e.value.chars().count()).unwrap_or(0);
                        st.focused_sel = (len > 0).then_some(0);
                        st.focused_caret = len;
                        st.sync_selection_to_bridge();
                        st.mark_dirty();
                    }
                }
                13 => {
                    if let Some(text) = ctx.link_url {
                        engine_bridge::post_ui_msg(UiMsg::SetClipboard { hwnd_key, text });
                    }
                }
                14 => {
                    if let Some(text) = ctx.img_url {
                        engine_bridge::post_ui_msg(UiMsg::SetClipboard { hwnd_key, text });
                    }
                }
                15 => {
                    post(Ev::TranslatePage(ctx.tab_id));
                }
                id if id >= 100 && id - 100 < ctx.ext_items.len() => {
                    let (ext_id, menu_id, _) = ctx.ext_items[id - 100].clone();
                    let mut info = json!({ "pageUrl": ctx.page_url, "editable": editable });
                    if let Some(ref s) = ctx.sel_text { info["selectionText"] = json!(s); }
                    if let Some(ref u) = ctx.link_url { info["linkUrl"] = json!(u); }
                    if let Some(mt) = ctx.media_type { info["mediaType"] = json!(mt); }
                    if let Some(ref u) = ctx.media_src { info["srcUrl"] = json!(u); }
                    dispatch_context_menu_click(env, &ext_id, &menu_id, ctx.tab_id, info);
                }
                _ => {}
            }
        }
        InputEvent::SelectChoice { node, index } => {
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                st.active = None;
                st.mouse_down_node = None;
                let chosen = st
                    .pending_select_menu
                    .take()
                    .filter(|(sel_nid, _)| *sel_nid == node)
                    .and_then(|(_, mapping)| mapping.get(index).and_then(|o| o.clone()));
                if let Some((opt_id, opt_val)) = chosen {
                    st.js.set_user_gesture(true);
                    apply_select_option(&mut st, node, opt_id, opt_val);
                    st.js.set_user_gesture(false);
                } else {
                    st.relayout();
                }
            }
        }
        InputEvent::FilePickerResult { node, files } => {
            let selected: Vec<SelectedFile> = files
                .into_iter()
                .map(|(name, mime, bytes)| SelectedFile { name, mime, bytes })
                .collect();
            if selected.is_empty() {
                return;
            }
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                if is_node_attached(&st.doc.borrow(), node) {
                    st.doc.borrow_mut().set_file_input(node, selected);
                    st.js.set_user_gesture(true);
                    st.dispatch_event_all(node, "input");
                    st.dispatch_event_all(node, "change");
                    st.flush_js_all();
                    st.relayout();
                    st.js.set_user_gesture(false);
                }
            }
        }
        InputEvent::ColorPickerResult { node, color } => {
            if let Ok(mut st) = st_rc.try_borrow_mut() {
                if is_node_attached(&st.doc.borrow(), node) {
                    {
                        let mut d = st.doc.borrow_mut();
                        if let Some(e) = d.elem_mut(node) {
                            e.value = color;
                            d.mark_style_dirty(node);
                            d.mark_layout_dirty(node);
                        }
                        d.mutation_ver = d.mutation_ver.wrapping_add(1);
                    }
                    st.js.set_user_gesture(true);
                    st.dispatch_event_all(node, "input");
                    st.dispatch_event_all(node, "change");
                    st.flush_js_all();
                    st.relayout();
                    st.js.set_user_gesture(false);
                }
            }
        }
    }
}

pub unsafe extern "system" fn engine_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let key = hwnd.0 as isize;
    match msg {
        WM_GETOBJECT => {
            if let Some(res) = os_uia::handle_wm_getobject(hwnd, wp, lp) {
                return res;
            }
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            engine_bridge::with_ui_tab_mut(key, |tab| {
                tab.present_frame(Some(dc));
            });
            let _ = EndPaint(hwnd, &mut ps);
            return LRESULT(0);
        }
        WM_CONTEXTMENU => {
            let mut screen_pt = POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 };
            if lp.0 == -1 {
                let _ = GetCursorPos(&mut screen_pt);
            }
            let mut client_pt = screen_pt;
            let _ = ScreenToClient(hwnd, &mut client_pt);
            let has_clip_text = crate::clip_has_text();
            let mods = engine_bridge::snapshot_mods();
            let dpi = GetDpiForWindow(hwnd).max(96);
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::ContextMenuReq {
                    x: client_pt.x,
                    y: client_pt.y,
                    screen_x: screen_pt.x,
                    screen_y: screen_pt.y,
                    has_clip_text,
                    mods,
                    dpi,
                },
            });
            return LRESULT(0);
        }
        WM_SIZE => {
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            let dpi = GetDpiForWindow(hwnd).max(96);
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::Resize {
                    w: (r.right - r.left).max(1),
                    h: (r.bottom - r.top).max(1),
                    dpi,
                },
            });
            return LRESULT(0);
        }
        WM_CAPTURECHANGED => {
            send_worker_cmd(WorkerCmd::Input { hwnd_key: key, ev: InputEvent::CaptureChanged });
            return LRESULT(0);
        }
        WM_SETFOCUS => {
            send_worker_cmd(WorkerCmd::Input { hwnd_key: key, ev: InputEvent::SetFocus });
            return LRESULT(0);
        }
        WM_KILLFOCUS => {
            UI_HIGH_SURROGATE.set(None);
            send_worker_cmd(WorkerCmd::Input { hwnd_key: key, ev: InputEvent::KillFocus });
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
            if let Some(cur) = engine_bridge::with_ui_tab(key, |tab| tab.cursor) {
                engine_bridge::apply_cursor(cur);
            }
            let x = lp.0 as i16 as i32;
            let y = (lp.0 >> 16) as i16 as i32;
            let lbutton = (wp.0 & 1) != 0;
            let mods = engine_bridge::snapshot_mods();
            let dpi = GetDpiForWindow(hwnd).max(96);
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::MouseMove { x, y, lbutton, mods, dpi },
            });
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            let mods = engine_bridge::snapshot_mods();
            let dpi = GetDpiForWindow(hwnd).max(96);
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::MouseLeave { mods, dpi },
            });
            return LRESULT(0);
        }
        WM_LBUTTONDBLCLK => {
            let _ = SetFocus(Some(hwnd));
            let x = lp.0 as i16 as i32;
            let y = (lp.0 >> 16) as i16 as i32;
            let mods = engine_bridge::snapshot_mods();
            let dpi = GetDpiForWindow(hwnd).max(96);
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::LButtonDblClk { x, y, mods, dpi },
            });
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let _ = SetFocus(Some(hwnd));
            SetCapture(hwnd);
            let x = lp.0 as i16 as i32;
            let y = (lp.0 >> 16) as i16 as i32;
            let mods = engine_bridge::snapshot_mods();
            let dpi = GetDpiForWindow(hwnd).max(96);
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::LButtonDown { x, y, mods, dpi },
            });
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let x = lp.0 as i16 as i32;
            let y = (lp.0 >> 16) as i16 as i32;
            let mods = engine_bridge::snapshot_mods();
            let dpi = GetDpiForWindow(hwnd).max(96);
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::LButtonUp { x, y, mods, dpi },
            });
            return LRESULT(0);
        }
        WM_MBUTTONUP => {
            let x = lp.0 as i16 as i32;
            let y = (lp.0 >> 16) as i16 as i32;
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::MButtonUp { x, y },
            });
            return LRESULT(0);
        }
        WM_XBUTTONUP => {
            let btn = (wp.0 >> 16) as u16;
            if btn == 1 || btn == 2 {
                send_worker_cmd(WorkerCmd::Input {
                    hwnd_key: key,
                    ev: InputEvent::XButtonUp { back: btn == 1 },
                });
            }
            return LRESULT(1);
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as i16 as i32;
            let mut pt = POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 };
            let _ = ScreenToClient(hwnd, &mut pt);
            let mods = engine_bridge::snapshot_mods();
            let dpi = GetDpiForWindow(hwnd).max(96);
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::Wheel { x: pt.x, y: pt.y, delta, mods, dpi },
            });
            return LRESULT(0);
        }
        WM_MOUSEHWHEEL => {
            let delta = (wp.0 >> 16) as i16 as i32;
            let mut pt = POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 };
            let _ = ScreenToClient(hwnd, &mut pt);
            let mods = engine_bridge::snapshot_mods();
            let dpi = GetDpiForWindow(hwnd).max(96);
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::HWheel { x: pt.x, y: pt.y, delta, mods, dpi },
            });
            return LRESULT(0);
        }
        WM_IME_STARTCOMPOSITION => {
            let himc = ImmGetContext(hwnd);
            if himc != 0 {
                let (ix, iy) = engine_bridge::with_ui_tab(key, |t| t.ime_rect)
                    .flatten()
                    .map(|(x, y, _)| (x, y))
                    .unwrap_or((16, 32));
                position_ime_point(himc, ix, iy);
                ImmReleaseContext(hwnd, himc);
            }
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::ImeUpdate {
                    preedit: Some(String::new()),
                    commit: None,
                    ended: false,
                },
            });
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_IME_COMPOSITION => {
            let flags = lp.0 as u32;
            let himc = ImmGetContext(hwnd);
            let mut preedit = None;
            let mut commit = None;
            if himc != 0 {
                let (ix, iy) = engine_bridge::with_ui_tab(key, |t| t.ime_rect)
                    .flatten()
                    .map(|(x, y, _)| (x, y))
                    .unwrap_or((16, 32));
                position_ime_point(himc, ix, iy);
                if flags & GCS_COMPSTR != 0 {
                    preedit = Some(read_imm_string(himc, GCS_COMPSTR));
                }
                if flags & GCS_RESULTSTR != 0 {
                    commit = Some(read_imm_string(himc, GCS_RESULTSTR));
                }
                ImmReleaseContext(hwnd, himc);
            }
            if preedit.is_some() || commit.is_some() {
                let ended = commit.is_some();
                send_worker_cmd(WorkerCmd::Input {
                    hwnd_key: key,
                    ev: InputEvent::ImeUpdate { preedit, commit, ended },
                });
                return LRESULT(0);
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_IME_ENDCOMPOSITION => {
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::ImeUpdate {
                    preedit: None,
                    commit: None,
                    ended: true,
                },
            });
            return LRESULT(0);
        }
        WM_SYSCHAR => return LRESULT(0),
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u16;
            if vk == VK_PROCESSKEY {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let mut mods = engine_bridge::snapshot_mods();
            if msg == WM_SYSKEYDOWN {
                mods.alt = true;
            }
            let is_popup = engine_bridge::with_ui_tab(key, |t| t.tab_id == POP_ID).unwrap_or(false);
            if is_popup && mods.ctrl && VIRTUAL_KEY(vk) == VK_W {
                post(Ev::CloseTab(POP_ID));
                return LRESULT(0);
            }
            if let Some(cmd) = key_to_cmd(vk) {
                post(Ev::Cmd(cmd));
                return LRESULT(0);
            }
            let paste_text = (mods.ctrl && !mods.alt && !mods.shift && VIRTUAL_KEY(vk) == VK_V)
                .then(|| crate::clip_text(hwnd));
            let dpi = GetDpiForWindow(hwnd).max(96);
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::KeyDown {
                    vk,
                    lparam: lp.0,
                    mods,
                    dpi,
                    paste_text,
                },
            });
            if msg == WM_SYSKEYDOWN && mods.alt && !mods.ctrl && (vk == 0x73 || VIRTUAL_KEY(vk) == VK_SPACE) {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            return LRESULT(0);
        }
        WM_KEYUP => {
            let vk = wp.0 as u16;
            let mods = engine_bridge::snapshot_mods();
            send_worker_cmd(WorkerCmd::Input {
                hwnd_key: key,
                ev: InputEvent::KeyUp { vk, lparam: lp.0, mods },
            });
            return LRESULT(0);
        }
        WM_CHAR => {
            let code_unit = wp.0 as u32;
            if (0xD800..=0xDBFF).contains(&code_unit) {
                UI_HIGH_SURROGATE.set(Some(code_unit as u16));
                return LRESULT(0);
            }
            let ch_opt = if (0xDC00..=0xDFFF).contains(&code_unit) {
                UI_HIGH_SURROGATE.take().and_then(|hi| {
                    let cp = 0x10000 + ((((hi as u32) - 0xD800) << 10) | (code_unit - 0xDC00));
                    char::from_u32(cp)
                })
            } else {
                UI_HIGH_SURROGATE.set(None);
                char::from_u32(code_unit)
            };
            if let Some(ch) = ch_opt {
                if !ch.is_control() {
                    send_worker_cmd(WorkerCmd::Input {
                        hwnd_key: key,
                        ev: InputEvent::Char { ch },
                    });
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

fn compute_memory_report(env: Option<&EnvCore>) -> Vec<(String, u64)> {
    let total_ws = private_bytes(std::process::id()).unwrap_or(0);
    let mut sub_rows: Vec<(String, u64)> = Vec::new();
    PAGES.with(|map| {
        for p in map.borrow().values() {
            let Ok(st) = p.try_borrow() else { continue };
            let (dom_bytes, canvas_bytes) = {
                let d = st.doc.borrow();
                let nodes_b = (d.nodes.len() as u64).saturating_mul(256);
                let canvas_b: u64 = d.canvases.values().map(|c| (c.pixels.len() as u64).saturating_mul(4)).sum();
                (nodes_b, canvas_b)
            };
            let img_bytes: u64 = st
                .images
                .values()
                .map(|img| {
                    let (w, h) = img.size();
                    (w.max(0) as u64).saturating_mul(h.max(0) as u64).saturating_mul(4)
                })
                .sum();
            let css_bytes: u64 = st
                .sheets
                .iter()
                .map(|(_, sh)| (sh.rules.len() as u64).saturating_mul(192))
                .sum();
            let style_bytes = if st.layout.is_some() {
                (st.layout_bridge.borrow().styles.len() as u64).saturating_mul(512)
            } else {
                0
            };
            let js_bytes = (st.js.ctx.logs.len() as u64).saturating_mul(128)
                + (st.ext_worlds.len() as u64).saturating_mul(65_536)
                + 262_144;
            let est = dom_bytes + canvas_bytes + img_bytes + css_bytes + style_bytes + js_bytes;
            let label = if st.tab_id == POP_ID {
                "Popup Ekstensi".to_string()
            } else if !st.last_title.trim().is_empty() {
                st.last_title.clone()
            } else if !st.url.is_empty() {
                ParsedUrl::parse(&st.url)
                    .filter(|u| !u.host.is_empty())
                    .map(|u| u.host)
                    .unwrap_or_else(|| st.url.clone())
            } else {
                format!("Tab #{}", st.tab_id)
            };
            sub_rows.push((label, est));
        }
    });
    let env_ref = env.cloned().or_else(|| ACTIVE_ENV.with(|e| e.borrow().clone()));
    if let Some(ref e) = env_ref {
        if let Ok(bm) = e.bg_engines.try_borrow() {
            let mods = e.bg_modules.try_borrow().ok();
            for (eid, bg) in bm.iter() {
                let name = e
                    .ext
                    .meta(eid)
                    .and_then(|m| m.manifest.get("name").and_then(Value::as_str).map(String::from))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| eid.clone());
                let mod_b: u64 = mods
                    .as_ref()
                    .and_then(|mm| mm.get(eid))
                    .map(|mg| mg.sources.values().map(|s| s.len() as u64).sum())
                    .unwrap_or(0);
                let est = 131_072
                    + mod_b
                    + (bg.ctx.ext_listeners.len() as u64).saturating_mul(512)
                    + (bg.ctx.logs.len() as u64).saturating_mul(128);
                sub_rows.push((format!("Ekstensi: {name}"), est));
            }
        }
    }
    sub_rows.sort_by(|a, b| b.1.cmp(&a.1));
    let sum_sub: u64 = sub_rows.iter().map(|(_, b)| *b).sum();
    let mut out = Vec::with_capacity(sub_rows.len() + 1);
    if total_ws > 0 && sum_sub > 0 {
        let cap = total_ws * 3 / 4;
        if sum_sub > cap {
            for (_, b) in &mut sub_rows {
                *b = ((*b as u128) * (cap as u128) / (sum_sub as u128)).max(4096) as u64;
            }
        }
        let used: u64 = sub_rows.iter().map(|(_, b)| *b).sum();
        out.push(("Madify Engine (Rust)".to_string(), total_ws.saturating_sub(used)));
    } else {
        out.push(("Madify Engine (Rust)".to_string(), total_ws));
    }
    out.extend(sub_rows);
    out
}

fn refresh_shared_memory_report(env: &EnvCore) {
    engine_bridge::set_shared_memory_report(compute_memory_report(Some(env)));
}

pub fn memory_report(_env: Option<&Env>) -> Vec<(String, u64)> {
    if let Some(core) = ACTIVE_ENV.with(|e| e.borrow().clone()) {
        return compute_memory_report(Some(&core));
    }
    let rows = engine_bridge::get_shared_memory_report();
    if !rows.is_empty() {
        return rows;
    }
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
        assert!(is_chrome_web_store("https://microsoftedge.microsoft.com/addons/detail/demo/abcdefghijklmnopabcdefghijklmnop"));
    }

    #[test]
    fn wave3a_helpers_scrub_response_json_textarea_and_origins() {
        let mut yt_js = JsEngine::new(None, "https://www.youtube.com/watch?v=2", None, None);
        yt_js.eval("const origParse = JSON.parse;").unwrap();
        yt_js.eval(adclean_js("www.youtube.com").unwrap()).unwrap();
        yt_js
            .eval(
                r#"
                JSON.parse = origParse;
                let rOut = "";
                new Response('{"adPlacements":[1],"adSlots":[2],"playerAds":[3],"ok":42}').json().then(d => {
                    rOut = (d.adPlacements || d.adSlots || d.playerAds) ? "bad" : ("" + d.ok);
                });
                "#,
            )
            .unwrap();
        assert_eq!(yt_js.eval("rOut").unwrap().to_str_val(), "42");

        let txt = "abc\ndefgh\nij";
        assert_eq!(textarea_line_bounds(txt, 14.0, false, false, true, &[], 400.0, 5), (4, 9));
        assert_eq!(textarea_move_vert(txt, 14.0, false, false, true, &[], 400.0, 6, true), 2);
        assert_eq!(textarea_move_vert(txt, 14.0, false, false, true, &[], 400.0, 6, false), 12);
        assert_eq!(textarea_move_vert(txt, 14.0, false, false, true, &[], 400.0, 1, true), 0);
        assert_eq!(textarea_move_vert(txt, 14.0, false, false, true, &[], 400.0, 11, false), 12);

        let mut agg = RuntimeMsgResult::NoListeners;
        merge_runtime_msg_res(&mut agg, RuntimeMsgResult::Rejected("boom".into()));
        assert!(matches!(agg, RuntimeMsgResult::Rejected(ref s) if s == "boom"));
        merge_runtime_msg_res(&mut agg, RuntimeMsgResult::Deferred);
        assert!(matches!(agg, RuntimeMsgResult::Rejected(ref s) if s == "boom"));
        merge_runtime_msg_res(&mut agg, RuntimeMsgResult::Immediate(json!(7)));
        assert!(matches!(agg, RuntimeMsgResult::Immediate(ref v) if v == &json!(7)));

        let ms = default_media_snapshot();
        assert_eq!(ms.volume, 1.0);
        assert_eq!(ms.playback_rate, 1.0);
        assert!(ms.paused);

        let (play_w, track_l, track_r, right_w, fs_w) = fullscreen_bar_layout(1280, 1.5);
        assert_eq!(play_w, 54);
        assert_eq!(track_l, 54);
        assert!(track_r > track_l + 200);
        assert!(right_w > fs_w && fs_w > 0);

        let wrapped = "aaaa bbbb cccc dddd";
        let (ws, we) = textarea_line_bounds(wrapped, 14.0, false, false, true, &[], 90.0, 0);
        assert_eq!(ws, 0);
        assert!(we < wrapped.len());
        let down_c = textarea_move_vert(wrapped, 14.0, false, false, true, &[], 90.0, 1, false);
        assert!(down_c > we);

        crate::gfx::startup();
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20" viewBox="0 0 40 20"><rect width="40" height="20" fill="#000"/></svg>"##;
        let (img_opt, svg_s) = decode_web_image(svg, "image/svg+xml", 2.0);
        assert_eq!(svg_s, Some(2.0));
        assert_eq!(img_opt.expect("scaled svg").size(), (80, 40));

        assert_eq!(html_escape("<script>&\"'"), "&lt;script&gt;&amp;&quot;&#39;");
        assert!(origin_matches("*", "https://a.example/x"));
        assert!(origin_matches("https://a.example", "https://a.example/path"));
        assert!(!origin_matches("https://b.example", "https://a.example/path"));
    }

    #[test]
    fn pass5_wave3a_click_sandbox_offscreen_and_frames() {
        let doc = html::parse_html(
            r##"<html><body>
            <form id="f">
              <button id="b1"><span id="s1">Go</span></button>
              <button id="bdis" disabled><span id="sdis">No</span></button>
              <label id="lbl" for="cb"><span id="ls">Check</span></label>
              <input id="cb" type="checkbox">
              <label id="lblwrap"><button id="b2"><span id="s2">Inside</span></button></label>
              <input id="imgbtn" type="image" src="go.png" alt="Go">
            </form>
            </body></html>"##,
        );
        let mk_hit = |node: NodeId| layout::HitInfo {
            node,
            link_href: None,
            link_node: None,
            image_src: None,
            cursor: CursorKind::Default,
            box_rect: RectF { x: 0.0, y: 0.0, w: 20.0, h: 20.0 },
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        };
        let b1 = doc.get_element_by_id("b1").unwrap();
        let s1 = doc.get_element_by_id("s1").unwrap();
        assert_eq!(resolve_click_target(&doc, &mk_hit(s1)), (b1, false, false, false, true, false));

        let bdis = doc.get_element_by_id("bdis").unwrap();
        let sdis = doc.get_element_by_id("sdis").unwrap();
        assert_eq!(resolve_click_target(&doc, &mk_hit(sdis)), (bdis, false, false, false, true, false));
        assert!(doc.is_control_disabled(bdis));

        let b2 = doc.get_element_by_id("b2").unwrap();
        let s2 = doc.get_element_by_id("s2").unwrap();
        assert_eq!(resolve_click_target(&doc, &mk_hit(s2)), (b2, false, false, false, true, false));

        let cb = doc.get_element_by_id("cb").unwrap();
        let ls = doc.get_element_by_id("ls").unwrap();
        assert_eq!(resolve_click_target(&doc, &mk_hit(ls)), (cb, false, false, true, false, true));

        let imgbtn = doc.get_element_by_id("imgbtn").unwrap();
        assert_eq!(resolve_click_target(&doc, &mk_hit(imgbtn)), (imgbtn, false, false, false, true, false));
        assert!(!is_text_input_elem(&doc, imgbtn));

        let sb_none = SubFrameSandbox::parse(None);
        assert!(
            !sb_none.enabled
                && sb_none.scripts_allowed()
                && !sb_none.opaque_origin()
                && sb_none.forms_allowed()
                && sb_none.popups_allowed()
                && sb_none.top_nav_allowed()
        );
        let sb_empty = SubFrameSandbox::parse(Some(""));
        assert!(
            sb_empty.enabled
                && !sb_empty.scripts_allowed()
                && sb_empty.opaque_origin()
                && !sb_empty.forms_allowed()
                && !sb_empty.popups_allowed()
                && !sb_empty.top_nav_allowed()
        );
        let sb_part = SubFrameSandbox::parse(Some("allow-scripts allow-forms"));
        assert!(
            sb_part.scripts_allowed()
                && sb_part.forms_allowed()
                && sb_part.opaque_origin()
                && !sb_part.popups_allowed()
                && !sb_part.top_nav_allowed()
        );
        let sb_other = SubFrameSandbox::parse(Some(
            "allow-same-origin allow-popups allow-top-navigation-by-user-activation",
        ));
        assert!(
            !sb_other.opaque_origin()
                && sb_other.popups_allowed()
                && sb_other.top_nav_allowed()
                && !sb_other.scripts_allowed()
                && !sb_other.forms_allowed()
        );

        let tmp_root = std::env::temp_dir().join(format!("madify_w3a_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_off");
        let no_act_dir = tmp_root.join("ext_no_action");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::create_dir_all(&no_act_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"OffTest","version":"1.0","action":{},"background":{"service_worker":"sw.js"},"permissions":["offscreen"]}"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("sw.js"),
            r#"globalThis.gotFromOff = null; globalThis.offPortDisc = false; chrome.runtime.onMessage.addListener((m, s, send) => { if (m && m.fromOff) { globalThis.gotFromOff = m.val; send({ ack: m.val + 1 }); } }); chrome.runtime.onConnect.addListener(p => { if (p.name === 'from_off') { p.onDisconnect.addListener(() => { globalThis.offPortDisc = true; }); } });"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("offscreen.html"),
            r#"<!doctype html><html><body><div id="root">hi</div><script src="offscreen.js"></script></body></html>"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("offscreen.js"),
            r#"globalThis.offReady = document.getElementById('root').textContent; chrome.runtime.onMessage.addListener((m, s, send) => { if (m && m.ping) { send({ pong: m.ping + 1 }); } }); chrome.runtime.onConnect.addListener(p => { if (p.name === 'bg_ch') { p.onMessage.addListener(m => { p.postMessage({ echo: m.v + 1 }); }); } });"#,
        )
        .unwrap();
        std::fs::write(
            no_act_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"NoAction","version":"1.0","background":{"service_worker":"sw.js"}}"#,
        )
        .unwrap();
        std::fs::write(no_act_dir.join("sw.js"), "").unwrap();
        let jar = CookieJar::new(None);
        let ls = OriginStorage::new(None);
        let ext = ExtRuntime::new(tmp_root.clone(), "en", jar.clone());
        let (net_tx, net_rx) = mpsc::channel();
        let env: EnvCore = Rc::new(EngineEnvCore {
            ext,
            jar,
            local_storage: ls,
            indexed_db: open_indexed_db_store(None),
            cache_storage: open_cache_storage_db(None),
            private: false,
            ext_initialized: Cell::new(false),
            known_ext_ids: RefCell::new(HashSet::new()),
            bg_engines: RefCell::new(HashMap::new()),
            bg_modules: RefCell::new(HashMap::new()),
            bg_ws_txs: RefCell::new(HashMap::new()),
            offscreen_engines: RefCell::new(HashMap::new()),
            offscreen_modules: RefCell::new(HashMap::new()),
            offscreen_ws_txs: RefCell::new(HashMap::new()),
            pending_async_replies: RefCell::new(HashMap::new()),
            deferred_ext_msgs: RefCell::new(VecDeque::new()),
            deferred_host_replies: RefCell::new(VecDeque::new()),
            host_rpc_waiters: RefCell::new(HashMap::new()),
            pending_script_evals: RefCell::new(HashMap::new()),
            script_eval_tokens: RefCell::new(HashMap::new()),
            next_script_token: Cell::new(0x4000_0000_0000_0001),
            next_reply_id: Cell::new(1),
            port_owners: RefCell::new(HashMap::new()),
            port_initiators: RefCell::new(HashMap::new()),
            site_instances: RefCell::new(SiteInstanceManager::default()),
            sw_hibernation: RefCell::new(SwHibernationTracker::default()),
            pending_net_events: RefCell::new(VecDeque::new()),
            net_rx: RefCell::new(net_rx),
            net_tx,
            wake_tx: None,
            wake_pending: Arc::new(AtomicBool::new(false)),
        });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(
            &env,
            vec![
                ("ext_off".into(), ext_dir.clone(), true, false),
                ("ext_no_action".into(), no_act_dir.clone(), true, false),
            ],
        );
        assert!(ext_has_bg_action("ext_off"));
        assert!(!ext_has_bg_action("ext_no_action"));
        assert!(!ext_has_bg_action("missing_ext"));

        let mut cmds = Vec::new();
        assert_eq!(
            env.ext
                .handle_rpc_with_reply(
                    "ext_off",
                    "offscreen.createDocument",
                    json!({ "url": "missing.html" }),
                    None,
                    8101,
                    &mut |c| cmds.push(c),
                )
                .unwrap(),
            None
        );
        register_host_rpc_waiters(&env, &JsTarget::Background("ext_off".into()), &cmds);
        assert!(env.host_rpc_waiters.borrow().contains_key(&8101));
        create_offscreen_local(&env, "ext_off".into(), "chrome-extension://ext_off/missing.html".into(), 8101);
        assert!(!env.offscreen_engines.borrow().contains_key("ext_off"));
        assert!(!env.host_rpc_waiters.borrow().contains_key(&8101));
        assert_eq!(
            env.ext.handle_rpc("ext_off", "offscreen.hasDocument", json!({}), &mut |_| {}).unwrap(),
            json!(false)
        );

        create_offscreen_local(&env, "ext_off".into(), "chrome-extension://ext_off/offscreen.html".into(), 0);
        assert!(env.offscreen_engines.borrow().contains_key("ext_off"));
        let ready_txt = with_offscreen(&env, "ext_off", |eng| eng.eval("globalThis.offReady").unwrap().to_str_val()).unwrap();
        assert_eq!(ready_txt, "hi");

        let _ = with_bg(&env, "ext_off", |bg| {
            let _ = bg.eval(
                "globalThis.swReply = 0; chrome.runtime.sendMessage({ ping: 41 }).then(r => { globalThis.swReply = r.pong; });",
            );
        });
        let sw_reply = with_bg(&env, "ext_off", |bg| bg.eval("globalThis.swReply").unwrap().to_str_val()).unwrap();
        assert_eq!(sw_reply, "42");

        let _ = with_bg(&env, "ext_off", |bg| {
            let _ = bg.eval(
                "globalThis.bgPortReply = 0; const p = chrome.runtime.connect({ name: 'bg_ch' }); p.onMessage.addListener(m => { globalThis.bgPortReply = m.echo; }); p.postMessage({ v: 7 });",
            );
        });
        let bg_port_reply = with_bg(&env, "ext_off", |bg| bg.eval("globalThis.bgPortReply").unwrap().to_str_val()).unwrap();
        assert_eq!(bg_port_reply, "8");

        let _ = with_offscreen(&env, "ext_off", |eng| {
            let _ = eng.eval(
                "globalThis.offAck = 0; chrome.runtime.sendMessage({ fromOff: true, val: 9 }).then(r => { globalThis.offAck = r.ack; }); chrome.runtime.connect({ name: 'from_off' });",
            );
        });
        let sw_got = with_bg(&env, "ext_off", |bg| bg.eval("globalThis.gotFromOff").unwrap().to_str_val()).unwrap();
        assert_eq!(sw_got, "9");
        let off_ack = with_offscreen(&env, "ext_off", |eng| eng.eval("globalThis.offAck").unwrap().to_str_val()).unwrap();
        assert_eq!(off_ack, "10");

        close_offscreen_local(&env, "ext_off", 0);
        assert!(!env.offscreen_engines.borrow().contains_key("ext_off"));
        let off_disc = with_bg(&env, "ext_off", |bg| bg.eval("globalThis.offPortDisc").unwrap().to_str_val()).unwrap();
        assert_eq!(off_disc, "true");

        let _ = with_bg(&env, "ext_off", |bg| {
            let _ = bg.eval(
                "globalThis.cancelErr = ''; chrome.tabs.getZoom(77).catch(e => { globalThis.cancelErr = e.message; });",
            );
        });
        let err_rid = *env.host_rpc_waiters.borrow().keys().next().unwrap();
        env.pending_script_evals.borrow_mut().insert(
            err_rid,
            PendingScriptEval {
                tab_id: 77,
                ext_id: "ext_off".into(),
                remaining: 1,
                results: Vec::new(),
                first_err: None,
            },
        );
        env.script_eval_tokens.borrow_mut().insert(99001, (err_rid, 2));
        cancel_pending_script_evals(&env, Some(77), Some(2), None);
        assert!(env.pending_script_evals.borrow().is_empty());
        assert!(env.script_eval_tokens.borrow().is_empty());
        assert!(!env.host_rpc_waiters.borrow().contains_key(&err_rid));
        let cancel_err = with_bg(&env, "ext_off", |bg| bg.eval("globalThis.cancelErr").unwrap().to_str_val()).unwrap();
        assert_eq!(cancel_err, "Target frame closed");

        let _ = with_bg(&env, "ext_off", |bg| {
            let _ = bg.eval(
                "globalThis.cancelRes = ''; chrome.tabs.getZoom(78).then(r => { globalThis.cancelRes = (Array.isArray(r) && r.length === 1 && r[0].frameId === 0) ? r[0].result : 'bad'; });",
            );
        });
        let ok_rid = *env.host_rpc_waiters.borrow().keys().next().unwrap();
        env.pending_script_evals.borrow_mut().insert(
            ok_rid,
            PendingScriptEval {
                tab_id: 78,
                ext_id: "ext_off".into(),
                remaining: 1,
                results: vec![(0, json!("ok"))],
                first_err: None,
            },
        );
        env.script_eval_tokens.borrow_mut().insert(99002, (ok_rid, 3));
        cancel_pending_script_evals(&env, Some(78), None, None);
        assert!(env.pending_script_evals.borrow().is_empty());
        assert!(env.script_eval_tokens.borrow().is_empty());
        let cancel_res = with_bg(&env, "ext_off", |bg| bg.eval("globalThis.cancelRes").unwrap().to_str_val()).unwrap();
        assert_eq!(cancel_res, "ok");

        let _ = with_bg(&env, "ext_off", |bg| {
            let _ = bg.eval(
                "globalThis.defReply = ''; chrome.tabs.getZoom(79).then(r => { globalThis.defReply = String(r); });",
            );
        });
        let def_rid = *env.host_rpc_waiters.borrow().keys().next().unwrap();
        env.deferred_host_replies.borrow_mut().push_back((def_rid, Ok(json!("deferred_ok"))));
        drain_deferred_ext_msgs_global(&env);
        assert!(env.deferred_host_replies.borrow().is_empty());
        let def_reply = with_bg(&env, "ext_off", |bg| bg.eval("globalThis.defReply").unwrap().to_str_val()).unwrap();
        assert_eq!(def_reply, "deferred_ok");

        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    fn make_test_env(tmp_root: &Path) -> EnvCore {
        let jar = CookieJar::new(None);
        let ls = OriginStorage::new(None);
        let ext = ExtRuntime::new(tmp_root.to_path_buf(), "en", jar.clone());
        let (net_tx, net_rx) = mpsc::channel();
        Rc::new(EngineEnvCore {
            ext,
            jar,
            local_storage: ls,
            indexed_db: open_indexed_db_store(None),
            cache_storage: open_cache_storage_db(None),
            private: false,
            ext_initialized: Cell::new(false),
            known_ext_ids: RefCell::new(HashSet::new()),
            bg_engines: RefCell::new(HashMap::new()),
            bg_modules: RefCell::new(HashMap::new()),
            bg_ws_txs: RefCell::new(HashMap::new()),
            offscreen_engines: RefCell::new(HashMap::new()),
            offscreen_modules: RefCell::new(HashMap::new()),
            offscreen_ws_txs: RefCell::new(HashMap::new()),
            pending_async_replies: RefCell::new(HashMap::new()),
            deferred_ext_msgs: RefCell::new(VecDeque::new()),
            deferred_host_replies: RefCell::new(VecDeque::new()),
            host_rpc_waiters: RefCell::new(HashMap::new()),
            pending_script_evals: RefCell::new(HashMap::new()),
            script_eval_tokens: RefCell::new(HashMap::new()),
            next_script_token: Cell::new(0x4000_0000_0000_0001),
            next_reply_id: Cell::new(1),
            port_owners: RefCell::new(HashMap::new()),
            port_initiators: RefCell::new(HashMap::new()),
            site_instances: RefCell::new(SiteInstanceManager::default()),
            sw_hibernation: RefCell::new(SwHibernationTracker::default()),
            pending_net_events: RefCell::new(VecDeque::new()),
            net_rx: RefCell::new(net_rx),
            net_tx,
            wake_tx: None,
            wake_pending: Arc::new(AtomicBool::new(false)),
        })
    }

    fn make_test_page(
        env: &EnvCore,
        tab_id: u64,
        hwnd_raw: isize,
        url: &str,
        html_src: &str,
    ) -> Rc<RefCell<PageState>> {
        let jar = env.jar.clone();
        let local_storage = env.local_storage.clone();
        let session_storage = OriginStorage::new(None);
        let layout_bridge = Rc::new(RefCell::new(LayoutBridge::default()));
        let media_states = Rc::new(RefCell::new(HashMap::new()));
        let doc = Rc::new(RefCell::new(html::parse_html(html_src)));
        let ext_id = caller_ext_from_url(url);
        let ext_opt = ext_id.as_ref().map(|_| env.ext.clone());
        let mut js = JsEngine::new_with_session(
            Some(doc.clone()),
            url,
            ext_opt,
            ext_id,
            Some(local_storage.clone()),
            Some(session_storage.clone()),
            false,
        );
        if !env.private {
            js.set_indexed_db(env.indexed_db.clone());
            js.set_cache_storage(env.cache_storage.clone());
        }
        configure_js(
            &mut js,
            jar.clone(),
            local_storage.clone(),
            Some(layout_bridge.clone()),
            Some(media_states.clone()),
            false,
            Some(PAGE_JS_EXEC_BUDGET_MS),
        );
        js.set_shared_mutation_pump(true);
        js.set_caller_tab_id(Some(tab_id));
        let page = Rc::new(RefCell::new(PageState {
            tab_id,
            hwnd_key: hwnd_raw,
            env: env.clone(),
            burn: false,
            private: false,
            tab_visible: true,
            paper_rgb: 0x00ff_ffff,
            dpi: 96,
            frame_dirty: false,
            jar,
            local_storage,
            session_storage,
            layout_bridge,
            sync_layout_snap: Rc::new(RefCell::new(SyncLayoutSnap::new(false, 800.0, 600.0, 1.0))),
            sync_fonts: Rc::new(RefCell::new(FontCache::default())),
            media_states,
            media_nodes: HashSet::new(),
            media_snaps: HashMap::new(),
            media_meta_emitted: HashSet::new(),
            pending_media_ops: Vec::new(),
            media_fetch_retried: HashSet::new(),
            select_defaults: HashMap::new(),
            autoplay_started: HashSet::new(),
            last_audio_playing: false,
            tab_muted: false,
            pip_node: None,
            fullscreen_node: None,
            box_scrolls: HashMap::new(),
            ws_txs: HashMap::new(),
            doc,
            raw_html: html_src.to_string(),
            sheets: Vec::new(),
            sheets_version: 0,
            compiled_style_index: None,
            style_index_key: (0, false, 0, 0),
            prev_match_state: dom::MatchState::default(),
            layout_cache: layout::LayoutCache::new(),
            img_version: 0,
            last_layout_key: (0, 0, 0, None, 0, 0),
            relayout_count: 0,
            loaded_css: HashMap::new(),
            inline_sheet_cache: HashMap::new(),
            last_style_sig: 0,
            layout: None,
            total_w: 0.0,
            total_h: 0.0,
            images: HashMap::new(),
            image_order: VecDeque::new(),
            svg_scales: HashMap::new(),
            requested_images: HashSet::new(),
            requested_css: HashSet::new(),
            favicon_queue: VecDeque::new(),
            seen_scripts: HashSet::new(),
            last_title: String::new(),
            in_observer_flush: false,
            csp: CspPolicySet::default(),
            ext_style_nodes: HashSet::new(),
            js,
            ext_worlds: HashMap::new(),
            ready_state: "complete",
            subframes: HashMap::new(),
            next_frame_id: 1,
            requested_iframes: HashMap::new(),
            focused_subframe: None,
            focused_subframe_sel_all: false,
            requested_fonts: HashSet::new(),
            modules: ModuleGraph::default(),
            pending_scripts: VecDeque::new(),
            waiting_script: None,
            defer_scripts: Vec::new(),
            base_url_override: None,
            last_dom_ver: 0,
            doc_seq: 1,
            pending_nav: None,
            pending_nav_is_post: false,
            subresource_cache_mode: CacheMode::Default,
            pending_replace: false,
            pending_hist_idx: None,
            pending_transition: "link",
            ready_dispatched: true,
            pending_hash: None,
            opened_by_script: false,
            meta_refresh: None,
            history: vec![(url.to_string(), 1)],
            hist_idx: 0,
            url: url.to_string(),
            nav_seq: 1,
            scroll_x: 0.0,
            scroll_y: 0.0,
            sb_drag: false,
            sb_drag_off: 0.0,
            zoom: 1.0,
            dark: false,
            vw: 800,
            vh: 600,
            hovered: None,
            focused: None,
            focused_caret: 0,
            focused_sel: None,
            focused_initial_val: String::new(),
            active: None,
            mouse_down_node: None,
            mouse_down_pos: (0.0, 0.0),
            cursor: CursorKind::Default,
            drag_start: None,
            selection: None,
            last_mouse: (0, 0),
            find_open: false,
            find_focused: false,
            find_sel_all: false,
            find_query: String::new(),
            find_matches: Vec::new(),
            find_idx: 0,
            ime_preedit: String::new(),
            ime_composing: false,
            quick_on: false,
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
            pending_context_menu: None,
            pending_select_menu: None,
            measure_deadlines: Vec::new(),
            published_blobs: Vec::new(),
            last_bg_tick: None,
            suspended: false,
        }));
        page.borrow().install_sync_layout_hook();
        page
    }

    #[test]
    fn pass7_utf8_byte_slices_do_not_panic_on_non_ascii() {
        crate::gfx::startup();
        assert_eq!(parse_hex_color_ref("#あい"), COLORREF(0));
        assert_eq!(parse_hex_color_ref("あい"), COLORREF(0));
        assert_eq!(parse_hex_color_ref("#123456"), COLORREF(0x0056_3412));

        assert!(decode_data_url("日本語.mp4").is_none());
        assert!(decode_data_url("/trang-chủ/123").is_none());
        assert_eq!(
            decode_data_url("DATA:text/plain;base64,SGk="),
            Some((b"Hi".to_vec(), "text/plain".to_string()))
        );

        let tmp_root = std::env::temp_dir().join(format!("madify_p7_utf8_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&tmp_root).unwrap();
        let env = make_test_env(&tmp_root);
        let page = make_test_page(
            &env,
            701,
            701,
            "/trang-chủ/123",
            r##"<html><body><iframe id="f1" src="/trang-chủ/123"></iframe><iframe id="f2" src="JAVASCRIPT:void(0)"></iframe><video id="v"></video></body></html>"##,
        );
        {
            let mut st = page.borrow_mut();
            let seq = st.doc_seq;
            st.sync_iframes(seq);
            assert!(st.subframes.is_empty());

            let abu_resolved = ParsedUrl::parse("https://abü.com")
                .and_then(|b| b.resolve("https://abü.com"))
                .map(|u| u.raw)
                .unwrap_or_else(|| "https://abü.com".to_string());
            let f1 = st.doc.borrow().get_element_by_id("f1").unwrap();
            st.url = abu_resolved;
            st.doc.borrow_mut().set_attr(f1, "src", "https://abü.com");
            let seq = st.doc_seq;
            st.sync_iframes(seq);
            assert!(st.subframes.is_empty());

            let v_nid = st.doc.borrow().get_element_by_id("v").unwrap();
            st.url.clear();
            st.start_or_toggle_media(v_nid, Some("日本語.mp4"), false, false);
            assert!(st.media_states.borrow().get(&v_nid).is_some_and(|s| s.paused));

            st.url = "/trang-chủ/123#a".to_string();
            st.doc_seq = 1;
            st.navigate_opt("/trang-chủ/123#b", false, false);
            assert_eq!(st.url, "/trang-chủ/123#b");

            st.url = "https://abü.com#a".to_string();
            st.navigate_opt("https://abü.com#b", false, false);
            assert_eq!(st.url, "https://abü.com#b");

            st.navigate_opt("JaVaScRiPt:globalThis.p7JsNav=42", false, false);
            assert_eq!(st.js.eval("globalThis.p7JsNav").unwrap().to_str_val(), "42");
        }
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn pass7_init_subframe_inplace_nav_cancels_evals_waiters_and_ports() {
        let tmp_root = std::env::temp_dir().join(format!("madify_p7_sf_nav_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_sf_nav");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"SfNav","version":"1.0","background":{"service_worker":"sw.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("sw.js"),
            r#"
            globalThis.sfPortDisc = false;
            globalThis.sfNavCancelErr = '';
            chrome.runtime.onConnect.addListener(p => {
                if (p.name === 'sf_nav_port') {
                    p.onDisconnect.addListener(() => { globalThis.sfPortDisc = true; });
                }
            });
            chrome.runtime.onMessage.addListener((m, s, send) => {
                if (m && m.hold) {
                    globalThis.heldSend = send;
                    return true;
                }
            });
            "#,
        )
        .unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(&env, vec![("ext_sf_nav".into(), ext_dir.clone(), true, false)]);

        let tab_id = 801;
        let hwnd_raw = 801isize;
        let page = make_test_page(
            &env,
            tab_id,
            hwnd_raw,
            "https://parent.test/",
            r##"<html><body><iframe id="f1"></iframe><iframe id="f2"></iframe></body></html>"##,
        );
        PAGES.with(|m| { m.borrow_mut().insert(hwnd_raw, page.clone()); });
        PAGE_META.with(|m| { m.borrow_mut().insert(hwnd_raw, (tab_id, None)); });

        let (f1, f2, f1_fid, f2_fid) = {
            let mut st = page.borrow_mut();
            let f1 = st.doc.borrow().get_element_by_id("f1").unwrap();
            let f2 = st.doc.borrow().get_element_by_id("f2").unwrap();
            st.init_subframe(f1, "https://child.test/a".into(), "<p>a</p>".into());
            st.init_subframe(f2, "https://child.test/b".into(), "<p>b</p>".into());
            let f1_fid = st.subframes[&f1].frame_id;
            let f2_fid = st.subframes[&f2].frame_id;
            {
                let w = st.get_or_create_subframe_ext_world(f1, "ext_sf_nav", "ISOLATED").unwrap();
                w.eval("chrome.runtime.connect({ name: 'sf_nav_port' }); chrome.runtime.sendMessage({ hold: true });").unwrap();
            }
            st.flush_subframe_messages(f1);
            (f1, f2, f1_fid, f2_fid)
        };

        let f1_port_id = {
            let po = env.port_owners.borrow();
            let sf1_wk = format!("__SF__:{f1_fid}:ISOLATED");
            *po.iter()
                .find(|(_, ((eid, wk), tid, _))| eid == "ext_sf_nav" && wk == &sf1_wk && *tid == Some(tab_id))
                .expect("subframe port owner registered")
                .0
        };
        let keep_port_id = f1_port_id + 9000;
        env.port_owners.borrow_mut().insert(
            keep_port_id,
            (("ext_sf_nav".into(), format!("__SF__:{f2_fid}:ISOLATED")), Some(tab_id), false),
        );
        assert!(!env.pending_async_replies.borrow().is_empty());

        let _ = with_bg(&env, "ext_sf_nav", |bg| {
            let _ = bg.eval(
                "chrome.tabs.getZoom(801).catch(e => { globalThis.sfNavCancelErr = e.message; });",
            );
        });
        let err_rid = *env
            .host_rpc_waiters
            .borrow()
            .iter()
            .find(|(_, t)| matches!(t, JsTarget::Background(e) if e == "ext_sf_nav"))
            .expect("bg waiter")
            .0;
        env.pending_script_evals.borrow_mut().insert(
            err_rid,
            PendingScriptEval {
                tab_id,
                ext_id: "ext_sf_nav".into(),
                remaining: 1,
                results: Vec::new(),
                first_err: None,
            },
        );
        env.script_eval_tokens.borrow_mut().insert(99101, (err_rid, f1_fid));

        let keep_eval_rid = err_rid + 500;
        env.pending_script_evals.borrow_mut().insert(
            keep_eval_rid,
            PendingScriptEval {
                tab_id,
                ext_id: "ext_sf_nav".into(),
                remaining: 1,
                results: Vec::new(),
                first_err: None,
            },
        );
        env.script_eval_tokens.borrow_mut().insert(99102, (keep_eval_rid, f2_fid));

        {
            let mut w = env.host_rpc_waiters.borrow_mut();
            w.insert(5001, JsTarget::SubFrame(tab_id, f1));
            w.insert(5002, JsTarget::SubFrameWorld(tab_id, f1, ("ext_sf_nav".into(), "ISOLATED".into())));
            w.insert(5003, JsTarget::SubFrame(tab_id, f2));
            w.insert(5004, JsTarget::Page(tab_id));
        }

        {
            let mut st = page.borrow_mut();
            st.init_subframe(f1, "https://child.test/a2".into(), "<p>a2</p>".into());
            assert_eq!(st.subframes[&f1].frame_id, f1_fid);
            assert_eq!(st.subframes[&f1].url, "https://child.test/a2");
        }

        assert!(!env.pending_script_evals.borrow().contains_key(&err_rid));
        assert!(!env.script_eval_tokens.borrow().contains_key(&99101));
        assert!(env.pending_script_evals.borrow().contains_key(&keep_eval_rid));
        assert!(env.script_eval_tokens.borrow().contains_key(&99102));

        let cancel_err = with_bg(&env, "ext_sf_nav", |bg| {
            bg.eval("globalThis.sfNavCancelErr").unwrap().to_str_val()
        })
        .unwrap();
        assert_eq!(cancel_err, "Target frame closed");

        {
            let w = env.host_rpc_waiters.borrow();
            assert!(!w.contains_key(&5001));
            assert!(!w.contains_key(&5002));
            assert!(w.contains_key(&5003));
            assert!(w.contains_key(&5004));
        }

        {
            let po = env.port_owners.borrow();
            assert!(!po.contains_key(&f1_port_id));
            assert!(po.contains_key(&keep_port_id));
        }
        assert!(env.pending_async_replies.borrow().is_empty());

        let sf_port_disc = with_bg(&env, "ext_sf_nav", |bg| {
            bg.eval("globalThis.sfPortDisc").unwrap().to_str_val()
        })
        .unwrap();
        assert_eq!(sf_port_disc, "true");

        {
            let mut st = page.borrow_mut();
            st.doc.borrow_mut().remove_node(f2);
            let seq = st.doc_seq;
            st.sync_iframes(seq);
            assert!(!st.subframes.contains_key(&f2));
        }
        assert!(!env.pending_script_evals.borrow().contains_key(&keep_eval_rid));
        assert!(!env.script_eval_tokens.borrow().contains_key(&99102));
        assert!(!env.host_rpc_waiters.borrow().contains_key(&5003));
        assert!(env.host_rpc_waiters.borrow().contains_key(&5004));
        assert!(!env.port_owners.borrow().contains_key(&keep_port_id));

        PAGES.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        PAGE_META.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn pass7_subframe_port_message_and_disconnect_live_and_deferred() {
        let tmp_root = std::env::temp_dir().join(format!("madify_p7_sf_port_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_sf_port");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"SfPort","version":"1.0","background":{"service_worker":"sw.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("sw.js"),
            r#"
            globalThis.bgPorts = {};
            globalThis.bgFollowups = {};
            chrome.runtime.onConnect.addListener(p => {
                globalThis.bgPorts[p.name] = p;
                p.onMessage.addListener(m => {
                    if (m && typeof m.followup !== 'undefined') {
                        globalThis.bgFollowups[p.name] = m.followup;
                    }
                });
            });
            "#,
        )
        .unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(&env, vec![("ext_sf_port".into(), ext_dir.clone(), true, false)]);

        let tab_id = 802;
        let hwnd_raw = 802isize;
        let page = make_test_page(
            &env,
            tab_id,
            hwnd_raw,
            "https://host.test/",
            r##"<html><body><iframe id="f_live" src="chrome-extension://ext_sf_port/frame.html"></iframe><iframe id="f_def" src="chrome-extension://ext_sf_port/frame2.html"></iframe></body></html>"##,
        );
        PAGES.with(|m| { m.borrow_mut().insert(hwnd_raw, page.clone()); });
        PAGE_META.with(|m| { m.borrow_mut().insert(hwnd_raw, (tab_id, None)); });

        let (f_live, f_def) = {
            let mut st = page.borrow_mut();
            let f_live = st.doc.borrow().get_element_by_id("f_live").unwrap();
            let f_def = st.doc.borrow().get_element_by_id("f_def").unwrap();

            let live_url = "chrome-extension://ext_sf_port/frame.html".to_string();
            st.requested_iframes.insert(f_live, live_url.clone());
            st.init_subframe(
                f_live,
                live_url,
                "<html><body><p>live</p></body></html>".into(),
            );
            st.subframes
                .get_mut(&f_live)
                .unwrap()
                .js
                .eval(
                    r#"
                    globalThis.pageMsg = '';
                    globalThis.pageDisc = false;
                    const lp = chrome.runtime.connect({ name: 'live_page' });
                    lp.onMessage.addListener(m => {
                        globalThis.pageMsg = String(m.v);
                        lp.postMessage({ followup: m.v + 1 });
                    });
                    lp.onDisconnect.addListener(() => { globalThis.pageDisc = true; });
                    "#,
                )
                .unwrap();
            {
                let w = st
                    .get_or_create_subframe_ext_world(f_live, "ext_sf_port", "ISOLATED")
                    .unwrap();
                w.eval(
                    r#"
                    globalThis.wkMsg = '';
                    globalThis.wkDisc = false;
                    const lw = chrome.runtime.connect({ name: 'live_wk' });
                    lw.onMessage.addListener(m => {
                        globalThis.wkMsg = String(m.v);
                        lw.postMessage({ followup: m.v + 10 });
                    });
                    lw.onDisconnect.addListener(() => { globalThis.wkDisc = true; });
                    "#,
                )
                .unwrap();
            }
            st.flush_subframe_messages(f_live);

            let def_url = "chrome-extension://ext_sf_port/frame2.html".to_string();
            st.requested_iframes.insert(f_def, def_url.clone());
            st.init_subframe(
                f_def,
                def_url,
                "<html><body><p>def</p></body></html>".into(),
            );
            st.subframes
                .get_mut(&f_def)
                .unwrap()
                .js
                .eval(
                    r#"
                    globalThis.defPageMsg = '';
                    globalThis.defPageDisc = false;
                    const dp = chrome.runtime.connect({ name: 'def_page' });
                    dp.onMessage.addListener(m => {
                        globalThis.defPageMsg = String(m.v);
                        dp.postMessage({ followup: m.v + 1 });
                    });
                    dp.onDisconnect.addListener(() => { globalThis.defPageDisc = true; });
                    "#,
                )
                .unwrap();
            {
                let w = st
                    .get_or_create_subframe_ext_world(f_def, "ext_sf_port", "ISOLATED")
                    .unwrap();
                w.eval(
                    r#"
                    globalThis.defWkMsg = '';
                    globalThis.defWkDisc = false;
                    const dw = chrome.runtime.connect({ name: 'def_wk' });
                    dw.onMessage.addListener(m => {
                        globalThis.defWkMsg = String(m.v);
                        dw.postMessage({ followup: m.v + 10 });
                    });
                    dw.onDisconnect.addListener(() => { globalThis.defWkDisc = true; });
                    "#,
                )
                .unwrap();
            }
            st.flush_subframe_messages(f_def);

            (f_live, f_def)
        };

        let _ = with_bg(&env, "ext_sf_port", |bg| {
            let _ = bg.eval(
                "globalThis.bgPorts['live_page'].postMessage({ v: 101 }); globalThis.bgPorts['live_wk'].postMessage({ v: 202 });",
            );
        });
        {
            let mut st = page.borrow_mut();
            let sf = st.subframes.get_mut(&f_live).unwrap();
            assert_eq!(sf.js.eval("globalThis.pageMsg").unwrap().to_str_val(), "101");
            let w = sf
                .ext_worlds
                .get_mut(&("ext_sf_port".to_string(), "ISOLATED".to_string()))
                .unwrap();
            assert_eq!(w.eval("globalThis.wkMsg").unwrap().to_str_val(), "202");
        }
        let live_followups = with_bg(&env, "ext_sf_port", |bg| {
            bg.eval("globalThis.bgFollowups['live_page'] + ':' + globalThis.bgFollowups['live_wk']")
                .unwrap()
                .to_str_val()
        })
        .unwrap();
        assert_eq!(live_followups, "102:212");

        let _ = with_bg(&env, "ext_sf_port", |bg| {
            let _ = bg.eval(
                "globalThis.bgPorts['live_page'].disconnect(); globalThis.bgPorts['live_wk'].disconnect();",
            );
        });
        {
            let mut st = page.borrow_mut();
            let sf = st.subframes.get_mut(&f_live).unwrap();
            assert_eq!(sf.js.eval("globalThis.pageDisc").unwrap().to_str_val(), "true");
            let w = sf
                .ext_worlds
                .get_mut(&("ext_sf_port".to_string(), "ISOLATED".to_string()))
                .unwrap();
            assert_eq!(w.eval("globalThis.wkDisc").unwrap().to_str_val(), "true");
        }

        {
            let mut guard = page.borrow_mut();
            let st = &mut *guard;
            let _ = with_bg(&env, "ext_sf_port", |bg| {
                let _ = bg.eval(
                    "globalThis.bgPorts['def_page'].postMessage({ v: 303 }); globalThis.bgPorts['def_wk'].postMessage({ v: 404 });",
                );
            });
            assert!(!env.deferred_ext_msgs.borrow().is_empty());
            let (delivered, touched_sfs) = drain_deferred_ext_msgs_for_tab(
                &env,
                st.tab_id,
                &mut st.js,
                &mut st.ext_worlds,
                &mut st.subframes,
            );
            assert!(delivered);
            assert!(touched_sfs.contains(&f_def));
            for sf_nid in touched_sfs {
                st.flush_subframe_messages(sf_nid);
            }
            {
                let sf = st.subframes.get_mut(&f_def).unwrap();
                assert_eq!(sf.js.eval("globalThis.defPageMsg").unwrap().to_str_val(), "303");
                let w = sf
                    .ext_worlds
                    .get_mut(&("ext_sf_port".to_string(), "ISOLATED".to_string()))
                    .unwrap();
                assert_eq!(w.eval("globalThis.defWkMsg").unwrap().to_str_val(), "404");
            }

            let _ = with_bg(&env, "ext_sf_port", |bg| {
                let _ = bg.eval(
                    "globalThis.bgPorts['def_page'].disconnect(); globalThis.bgPorts['def_wk'].disconnect();",
                );
            });
            assert!(!env.deferred_ext_msgs.borrow().is_empty());
            let (delivered_disc, touched_disc) = drain_deferred_ext_msgs_for_tab(
                &env,
                st.tab_id,
                &mut st.js,
                &mut st.ext_worlds,
                &mut st.subframes,
            );
            assert!(delivered_disc);
            assert!(touched_disc.contains(&f_def));
            for sf_nid in touched_disc {
                st.flush_subframe_messages(sf_nid);
            }
            let sf = st.subframes.get_mut(&f_def).unwrap();
            assert_eq!(sf.js.eval("globalThis.defPageDisc").unwrap().to_str_val(), "true");
            let w = sf
                .ext_worlds
                .get_mut(&("ext_sf_port".to_string(), "ISOLATED".to_string()))
                .unwrap();
            assert_eq!(w.eval("globalThis.defWkDisc").unwrap().to_str_val(), "true");
        }

        let def_followups = with_bg(&env, "ext_sf_port", |bg| {
            bg.eval("globalThis.bgFollowups['def_page'] + ':' + globalThis.bgFollowups['def_wk']")
                .unwrap()
                .to_str_val()
        })
        .unwrap();
        assert_eq!(def_followups, "304:414");
        assert!(env.deferred_ext_msgs.borrow().is_empty());
        assert!(env.port_owners.borrow().is_empty());

        PAGES.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        PAGE_META.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn pass8_refcell_no_borrow_mut_panic_on_sync_subframe_and_chained_send() {
        let tmp_root = std::env::temp_dir().join(format!("madify_p8_rc_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_p8_rc");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"P8Rc","version":"1.0","background":{"service_worker":"sw.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("sw.js"),
            r#"
            globalThis.chainStep1 = '';
            globalThis.chainStep2 = '';
            globalThis.sfFollowup = '';
            chrome.runtime.onMessage.addListener((m, s, send) => {
                if (m && m.syncSf) {
                    send({ reply: 'bg_sync_' + m.syncSf });
                } else if (m && m.sfFollowup) {
                    globalThis.sfFollowup = m.sfFollowup;
                    send({ ack: true });
                }
            });
            "#,
        )
        .unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(&env, vec![("ext_p8_rc".into(), ext_dir, true, false)]);

        let tab_id = 811;
        let hwnd_raw = 811isize;
        let page = make_test_page(
            &env,
            tab_id,
            hwnd_raw,
            "https://host.test/",
            r##"<html><body><iframe id="f1"></iframe></body></html>"##,
        );
        PAGES.with(|m| { m.borrow_mut().insert(hwnd_raw, page.clone()); });
        PAGE_META.with(|m| { m.borrow_mut().insert(hwnd_raw, (tab_id, None)); });

        let f1 = {
            let mut st = page.borrow_mut();
            let f1 = st.doc.borrow().get_element_by_id("f1").unwrap();
            let sf_url = "https://child.test/a".to_string();
            st.doc.borrow_mut().set_attr(f1, "src", &sf_url);
            st.requested_iframes.insert(f1, sf_url.clone());
            st.init_subframe(f1, sf_url, "<p>a</p>".into());
            {
                let mw = st.get_or_create_ext_world("ext_p8_rc", "ISOLATED");
                mw.eval(
                    r#"
                    chrome.runtime.onMessage.addListener((m, s, send) => {
                        if (m && m.step === 1) send({ out: 'main_1' });
                        else if (m && m.step === 2) send({ out: 'main_2' });
                        else if (m && m.fromSfTabSend) send({ out: 'main_got_sf' });
                    });
                    "#,
                )
                .unwrap();
            }
            {
                let sw = st.get_or_create_subframe_ext_world(f1, "ext_p8_rc", "ISOLATED").unwrap();
                sw.eval(
                    r#"
                    globalThis.sfSyncReply = '';
                    chrome.runtime.sendMessage({ syncSf: 7 }).then(r => {
                        globalThis.sfSyncReply = r.reply;
                    });
                    "#,
                )
                .unwrap();
            }
            st.flush_subframe_messages(f1);
            st.flush_js_all();
            let sw = st
                .subframes
                .get_mut(&f1)
                .unwrap()
                .ext_worlds
                .get_mut(&("ext_p8_rc".to_string(), "ISOLATED".to_string()))
                .unwrap();
            assert_eq!(sw.eval("globalThis.sfSyncReply").unwrap().to_str_val(), "bg_sync_7");
            f1
        };

        let _ = with_bg(&env, "ext_p8_rc", |bg| {
            let _ = bg.eval(
                r#"
                chrome.tabs.sendMessage(811, { step: 1 }).then(r1 => {
                    globalThis.chainStep1 = r1.out;
                    return chrome.tabs.sendMessage(811, { step: 2 });
                }).then(r2 => {
                    globalThis.chainStep2 = r2.out;
                });
                "#,
            );
        });
        let chain_res = with_bg(&env, "ext_p8_rc", |bg| {
            bg.eval("globalThis.chainStep1 + '|' + globalThis.chainStep2")
                .unwrap()
                .to_str_val()
        })
        .unwrap();
        assert_eq!(chain_res, "main_1|main_2");

        {
            let mut st = page.borrow_mut();
            {
                let sw = st.get_or_create_subframe_ext_world(f1, "ext_p8_rc", "ISOLATED").unwrap();
                sw.eval(
                    r#"
                    globalThis.sfTabReply = '';
                    chrome.tabs.sendMessage(811, { fromSfTabSend: true }).then(r => {
                        globalThis.sfTabReply = r.out;
                        return chrome.runtime.sendMessage({ sfFollowup: 'chained_ok' });
                    });
                    "#,
                )
                .unwrap();
            }
            st.flush_subframe_messages(f1);
            st.flush_js_all();
            let sw = st
                .subframes
                .get_mut(&f1)
                .unwrap()
                .ext_worlds
                .get_mut(&("ext_p8_rc".to_string(), "ISOLATED".to_string()))
                .unwrap();
            assert_eq!(sw.eval("globalThis.sfTabReply").unwrap().to_str_val(), "main_got_sf");
        }
        let sf_followup = with_bg(&env, "ext_p8_rc", |bg| {
            bg.eval("globalThis.sfFollowup").unwrap().to_str_val()
        })
        .unwrap();
        assert_eq!(sf_followup, "chained_ok");
        assert!(env.pending_async_replies.borrow().is_empty());

        PAGES.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        PAGE_META.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn pass8_eval_ext_js_async_frames_subframe_nav_cancels_cleanly() {
        crate::gfx::startup();
        let tmp_root = std::env::temp_dir().join(format!("madify_p8_ev_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_p8_ev");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"P8Ev","version":"1.0","background":{"service_worker":"sw.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("sw.js"),
            "globalThis.evErr = ''; globalThis.evPartial = '';",
        )
        .unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(&env, vec![("ext_p8_ev".into(), ext_dir, true, false)]);

        let tab_id = 812;
        let hwnd_raw = 812isize;
        let page = make_test_page(
            &env,
            tab_id,
            hwnd_raw,
            "https://host.test/",
            r##"<html><body><iframe id="f1"></iframe><iframe id="f2"></iframe></body></html>"##,
        );
        PAGES.with(|m| { m.borrow_mut().insert(hwnd_raw, page.clone()); });
        PAGE_META.with(|m| { m.borrow_mut().insert(hwnd_raw, (tab_id, None)); });

        let (f1, fid1, fid2) = {
            let mut st = page.borrow_mut();
            let f1 = st.doc.borrow().get_element_by_id("f1").unwrap();
            let f2 = st.doc.borrow().get_element_by_id("f2").unwrap();
            let u1 = "https://child.test/nav1".to_string();
            let u2 = "https://child.test/nav2".to_string();
            st.doc.borrow_mut().set_attr(f1, "src", &u1);
            st.doc.borrow_mut().set_attr(f2, "src", &u2);
            st.requested_iframes.insert(f1, u1.clone());
            st.requested_iframes.insert(f2, u2.clone());
            st.init_subframe(f1, u1, "<p>1</p>".into());
            st.init_subframe(f2, u2, "<p>2</p>".into());
            (f1, st.subframes[&f1].frame_id, st.subframes[&f2].frame_id)
        };

        let _ = with_bg(&env, "ext_p8_ev", |bg| {
            let _ = bg.eval("chrome.tabs.getZoom(812).catch(e => { globalThis.evErr = e.message; });");
        });
        let rid1 = *env
            .host_rpc_waiters
            .borrow()
            .iter()
            .find(|(_, t)| matches!(t, JsTarget::Background(e) if e == "ext_p8_ev"))
            .expect("bg waiter 1")
            .0;
        eval_ext_js_async_frames_local(
            &page,
            "ext_p8_ev",
            "(function(){ location.href = 'about:blank'; return new Promise(() => {}); })()",
            "ISOLATED",
            rid1,
            false,
            Some(vec![fid1]),
        );
        assert!(env.pending_script_evals.borrow().is_empty());
        assert!(env.script_eval_tokens.borrow().is_empty());
        assert_eq!(page.borrow().subframes[&f1].url, "about:blank");
        let ev_err = with_bg(&env, "ext_p8_ev", |bg| bg.eval("globalThis.evErr").unwrap().to_str_val()).unwrap();
        assert_eq!(ev_err, "Target frame closed");

        let _ = with_bg(&env, "ext_p8_ev", |bg| {
            let _ = bg.eval(
                "chrome.tabs.getZoom(812).then(r => { globalThis.evPartial = JSON.stringify(r); });",
            );
        });
        let rid2 = *env
            .host_rpc_waiters
            .borrow()
            .iter()
            .find(|(_, t)| matches!(t, JsTarget::Background(e) if e == "ext_p8_ev"))
            .expect("bg waiter 2")
            .0;
        eval_ext_js_async_frames_local(
            &page,
            "ext_p8_ev",
            "(function(){ if (location.href.indexOf('child.test') >= 0) { location.href = 'about:blank'; return new Promise(() => {}); } return 'main_ok'; })()",
            "ISOLATED",
            rid2,
            false,
            Some(vec![0, fid2]),
        );
        assert!(env.pending_script_evals.borrow().is_empty());
        assert!(env.script_eval_tokens.borrow().is_empty());
        let ev_partial = with_bg(&env, "ext_p8_ev", |bg| {
            bg.eval("globalThis.evPartial").unwrap().to_str_val()
        })
        .unwrap();
        assert_eq!(ev_partial, r#"[{"frameId":0,"result":"main_ok"}]"#);

        PAGES.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        PAGE_META.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn pass8_cleanup_defers_port_disconnect_for_busy_ext_page() {
        let tmp_root = std::env::temp_dir().join(format!("madify_p8_disc_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_p8_disc");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"P8Disc","version":"1.0","permissions":["offscreen"],"background":{"service_worker":"sw.js"}}"#,
        )
        .unwrap();
        std::fs::write(ext_dir.join("sw.js"), "globalThis.swReady = true;").unwrap();
        std::fs::write(
            ext_dir.join("offscreen.html"),
            "<html><body><script>chrome.runtime.connect({ name: 'off_port' });</script></body></html>",
        )
        .unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(&env, vec![("ext_p8_disc".into(), ext_dir, true, false)]);

        let ext_page = make_test_page(
            &env,
            813,
            813,
            "chrome-extension://ext_p8_disc/panel.html",
            "<html><body><p>panel</p></body></html>",
        );
        let tab_a = make_test_page(
            &env,
            814,
            814,
            "https://a.test/",
            r##"<html><body><iframe id="f1"></iframe></body></html>"##,
        );
        let tab_b = make_test_page(&env, 815, 815, "https://b.test/", "<html><body><p>b</p></body></html>");
        PAGES.with(|m| {
            let mut map = m.borrow_mut();
            map.insert(813, ext_page.clone());
            map.insert(814, tab_a.clone());
            map.insert(815, tab_b.clone());
        });
        PAGE_META.with(|m| {
            let mut map = m.borrow_mut();
            map.insert(813, (813, Some("ext_p8_disc".into())));
            map.insert(814, (814, None));
            map.insert(815, (815, None));
        });

        ext_page
            .borrow_mut()
            .js
            .eval(
                r#"
                globalThis.discPorts = [];
                chrome.runtime.onConnect.addListener(p => {
                    p.onDisconnect.addListener(() => { globalThis.discPorts.push(p.name); });
                });
                "#,
            )
            .unwrap();

        let f1 = {
            let mut st = tab_a.borrow_mut();
            let f1 = st.doc.borrow().get_element_by_id("f1").unwrap();
            st.init_subframe(f1, "https://a.test/sub1".into(), "<p>1</p>".into());
            {
                let w = st.get_or_create_subframe_ext_world(f1, "ext_p8_disc", "ISOLATED").unwrap();
                w.eval("chrome.runtime.connect({ name: 'sf_port' });").unwrap();
            }
            st.flush_subframe_messages(f1);
            f1
        };
        {
            let mut st = tab_b.borrow_mut();
            st.get_or_create_ext_world("ext_p8_disc", "ISOLATED")
                .eval("chrome.runtime.connect({ name: 'tab_port' });")
                .unwrap();
            st.flush_js_all();
        }
        create_offscreen_local(
            &env,
            "ext_p8_disc".into(),
            "chrome-extension://ext_p8_disc/offscreen.html".into(),
            0,
        );

        {
            let _busy_ext = ext_page.borrow_mut();
            tab_a
                .borrow_mut()
                .init_subframe(f1, "https://a.test/sub2".into(), "<p>2</p>".into());
            cleanup_tab_ext_state(&env, 815);
            close_offscreen_local(&env, "ext_p8_disc", 0);
            assert_eq!(env.deferred_ext_msgs.borrow().len(), 3);
        }

        drain_deferred_ext_msgs_global(&env);
        assert!(env.deferred_ext_msgs.borrow().is_empty());
        let disc = ext_page
            .borrow_mut()
            .js
            .eval("globalThis.discPorts.slice().sort().join(',')")
            .unwrap()
            .to_str_val();
        assert_eq!(disc, "off_port,sf_port,tab_port");

        PAGES.with(|m| {
            let mut map = m.borrow_mut();
            map.remove(&813);
            map.remove(&814);
            map.remove(&815);
        });
        PAGE_META.with(|m| {
            let mut map = m.borrow_mut();
            map.remove(&813);
            map.remove(&814);
            map.remove(&815);
        });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn pass8_subframe_sender_frame_id_and_tab_send_preserves_sender() {
        assert_eq!(frame_id_from_caller_wk(None), 0);
        assert_eq!(frame_id_from_caller_wk(Some("ISOLATED")), 0);
        assert_eq!(frame_id_from_caller_wk(Some("__OFFSCREEN__")), 0);
        assert_eq!(frame_id_from_caller_wk(Some("__SF__:4:ISOLATED")), 4);
        assert_eq!(frame_id_from_caller_wk(Some("__SF__:9:PAGE")), 9);

        let tmp_root = std::env::temp_dir().join(format!("madify_p8_fid_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_p8_fid");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"P8Fid","version":"1.0","background":{"service_worker":"sw.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("sw.js"),
            r#"
            globalThis.msgSenderFid = -1;
            globalThis.portSenderFid = -1;
            chrome.runtime.onMessage.addListener((m, s, send) => {
                if (m && m.who === 'sf') {
                    globalThis.msgSenderFid = s.frameId;
                    send({ ok: true });
                }
            });
            chrome.runtime.onConnect.addListener(p => {
                if (p.name === 'sf_fid_port') {
                    globalThis.portSenderFid = p.sender ? p.sender.frameId : -2;
                }
            });
            "#,
        )
        .unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(&env, vec![("ext_p8_fid".into(), ext_dir, true, false)]);

        let tab_id = 816;
        let hwnd_raw = 816isize;
        let page = make_test_page(
            &env,
            tab_id,
            hwnd_raw,
            "https://host.test/",
            r##"<html><body><iframe id="f1"></iframe><iframe id="f2"></iframe></body></html>"##,
        );
        PAGES.with(|m| { m.borrow_mut().insert(hwnd_raw, page.clone()); });
        PAGE_META.with(|m| { m.borrow_mut().insert(hwnd_raw, (tab_id, None)); });

        let (f1, f2, fid1, fid2) = {
            let mut st = page.borrow_mut();
            let f1 = st.doc.borrow().get_element_by_id("f1").unwrap();
            let f2 = st.doc.borrow().get_element_by_id("f2").unwrap();
            let u1 = "https://child.test/one".to_string();
            let u2 = "https://child.test/two".to_string();
            st.doc.borrow_mut().set_attr(f1, "src", &u1);
            st.doc.borrow_mut().set_attr(f2, "src", &u2);
            st.requested_iframes.insert(f1, u1.clone());
            st.requested_iframes.insert(f2, u2.clone());
            st.init_subframe(f1, u1, "<p>1</p>".into());
            st.init_subframe(f2, u2, "<p>2</p>".into());
            let fid1 = st.subframes[&f1].frame_id;
            let fid2 = st.subframes[&f2].frame_id;
            assert!(fid1 > 0 && fid2 > 0 && fid1 != fid2);
            {
                let w1 = st.get_or_create_subframe_ext_world(f1, "ext_p8_fid", "ISOLATED").unwrap();
                w1.eval(
                    "chrome.runtime.sendMessage({ who: 'sf' }); chrome.runtime.connect({ name: 'sf_fid_port' });",
                )
                .unwrap();
            }
            {
                let w2 = st.get_or_create_subframe_ext_world(f2, "ext_p8_fid", "ISOLATED").unwrap();
                w2.eval(
                    r#"
                    globalThis.bgTabSenderFid = -1;
                    globalThis.sf1TabSenderFid = -1;
                    chrome.runtime.onMessage.addListener((m, s, send) => {
                        if (m && m.from === 'bg') {
                            globalThis.bgTabSenderFid = s.frameId;
                            send({ got: 'bg' });
                        } else if (m && m.from === 'sf1') {
                            globalThis.sf1TabSenderFid = s.frameId;
                            send({ got: 'sf1' });
                        }
                    });
                    "#,
                )
                .unwrap();
            }
            st.flush_subframe_messages(f1);
            st.flush_js_all();
            (f1, f2, fid1, fid2)
        };

        let bg_seen = with_bg(&env, "ext_p8_fid", |bg| {
            bg.eval("globalThis.msgSenderFid + ':' + globalThis.portSenderFid")
                .unwrap()
                .to_str_val()
        })
        .unwrap();
        assert_eq!(bg_seen, format!("{fid1}:{fid1}"));

        let _ = with_bg(&env, "ext_p8_fid", |bg| {
            let _ = bg.eval(&format!(
                "chrome.tabs.sendMessage(816, {{ from: 'bg' }}, {{ frameId: {fid2} }});"
            ));
        });
        {
            let mut st = page.borrow_mut();
            let w1 = st.get_or_create_subframe_ext_world(f1, "ext_p8_fid", "ISOLATED").unwrap();
            w1.eval(&format!(
                "chrome.tabs.sendMessage(816, {{ from: 'sf1' }}, {{ frameId: {fid2} }});"
            ))
            .unwrap();
            st.flush_subframe_messages(f1);
            st.flush_js_all();
            let w2 = st
                .subframes
                .get_mut(&f2)
                .unwrap()
                .ext_worlds
                .get_mut(&("ext_p8_fid".to_string(), "ISOLATED".to_string()))
                .unwrap();
            assert_eq!(w2.eval("globalThis.bgTabSenderFid").unwrap().to_str_val(), "0");
            assert_eq!(
                w2.eval("globalThis.sf1TabSenderFid").unwrap().to_str_val(),
                fid1.to_string()
            );
        }

        PAGES.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        PAGE_META.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn pass8_same_tab_tabs_send_message_reaches_subframe_without_frame_id() {
        let tmp_root = std::env::temp_dir().join(format!("madify_p8_same_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_p8_same");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"P8Same","version":"1.0"}"#,
        )
        .unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(&env, vec![("ext_p8_same".into(), ext_dir, true, false)]);

        let tab_id = 817;
        let hwnd_raw = 817isize;
        let page = make_test_page(
            &env,
            tab_id,
            hwnd_raw,
            "chrome-extension://ext_p8_same/page.html",
            r##"<html><body><iframe id="f1"></iframe></body></html>"##,
        );
        PAGES.with(|m| { m.borrow_mut().insert(hwnd_raw, page.clone()); });
        PAGE_META.with(|m| { m.borrow_mut().insert(hwnd_raw, (tab_id, Some("ext_p8_same".into()))); });

        {
            let mut st = page.borrow_mut();
            let f1 = st.doc.borrow().get_element_by_id("f1").unwrap();
            let u1 = "https://sub.test/inner".to_string();
            st.doc.borrow_mut().set_attr(f1, "src", &u1);
            st.requested_iframes.insert(f1, u1.clone());
            st.init_subframe(f1, u1, "<p>in</p>".into());
            {
                let w = st.get_or_create_subframe_ext_world(f1, "ext_p8_same", "ISOLATED").unwrap();
                w.eval(
                    r#"
                    globalThis.sfHits = 0;
                    chrome.runtime.onMessage.addListener((m, s, send) => {
                        globalThis.sfHits++;
                        if (m && m.ask) send({ from: 'sf', got: m.ask, senderFid: s.frameId });
                    });
                    "#,
                )
                .unwrap();
            }
            st.js
                .eval(
                    r#"
                    globalThis.mainHits = 0;
                    globalThis.gotReply = '';
                    chrome.runtime.onMessage.addListener(() => { globalThis.mainHits++; });
                    chrome.tabs.sendMessage(817, { ask: 'ping' }).then(r => {
                        globalThis.gotReply = r.from + ':' + r.got + ':' + r.senderFid;
                    });
                    "#,
                )
                .unwrap();
            st.flush_js_all();
            assert_eq!(st.js.eval("globalThis.gotReply").unwrap().to_str_val(), "sf:ping:0");
            assert_eq!(st.js.eval("globalThis.mainHits").unwrap().to_str_val(), "1");
            let w = st
                .subframes
                .get_mut(&f1)
                .unwrap()
                .ext_worlds
                .get_mut(&("ext_p8_same".to_string(), "ISOLATED".to_string()))
                .unwrap();
            assert_eq!(w.eval("globalThis.sfHits").unwrap().to_str_val(), "1");
        }

        PAGES.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        PAGE_META.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn pass8_init_subframe_injects_all_frames_content_user_scripts_and_css() {
        let tmp_root = std::env::temp_dir().join(format!("madify_p8_cs_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_p8_cs");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{
                "manifest_version": 3,
                "name": "P8Cs",
                "version": "1.0",
                "permissions": ["scripting", "userScripts"],
                "content_scripts": [
                    {
                        "matches": ["https://sub.test/*"],
                        "run_at": "document_start",
                        "all_frames": true,
                        "css": ["af.css"],
                        "js": ["af_start.js"]
                    },
                    {
                        "matches": ["https://sub.test/*"],
                        "run_at": "document_end",
                        "all_frames": true,
                        "js": ["af_end.js"]
                    },
                    {
                        "matches": ["https://sub.test/*"],
                        "run_at": "document_idle",
                        "all_frames": true,
                        "world": "MAIN",
                        "js": ["af_main.js"]
                    },
                    {
                        "matches": ["https://sub.test/*"],
                        "run_at": "document_start",
                        "all_frames": false,
                        "css": ["top_only.css"],
                        "js": ["top_only.js"]
                    }
                ]
            }"#,
        )
        .unwrap();
        std::fs::write(ext_dir.join("af.css"), ".af-hide { display: none; }").unwrap();
        std::fs::write(ext_dir.join("top_only.css"), ".top-hide { display: none; }").unwrap();
        std::fs::write(ext_dir.join("af_start.js"), "globalThis.sfOrder = ['start:' + document.readyState];").unwrap();
        std::fs::write(ext_dir.join("af_end.js"), "globalThis.sfOrder.push('end:' + document.readyState);").unwrap();
        std::fs::write(ext_dir.join("af_main.js"), "globalThis.sfMainRan = true;").unwrap();
        std::fs::write(ext_dir.join("top_only.js"), "globalThis.sfTopOnlyRan = true;").unwrap();
        std::fs::write(ext_dir.join("dyn_af.js"), "globalThis.sfOrder.push('dyn_idle');").unwrap();
        std::fs::write(ext_dir.join("dyn_top.js"), "globalThis.sfDynTopRan = true;").unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(&env, vec![("ext_p8_cs".into(), ext_dir, true, false)]);

        env.ext
            .handle_rpc(
                "ext_p8_cs",
                "scripting.registerContentScripts",
                json!([
                    {
                        "id": "dyn_af",
                        "matches": ["https://sub.test/*"],
                        "runAt": "document_idle",
                        "allFrames": true,
                        "js": ["dyn_af.js"]
                    },
                    {
                        "id": "dyn_top",
                        "matches": ["https://sub.test/*"],
                        "runAt": "document_idle",
                        "allFrames": false,
                        "js": ["dyn_top.js"]
                    }
                ]),
                &mut |_| {},
            )
            .unwrap();
        env.ext
            .handle_rpc(
                "ext_p8_cs",
                "userScripts.register",
                json!([
                    {
                        "id": "us_af",
                        "matches": ["https://sub.test/*"],
                        "runAt": "document_end",
                        "allFrames": true,
                        "world": "USER_SCRIPT",
                        "worldId": "sf_u",
                        "js": [{"code": "globalThis.sfUserRan = 'ok';"}]
                    },
                    {
                        "id": "us_top",
                        "matches": ["https://sub.test/*"],
                        "runAt": "document_end",
                        "allFrames": false,
                        "world": "USER_SCRIPT",
                        "worldId": "sf_u_top",
                        "js": [{"code": "globalThis.sfUserTopRan = 'bad';"}]
                    }
                ]),
                &mut |_| {},
            )
            .unwrap();

        let tab_id = 818;
        let hwnd_raw = 818isize;
        let page = make_test_page(
            &env,
            tab_id,
            hwnd_raw,
            "https://parent.test/",
            r##"<html><body><iframe id="f_ok"></iframe><iframe id="f_sb" sandbox="allow-scripts"></iframe><iframe id="f_priv"></iframe></body></html>"##,
        );
        PAGES.with(|m| { m.borrow_mut().insert(hwnd_raw, page.clone()); });
        PAGE_META.with(|m| { m.borrow_mut().insert(hwnd_raw, (tab_id, None)); });

        {
            let mut st = page.borrow_mut();
            let f_ok = st.doc.borrow().get_element_by_id("f_ok").unwrap();
            let f_sb = st.doc.borrow().get_element_by_id("f_sb").unwrap();
            let f_priv = st.doc.borrow().get_element_by_id("f_priv").unwrap();

            st.init_subframe(
                f_ok,
                "https://sub.test/child".into(),
                r#"<html><body><div id="h" class="af-hide">x</div><div id="t" class="top-hide">y</div></body></html>"#.into(),
            );
            {
                let sf = st.subframes.get_mut(&f_ok).unwrap();
                assert!(sf.dirty);
                assert_eq!(sf.ext_sheets.len(), 1);
                assert_eq!(sf.sheets.len(), 1);
                {
                    let d = sf.doc.borrow();
                    let sheet_refs: Vec<&CssSheet> = sf.sheets.iter().map(Rc::as_ref).collect();
                    let styles = css::compute_styles_refs(&d, &sheet_refs, false, 800.0, 600.0, None, None, None);
                    let h_node = d.get_element_by_id("h").unwrap();
                    let t_node = d.get_element_by_id("t").unwrap();
                    assert_eq!(styles[h_node.0].display, css::Display::None);
                    assert_ne!(styles[t_node.0].display, css::Display::None);
                }
                assert_eq!(sf.js.eval("globalThis.sfMainRan").unwrap().to_str_val(), "true");
                let iso = sf
                    .ext_worlds
                    .get_mut(&("ext_p8_cs".to_string(), "ISOLATED".to_string()))
                    .expect("isolated world created");
                assert_eq!(
                    iso.eval("globalThis.sfOrder.join(',')").unwrap().to_str_val(),
                    "start:loading,end:interactive,dyn_idle"
                );
                assert_eq!(iso.eval("typeof globalThis.sfTopOnlyRan").unwrap().to_str_val(), "undefined");
                assert_eq!(iso.eval("typeof globalThis.sfDynTopRan").unwrap().to_str_val(), "undefined");
                let us = sf
                    .ext_worlds
                    .get_mut(&("ext_p8_cs".to_string(), "USER_SCRIPT:sf_u".to_string()))
                    .expect("user script world created");
                assert_eq!(us.eval("globalThis.sfUserRan").unwrap().to_str_val(), "ok");
                assert!(!sf.ext_worlds.contains_key(&("ext_p8_cs".to_string(), "USER_SCRIPT:sf_u_top".to_string())));
            }

            st.init_subframe(f_sb, "https://sub.test/sb".into(), "<p>sb</p>".into());
            {
                let sf = st.subframes.get_mut(&f_sb).unwrap();
                assert!(sf.ext_worlds.is_empty());
                assert!(sf.ext_sheets.is_empty());
                assert_eq!(sf.js.eval("typeof globalThis.sfMainRan").unwrap().to_str_val(), "undefined");
            }

            st.private = true;
            st.init_subframe(f_priv, "https://sub.test/priv".into(), "<p>priv</p>".into());
            {
                let sf = st.subframes.get_mut(&f_priv).unwrap();
                assert!(sf.ext_worlds.is_empty());
                assert!(sf.ext_sheets.is_empty());
                assert_eq!(sf.js.eval("typeof globalThis.sfMainRan").unwrap().to_str_val(), "undefined");
            }
        }

        PAGES.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        PAGE_META.with(|m| { m.borrow_mut().remove(&hwnd_raw); });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn pass9_targeted_deferred_ext_msgs_not_stolen_by_idle_ext_page() {
        let tmp_root = std::env::temp_dir().join(format!("madify_p9_tgt_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_p9_tgt");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"P9Tgt","version":"1.0","permissions":["offscreen"],"background":{"service_worker":"sw.js"}}"#,
        )
        .unwrap();
        std::fs::write(ext_dir.join("sw.js"), "globalThis.swReady = true;").unwrap();
        std::fs::write(
            ext_dir.join("offscreen.html"),
            "<html><body><script>chrome.runtime.connect({ name: 'off_port' });</script></body></html>",
        )
        .unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(&env, vec![("ext_p9_tgt".into(), ext_dir, true, false)]);

        let ext_e1 = make_test_page(
            &env,
            901,
            901,
            "chrome-extension://ext_p9_tgt/e1.html",
            "<html><body><p>e1</p></body></html>",
        );
        let ext_e2 = make_test_page(
            &env,
            902,
            902,
            "chrome-extension://ext_p9_tgt/e2.html",
            "<html><body><p>e2</p></body></html>",
        );
        let tab_a = make_test_page(
            &env,
            903,
            903,
            "https://a.test/",
            r##"<html><body><iframe id="f1"></iframe></body></html>"##,
        );
        let tab_b = make_test_page(
            &env,
            904,
            904,
            "https://b.test/",
            "<html><body><p>b</p></body></html>",
        );
        PAGES.with(|m| {
            let mut map = m.borrow_mut();
            map.insert(901, ext_e1.clone());
            map.insert(902, ext_e2.clone());
            map.insert(903, tab_a.clone());
            map.insert(904, tab_b.clone());
        });
        PAGE_META.with(|m| {
            let mut map = m.borrow_mut();
            map.insert(901, (901, Some("ext_p9_tgt".into())));
            map.insert(902, (902, Some("ext_p9_tgt".into())));
            map.insert(903, (903, None));
            map.insert(904, (904, None));
        });

        let ext_setup = r#"
            globalThis.discPorts = [];
            globalThis.msgHits = 0;
            chrome.runtime.onConnect.addListener(p => {
                p.onDisconnect.addListener(() => { globalThis.discPorts.push(p.name); });
            });
            chrome.runtime.onMessage.addListener((m, _s, send) => {
                globalThis.msgHits++;
                if (m && m.replyFrom === 'e2' && globalThis.isE2) {
                    send({ from: 'e2' });
                }
            });
        "#;
        ext_e1.borrow_mut().js.eval(ext_setup).unwrap();
        {
            let mut st = ext_e2.borrow_mut();
            st.js.eval("globalThis.isE2 = true;").unwrap();
            st.js.eval(ext_setup).unwrap();
        }

        let f1 = {
            let mut st = tab_a.borrow_mut();
            let f1 = st.doc.borrow().get_element_by_id("f1").unwrap();
            st.init_subframe(f1, "https://a.test/sub1".into(), "<p>1</p>".into());
            {
                let w = st.get_or_create_subframe_ext_world(f1, "ext_p9_tgt", "ISOLATED").unwrap();
                w.eval("chrome.runtime.connect({ name: 'sf_port' });").unwrap();
            }
            st.flush_subframe_messages(f1);
            f1
        };
        {
            let mut st = tab_b.borrow_mut();
            st.get_or_create_ext_world("ext_p9_tgt", "ISOLATED")
                .eval("chrome.runtime.connect({ name: 'tab_port' });")
                .unwrap();
            st.flush_js_all();
        }
        create_offscreen_local(
            &env,
            "ext_p9_tgt".into(),
            "chrome-extension://ext_p9_tgt/offscreen.html".into(),
            0,
        );

        {
            let _busy_e1 = ext_e1.borrow_mut();
            tab_a
                .borrow_mut()
                .init_subframe(f1, "https://a.test/sub2".into(), "<p>2</p>".into());
            cleanup_tab_ext_state(&env, 904);
            close_offscreen_local(&env, "ext_p9_tgt", 0);
            {
                let mut st = tab_a.borrow_mut();
                st.get_or_create_ext_world("ext_p9_tgt", "ISOLATED")
                    .eval("chrome.runtime.sendMessage({ ping: 1 });")
                    .unwrap();
                st.flush_js_all();
            }

            {
                let mut st2 = ext_e2.borrow_mut();
                assert_eq!(
                    st2.js.eval("globalThis.discPorts.slice().sort().join(',')").unwrap().to_str_val(),
                    "off_port,sf_port,tab_port"
                );
                assert_eq!(st2.js.eval("globalThis.msgHits").unwrap().to_str_val(), "1");
                st2.flush_js_all();
                assert_eq!(st2.js.eval("globalThis.msgHits").unwrap().to_str_val(), "1");
            }
            let q = env.deferred_ext_msgs.borrow();
            assert_eq!(q.len(), 4);
            assert!(q.iter().all(|b| b.target_tabs == vec![901]));
        }

        drain_deferred_ext_msgs_global(&env);
        assert!(env.deferred_ext_msgs.borrow().is_empty());
        {
            let mut st1 = ext_e1.borrow_mut();
            assert_eq!(
                st1.js.eval("globalThis.discPorts.slice().sort().join(',')").unwrap().to_str_val(),
                "off_port,sf_port,tab_port"
            );
            assert_eq!(st1.js.eval("globalThis.msgHits").unwrap().to_str_val(), "1");
        }
        {
            let mut st2 = ext_e2.borrow_mut();
            assert_eq!(
                st2.js.eval("globalThis.discPorts.slice().sort().join(',')").unwrap().to_str_val(),
                "off_port,sf_port,tab_port"
            );
            assert_eq!(st2.js.eval("globalThis.msgHits").unwrap().to_str_val(), "1");
        }

        {
            let mut g1 = ext_e1.borrow_mut();
            let st1 = &mut *g1;
            let mut g2 = ext_e2.borrow_mut();
            let st2 = &mut *g2;
            {
                let mut st = tab_a.borrow_mut();
                st.get_or_create_ext_world("ext_p9_tgt", "ISOLATED")
                    .eval(
                        r#"
                        globalThis.twoBusyReply = 'pending';
                        chrome.runtime.sendMessage({ replyFrom: 'e2' }).then(r => {
                            globalThis.twoBusyReply = r ? String(r.from) : 'null';
                        });
                        "#,
                    )
                    .unwrap();
                st.flush_js_all();
            }
            {
                let q = env.deferred_ext_msgs.borrow();
                assert_eq!(q.len(), 1);
                let front = q.front().unwrap();
                assert_eq!(front.target_tabs.len(), 2);
                assert!(front.target_tabs.contains(&901) && front.target_tabs.contains(&902));
            }
            let (d1, _) = drain_deferred_ext_msgs_for_tab(
                &env,
                901,
                &mut st1.js,
                &mut st1.ext_worlds,
                &mut st1.subframes,
            );
            assert!(d1);
            {
                let q = env.deferred_ext_msgs.borrow();
                assert_eq!(q.len(), 1);
                assert_eq!(q.front().unwrap().target_tabs, vec![902]);
            }
            {
                let mut st = tab_a.borrow_mut();
                let w = st.get_or_create_ext_world("ext_p9_tgt", "ISOLATED");
                assert_eq!(w.eval("globalThis.twoBusyReply").unwrap().to_str_val(), "pending");
            }
            let (d2, _) = drain_deferred_ext_msgs_for_tab(
                &env,
                902,
                &mut st2.js,
                &mut st2.ext_worlds,
                &mut st2.subframes,
            );
            assert!(d2);
            assert!(env.deferred_ext_msgs.borrow().is_empty());
        }
        {
            let mut st = tab_a.borrow_mut();
            let w = st.get_or_create_ext_world("ext_p9_tgt", "ISOLATED");
            assert_eq!(w.eval("globalThis.twoBusyReply").unwrap().to_str_val(), "e2");
        }

        PAGES.with(|m| {
            let mut map = m.borrow_mut();
            map.remove(&901);
            map.remove(&902);
            map.remove(&903);
            map.remove(&904);
        });
        PAGE_META.with(|m| {
            let mut map = m.borrow_mut();
            map.remove(&901);
            map.remove(&902);
            map.remove(&903);
            map.remove(&904);
        });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn pass9_tabs_connect_tracks_initiator_and_disconnects_on_close_or_not_found() {
        let tmp_root = std::env::temp_dir().join(format!("madify_p9_tc_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_p9_tc");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"P9Tc","version":"1.0","permissions":["offscreen"],"background":{"service_worker":"sw.js"}}"#,
        )
        .unwrap();
        std::fs::write(ext_dir.join("sw.js"), "globalThis.swReady = true;").unwrap();
        std::fs::write(
            ext_dir.join("offscreen.html"),
            "<html><body><script>globalThis.offPort = chrome.tabs.connect(912, { name: 'from_off' });</script></body></html>",
        )
        .unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(&env, vec![("ext_p9_tc".into(), ext_dir, true, false)]);

        let popup = make_test_page(
            &env,
            911,
            911,
            "chrome-extension://ext_p9_tc/popup.html",
            "<html><body><p>popup</p></body></html>",
        );
        let target_tab = make_test_page(
            &env,
            912,
            912,
            "https://target.test/",
            "<html><body><p>target</p></body></html>",
        );
        let plain_tab = make_test_page(
            &env,
            913,
            913,
            "https://plain.test/",
            "<html><body><p>plain</p></body></html>",
        );
        PAGES.with(|m| {
            let mut map = m.borrow_mut();
            map.insert(911, popup.clone());
            map.insert(912, target_tab.clone());
            map.insert(913, plain_tab.clone());
        });
        PAGE_META.with(|m| {
            let mut map = m.borrow_mut();
            map.insert(911, (911, Some("ext_p9_tc".into())));
            map.insert(912, (912, None));
            map.insert(913, (913, None));
        });

        {
            let mut st = target_tab.borrow_mut();
            st.get_or_create_ext_world("ext_p9_tc", "ISOLATED")
                .eval(
                    r#"
                    globalThis.discNames = [];
                    chrome.runtime.onConnect.addListener(p => {
                        p.onDisconnect.addListener(() => { globalThis.discNames.push(p.name); });
                    });
                    "#,
                )
                .unwrap();
        }

        {
            let mut st = popup.borrow_mut();
            st.js.eval("globalThis.popPort = chrome.tabs.connect(912, { name: 'from_popup' });").unwrap();
            st.flush_js_all();
        }
        assert_eq!(env.port_owners.borrow().len(), 1);
        assert_eq!(env.port_initiators.borrow().len(), 1);

        cleanup_tab_ext_state(&env, 911);
        assert!(env.port_owners.borrow().is_empty());
        assert!(env.port_initiators.borrow().is_empty());
        {
            let mut st = target_tab.borrow_mut();
            let w = st.get_or_create_ext_world("ext_p9_tc", "ISOLATED");
            assert_eq!(w.eval("globalThis.discNames.join(',')").unwrap().to_str_val(), "from_popup");
        }

        create_offscreen_local(
            &env,
            "ext_p9_tc".into(),
            "chrome-extension://ext_p9_tc/offscreen.html".into(),
            0,
        );
        assert_eq!(env.port_owners.borrow().len(), 1);
        assert_eq!(env.port_initiators.borrow().len(), 1);

        close_offscreen_local(&env, "ext_p9_tc", 0);
        assert!(env.port_owners.borrow().is_empty());
        assert!(env.port_initiators.borrow().is_empty());
        {
            let mut st = target_tab.borrow_mut();
            let w = st.get_or_create_ext_world("ext_p9_tc", "ISOLATED");
            assert_eq!(
                w.eval("globalThis.discNames.join(',')").unwrap().to_str_val(),
                "from_popup,from_off"
            );
        }

        {
            let mut guard = plain_tab.borrow_mut();
            let st_plain = &mut *guard;
            {
                let mut st = popup.borrow_mut();
                st.js
                    .eval(
                        r#"
                        globalThis.nfTabDisc = false;
                        const p1 = chrome.tabs.connect(913, { name: 'nf_tab' });
                        p1.onDisconnect.addListener(() => { globalThis.nfTabDisc = true; });
                        "#,
                    )
                    .unwrap();
                st.flush_js_all();
            }
            assert_eq!(env.deferred_ext_msgs.borrow().len(), 1);
            let (delivered, _) = drain_deferred_ext_msgs_for_tab(
                &env,
                913,
                &mut st_plain.js,
                &mut st_plain.ext_worlds,
                &mut st_plain.subframes,
            );
            assert!(delivered);
        }
        assert_eq!(popup.borrow_mut().js.eval("globalThis.nfTabDisc").unwrap().to_str_val(), "true");
        assert!(env.deferred_ext_msgs.borrow().is_empty());
        assert!(env.port_owners.borrow().is_empty());
        assert!(env.port_initiators.borrow().is_empty());

        {
            let _busy = plain_tab.borrow_mut();
            let mut st = popup.borrow_mut();
            st.js
                .eval(
                    r#"
                    globalThis.nfGlobalDisc = false;
                    const p2 = chrome.tabs.connect(913, { name: 'nf_global' });
                    p2.onDisconnect.addListener(() => { globalThis.nfGlobalDisc = true; });
                    "#,
                )
                .unwrap();
            st.flush_js_all();
            assert_eq!(env.deferred_ext_msgs.borrow().len(), 1);
        }
        drain_deferred_ext_msgs_global(&env);
        assert_eq!(popup.borrow_mut().js.eval("globalThis.nfGlobalDisc").unwrap().to_str_val(), "true");
        assert!(env.deferred_ext_msgs.borrow().is_empty());
        assert!(env.port_owners.borrow().is_empty());
        assert!(env.port_initiators.borrow().is_empty());

        PAGES.with(|m| {
            let mut map = m.borrow_mut();
            map.remove(&911);
            map.remove(&912);
            map.remove(&913);
        });
        PAGE_META.with(|m| {
            let mut map = m.borrow_mut();
            map.remove(&911);
            map.remove(&912);
            map.remove(&913);
        });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn pass9_deferred_runtime_send_preserves_bg_async_deferred_result() {
        let tmp_root = std::env::temp_dir().join(format!("madify_p9_def_{}", std::process::id()));
        let ext_dir = tmp_root.join("ext_p9_def");
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"P9Def","version":"1.0","background":{"service_worker":"sw.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("sw.js"),
            r#"
            chrome.runtime.onMessage.addListener((m, _s, send) => {
                if (m && m.ask === 'async_bg') {
                    setTimeout(() => send({ ok: 42 }), 50);
                    return true;
                }
            });
            "#,
        )
        .unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        sync_exts_local(&env, vec![("ext_p9_def".into(), ext_dir, true, false)]);

        let ext_e1 = make_test_page(
            &env,
            921,
            921,
            "chrome-extension://ext_p9_def/panel.html",
            "<html><body><p>panel</p></body></html>",
        );
        let caller_tab = make_test_page(
            &env,
            922,
            922,
            "https://caller.test/",
            "<html><body><p>caller</p></body></html>",
        );
        PAGES.with(|m| {
            let mut map = m.borrow_mut();
            map.insert(921, ext_e1.clone());
            map.insert(922, caller_tab.clone());
        });
        PAGE_META.with(|m| {
            let mut map = m.borrow_mut();
            map.insert(921, (921, Some("ext_p9_def".into())));
            map.insert(922, (922, None));
        });

        {
            let mut e1_guard = ext_e1.borrow_mut();
            let st_e1 = &mut *e1_guard;
            {
                let mut st = caller_tab.borrow_mut();
                st.get_or_create_ext_world("ext_p9_def", "ISOLATED")
                    .eval(
                        r#"
                        globalThis.resA = 'pending';
                        chrome.runtime.sendMessage({ ask: 'async_bg' }).then(r => {
                            globalThis.resA = (r === null) ? 'null' : String(r && r.ok);
                        });
                        "#,
                    )
                    .unwrap();
                st.flush_js_all();
            }
            {
                let q = env.deferred_ext_msgs.borrow();
                assert_eq!(q.len(), 1);
                assert!(q.front().unwrap().had_deferred);
            }
            let (delivered, _) = drain_deferred_ext_msgs_for_tab(
                &env,
                921,
                &mut st_e1.js,
                &mut st_e1.ext_worlds,
                &mut st_e1.subframes,
            );
            assert!(delivered);
        }
        assert!(env.deferred_ext_msgs.borrow().is_empty());
        {
            let mut st = caller_tab.borrow_mut();
            let w = st.get_or_create_ext_world("ext_p9_def", "ISOLATED");
            assert_eq!(w.eval("globalThis.resA").unwrap().to_str_val(), "pending");
        }
        let ticked_a = with_bg(&env, "ext_p9_def", |bg| {
            bg.tick_timers(Instant::now() + Duration::from_millis(100))
        })
        .unwrap();
        assert!(ticked_a);
        {
            let mut st = caller_tab.borrow_mut();
            let w = st.get_or_create_ext_world("ext_p9_def", "ISOLATED");
            assert_eq!(w.eval("globalThis.resA").unwrap().to_str_val(), "42");
        }
        assert!(env.pending_async_replies.borrow().is_empty());

        {
            let _busy = ext_e1.borrow_mut();
            let mut st = caller_tab.borrow_mut();
            st.get_or_create_ext_world("ext_p9_def", "ISOLATED")
                .eval(
                    r#"
                    globalThis.resB = 'pending';
                    chrome.runtime.sendMessage({ ask: 'async_bg' }).then(r => {
                        globalThis.resB = (r === null) ? 'null' : String(r && r.ok);
                    });
                    "#,
                )
                .unwrap();
            st.flush_js_all();
            let q = env.deferred_ext_msgs.borrow();
            assert_eq!(q.len(), 1);
            assert!(q.front().unwrap().had_deferred);
        }
        drain_deferred_ext_msgs_global(&env);
        assert!(env.deferred_ext_msgs.borrow().is_empty());
        {
            let mut st = caller_tab.borrow_mut();
            let w = st.get_or_create_ext_world("ext_p9_def", "ISOLATED");
            assert_eq!(w.eval("globalThis.resB").unwrap().to_str_val(), "pending");
        }
        let ticked_b = with_bg(&env, "ext_p9_def", |bg| {
            bg.tick_timers(Instant::now() + Duration::from_millis(100))
        })
        .unwrap();
        assert!(ticked_b);
        {
            let mut st = caller_tab.borrow_mut();
            let w = st.get_or_create_ext_world("ext_p9_def", "ISOLATED");
            assert_eq!(w.eval("globalThis.resB").unwrap().to_str_val(), "42");
        }
        assert!(env.pending_async_replies.borrow().is_empty());

        PAGES.with(|m| {
            let mut map = m.borrow_mut();
            map.remove(&921);
            map.remove(&922);
        });
        PAGE_META.with(|m| {
            let mut map = m.borrow_mut();
            map.remove(&921);
            map.remove(&922);
        });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn wave3b_import_map_and_module_graph_cached_imports_and_css_refs() {
        crate::gfx::startup();

        let doc_html = r#"<!doctype html><html><head>
            <script type="importmap">{
                "imports": {
                    "mylib": "/assets/mylib-v2.js",
                    "pkg/": "https://cdn.example/pkg/",
                    "./legacy.js": "/modern.js"
                }
            }</script>
        </head><body></body></html>"#;
        let doc = html::parse_html(doc_html);
        let doc_url = "https://app.example/dir/index.html";
        let mut mg = ModuleGraph::default();
        collect_doc_import_maps(&doc, Some(doc_url), &mut mg);

        assert_eq!(
            mg.resolve_specifier("mylib", "https://app.example/dir/sub/entry.js").as_deref(),
            Some("https://app.example/assets/mylib-v2.js")
        );
        assert_eq!(
            mg.resolve_specifier("pkg/util.js", "https://app.example/dir/entry.js").as_deref(),
            Some("https://cdn.example/pkg/util.js")
        );
        assert_eq!(
            mg.resolve_specifier("../legacy.js", "https://app.example/dir/sub/entry.js").as_deref(),
            Some("https://app.example/modern.js")
        );
        assert_eq!(
            mg.resolve_specifier("unmapped-bare", "https://app.example/dir/entry.js"),
            None
        );

        let entry_url = "https://app.example/dir/entry.js".to_string();
        let entry2_url = "https://app.example/dir/entry2.js".to_string();
        let mylib_url = "https://app.example/assets/mylib-v2.js".to_string();
        let util_url = "https://cdn.example/pkg/util.js".to_string();
        let modern_url = "https://app.example/modern.js".to_string();

        let entry_src = r#"
            import { a } from "mylib";
            import { b } from "pkg/util.js";
            import { c } from "./legacy.js";
            globalThis.modSum = a + b + c;
            export const total = a + b + c;
        "#
        .to_string();
        let entry2_src = r#"
            import { total } from "./entry.js";
            globalThis.modDouble = total * 2;
        "#
        .to_string();

        let entry_imports = extract_module_imports(&entry_src).unwrap();
        assert_eq!(entry_imports, vec!["mylib", "pkg/util.js", "./legacy.js"]);

        mg.entries.push(entry_url.clone());
        mg.entries.push(entry2_url.clone());
        let deps = mg.register_source_with_imports(entry_url.clone(), entry_src, entry_imports.clone());
        assert_eq!(deps, vec![mylib_url.clone(), util_url.clone(), modern_url.clone()]);
        assert_eq!(mg.imports.get(&entry_url), Some(&entry_imports));

        assert!(mg.register_source_with_imports(mylib_url, "export const a = 10;".into(), Vec::new()).is_empty());
        assert!(mg.register_source_with_imports(util_url, "export const b = 20;".into(), Vec::new()).is_empty());
        assert!(mg.register_source_with_imports(modern_url, "export const c = 12;".into(), Vec::new()).is_empty());
        let deps2 = mg.register_source_with_imports(entry2_url.clone(), entry2_src, vec!["./entry.js".into()]);
        assert!(deps2.is_empty());

        let mut js = JsEngine::new(None, doc_url, None, None);
        assert_eq!(js.ctx.exec_budget_ms, 2500);

        let yielded_1 = mg.eval_ready_sliced(&mut js, Duration::from_millis(TICK_ENGINE_BUDGET_MS), 1);
        assert!(yielded_1);
        assert!(mg.has_deferred_evals);
        assert!(!mg.all_settled());

        let mut steps = 0usize;
        while mg.has_deferred_evals && steps < 10 {
            let _ = mg.eval_ready_sliced(&mut js, Duration::from_millis(TICK_ENGINE_BUDGET_MS), 2);
            steps += 1;
        }
        assert!(!mg.has_deferred_evals);
        assert!(mg.all_settled());
        assert_eq!(js.eval("globalThis.modSum").unwrap().to_str_val(), "42");
        assert_eq!(js.eval("globalThis.modDouble").unwrap().to_str_val(), "84");

        assert!(MAX_PAGE_STYLESHEETS >= 64);
        assert!(MAX_SUBFRAME_STYLESHEETS >= 24);
        let mut links_html = String::from("<!doctype html><html><head>");
        for i in 1..=20 {
            links_html.push_str(&format!("<link rel=\"stylesheet\" href=\"/css/s{i}.css\">"));
        }
        links_html.push_str("<link rel=\"stylesheet\" href=\"/css/s5.css\">");
        links_html.push_str("<link rel=\"stylesheet\" href=\"/css/disabled.css\" disabled>");
        links_html.push_str("<link rel=\"stylesheet\" href=\"/css/print.css\" media=\"print\">");
        links_html.push_str("</head><body><div id=\"target\" class=\"c20\">hello</div><img id=\"pic\" src=\"/img/logo.svg\"></body></html>");

        let css_doc = html::parse_html(&links_html);
        let base = ParsedUrl::parse("https://sheets.example/").unwrap();
        let urls = css_doc.stylesheet_urls(&base);
        assert_eq!(urls.len(), 20);
        let queued: Vec<String> = urls.iter().take(MAX_PAGE_STYLESHEETS).cloned().collect();
        assert_eq!(queued.len(), 20);
        assert_eq!(queued[19], "https://sheets.example/css/s20.css");

        let parsed_sheets: Vec<(String, CssSheet)> = std::thread::spawn(move || {
            queued
                .into_iter()
                .enumerate()
                .map(|(idx, u)| {
                    let n = idx + 1;
                    let src = if n == 20 {
                        ".c20 { color: #123456; } .c20::before { content: \"ok\"; }".to_string()
                    } else {
                        format!(".c{n} {{ padding: {n}px; }}")
                    };
                    let sh = css::parse_css_with_base(&src, Some(u.clone()));
                    (u, sh)
                })
                .collect()
        })
        .join()
        .unwrap();

        let sheet_refs: Vec<&CssSheet> = parsed_sheets.iter().map(|(_, s)| s).collect();
        let target_id = css_doc.get_element_by_id("target").unwrap();
        let styles = css::compute_styles_refs(&css_doc, &sheet_refs, false, 800.0, 600.0, None, None, None);
        let pseudos = css::compute_pseudo_styles_refs(&css_doc, &sheet_refs, false, 800.0, 600.0, None, None, None, &styles);
        assert_eq!(styles[target_id.0].color, css::Color { r: 0x12, g: 0x34, b: 0x56, a: 255 });
        assert_eq!(pseudos.before.get(&target_id).and_then(|s| s.content.as_deref()), Some("ok"));

        let tmp_root = std::env::temp_dir().join(format!("madify_wave3b_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&tmp_root).unwrap();
        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        let page = make_test_page(&env, 951, 951, "https://sheets.example/", &links_html);
        {
            let mut st = page.borrow_mut();
            assert_eq!(st.js.ctx.exec_budget_ms, PAGE_JS_EXEC_BUDGET_MS);
            for (u, _) in &parsed_sheets {
                st.requested_css.insert(u.clone());
            }
            st.requested_images.insert("/img/logo.svg".into());
            st.requested_images.insert("https://sheets.example/img/logo.svg".into());
        }
        PAGES.with(|m| { m.borrow_mut().insert(951, page.clone()); });
        PAGE_META.with(|m| { m.borrow_mut().insert(951, (951, None)); });

        for (u, sh) in parsed_sheets {
            let _ = env.net_tx.send(NetEvent::CssLoaded {
                tab_id: 951,
                seq: 1,
                req_url: u.clone(),
                base_url: u,
                sheet: Some(Box::new(sh)),
                byte_len: 32,
                ok: true,
            });
        }
        let svg_raw = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="20" viewBox="0 0 32 20"><rect width="32" height="20" fill="#336699"/></svg>"##;
        let bg_decoded = std::thread::spawn(move || decode_web_bytes_bg(svg_raw)).join().unwrap();
        assert!(bg_decoded.is_some());
        let _ = env.net_tx.send(NetEvent::ImgLoaded {
            tab_id: 951,
            seq: 1,
            src: "/img/logo.svg".into(),
            ct: "image/svg+xml".into(),
            decoded: bg_decoded,
            bytes: Vec::new(),
            byte_len: svg_raw.len(),
            ok: true,
        });

        for _ in 0..8 {
            tick_engine_local();
            if env.pending_net_events.borrow().is_empty()
                && page.borrow().loaded_css.len() == 20
                && page.borrow().images.contains_key("/img/logo.svg")
            {
                break;
            }
        }

        {
            let st = page.borrow();
            assert_eq!(st.loaded_css.len(), 20);
            assert!(st.layout.is_some());
            let tid = st.doc.borrow().get_element_by_id("target").unwrap();
            let lb = st.layout_bridge.borrow();
            assert_eq!(lb.styles[tid.0].color, css::Color { r: 0x12, g: 0x34, b: 0x56, a: 255 });
            assert_eq!(lb.pseudo_before.get(&tid).and_then(|s| s.content.as_deref()), Some("ok"));
            assert_eq!(lb.image_sizes.get("/img/logo.svg"), Some(&(32, 20)));
        }

        PAGES.with(|m| { m.borrow_mut().remove(&951); });
        PAGE_META.with(|m| { m.borrow_mut().remove(&951); });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn rc_css_sheet_sharing_across_loaded_css_and_sheets() {
        crate::gfx::startup();
        let html_src = r#"<!doctype html><html><head>
            <style>.in { color: #112233; }</style>
            <link rel="stylesheet" href="/app.css">
        </head><body>
            <div id="inbox" class="in">a</div>
            <div id="extbox" class="ext">b</div>
        </body></html>"#;
        let tmp_root = std::env::temp_dir().join(format!("madify_rc_css_share_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&tmp_root).unwrap();
        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));
        let page = make_test_page(&env, 961, 961, "https://rc.example/", html_src);
        let req_url = "https://rc.example/app.css".to_string();
        let base_url = "https://cdn.example/app-v2.css".to_string();
        page.borrow_mut().requested_css.insert(req_url.clone());
        PAGES.with(|m| { m.borrow_mut().insert(961, page.clone()); });
        PAGE_META.with(|m| { m.borrow_mut().insert(961, (961, None)); });

        let parsed = css::parse_css_with_base(".ext { color: #445566; }", Some(base_url.clone()));
        let _ = env.net_tx.send(NetEvent::CssLoaded {
            tab_id: 961,
            seq: 1,
            req_url: req_url.clone(),
            base_url: base_url.clone(),
            sheet: Some(Box::new(parsed)),
            byte_len: 24,
            ok: true,
        });
        for _ in 0..4 {
            tick_engine_local();
            if env.pending_net_events.borrow().is_empty() && page.borrow().loaded_css.contains_key(&req_url) {
                break;
            }
        }

        {
            let mut st = page.borrow_mut();
            let loaded_req = st.loaded_css.get(&req_url).expect("req_url loaded");
            let loaded_base = st.loaded_css.get(&base_url).expect("base_url loaded");
            assert!(Rc::ptr_eq(loaded_req, loaded_base));
            let link_sheet = st
                .sheets
                .iter()
                .find_map(|(owner, s)| matches!(owner, Some((o, k)) if o == "__page__" && k == "__link__").then_some(s))
                .expect("link sheet present");
            assert!(Rc::ptr_eq(loaded_req, link_sheet));
            let inline_sheet = st
                .sheets
                .iter()
                .find_map(|(owner, s)| matches!(owner, Some((o, k)) if o == "__page__" && k == "__dyn_inline__").then_some(s))
                .expect("inline sheet present");
            let cached_inline = st.inline_sheet_cache.values().next().expect("inline cached");
            assert!(Rc::ptr_eq(cached_inline, inline_sheet));

            st.last_style_sig = 0;
            st.relayout();
            let loaded_req2 = st.loaded_css.get(&req_url).unwrap();
            let link_sheet2 = st
                .sheets
                .iter()
                .find_map(|(owner, s)| matches!(owner, Some((o, k)) if o == "__page__" && k == "__link__").then_some(s))
                .unwrap();
            assert!(Rc::ptr_eq(loaded_req2, link_sheet2));
            assert!(st.layout.is_some());
            let doc = st.doc.borrow();
            let in_id = doc.get_element_by_id("inbox").unwrap();
            let ext_id = doc.get_element_by_id("extbox").unwrap();
            let lb = st.layout_bridge.borrow();
            assert_eq!(lb.styles[in_id.0].color, css::Color { r: 0x11, g: 0x22, b: 0x33, a: 255 });
            assert_eq!(lb.styles[ext_id.0].color, css::Color { r: 0x44, g: 0x55, b: 0x66, a: 255 });
        }

        PAGES.with(|m| { m.borrow_mut().remove(&961); });
        PAGE_META.with(|m| { m.borrow_mut().remove(&961); });
        ACTIVE_ENV.with(|s| *s.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn module_graph_releases_evaluated_sources_and_caps_fanout() {
        crate::gfx::startup();
        let doc_url = "https://mod.example/index.html";
        let mut js = JsEngine::new(None, doc_url, None, None);
        let mut mg = ModuleGraph::default();
        let dep_url = "https://mod.example/dep.js".to_string();
        let entry_url = "https://mod.example/entry.js".to_string();
        let entry2_url = "https://mod.example/entry2.js".to_string();

        mg.entries.push(entry_url.clone());
        let deps = mg.register_source(
            entry_url.clone(),
            "import { v } from './dep.js'; globalThis.modRes = v + 1;".into(),
        );
        assert_eq!(deps, vec![dep_url.clone()]);
        assert!(mg.try_start_fetch(&dep_url, MAX_PAGE_MODULES));
        assert!(!mg.all_settled());
        assert!(mg.register_source(dep_url.clone(), "export const v = 98;".into()).is_empty());
        assert!(mg.sources.contains_key(&entry_url));
        assert!(mg.sources.contains_key(&dep_url));

        mg.eval_ready(&mut js);
        assert_eq!(js.eval("globalThis.modRes").unwrap().to_str_val(), "99");
        assert!(mg.sources.is_empty());
        assert!(mg.imports.is_empty());
        assert!(mg.loaded.contains(&entry_url));
        assert!(mg.loaded.contains(&dep_url));
        assert!(mg.all_settled());
        assert!(!mg.try_start_fetch(&dep_url, MAX_PAGE_MODULES));
        assert!(!mg.failed.contains(&dep_url));

        mg.entries.push(entry2_url.clone());
        let deps2 = mg.register_source(
            entry2_url.clone(),
            "import { v } from './dep.js'; globalThis.modRes2 = v + 2;".into(),
        );
        assert!(deps2.is_empty());
        mg.eval_ready(&mut js);
        assert_eq!(js.eval("globalThis.modRes2").unwrap().to_str_val(), "100");
        assert!(mg.sources.is_empty());
        assert!(mg.all_settled());

        let mut cap_mg = ModuleGraph::default();
        for i in 0..MAX_PAGE_MODULES {
            let u = format!("https://cap.example/m{i}.js");
            cap_mg.entries.push(u.clone());
            assert!(cap_mg.try_start_fetch(&u, MAX_PAGE_MODULES));
        }
        assert_eq!(cap_mg.in_flight.len(), MAX_PAGE_MODULES);
        assert!(!cap_mg.all_settled());
        for i in MAX_PAGE_MODULES..(MAX_PAGE_MODULES + 5) {
            let u = format!("https://cap.example/m{i}.js");
            cap_mg.entries.push(u.clone());
            assert!(!cap_mg.try_start_fetch(&u, MAX_PAGE_MODULES));
            assert!(cap_mg.failed.contains(&u));
        }
        assert_eq!(cap_mg.in_flight.len(), MAX_PAGE_MODULES);
        for i in 0..MAX_PAGE_MODULES {
            let u = format!("https://cap.example/m{i}.js");
            assert!(cap_mg.register_source_with_imports(u, format!("export const n = {i};"), Vec::new()).is_empty());
        }
        cap_mg.eval_ready(&mut js);
        assert!(cap_mg.in_flight.is_empty());
        assert!(cap_mg.sources.is_empty());
        assert_eq!(cap_mg.loaded.len(), MAX_PAGE_MODULES);
        assert_eq!(cap_mg.failed.len(), 5);
        assert!(cap_mg.all_settled());

        let tmp_root = std::env::temp_dir().join(format!("madify_mod_cap_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&tmp_root).unwrap();
        let env = make_test_env(&tmp_root);
        let page = make_test_page(&env, 962, 962, "https://cap.example/", "<!doctype html><html><body></body></html>");
        {
            let mut st = page.borrow_mut();
            for i in 0..MAX_PAGE_MODULES {
                let u = format!("https://cap.example/p{i}.js");
                st.modules.entries.push(u.clone());
                let _ = st.modules.register_source_with_imports(u, format!("export const p = {i};"), Vec::new());
            }
            let overflow_url = "https://cap.example/overflow.js".to_string();
            st.modules.entries.push(overflow_url.clone());
            st.spawn_module_fetch(1, overflow_url.clone());
            assert!(st.modules.failed.contains(&overflow_url));
            assert!(!st.modules.in_flight.contains(&overflow_url));
            assert!(st.modules.all_settled());
        }
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    fn spawn_worker_for_test(
        tmp_root: &Path,
    ) -> (mpsc::Sender<WorkerCmd>, std::thread::JoinHandle<()>, std::thread::ThreadId) {
        let jar = CookieJar::new(None);
        let ls = OriginStorage::new(None);
        let ext = ExtRuntime::new(tmp_root.to_path_buf(), "en", jar.clone());
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (tid_tx, tid_rx) = mpsc::channel::<std::thread::ThreadId>();
        let worker_tx = cmd_tx.clone();
        let join = std::thread::Builder::new()
            .name("madify-engine-worker-test".into())
            .stack_size(ENGINE_WORKER_STACK_SIZE)
            .spawn(move || {
                run_engine_worker_loop(
                    ext,
                    jar,
                    ls,
                    open_indexed_db_store(None),
                    open_cache_storage_db(None),
                    false,
                    false,
                    (false, 0x00ff_ffff),
                    ("en".into(), false),
                    String::new(),
                    cmd_rx,
                    worker_tx,
                    false,
                    Some(tid_tx),
                );
            })
            .expect("spawn test engine worker");
        let worker_tid = tid_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("worker thread id");
        (cmd_tx, join, worker_tid)
    }

    #[test]
    fn phase1b_engine_worker_thread_commits_display_list_off_ui_thread() {
        crate::gfx::startup();
        let tmp_root = std::env::temp_dir().join(format!("madify_phase1b_worker_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&tmp_root).unwrap();

        let caller_tid = std::thread::current().id();
        let (tx, join, worker_tid) = spawn_worker_for_test(&tmp_root);
        assert_ne!(worker_tid, caller_tid, "engine worker must run off the caller/UI thread");

        let test_key: isize = 0x51B2_0001;
        let test_tab_id: u64 = 9951;
        engine_bridge::UI_TABS.with(|m| {
            m.borrow_mut().insert(
                test_key,
                engine_bridge::UiTabState::new(HWND(std::ptr::null_mut()), test_tab_id, 0x00ff_ffff),
            );
        });

        let tab_jar = CookieJar::new(None);
        let _ = tx.send(WorkerCmd::CreatePage {
            hwnd_key: test_key,
            tab_id: test_tab_id,
            private: false,
            burn: false,
            w: 400,
            h: 300,
            dpi: 96,
            jar: tab_jar,
        });
        let _ = tx.send(WorkerCmd::Input {
            hwnd_key: test_key,
            ev: InputEvent::Resize { w: 400, h: 300, dpi: 96 },
        });
        let _ = tx.send(WorkerCmd::PageOp {
            hwnd_key: test_key,
            cmd: PageCmd::Navigate(
                "data:text/html,<html><body style='background:#224466'><h1>Off-Thread GPU</h1></body></html>".into(),
            ),
        });

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut committed = None;
        while Instant::now() < deadline {
            engine_bridge::drain_ui_msgs(Some(&tx));
            if let Some(frame) = engine_bridge::with_ui_tab(test_key, |t| t.committed.clone()).flatten() {
                if frame.display_list.width == 400
                    && frame.display_list.height == 300
                    && !frame.display_list.cmds.is_empty()
                {
                    committed = Some(frame);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let frame = committed.expect("expected UiMsg::CommitFrame from Engine Worker within 3s");
        assert_eq!(frame.display_list.width, 400);
        assert_eq!(frame.display_list.height, 300);
        assert!(!frame.display_list.cmds.is_empty());

        engine_bridge::remove_ui_tab(test_key);
        let _ = tx.send(WorkerCmd::Shutdown);
        drop(tx);
        join.join().expect("engine worker thread clean join");
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    fn find_layout_box_by_node<'a>(b: &'a LayoutBox, id: NodeId) -> Option<&'a LayoutBox> {
        if b.node == id {
            return Some(b);
        }
        for c in &b.children {
            if let Some(found) = find_layout_box_by_node(c, id) {
                return Some(found);
            }
        }
        None
    }

    #[test]
    fn phase2b_overflow_scroll_triggers_zero_relayouts() {
        crate::gfx::startup();
        let tmp_root = std::env::temp_dir().join(format!("madify_phase2b_scroll_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&tmp_root).unwrap();
        let env = make_test_env(&tmp_root);
        let html_src = "<!doctype html><html><body style='margin:0'><div id='sc' style='width:200px;height:100px;overflow-y:auto'><div style='height:600px'>tall</div></div></body></html>";
        let hwnd_key: isize = 971;
        let page = make_test_page(&env, 971, hwnd_key, "https://scroll.example/", html_src);
        PAGES.with(|m| {
            m.borrow_mut().insert(hwnd_key, Rc::clone(&page));
        });

        let (sc_id, before) = {
            let mut st = page.borrow_mut();
            st.relayout();
            let sc_id = st.doc.borrow().get_element_by_id("sc").expect("sc element");
            let before = st.relayout_count;
            assert!(before >= 1);

            assert!(st.apply_box_scroll_in_place(sc_id, 0.0, 120.0));
            assert_eq!(st.relayout_count, before);
            assert!(st.frame_dirty);
            let &(sx, sy) = st.box_scrolls.get(&sc_id).expect("box_scrolls updated");
            assert_eq!(sx, 0.0);
            assert!((sy - 120.0).abs() < 0.5, "expected scroll_y ~120, got {sy}");
            assert_eq!(st.layout_bridge.borrow().box_scrolls.get(&sc_id).copied(), Some((sx, sy)));
            let sc_box = find_layout_box_by_node(st.layout.as_ref().expect("layout"), sc_id).expect("sc layout box");
            assert!((sc_box.scroll_y - 120.0).abs() < 0.5 && sc_box.scroll_y > 0.0);

            assert!(st.apply_box_scroll_in_place(sc_id, 0.0, 9999.0));
            assert_eq!(st.relayout_count, before);
            let &(_, clamped_sy) = st.box_scrolls.get(&sc_id).expect("clamped box_scrolls");
            assert!((clamped_sy - 500.0).abs() < 1.0, "expected clamped scroll_y ~500, got {clamped_sy}");
            let sc_box_clamped = find_layout_box_by_node(st.layout.as_ref().expect("layout"), sc_id).expect("sc layout box");
            assert!((sc_box_clamped.scroll_y - clamped_sy).abs() < 0.5);

            assert!(st.apply_box_scroll_in_place(sc_id, 0.0, 50.0));
            (sc_id, before)
        };

        handle_worker_input(
            &env,
            hwnd_key,
            InputEvent::Wheel {
                x: 50,
                y: 50,
                delta: -120,
                mods: InputMods::default(),
                dpi: 96,
            },
        );
        {
            let st = page.borrow();
            assert_eq!(st.relayout_count, before);
            let &(_, wheel_sy) = st.box_scrolls.get(&sc_id).expect("wheel box_scrolls");
            assert!(wheel_sy > 50.0, "expected wheel scroll_y > 50, got {wheel_sy}");
            let sc_box = find_layout_box_by_node(st.layout.as_ref().expect("layout"), sc_id).expect("sc layout box");
            assert!((sc_box.scroll_y - wheel_sy).abs() < 0.5 && sc_box.scroll_y > 50.0);
        }

        PAGES.with(|m| {
            m.borrow_mut().remove(&hwnd_key);
        });
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn phase2b_persistent_style_index_and_incremental_relayout() {
        crate::gfx::startup();
        let tmp_root = std::env::temp_dir().join(format!("madify_phase2b_restyle_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&tmp_root).unwrap();
        let env = make_test_env(&tmp_root);
        let html_src = "<!doctype html><html><head><style>body{margin:0;}.sec{width:300px;height:100px;color:#112233;}.leaf{color:#112233;}</style></head><body><div id='s1' class='sec'><div id='leaf1' class='leaf'>Section 1</div></div><div id='s2' class='sec'><div id='leaf2' class='leaf'>Section 2</div></div><div id='s3' class='sec'><div id='leaf3' class='leaf'>Section 3</div></div></body></html>";
        let page = make_test_page(&env, 972, 972, "https://inc.example/", html_src);

        {
            let mut st = page.borrow_mut();
            st.relayout();
            assert!(st.compiled_style_index.is_some());
            assert!(st.layout_cache.len() > 0);
            let initial_relayouts = st.relayout_count;
            assert_eq!(initial_relayouts, 1);

            let (s1_id, s2_id, leaf1_id) = {
                let d = st.doc.borrow();
                (
                    d.get_element_by_id("s1").expect("s1"),
                    d.get_element_by_id("s2").expect("s2"),
                    d.get_element_by_id("leaf1").expect("leaf1"),
                )
            };

            st.doc.borrow_mut().set_attr(leaf1_id, "style", "color: red");
            st.relayout();
            assert_eq!(st.relayout_count, initial_relayouts);
            let leaf1_box = find_layout_box_by_node(st.layout.as_ref().expect("layout"), leaf1_id).expect("leaf1 box");
            assert_eq!(leaf1_box.style.color, css::Color { r: 255, g: 0, b: 0, a: 255 });
            assert_eq!(st.layout_bridge.borrow().styles[leaf1_id.0].color, css::Color { r: 255, g: 0, b: 0, a: 255 });

            let hits_before = st.layout_cache.hits();
            st.doc.borrow_mut().set_attr(s1_id, "style", "height: 250px");
            st.relayout();
            assert_eq!(st.relayout_count, initial_relayouts + 1);
            assert!(st.layout_cache.hits() > hits_before);
            let s1_box = find_layout_box_by_node(st.layout.as_ref().expect("layout"), s1_id).expect("s1 box");
            let s2_box = find_layout_box_by_node(st.layout.as_ref().expect("layout"), s2_id).expect("s2 box");
            assert!((s1_box.rect.h - 250.0).abs() < 1.0, "expected s1 height ~250, got {}", s1_box.rect.h);
            assert!((s2_box.rect.y - 250.0).abs() < 1.0, "expected s2 y ~250, got {}", s2_box.rect.y);
        }

        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn phase4a_engine_csp_blocks_inline_script_and_disallowed_origin_and_xfo() {
        crate::gfx::startup();
        let tmp_root = std::env::temp_dir().join(format!("madify_phase4a_csp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&tmp_root).unwrap();
        let env = make_test_env(&tmp_root);
        let page = make_test_page(&env, 973, 973, "about:blank", "");

        let html_src = concat!(
            "<!doctype html><html><head>",
            "<link rel=\"icon\" href=\"data:image/png;base64,\">",
            "<link rel=\"stylesheet\" href=\"https://evil.example/a.css\">",
            "<style>.blocked { color: red; }</style>",
            "<script>globalThis.badInline = 1;</script>",
            "<script nonce=\"abc123\">globalThis.goodInline = 42;</script>",
            "<script src=\"https://evil.example/x.js\"></script>",
            "</head><body>",
            "<img src=\"https://evil.example/pic.png\">",
            "<iframe id=\"f1\"></iframe>",
            "</body></html>"
        );
        let resp = HttpResponse {
            final_url: "https://app.example/index.html".into(),
            status: 200,
            status_text: "OK".into(),
            headers: vec![(
                "Content-Security-Policy".into(),
                "default-src 'self'; script-src 'nonce-abc123'".into(),
            )],
            content_type: "text/html; charset=utf-8".into(),
            content_disposition: String::new(),
            content_length: Some(html_src.len() as u64),
            content_range: String::new(),
            redirected: false,
            body: html_src.as_bytes().to_vec(),
        };

        {
            let mut st = page.borrow_mut();
            let seq = st.nav_seq;
            st.on_page_loaded(seq, "https://app.example/index.html".into(), Ok(resp), None);

            assert!(!st.csp.is_empty());
            assert_eq!(st.js.eval("typeof globalThis.badInline").unwrap().to_str_val(), "undefined");
            assert_eq!(st.js.eval("globalThis.goodInline").unwrap().to_str_val(), "42");
            assert_eq!(
                st.js.eval("try { eval('1+1'); 'ok'; } catch (e) { e.name; }").unwrap().to_str_val(),
                "EvalError"
            );

            assert!(!st.csp_allows_url(CspDirective::ScriptSrcElem, "https://evil.example/x.js"));
            assert!(st.waiting_script.is_none());
            assert!(st.pending_scripts.is_empty());
            assert!(!st.requested_css.contains("https://evil.example/a.css"));
            assert!(!st.requested_images.contains("https://evil.example/pic.png"));
            assert!(!st.sheets.iter().any(|(o, _)| matches!(o, Some((a, _)) if a == "__page__")));

            assert!(st.csp_allows_url(CspDirective::StyleSrcElem, "https://app.example/app.css"));
            assert!(st.csp_allows_url(CspDirective::ImgSrc, "https://app.example/logo.png"));
            assert!(st.csp_allows_url(CspDirective::ConnectSrc, "https://app.example/api"));
            assert!(!st.csp_allows_url(CspDirective::ConnectSrc, "https://evil.example/api"));

            st.js
                .eval("globalThis.fetchBlocked = ''; fetch('https://evil.example/api').catch(e => { globalThis.fetchBlocked = e.message; });")
                .unwrap();
            st.flush_js_all();
            assert!(st.js.eval("globalThis.fetchBlocked").unwrap().to_str_val().contains("Failed to fetch"));

            let f1 = st.doc.borrow().get_element_by_id("f1").expect("f1 iframe");
            assert!(st.on_iframe_loaded(
                seq,
                f1,
                "https://other.example/embed".into(),
                "<html><body>secret</body></html>".into(),
                None,
                vec![("X-Frame-Options".into(), "SAMEORIGIN".into())],
                true,
            ));
            {
                let sf = st.subframes.get(&f1).expect("blocked subframe");
                assert_eq!(sf.url, "about:blank");
                assert!(!sf.doc.borrow().text_content(sf.doc.borrow().root).contains("secret"));
            }

            assert!(st.on_iframe_loaded(
                seq,
                f1,
                "https://app.example/inner".into(),
                "<html><body>allowed</body></html>".into(),
                None,
                vec![("X-Frame-Options".into(), "SAMEORIGIN".into())],
                true,
            ));
            {
                let sf = st.subframes.get(&f1).expect("allowed subframe");
                assert_eq!(sf.url, "https://app.example/inner");
                assert!(sf.doc.borrow().text_content(sf.doc.borrow().root).contains("allowed"));
            }

            assert!(st.on_iframe_loaded(
                seq,
                f1,
                "https://app.example/fa-none".into(),
                "<html><body>hidden</body></html>".into(),
                None,
                vec![("Content-Security-Policy".into(), "frame-ancestors 'none'".into())],
                true,
            ));
            {
                let sf = st.subframes.get(&f1).expect("fa-blocked subframe");
                assert_eq!(sf.url, "about:blank");
                assert!(!sf.doc.borrow().text_content(sf.doc.borrow().root).contains("hidden"));
            }

            assert!(st.on_iframe_loaded(
                seq,
                f1,
                "https://app.example/fa-allow".into(),
                "<html><body>visible</body></html>".into(),
                None,
                vec![
                    ("Content-Security-Policy".into(), "frame-ancestors https://app.example".into()),
                    ("X-Frame-Options".into(), "DENY".into()),
                ],
                true,
            ));
            {
                let sf = st.subframes.get(&f1).expect("fa-allowed subframe");
                assert_eq!(sf.url, "https://app.example/fa-allow");
                assert!(sf.doc.borrow().text_content(sf.doc.borrow().root).contains("visible"));
            }
        }

        register_host_rpc_waiters(
            &env,
            &JsTarget::Background("ext_perm".into()),
            &[HostCmd::PermissionsRequest {
                ext_id: "ext_perm".into(),
                ext_name: "PermExt".into(),
                permissions: vec!["tabs".into()],
                origins: Vec::new(),
                reply_id: 9731,
            }],
        );
        assert!(env.host_rpc_waiters.borrow().contains_key(&9731));

        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn phase5b_engine_uia_site_isolation_and_mv3_sw_hibernation() {
        let tmp_root = std::env::temp_dir().join(format!(
            "madify_phase5b_engine_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);
        let mv3_dir = tmp_root.join("ext_mv3");
        let mv2_dir = tmp_root.join("ext_mv2");
        std::fs::create_dir_all(&mv3_dir).unwrap();
        std::fs::create_dir_all(&mv2_dir).unwrap();
        std::fs::write(
            mv3_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Phase5bSw","version":"1.0","background":{"service_worker":"sw.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            mv3_dir.join("sw.js"),
            concat!(
                "globalThis.bootCount = (globalThis.bootCount || 0) + 1;\n",
                "chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {",
                "  if (msg && msg.ping) { sendResponse({ pong: msg.ping + 1, woke: true }); }",
                "});\n",
                "chrome.runtime.onConnect.addListener(port => { globalThis.lastPort = port.name; });\n"
            ),
        )
        .unwrap();
        std::fs::write(
            mv2_dir.join("manifest.json"),
            r#"{"manifest_version":2,"name":"Phase5bMv2","version":"1.0","background":{"scripts":["bg.js"]}}"#,
        )
        .unwrap();
        std::fs::write(mv2_dir.join("bg.js"), "globalThis.mv2Alive = true;").unwrap();

        let env = make_test_env(&tmp_root);
        ACTIVE_ENV.with(|s| *s.borrow_mut() = Some(env.clone()));

        let hwnd_gh: isize = 9501;
        let hwnd_ex: isize = 9502;
        let hwnd_gh_api: isize = 9503;
        let page_gh = make_test_page(&env, 9501, hwnd_gh, "about:blank", "");
        let page_ex = make_test_page(&env, 9502, hwnd_ex, "about:blank", "");
        let page_gh_api = make_test_page(&env, 9503, hwnd_gh_api, "about:blank", "");
        PAGES.with(|m| {
            let mut map = m.borrow_mut();
            map.insert(hwnd_gh, page_gh.clone());
            map.insert(hwnd_ex, page_ex.clone());
            map.insert(hwnd_gh_api, page_gh_api.clone());
        });

        let gh_html = concat!(
            "<!doctype html><html><head><title>Madify UIA Live</title></head>",
            "<body style=\"margin:0;\">",
            "<h1 id=\"hdr\">Live Accessibility Tree</h1>",
            "<a id=\"docs-link\" href=\"https://example.com/docs\">Documentation</a>",
            "<button id=\"run-btn\">Run Action</button>",
            "<input id=\"query-box\" type=\"text\" aria-label=\"Search\" value=\"phase5b\" />",
            "</body></html>"
        );
        let mk_resp = |final_url: &str, body: &str| HttpResponse {
            final_url: final_url.to_string(),
            status: 200,
            status_text: "OK".into(),
            headers: Vec::new(),
            content_type: "text/html; charset=utf-8".into(),
            content_disposition: String::new(),
            content_length: Some(body.len() as u64),
            content_range: String::new(),
            redirected: false,
            body: body.as_bytes().to_vec(),
        };

        {
            let mut st = page_gh.borrow_mut();
            let seq = st.nav_seq;
            st.on_page_loaded(
                seq,
                "https://github.com/madriztra/Madify".into(),
                Ok(mk_resp("https://github.com/madriztra/Madify", gh_html)),
                None,
            );
        }
        {
            let mut st = page_ex.borrow_mut();
            let seq = st.nav_seq;
            st.on_page_loaded(
                seq,
                "https://example.com/index.html".into(),
                Ok(mk_resp(
                    "https://example.com/index.html",
                    "<!doctype html><html><head><title>Example</title></head><body><p>Hello</p></body></html>",
                )),
                None,
            );
        }
        {
            let mut st = page_gh_api.borrow_mut();
            let seq = st.nav_seq;
            st.on_page_loaded(
                seq,
                "https://api.github.com/repos".into(),
                Ok(mk_resp(
                    "https://api.github.com/repos",
                    "<!doctype html><html><head><title>API</title></head><body><p>Repos</p></body></html>",
                )),
                None,
            );
        }

        // 1. Verify cross-origin site isolation, same-site grouping, and crash isolation.
        let (gh_site, ex_site) = {
            let sites = env.site_instances.borrow();
            assert_eq!(sites.instance_count(), 2);
            assert_eq!(sites.tab_count(), 3);
            let k_gh = sites.site_for_tab(hwnd_gh).expect("github site").clone();
            let k_ex = sites.site_for_tab(hwnd_ex).expect("example site").clone();
            let k_api = sites.site_for_tab(hwnd_gh_api).expect("api.github site").clone();
            assert_eq!(k_gh, k_api);
            assert_ne!(k_gh, k_ex);
            assert_eq!(k_gh.site, "github.com");
            assert_eq!(k_ex.site, "example.com");
            (k_gh, k_ex)
        };
        assert_eq!(record_tab_site_crash(&env, hwnd_gh, None), 1);
        {
            let sites = env.site_instances.borrow();
            assert_eq!(sites.get_instance(&gh_site).unwrap().crash_count, 1);
            assert_eq!(sites.get_instance(&ex_site).unwrap().crash_count, 0);
        }

        // 2. Verify live UIA snapshot published from real HTML + Layout.
        let snap = os_uia::get_uia_snapshot(hwnd_gh).expect("UIA snapshot for github tab");
        assert_eq!(snap.title, "Madify UIA Live");
        assert_eq!(snap.url, "https://github.com/madriztra/Madify");
        assert_eq!(snap.nodes[0].control_type_id, os_uia::UiaRole::Document.control_type_id());
        assert!(snap
            .nodes
            .iter()
            .any(|n| n.heading_level == Some(1) && n.name.contains("Live Accessibility Tree")));
        assert!(snap
            .nodes
            .iter()
            .any(|n| n.control_type_id == os_uia::UiaRole::Hyperlink.control_type_id()
                && n.automation_id == "docs-link"));
        assert!(snap
            .nodes
            .iter()
            .any(|n| n.control_type_id == os_uia::UiaRole::Button.control_type_id()
                && n.automation_id == "run-btn"));
        assert!(snap
            .nodes
            .iter()
            .any(|n| n.control_type_id == os_uia::UiaRole::Edit.control_type_id()
                && n.automation_id == "query-box"
                && n.value.as_deref() == Some("phase5b")));

        // Verify clean teardown removes UIA snapshots and site instances.
        close_page_local(hwnd_gh);
        assert!(os_uia::get_uia_snapshot(hwnd_gh).is_none());
        assert!(env.site_instances.borrow().site_for_tab(hwnd_gh).is_none());
        assert_eq!(env.site_instances.borrow().instance_count(), 2);
        close_page_local(hwnd_gh_api);
        assert!(os_uia::get_uia_snapshot(hwnd_gh_api).is_none());
        assert_eq!(env.site_instances.borrow().instance_count(), 1);
        close_page_local(hwnd_ex);
        assert!(os_uia::get_uia_snapshot(hwnd_ex).is_none());
        assert_eq!(env.site_instances.borrow().instance_count(), 0);
        assert_eq!(env.site_instances.borrow().tab_count(), 0);

        // 3. Verify MV3 SW 30s idle hibernation, port/timer keepalive, and transparent revival.
        sync_exts_local(
            &env,
            vec![
                ("ext_mv3".into(), mv3_dir.clone(), true, false),
                ("ext_mv2".into(), mv2_dir.clone(), true, false),
            ],
        );
        assert!(env.bg_engines.borrow().contains_key("ext_mv3"));
        assert!(env.bg_engines.borrow().contains_key("ext_mv2"));
        assert!(env.sw_hibernation.borrow().state("ext_mv3").is_some());
        assert!(env.sw_hibernation.borrow().state("ext_mv2").is_none());

        let t0 = Instant::now();
        assert_eq!(hibernate_idle_mv3_workers(&env, t0 + Duration::from_secs(10)), 0);
        assert!(env.bg_engines.borrow().contains_key("ext_mv3"));

        assert_eq!(hibernate_idle_mv3_workers(&env, t0 + Duration::from_secs(35)), 1);
        assert!(!env.bg_engines.borrow().contains_key("ext_mv3"));
        assert!(env.bg_engines.borrow().contains_key("ext_mv2"));
        assert!(env.sw_hibernation.borrow().is_hibernated("ext_mv3"));
        assert_eq!(env.sw_hibernation.borrow().stats("ext_mv3"), Some((true, 1, 0)));

        // Subsequent message from an extension popup transparently revives the hibernated MV3 SW.
        let hwnd_pop: isize = 9510;
        let popup = make_test_page(
            &env,
            9510,
            hwnd_pop,
            "chrome-extension://ext_mv3/popup.html",
            "<html><body>popup</body></html>",
        );
        PAGES.with(|m| { m.borrow_mut().insert(hwnd_pop, popup.clone()); });
        PAGE_META.with(|m| {
            m.borrow_mut().insert(hwnd_pop, (9510, Some("ext_mv3".to_string())));
        });
        {
            let mut st = popup.borrow_mut();
            st.js
                .eval("globalThis.reply = 0; chrome.runtime.sendMessage({ ping: 99 }).then(r => { globalThis.reply = r.pong; });")
                .unwrap();
            st.flush_js_all();
            assert_eq!(st.js.eval("globalThis.reply").unwrap().to_str_val(), "100");
        }
        assert!(env.bg_engines.borrow().contains_key("ext_mv3"));
        assert!(!env.sw_hibernation.borrow().is_hibernated("ext_mv3"));
        assert_eq!(env.sw_hibernation.borrow().stats("ext_mv3"), Some((false, 1, 1)));

        // Active open port keeps MV3 SW awake past idle timeout; closing tab releases port.
        {
            let mut st = popup.borrow_mut();
            st.js
                .eval("globalThis.keepPort = chrome.runtime.connect({ name: 'keepalive' });")
                .unwrap();
            st.flush_js_all();
        }
        assert_eq!(env.sw_hibernation.borrow().state("ext_mv3").unwrap().active_ports, 1);
        assert_eq!(hibernate_idle_mv3_workers(&env, Instant::now() + Duration::from_secs(35)), 0);
        assert!(env.bg_engines.borrow().contains_key("ext_mv3"));
        assert!(!env.sw_hibernation.borrow().is_hibernated("ext_mv3"));

        close_page_local(hwnd_pop);
        assert_eq!(env.sw_hibernation.borrow().state("ext_mv3").unwrap().active_ports, 0);
        assert_eq!(hibernate_idle_mv3_workers(&env, Instant::now() + Duration::from_secs(35)), 1);
        assert!(!env.bg_engines.borrow().contains_key("ext_mv3"));
        assert_eq!(env.sw_hibernation.borrow().stats("ext_mv3"), Some((true, 2, 1)));

        // Pending JS timer also prevents hibernation.
        let _ = with_bg(&env, "ext_mv3", |bg| {
            let _ = bg.eval("setTimeout(() => {}, 60000);");
        });
        assert!(env.bg_engines.borrow().contains_key("ext_mv3"));
        assert_eq!(hibernate_idle_mv3_workers(&env, Instant::now() + Duration::from_secs(35)), 0);
        assert!(env.bg_engines.borrow().contains_key("ext_mv3"));
        assert!(!env.sw_hibernation.borrow().is_hibernated("ext_mv3"));

        clear_local_engine_state();
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn phase6b_dynamic_import_referrer_and_self_import_module_graph() {
        crate::gfx::startup();
        assert_eq!(PAGE_JS_EXEC_BUDGET_MS, 10_000);

        let mut js = JsEngine::new(None, "https://cdn.example/index.html", None, None);
        let mut mg = ModuleGraph::default();

        let core_url = "https://cdn.example/assets/core.js".to_string();
        mg.entries.push(core_url.clone());
        let self_deps = mg.register_source(
            core_url.clone(),
            "import * as selfNs from './core.js'; export const coreReady = 7; globalThis.coreSelfVal = coreReady;".into(),
        );
        assert!(self_deps.is_empty());
        assert!(mg.imports.get(&core_url).is_some_and(|v| v.is_empty()));
        let yielded_self = mg.eval_ready_sliced(&mut js, Duration::from_millis(TICK_ENGINE_BUDGET_MS), 2);
        assert!(!yielded_self);
        assert!(mg.namespaces.contains_key(&core_url));
        assert!(!mg.failed.contains(&core_url));
        assert!(mg.sources.is_empty());
        assert!(mg.all_settled());
        assert_eq!(js.eval("globalThis.coreSelfVal").unwrap().to_str_val(), "7");

        let a_url = "https://cdn.example/assets/a.js".to_string();
        let b_url = "https://cdn.example/assets/b.js".to_string();
        mg.entries.push(a_url.clone());
        let a_deps = mg.register_source(
            a_url.clone(),
            "import { bVal } from './b.js'; export const aVal = 10; globalThis.cycleSum = aVal + bVal;".into(),
        );
        assert_eq!(a_deps, vec![b_url.clone()]);
        let b_deps = mg.register_source(
            b_url.clone(),
            "import { aVal } from './a.js'; export const bVal = 32; globalThis.bOnly = bVal;".into(),
        );
        assert!(b_deps.is_empty());
        let mut steps = 0usize;
        loop {
            let more = mg.eval_ready_sliced(&mut js, Duration::from_millis(TICK_ENGINE_BUDGET_MS), 1);
            steps += 1;
            if !more || steps >= 10 {
                break;
            }
        }
        assert!(!mg.has_deferred_evals);
        assert!(mg.namespaces.contains_key(&a_url));
        assert!(mg.namespaces.contains_key(&b_url));
        assert!(!mg.failed.contains(&a_url));
        assert!(!mg.failed.contains(&b_url));
        assert!(mg.all_settled());
        assert_eq!(js.eval("globalThis.bOnly").unwrap().to_str_val(), "32");
        assert_eq!(js.eval("globalThis.cycleSum").unwrap().to_str_val(), "42");

        let tmp_root = std::env::temp_dir().join(format!("madify_phase6b_mod_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&tmp_root).unwrap();
        let env = make_test_env(&tmp_root);
        let page = make_test_page(
            &env,
            968,
            968,
            "https://app.example/index.html",
            "<!doctype html><html><body></body></html>",
        );
        {
            let mut st = page.borrow_mut();
            assert_eq!(st.js.ctx.exec_budget_ms, PAGE_JS_EXEC_BUDGET_MS);

            let runtime_url = "https://cdn.example/assets/runtime.js".to_string();
            let chunk_url = "https://cdn.example/assets/chunk.js".to_string();
            let mapped_url = "https://app.example/mapped.js".to_string();
            let doc_chunk_url = "https://app.example/doc-chunk.js".to_string();
            let wrong_doc_chunk_url = "https://app.example/chunk.js";

            st.modules.add_import_map_json(
                r#"{"imports":{"mapped-mod":"/mapped.js"}}"#,
                Some("https://app.example/index.html"),
            );
            assert!(st.modules.register_source(chunk_url.clone(), "export const answer = 42;".into()).is_empty());
            assert!(st.modules.register_source(mapped_url.clone(), "export const mappedVal = 8;".into()).is_empty());
            assert!(st.modules.register_source(doc_chunk_url.clone(), "export const docVal = 9;".into()).is_empty());
            st.modules.entries.push(runtime_url.clone());
            assert!(st
                .modules
                .register_source(
                    runtime_url.clone(),
                    concat!(
                        "globalThis.dynChunkAnswer = 0; globalThis.dynMappedVal = 0;",
                        "import('./chunk.js').then(m => { globalThis.dynChunkAnswer = m.answer; });",
                        "import('mapped-mod').then(m => { globalThis.dynMappedVal = m.mappedVal; });"
                    )
                    .into(),
                )
                .is_empty());

            {
                let s = &mut *st;
                s.modules.eval_ready(&mut s.js);
            }
            assert_eq!(st.js.ctx.pending_mod_imports.len(), 2);
            assert_eq!(st.js.ctx.pending_mod_imports[0].0, "./chunk.js");
            assert_eq!(st.js.ctx.pending_mod_imports[0].1.as_deref(), Some(runtime_url.as_str()));
            assert_eq!(st.js.ctx.pending_mod_imports[1].0, "mapped-mod");
            assert_eq!(st.js.ctx.pending_mod_imports[1].1.as_deref(), Some(runtime_url.as_str()));

            st.flush_js_all();
            while st.modules.has_deferred_evals {
                let s = &mut *st;
                let _ = s.modules.eval_ready_sliced(&mut s.js, Duration::from_millis(TICK_ENGINE_BUDGET_MS), 2);
            }
            assert!(st.modules.namespaces.contains_key(&chunk_url));
            assert!(st.modules.namespaces.contains_key(&mapped_url));
            assert!(!st.modules.requested.contains(wrong_doc_chunk_url));
            assert!(!st.modules.failed.contains(wrong_doc_chunk_url));
            assert_eq!(st.js.eval("globalThis.dynChunkAnswer").unwrap().to_str_val(), "42");
            assert_eq!(st.js.eval("globalThis.dynMappedVal").unwrap().to_str_val(), "8");

            st.js
                .eval("globalThis.docChunkVal = 0; import('./doc-chunk.js').then(m => { globalThis.docChunkVal = m.docVal; });")
                .unwrap();
            st.flush_js_all();
            assert!(st.modules.namespaces.contains_key(&doc_chunk_url));
            assert_eq!(st.js.eval("globalThis.docChunkVal").unwrap().to_str_val(), "9");
        }
        let _ = std::fs::remove_dir_all(&tmp_root);
    }
}
