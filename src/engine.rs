use crate::app::{key_to_cmd, main_hwnd_raw, post, post_cross, CrossEv, Ev, ExtEv, WM_ENGINE};
use crate::gfx::{Canvas, Image, Surface};
use crate::web::css::{self, CssSheet, CursorKind};
use crate::web::dom::{Document, NodeId};
use crate::web::ext_runtime::ExtRuntime;
use crate::web::html;
use crate::web::js::JsEngine;
use crate::web::layout::{self, extract_selected_text, hit_test, LayoutBox};
use crate::web::net::{self, CookieJar, HttpRequest, HttpResponse, StoredCookie, ERR_DNS, ERR_TIMEOUT, ERR_TLS};
use crate::web::paint::{render_page, FontCache, GdiMetrics};
use crate::web::url::{encode_form_component, ParsedUrl};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2};
use windows::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VIRTUAL_KEY, VK_BACK, VK_C, VK_CONTROL, VK_DOWN, VK_NEXT, VK_PRIOR,
    VK_RETURN, VK_SPACE, VK_UP, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, LoadCursorW, MoveWindow,
    PostMessageW, SetCursor, ShowWindow, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDC_NO, SW_HIDE, SW_SHOW,
    WINDOW_EX_STYLE, WM_CHAR, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SIZE, WM_SYSKEYDOWN, WS_CHILD,
    WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};

pub use crate::web::net::DlOp;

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
        500..=599 | 4 => Some(("Situs ini tidak bisa dihubungi", "Periksa koneksi internet, lalu coba lagi")),
        _ => None,
    }
}

pub struct EngineEnv {
    pub ext: Arc<ExtRuntime>,
    pub jar: Arc<CookieJar>,
    bg_engines: RefCell<HashMap<String, JsEngine>>,
    net_rx: RefCell<mpsc::Receiver<NetEvent>>,
    net_tx: mpsc::Sender<NetEvent>,
}

pub type Env = Rc<EngineEnv>;

enum NetEvent {
    PageLoaded { tab_id: u64, seq: u64, url: String, result: Result<HttpResponse, net::NetErr> },
    CssLoaded { tab_id: u64, seq: u64, css: String },
    ImgLoaded { tab_id: u64, seq: u64, src: String, bytes: Vec<u8> },
    ScriptLoaded { tab_id: u64, seq: u64, code: String },
    FaviconLoaded { tab_id: u64, bytes: Vec<u8> },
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

pub fn create_env(dir: &Path, dns: &str, _grab: &str, _lean: bool) -> windows::core::Result<()> {
    DNS_ON.with(|d| *d.borrow_mut() = dns.into());
    sync_adblock_flag();
    let cookie_file = dir.join("cookies.json");
    let jar = CookieJar::new(Some(cookie_file));
    let ext = ExtRuntime::new(dir.to_path_buf(), crate::lang::code());
    let (net_tx, net_rx) = mpsc::channel();
    let env = Rc::new(EngineEnv {
        ext,
        jar,
        bg_engines: RefCell::new(HashMap::new()),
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
        PAGES.with(|p| {
            p.borrow_mut().remove(&(self.hwnd.0 as isize));
        });
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

struct PageState {
    tab_id: u64,
    hwnd: HWND,
    env: Env,
    jar: Arc<CookieJar>,
    doc: Rc<RefCell<Document>>,
    sheets: Vec<CssSheet>,
    layout: Option<LayoutBox>,
    total_h: f32,
    images: HashMap<String, Rc<Image>>,
    js: JsEngine,
    history: Vec<String>,
    hist_idx: usize,
    url: String,
    nav_seq: u64,
    scroll_y: f32,
    zoom: f32,
    dark: bool,
    vw: i32,
    vh: i32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    cursor: CursorKind,
    drag_start: Option<f32>,
    selection: Option<(f32, f32)>,
    fonts: FontCache,
    tr_orig: HashMap<NodeId, String>,
    tr_active: bool,
    reader_orig_html: Option<String>,
}

impl PageState {
    fn relayout(&mut self) {
        let styles = css::compute_styles(
            &self.doc.borrow(),
            &self.sheets,
            self.dark,
            self.vw.max(1) as f32,
            self.vh.max(1) as f32,
            self.hovered,
            self.focused,
        );
        let (root, total_h) = layout::build_layout(
            &self.doc.borrow(),
            &styles,
            self.vw.max(1) as f32,
            self.zoom,
            self.focused,
            &GdiMetrics,
        );
        self.layout = Some(root);
        self.total_h = total_h;
        let max_scroll = (self.total_h - self.vh.max(1) as f32).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn flush_js_host_cmds(&mut self) {
        for cmd in self.js.ctx.host_cmds.drain(..) {
            post_cross(CrossEv::ExtRpc(cmd));
        }
        if let Some(next_url) = self.js.ctx.nav_request.take() {
            if let Some(base) = ParsedUrl::parse(&self.url) {
                if let Some(resolved) = base.resolve(&next_url) {
                    self.navigate(&resolved.raw, true);
                }
            }
        }
    }

    fn navigate(&mut self, raw_url: &str, push_hist: bool) {
        self.nav_seq += 1;
        let seq = self.nav_seq;
        self.url = raw_url.to_string();
        self.scroll_y = 0.0;
        self.selection = None;
        self.focused = None;
        self.tr_orig.clear();
        self.tr_active = false;
        self.reader_orig_html = None;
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

    fn on_page_loaded(&mut self, seq: u64, _req_url: String, result: Result<HttpResponse, net::NetErr>) {
        if seq != self.nav_seq {
            return;
        }
        let resp = match result {
            Ok(r) => r,
            Err(e) => {
                post(Ev::Loaded(self.tab_id, false, e.code));
                return;
            }
        };

        let ct = resp.content_type.to_ascii_lowercase();
        let cd = resp.content_disposition.to_ascii_lowercase();
        if let Some(item) = crate::media::classify_response(
            &resp.final_url,
            resp.status as i32,
            &ct,
            &resp.body.len().to_string(),
            "",
            &cd,
            &self.url,
            "",
            "",
            "",
        ) {
            post(Ev::MediaFound(self.tab_id, item));
        }
        if cd.contains("attachment")
            || (!ct.is_empty()
                && !ct.contains("html")
                && !ct.contains("xml")
                && !ct.contains("text/")
                && !ct.contains("javascript")
                && !ct.contains("json"))
        {
            start_download(self.tab_id, &resp.final_url, None);
            return;
        }

        self.url = resp.final_url.clone();
        if let Some(last) = self.history.get_mut(self.hist_idx) {
            *last = resp.final_url.clone();
        }
        post(Ev::Source(self.tab_id, resp.final_url.clone(), true));

        let html_text = resp.text();
        let doc = html::parse_html(&html_text);
        let title = doc.title();
        if !title.is_empty() {
            post(Ev::Title(self.tab_id, title));
        }

        let base = ParsedUrl::parse(&resp.final_url);
        let mut sheets: Vec<CssSheet> = doc.inline_styles().into_iter().map(|s| css::parse_css(&s)).collect();
        let ext_css = base.as_ref().map(|b| doc.stylesheet_urls(b)).unwrap_or_default();
        let favs = base.as_ref().map(|b| doc.favicon_urls(b)).unwrap_or_default();
        let scripts = base.as_ref().map(|b| doc.scripts(b)).unwrap_or_default();
        let mut img_srcs = Vec::new();
        if let Some(b) = &base {
            for id in doc.iter_elements(doc.root) {
                if doc.elem(id).is_some_and(|e| e.tag == "img") {
                    if let Some(src) = doc.get_attr(id, "src").filter(|s| !s.is_empty()) {
                        if let Some(resolved) = b.resolve(src) {
                            img_srcs.push((src.to_string(), resolved.raw));
                        }
                    }
                }
            }
        }

        let doc_rc = Rc::new(RefCell::new(doc));
        self.doc = doc_rc.clone();
        self.images.clear();

        let ext_id_opt = base
            .as_ref()
            .filter(|b| b.scheme == "chrome-extension")
            .map(|b| b.host.clone());
        self.js = JsEngine::new(
            Some(doc_rc.clone()),
            &self.url,
            Some(self.env.ext.clone()),
            ext_id_opt.as_deref(),
        );

        // Apply extension content_scripts (document_start / document_end)
        for (_eid, css_list, js_list) in self.env.ext.scripts_for_url(&self.url, "document_start") {
            for c in css_list { sheets.push(css::parse_css(&c)); }
            for j in js_list { let _ = self.js.eval(&j); }
        }
        for (_eid, css_list, js_list) in self.env.ext.scripts_for_url(&self.url, "document_end") {
            for c in css_list { sheets.push(css::parse_css(&c)); }
            for j in js_list { let _ = self.js.eval(&j); }
        }

        self.sheets = sheets;
        post(Ev::Dom(self.tab_id));

        for (src, code) in scripts {
            if let Some(remote_url) = src {
                self.spawn_subresource(seq, remote_url, "script", String::new());
            } else {
                let _ = self.js.eval(&code);
            }
        }

        for (_eid, css_list, js_list) in self.env.ext.scripts_for_url(&self.url, "document_idle") {
            for c in css_list { self.sheets.push(css::parse_css(&c)); }
            for j in js_list { let _ = self.js.eval(&j); }
        }
        self.flush_js_host_cmds();
        let new_title = self.doc.borrow().title();
        if !new_title.is_empty() {
            post(Ev::Title(self.tab_id, new_title));
        }

        self.relayout();
        post(Ev::Loaded(self.tab_id, true, 0));

        for css_url in ext_css.into_iter().take(12) {
            self.spawn_subresource(seq, css_url, "stylesheet", String::new());
        }
        for (raw_src, full_url) in img_srcs.into_iter().take(24) {
            self.spawn_subresource(seq, full_url, "image", raw_src);
        }
        if let Some(fav_url) = favs.into_iter().next().or_else(|| base.map(|b| format!("{}/favicon.ico", b.origin()))) {
            self.spawn_subresource(seq, fav_url, "favicon", String::new());
        }
    }

    fn spawn_subresource(&self, seq: u64, url: String, kind: &'static str, orig_key: String) {
        let tx = self.env.net_tx.clone();
        let jar = self.jar.clone();
        let ext = self.env.ext.clone();
        let tab_id = self.tab_id;
        let initiator = self.url.clone();
        let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
        std::thread::spawn(move || {
            let Ok(resp) = net::fetch(
                &HttpRequest::get(&url),
                &jar,
                &ext,
                adblock,
                Some(&initiator),
                kind,
                &|| { GLOBAL_BLOCK_COUNT.fetch_add(1, Ordering::Relaxed); },
            ) else {
                return;
            };
            if resp.status >= 400 {
                return;
            }
            let ev = match kind {
                "stylesheet" => NetEvent::CssLoaded { tab_id, seq, css: resp.text() },
                "image" => NetEvent::ImgLoaded { tab_id, seq, src: orig_key, bytes: resp.body },
                "script" => NetEvent::ScriptLoaded { tab_id, seq, code: resp.text() },
                "favicon" => NetEvent::FaviconLoaded { tab_id, bytes: resp.body },
                _ => return,
            };
            let _ = tx.send(ev);
            wake_engine();
        });
    }

    fn submit_form(&mut self, form: NodeId, btn: Option<NodeId>) {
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
        let target = if action.is_empty() {
            base.clone()
        } else {
            let Some(r) = base.resolve(&action) else { return };
            r
        };
        if method == "POST" {
            self.nav_seq += 1;
            let seq = self.nav_seq;
            let tx = self.env.net_tx.clone();
            let jar = self.jar.clone();
            let ext = self.env.ext.clone();
            let tab_id = self.tab_id;
            let url_owned = target.raw.clone();
            let adblock = GLOBAL_ADBLOCK.load(Ordering::Relaxed);
            std::thread::spawn(move || {
                let req = HttpRequest {
                    method: "POST".into(),
                    url: url_owned.clone(),
                    body: Some(encoded.into_bytes()),
                    headers: vec![("Content-Type".into(), "application/x-www-form-urlencoded".into())],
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

pub fn tick_engine() {
    BLOCK_COUNT.set(GLOBAL_BLOCK_COUNT.load(Ordering::Relaxed));
    let Some(env) = ACTIVE_ENV.with(|e| e.borrow().clone()) else { return };
    let events: Vec<NetEvent> = {
        let rx = env.net_rx.borrow();
        let mut list = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            list.push(ev);
        }
        list
    };
    if !events.is_empty() {
        PAGES.with(|map| {
            let pages: Vec<Rc<RefCell<PageState>>> = map.borrow().values().cloned().collect();
            for ev in events {
                match ev {
                    NetEvent::PageLoaded { tab_id, seq, url, result } => {
                        if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                            p.borrow_mut().on_page_loaded(seq, url, result);
                        }
                    }
                    NetEvent::CssLoaded { tab_id, seq, css } => {
                        if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                            let mut st = p.borrow_mut();
                            if st.nav_seq == seq {
                                st.sheets.push(css::parse_css(&css));
                                st.relayout();
                            }
                        }
                    }
                    NetEvent::ImgLoaded { tab_id, seq, src, bytes } => {
                        if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                            let mut st = p.borrow_mut();
                            if st.nav_seq == seq {
                                if let Some(img) = Image::from_bytes(&bytes) {
                                    st.images.insert(src, Rc::new(img));
                                    unsafe { let _ = InvalidateRect(Some(st.hwnd), None, false); }
                                }
                            }
                        }
                    }
                    NetEvent::ScriptLoaded { tab_id, seq, code } => {
                        if let Some(p) = pages.iter().find(|p| p.borrow().tab_id == tab_id) {
                            let mut st = p.borrow_mut();
                            if st.nav_seq == seq {
                                let _ = st.js.eval(&code);
                                st.flush_js_host_cmds();
                                st.relayout();
                            }
                        }
                    }
                    NetEvent::FaviconLoaded { tab_id, bytes } => {
                        let img = Image::from_bytes(&bytes);
                        post(Ev::Favicon(tab_id, img, bytes));
                    }
                }
            }
        });
    }
    let _ = env.ext.tick_alarms();
}

pub fn create_view(env: &Env, parent: HWND, id: u64, private: bool) -> windows::core::Result<()> {
    let inst = unsafe { GetModuleHandleW(None)? };
    let child = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            crate::ENGINEWIN,
            PCWSTR::null(),
            WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            0,
            0,
            1,
            1,
            Some(parent),
            None,
            Some(inst.into()),
            None,
        )?
    };
    let jar = if private { CookieJar::new(None) } else { env.jar.clone() };
    let doc = Rc::new(RefCell::new(Document::new()));
    let state = Rc::new(RefCell::new(PageState {
        tab_id: id,
        hwnd: child,
        env: env.clone(),
        jar,
        doc: doc.clone(),
        sheets: Vec::new(),
        layout: None,
        total_h: 0.0,
        images: HashMap::new(),
        js: JsEngine::new(Some(doc), "about:blank", Some(env.ext.clone()), None),
        history: Vec::new(),
        hist_idx: 0,
        url: String::new(),
        nav_seq: 0,
        scroll_y: 0.0,
        zoom: 1.0,
        dark: LOOK.get().0,
        vw: 1,
        vh: 1,
        hovered: None,
        focused: None,
        cursor: CursorKind::Default,
        drag_start: None,
        selection: None,
        fonts: FontCache::default(),
        tr_orig: HashMap::new(),
        tr_active: false,
        reader_orig_html: None,
    }));
    PAGES.with(|m| { m.borrow_mut().insert(child.0 as isize, state.clone()); });
    post(Ev::ViewReady(id, Ok(ViewHandle { hwnd: child, state })));
    Ok(())
}

pub struct View {
    handle: ViewHandle,
    env: Env,
    pub suspended: bool,
}

impl Drop for View {
    fn drop(&mut self) {
        self.handle.close();
    }
}

impl View {
    pub fn new(ctl: ViewHandle, env: &Env, _id: u64) -> windows::core::Result<Self> {
        Ok(Self { handle: ctl, env: env.clone(), suspended: false })
    }

    pub fn post_msg(&self, json_str: &str) {
        let Ok(v) = serde_json::from_str::<Value>(json_str) else { return };
        if v["__madify_tr"] == true {
            let mut st = self.handle.state.borrow_mut();
            if let Some(arr) = v["texts"].as_array() {
                let ids: Vec<(NodeId, String)> = st.doc.borrow().collect_text_nodes();
                let mut replacements = Vec::new();
                for (pair, txt) in ids.iter().zip(arr.iter()) {
                    if let Some(repl) = txt.as_str() {
                        st.tr_orig.entry(pair.0).or_insert_with(|| pair.1.clone());
                        replacements.push((pair.0, repl.to_string()));
                    }
                }
                {
                    let mut d = st.doc.borrow_mut();
                    for (id, repl) in replacements {
                        if let crate::web::dom::NodeKind::Text(node_txt) = &mut d.nodes[id.0].kind {
                            *node_txt = repl;
                        }
                    }
                }
                st.tr_active = true;
                st.relayout();
            }
        }
    }

    pub fn eval_js(&self, js: &str) {
        let mut st = self.handle.state.borrow_mut();
        let _ = st.js.eval(js);
        st.flush_js_host_cmds();
        st.relayout();
    }

    pub fn inject_css(&self, css_src: &str) {
        let mut st = self.handle.state.borrow_mut();
        st.sheets.push(css::parse_css(css_src));
        st.relayout();
    }

    pub fn translate_page(&self, target: &str) {
        let tl = crate::translate::valid_target(target).to_string();
        let nodes = self.handle.state.borrow().doc.borrow().collect_text_nodes();
        if nodes.is_empty() {
            return;
        }
        let texts: Vec<String> = nodes.iter().take(120).map(|(_, t)| t.clone()).collect();
        let tab_id = self.handle.state.borrow().tab_id;
        let req = json!({
            "__madify_tr": true,
            "kind": "batch",
            "rid": 1,
            "tl": tl,
            "texts": texts,
        })
        .to_string();
        post_cross(CrossEv::TrReq(tab_id, req));
    }

    pub fn translate_restore(&self) {
        let mut st = self.handle.state.borrow_mut();
        if st.tr_orig.is_empty() {
            return;
        }
        let orig = std::mem::take(&mut st.tr_orig);
        let mut d = st.doc.borrow_mut();
        for (id, text) in orig {
            if let crate::web::dom::NodeKind::Text(t) = &mut d.nodes[id.0].kind {
                *t = text;
            }
        }
        drop(d);
        st.tr_active = false;
        st.relayout();
    }

    pub fn translate_cfg(&self) {}

    pub fn scheme(&self) {
        let mut st = self.handle.state.borrow_mut();
        st.dark = LOOK.get().0;
        st.relayout();
    }

    pub fn paper(&self, _rgb: u32) {}

    pub fn process(&self) -> u32 {
        0
    }

    pub fn source(&self) -> String {
        self.handle.state.borrow().url.clone()
    }

    pub fn cookies_for(&self, url: &str, done: impl FnOnce(String) + 'static) {
        let hdr = ParsedUrl::parse(url)
            .map(|u| self.handle.state.borrow().jar.header_for(&u))
            .unwrap_or_default();
        done(hdr);
    }

    pub fn go(&self, url: &str) -> bool {
        if ParsedUrl::parse(url).is_none() {
            return false;
        }
        self.handle.state.borrow_mut().navigate(url, true);
        true
    }

    pub fn back(&self) {
        let mut st = self.handle.state.borrow_mut();
        if st.hist_idx > 0 {
            st.hist_idx -= 1;
            let u = st.history[st.hist_idx].clone();
            st.navigate(&u, false);
        }
    }

    pub fn forward(&self) {
        let mut st = self.handle.state.borrow_mut();
        if st.hist_idx + 1 < st.history.len() {
            st.hist_idx += 1;
            let u = st.history[st.hist_idx].clone();
            st.navigate(&u, false);
        }
    }

    pub fn reload(&self) {
        let mut st = self.handle.state.borrow_mut();
        let u = st.url.clone();
        if !u.is_empty() {
            st.navigate(&u, false);
        }
    }

    pub fn stop(&self) {
        self.handle.state.borrow_mut().nav_seq += 1;
    }

    pub fn bounds(&self, r: RECT) {
        let w = (r.right - r.left).max(1);
        let h = (r.bottom - r.top).max(1);
        unsafe {
            let _ = MoveWindow(self.handle.hwnd, r.left, r.top, w, h, true);
        }
        let mut st = self.handle.state.borrow_mut();
        if st.vw != w || st.vh != h {
            st.vw = w;
            st.vh = h;
            st.relayout();
        }
    }

    pub fn moved(&self) {}

    pub fn focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.handle.hwnd));
        }
    }

    pub fn show(&mut self, on: bool) {
        if on && self.suspended {
            self.suspended = false;
        }
        unsafe {
            let _ = ShowWindow(self.handle.hwnd, if on { SW_SHOW } else { SW_HIDE });
            if on {
                let _ = InvalidateRect(Some(self.handle.hwnd), None, false);
            }
        }
    }

    pub fn suspend(&mut self) {
        self.suspended = true;
    }

    pub fn tidy(&self) {}

    pub fn mute(&self, _on: bool) {}

    pub fn downloads(&self) {}

    pub fn clear_data(&self) {
        self.env.jar.clear();
    }

    pub fn print(&self) {}

    pub fn sync_exts(&self, want: Vec<(String, PathBuf, bool, bool)>) {
        let (bg, added) = self.env.ext.sync(&want);
        for (id, _dir, on, gone) in &want {
            if *gone {
                post(Ev::Ext(ExtEv::Gone(id.clone())));
            } else if added.contains(id) {
                post(Ev::Ext(ExtEv::Added(id.clone(), Ok(*on))));
            }
        }
        let mut bg_map = self.env.bg_engines.borrow_mut();
        bg_map.retain(|id, _| bg.iter().any(|(bid, _)| bid == id));
        for (id, sw_path) in bg {
            if !bg_map.contains_key(&id) {
                let mut eng = JsEngine::new(
                    None,
                    &format!("chrome-extension://{id}/{sw_path}"),
                    Some(self.env.ext.clone()),
                    Some(&id),
                );
                if let Some((bytes, _)) = self.env.ext.read_file(&id, &sw_path) {
                    if let Ok(code) = String::from_utf8(bytes) {
                        let _ = eng.eval(&code);
                        for cmd in eng.ctx.host_cmds.drain(..) {
                            post_cross(CrossEv::ExtRpc(cmd));
                        }
                    }
                }
                bg_map.insert(id, eng);
            }
        }
    }

    pub fn reload_ext(&self, id: String, dir: &Path, on: bool, quiet: bool) {
        match self.env.ext.reload_one(&id, dir, on) {
            Ok(_) => {
                self.env.bg_engines.borrow_mut().remove(&id);
                if !quiet {
                    post(Ev::Ext(ExtEv::Reloaded(id, Ok(()))));
                }
            }
            Err(_) => {
                post(Ev::Ext(ExtEv::Reloaded(id, Err(windows::core::Error::from(E_FAIL)))));
            }
        }
    }

    pub fn arm_scripts(&self, _names: &[String]) {}

    pub fn measure(&self, _wait: u32) {
        let st = self.handle.state.borrow();
        let w = st.layout.as_ref().map_or(360, |b| b.rect.w.ceil() as i32);
        let h = st.total_h.ceil() as i32;
        post(Ev::Ext(ExtEv::Size(w.clamp(240, 800), h.clamp(80, 600))));
    }

    pub fn pip(&self, id: u64) {
        post(Ev::Pip(id, false, false));
    }

    pub fn reader(&self, dark: bool) {
        let mut st = self.handle.state.borrow_mut();
        if let Some(orig) = st.reader_orig_html.take() {
            let doc = html::parse_html(&orig);
            st.sheets = doc.inline_styles().into_iter().map(|s| css::parse_css(&s)).collect();
            st.doc = Rc::new(RefCell::new(doc));
            st.relayout();
            return;
        }
        let orig_html = st.doc.borrow().outer_html(st.doc.borrow().root);
        let reader_html = st.doc.borrow().extract_reader_html(dark);
        if let Some(reader_html) = reader_html {
            let doc = html::parse_html(&reader_html);
            st.sheets = doc.inline_styles().into_iter().map(|s| css::parse_css(&s)).collect();
            st.doc = Rc::new(RefCell::new(doc));
            st.reader_orig_html = Some(orig_html);
            st.scroll_y = 0.0;
            st.relayout();
        }
    }

    pub fn zoom_now(&self) -> f64 {
        self.handle.state.borrow().zoom as f64
    }

    pub fn zoom(&self, step: f64) {
        let mut st = self.handle.state.borrow_mut();
        st.zoom = if step == 0.0 {
            1.0
        } else {
            (st.zoom + step as f32).clamp(0.4, 3.0)
        };
        st.relayout();
    }
}

pub fn set_cookie(env: &Env, url: &str, name: &str, value: &str, domain: Option<&str>, path: Option<&str>) {
    let Some(u) = ParsedUrl::parse(url) else { return };
    env.jar.set(StoredCookie {
        domain: domain.unwrap_or(&u.host).trim_start_matches('.').to_ascii_lowercase(),
        path: path.unwrap_or("/").to_string(),
        name: name.to_string(),
        value: value.to_string(),
        secure: u.scheme == "https",
    });
}

pub fn remove_cookie(env: &Env, url: &str, name: &str) {
    env.jar.remove(url, name);
}

pub fn get_cookies_json(env: &Env, url: &str, name: Option<String>, reply: mpsc::Sender<Value>) {
    let list = env.jar.list_for(url);
    let value = match name {
        Some(want) => list
            .into_iter()
            .find(|c| c.name == want)
            .map(|c| json!({ "name": c.name, "value": c.value, "domain": c.domain, "path": c.path }))
            .unwrap_or(Value::Null),
        None => Value::Array(
            list.into_iter()
                .map(|c| json!({ "name": c.name, "value": c.value, "domain": c.domain, "path": c.path }))
                .collect(),
        ),
    };
    let _ = reply.send(value);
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

pub fn dl_url(op: &DlOp) -> String {
    op.url()
}

pub fn dl_can_resume(op: &DlOp) -> bool {
    op.can_resume()
}

pub fn start_download(tab_id: u64, url: &str, suggested: Option<&str>) {
    let op = DlOp::start(url, suggested);
    post(Ev::Download(tab_id, 1));
    post(Ev::DlNew(tab_id, op));
}

pub enum DlEnd {
    Done,
    Paused,
    Stopped(&'static str),
}

pub struct DlRead {
    pub path: PathBuf,
    pub got: i64,
    pub total: i64,
    pub end: Option<DlEnd>,
}

pub unsafe extern "system" fn engine_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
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
                    let (sy, th, sel) = (st.scroll_y, st.total_h, st.selection);
                    render_page(&canvas, &root, &imgs, w, h, sy, th, sel, &mut st.fonts);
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
                let mut st = st_rc.borrow_mut();
                st.vw = (r.right - r.left).max(1);
                st.vh = (r.bottom - r.top).max(1);
                st.relayout();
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
                let py = y + st.scroll_y;
                if let Some(start) = st.drag_start {
                    st.selection = Some((start, py));
                    let _ = InvalidateRect(Some(hwnd), None, false);
                } else if let Some(root) = st.layout.as_ref() {
                    let hit = hit_test(root, x, py);
                    let next_cur = hit.as_ref().map_or(CursorKind::Default, |h| h.cursor);
                    let next_hov = hit.as_ref().map(|h| h.node);
                    st.cursor = next_cur;
                    if next_hov != st.hovered {
                        st.hovered = next_hov;
                    }
                    let cid = match next_cur {
                        CursorKind::Pointer => IDC_HAND,
                        CursorKind::Text => IDC_IBEAM,
                        CursorKind::NotAllowed => IDC_NO,
                        CursorKind::Default => IDC_ARROW,
                    };
                    if let Ok(cur) = LoadCursorW(None, cid) {
                        SetCursor(Some(cur));
                    }
                }
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                st_rc.borrow_mut().hovered = None;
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
                let py = y + st.scroll_y;
                st.drag_start = Some(py);
                st.selection = None;
                let hit = st.layout.as_ref().and_then(|r| hit_test(r, x, py));
                if let Some(h) = hit {
                    if h.is_input {
                        st.focused = Some(h.node);
                        st.relayout();
                    } else if h.is_checkbox {
                        if let Some(e) = st.doc.borrow_mut().elem_mut(h.node) {
                            e.checked = !e.checked;
                        }
                        st.js.dispatch_event(h.node, "change");
                        st.flush_js_host_cmds();
                        st.relayout();
                    } else if h.is_button {
                        st.js.dispatch_event(h.node, "click");
                        st.flush_js_host_cmds();
                        let form = st.doc.borrow().closest_tag(h.node, "form");
                        if let Some(form) = form {
                            st.submit_form(form, Some(h.node));
                        } else {
                            st.relayout();
                        }
                    } else if let Some(href) = h.link_href {
                        let base = ParsedUrl::parse(&st.url);
                        if let Some(ln) = h.link_node {
                            st.js.dispatch_event(ln, "click");
                            st.flush_js_host_cmds();
                        }
                        if let Some(resolved) = base.and_then(|b| b.resolve(&href)) {
                            let target_blank = h
                                .link_node
                                .and_then(|ln| st.doc.borrow().get_attr(ln, "target").map(String::from))
                                .is_some_and(|t| t == "_blank");
                            if target_blank {
                                post(Ev::OpenTab(st.tab_id, resolved.raw));
                            } else {
                                st.navigate(&resolved.raw, true);
                            }
                        }
                    } else {
                        st.focused = None;
                        st.js.dispatch_event(h.node, "click");
                        st.flush_js_host_cmds();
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
                st.drag_start = None;
                if let Some((a, b)) = st.selection {
                    if (a - b).abs() < 6.0 {
                        st.selection = None;
                        let _ = InvalidateRect(Some(hwnd), None, false);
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
                if let Some(href) = st.layout.as_ref().and_then(|r| hit_test(r, x, y + st.scroll_y)).and_then(|h| h.link_href) {
                    if let Some(resolved) = ParsedUrl::parse(&st.url).and_then(|b| b.resolve(&href)) {
                        post(Ev::OpenTab(st.tab_id, resolved.raw));
                    }
                }
            }
            return LRESULT(0);
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as i16 as f32;
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let mut st = st_rc.borrow_mut();
                let max_scroll = (st.total_h - st.vh.max(1) as f32).max(0.0);
                st.scroll_y = (st.scroll_y - delta * 0.65).clamp(0.0, max_scroll);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return LRESULT(0);
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u16;
            if let Some(cmd) = key_to_cmd(vk) {
                post(Ev::Cmd(cmd));
                return LRESULT(0);
            }
            if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                let mut st = st_rc.borrow_mut();
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                if ctrl && VIRTUAL_KEY(vk) == VK_C {
                    if let (Some((y1, y2)), Some(root)) = (st.selection, st.layout.as_ref()) {
                        let txt = extract_selected_text(root, y1, y2);
                        crate::clip_set_text(hwnd, &txt);
                    }
                    return LRESULT(0);
                }
                if ctrl && VIRTUAL_KEY(vk) == VK_V {
                    if let Some(fid) = st.focused {
                        let pasted = crate::clip_text(hwnd);
                        if let Some(e) = st.doc.borrow_mut().elem_mut(fid) {
                            e.value.push_str(&pasted);
                        }
                        st.relayout();
                    }
                    return LRESULT(0);
                }
                match VIRTUAL_KEY(vk) {
                    VK_BACK => {
                        if let Some(fid) = st.focused {
                            if let Some(e) = st.doc.borrow_mut().elem_mut(fid) {
                                e.value.pop();
                            }
                            st.relayout();
                        }
                    }
                    VK_RETURN => {
                        if let Some(fid) = st.focused {
                            let form = st.doc.borrow().closest_tag(fid, "form");
                            if let Some(form) = form {
                                st.submit_form(form, None);
                            }
                        }
                    }
                    VK_DOWN => {
                        let max_s = (st.total_h - st.vh.max(1) as f32).max(0.0);
                        st.scroll_y = (st.scroll_y + 48.0).clamp(0.0, max_s);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    VK_UP => {
                        st.scroll_y = (st.scroll_y - 48.0).max(0.0);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    VK_NEXT | VK_SPACE if st.focused.is_none() => {
                        let max_s = (st.total_h - st.vh.max(1) as f32).max(0.0);
                        st.scroll_y = (st.scroll_y + st.vh as f32 * 0.85).clamp(0.0, max_s);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    VK_PRIOR => {
                        st.scroll_y = (st.scroll_y - st.vh as f32 * 0.85).max(0.0);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    _ => {}
                }
            }
            return LRESULT(0);
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wp.0 as u32) {
                if !ch.is_control() {
                    if let Some(st_rc) = PAGES.with(|m| m.borrow().get(&key).cloned()) {
                        let mut st = st_rc.borrow_mut();
                        if let Some(fid) = st.focused {
                            if let Some(e) = st.doc.borrow_mut().elem_mut(fid) {
                                e.value.push(ch);
                            }
                            st.js.dispatch_event(fid, "input");
                            st.flush_js_host_cmds();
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

pub fn version() -> &'static str {
    "Madify Engine 0.1.0 (Rust)"
}

pub fn running(_dir: &Path) -> bool {
    false
}

pub fn wait_exit(pid: u32, ms: u32) {
    if pid == 0 {
        return;
    }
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
