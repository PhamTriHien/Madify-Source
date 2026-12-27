use crate::store::is_blocked;
use crate::web::compress;
use crate::web::ext_runtime::{DnrHeaderOp, DnrVerdict, ExtRuntime};
use crate::web::security::{self, CorsPreflightCache, RequestMode};
use crate::web::sqlite_store::{CachedHttpRow, CookieDb, CookieRow, PartitionedHttpCacheDb};
use crate::web::url::{parse_query, percent_decode, ParsedUrl};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::core::{s, w, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, WinHttpWebSocketCompleteUpgrade,
    WinHttpWebSocketQueryCloseStatus, WinHttpWebSocketReceive, WinHttpWebSocketSend,
    WinHttpWebSocketShutdown, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_DECOMPRESSION_FLAG_DEFLATE,
    WINHTTP_DECOMPRESSION_FLAG_GZIP, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_OPTION_DECOMPRESSION, WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
    WINHTTP_OPTION_MAX_CONNS_PER_SERVER, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
    WINHTTP_PROTOCOL_FLAG_HTTP2, WINHTTP_QUERY_CONTENT_DISPOSITION,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_CONTENT_RANGE, WINHTTP_QUERY_CONTENT_TYPE,
    WINHTTP_QUERY_CUSTOM, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_RAW_HEADERS_CRLF,
    WINHTTP_QUERY_SET_COOKIE, WINHTTP_QUERY_STATUS_CODE,
    WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE, WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_BUFFER_TYPE, WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_INVALID_PAYLOAD_CLOSE_STATUS, WINHTTP_WEB_SOCKET_MAX_CLOSE_REASON_LENGTH,
    WINHTTP_WEB_SOCKET_MESSAGE_TOO_BIG_CLOSE_STATUS,
    WINHTTP_WEB_SOCKET_PROTOCOL_ERROR_CLOSE_STATUS, WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS,
    WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE, WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const STREAM_CHUNK_BYTES: usize = 32 * 1024;
const MAX_STREAM_DECODE_BYTES: usize = 64 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const WS_BUF_BYTES: usize = 16 * 1024;
const WS_MAX_MSG_BYTES: usize = 16 * 1024 * 1024;

pub const DEFAULT_UA: &str = concat!(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36 Madify/",
    env!("CARGO_PKG_VERSION"),
);

struct SessionHandle(*mut core::ffi::c_void);
unsafe impl Send for SessionHandle {}
unsafe impl Sync for SessionHandle {}

struct HttpHandle(*mut core::ffi::c_void);
impl Drop for HttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

#[derive(Default)]
struct StreamCancelInner {
    cancelled: AtomicBool,
    // Holds the active WinHTTP request handle jointly with CancellableHttpHandle;
    // whichever side removes Some(h) under this lock is the sole caller of WinHttpCloseHandle.
    active_handle: Mutex<Option<usize>>,
    cv: Condvar,
}

#[derive(Clone, Default)]
pub struct StreamCancel {
    inner: Arc<StreamCancelInner>,
}

impl StreamCancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        let to_close = {
            let mut guard = self
                .inner
                .active_handle
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.inner.cancelled.store(true, Ordering::Release);
            guard.take()
        };
        self.inner.cv.notify_all();
        if let Some(h) = to_close {
            unsafe {
                let _ = WinHttpCloseHandle(h as *mut core::ffi::c_void);
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    fn attach_handle(&self, h: *mut core::ffi::c_void) -> bool {
        if h.is_null() {
            return false;
        }
        let mut guard = self
            .inner
            .active_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.inner.cancelled.load(Ordering::Acquire) {
            drop(guard);
            unsafe {
                let _ = WinHttpCloseHandle(h);
            }
            return false;
        }
        let prev = guard.replace(h as usize);
        drop(guard);
        if let Some(old) = prev {
            unsafe {
                let _ = WinHttpCloseHandle(old as *mut core::ffi::c_void);
            }
        }
        true
    }

    fn clear_handle(&self, h: *mut core::ffi::c_void) -> bool {
        let mut guard = self
            .inner
            .active_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *guard == Some(h as usize) {
            *guard = None;
            true
        } else {
            false
        }
    }

    fn wait_interruptible(&self, dur: Duration) -> bool {
        let mut guard = self
            .inner
            .active_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.inner.cancelled.load(Ordering::Acquire) {
            return false;
        }
        if dur.is_zero() {
            return true;
        }
        let deadline = Instant::now() + dur;
        while !self.inner.cancelled.load(Ordering::Acquire) {
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            let (next, _) = self
                .inner
                .cv
                .wait_timeout(guard, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
        false
    }
}

struct CancellableHttpHandle {
    raw: *mut core::ffi::c_void,
    cancel: Option<StreamCancel>,
}

impl CancellableHttpHandle {
    fn as_raw(&self) -> *mut core::ffi::c_void {
        self.raw
    }
}

impl Drop for CancellableHttpHandle {
    fn drop(&mut self) {
        if self.raw.is_null() {
            return;
        }
        let should_close = match self.cancel.as_ref() {
            Some(c) => c.clear_handle(self.raw),
            None => true,
        };
        if should_close {
            unsafe {
                let _ = WinHttpCloseHandle(self.raw);
            }
        }
        self.raw = std::ptr::null_mut();
    }
}

struct WsHandle {
    ws: *mut core::ffi::c_void,
    conn: *mut core::ffi::c_void,
}
unsafe impl Send for WsHandle {}
unsafe impl Sync for WsHandle {}
impl Drop for WsHandle {
    fn drop(&mut self) {
        unsafe {
            if !self.ws.is_null() {
                let _ = WinHttpCloseHandle(self.ws);
            }
            if !self.conn.is_null() {
                let _ = WinHttpCloseHandle(self.conn);
            }
        }
    }
}

fn shared_session() -> Result<*mut core::ffi::c_void, NetErr> {
    static SESSION: OnceLock<Result<SessionHandle, String>> = OnceLock::new();
    match SESSION.get_or_init(|| unsafe {
        // DEFAULT_PROXY honors system proxy config without WPAD auto-discovery stalls.
        let session = WinHttpOpen(
            &HSTRING::from(DEFAULT_UA),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            let code = windows::Win32::Foundation::GetLastError().0;
            return Err(format!("WinHttpOpen failed: {code}"));
        }
        // HTTP/2 only: enabling HTTP/3 globally triggers ~20s blind QUIC stalls on non-H3 servers.
        let h2 = WINHTTP_PROTOCOL_FLAG_HTTP2.to_le_bytes();
        let _ = WinHttpSetOption(Some(session as _), WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL, Some(&h2));
        let max_conns = 12u32.to_le_bytes();
        let _ = WinHttpSetOption(Some(session as _), WINHTTP_OPTION_MAX_CONNS_PER_SERVER, Some(&max_conns));
        Ok(SessionHandle(session))
    }) {
        Ok(h) => Ok(h.0),
        Err(_) => Err(NetErr { code: ERR_CONNECT }),
    }
}

#[derive(Debug, Clone)]
pub enum WsOut {
    Text(String),
    Binary(Vec<u8>),
    Close(u16, String),
}

#[derive(Debug, Clone)]
pub enum WsEvent {
    Open(String),
    Text(String),
    Binary(Vec<u8>),
    Close(u16, String, bool),
    Error(String),
}

pub const ERR_DNS: i32 = 1;
pub const ERR_TIMEOUT: i32 = 2;
pub const ERR_TLS: i32 = 3;
pub const ERR_CONNECT: i32 = 4;
pub const ERR_BLOCKED: i32 = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RedirectMode {
    #[default]
    Follow,
    Manual,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CredentialsMode {
    Omit,
    SameOrigin,
    #[default]
    Include,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CacheMode {
    #[default]
    Default,
    Revalidate,
    Bypass,
}

#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub body: Option<Vec<u8>>,
    pub headers: Vec<(String, String)>,
    pub redirect: RedirectMode,
    pub credentials: CredentialsMode,
    pub tab_id: Option<u64>,
    pub cache_mode: CacheMode,
    pub caller_ext_id: Option<String>,
    pub stop_if_attachment: bool,
}

impl HttpRequest {
    pub fn get(url: &str) -> Self {
        Self {
            method: "GET".into(),
            url: url.to_string(),
            body: None,
            headers: Vec::new(),
            redirect: RedirectMode::Follow,
            credentials: CredentialsMode::Include,
            tab_id: None,
            cache_mode: CacheMode::Default,
            caller_ext_id: None,
            stop_if_attachment: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub final_url: String,
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub content_type: String,
    pub content_disposition: String,
    pub content_length: Option<u64>,
    pub content_range: String,
    pub redirected: bool,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct HttpResponseHead {
    pub status: u16,
    pub status_text: String,
    pub final_url: String,
    pub headers: Vec<(String, String)>,
    pub content_type: String,
    pub content_length: Option<u64>,
    pub redirected: bool,
    pub is_opaque: bool,
}

#[link(name = "kernel32")]
extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        dw_flags: u32,
        lp_multi_byte_str: *const u8,
        cb_multi_byte: i32,
        lp_wide_char_str: *mut u16,
        cch_wide_char: i32,
    ) -> i32;
}

fn decode_utf16_le(bytes: &[u8]) -> String {
    let mut u16s = Vec::with_capacity(bytes.len().div_ceil(2));
    let mut chunks = bytes.chunks_exact(2);
    for c in &mut chunks {
        u16s.push(u16::from_le_bytes([c[0], c[1]]));
    }
    if !chunks.remainder().is_empty() {
        u16s.push(0xFFFD);
    }
    String::from_utf16_lossy(&u16s)
}

fn decode_utf16_be(bytes: &[u8]) -> String {
    let mut u16s = Vec::with_capacity(bytes.len().div_ceil(2));
    let mut chunks = bytes.chunks_exact(2);
    for c in &mut chunks {
        u16s.push(u16::from_be_bytes([c[0], c[1]]));
    }
    if !chunks.remainder().is_empty() {
        u16s.push(0xFFFD);
    }
    String::from_utf16_lossy(&u16s)
}

fn extract_charset_param(s: &str) -> Option<String> {
    for part in s.split(';') {
        if let Some((k, v)) = part.split_once('=') {
            if k.trim().eq_ignore_ascii_case("charset") {
                let cleaned = v
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .trim()
                    .trim_end_matches('/');
                if !cleaned.is_empty() {
                    return Some(cleaned.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

fn prescan_meta_charset(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(1024)];
    let len = head.len();
    let mut i = 0;
    while i < len {
        if head[i] != b'<' {
            i += 1;
            continue;
        }
        if head[i..].starts_with(b"<!--") {
            i += 4;
            let mut closed = false;
            while i + 2 < len {
                if &head[i..i + 3] == b"-->" {
                    i += 3;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return None;
            }
            continue;
        }
        if i + 5 < len
            && head[i + 1..i + 5].eq_ignore_ascii_case(b"meta")
            && matches!(head[i + 5], b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'\x0C')
        {
            i += 5;
            let mut charset_attr: Option<String> = None;
            let mut http_equiv_ct = false;
            let mut content_attr: Option<String> = None;
            while i < len {
                while i < len && matches!(head[i], b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'\x0C') {
                    i += 1;
                }
                if i >= len || head[i] == b'>' {
                    i = (i + 1).min(len);
                    break;
                }
                let name_start = i;
                while i < len
                    && !matches!(head[i], b'=' | b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'\x0C')
                {
                    i += 1;
                }
                let attr_name = &head[name_start..i];
                while i < len && matches!(head[i], b' ' | b'\t' | b'\r' | b'\n' | b'\x0C') {
                    i += 1;
                }
                let mut attr_val: &[u8] = &[];
                if i < len && head[i] == b'=' {
                    i += 1;
                    while i < len && matches!(head[i], b' ' | b'\t' | b'\r' | b'\n' | b'\x0C') {
                        i += 1;
                    }
                    if i < len && (head[i] == b'"' || head[i] == b'\'') {
                        let q = head[i];
                        i += 1;
                        let val_start = i;
                        while i < len && head[i] != q {
                            i += 1;
                        }
                        attr_val = &head[val_start..i];
                        if i < len && head[i] == q {
                            i += 1;
                        }
                    } else {
                        let val_start = i;
                        while i < len
                            && !matches!(head[i], b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'\x0C')
                        {
                            i += 1;
                        }
                        attr_val = &head[val_start..i];
                    }
                }
                if attr_name.eq_ignore_ascii_case(b"charset") {
                    if let Ok(s) = std::str::from_utf8(attr_val) {
                        let trimmed = s.trim().trim_end_matches('/');
                        if !trimmed.is_empty() {
                            charset_attr = Some(trimmed.to_ascii_lowercase());
                        }
                    }
                } else if attr_name.eq_ignore_ascii_case(b"http-equiv") {
                    if std::str::from_utf8(attr_val)
                        .is_ok_and(|s| s.trim().eq_ignore_ascii_case("content-type"))
                    {
                        http_equiv_ct = true;
                    }
                } else if attr_name.eq_ignore_ascii_case(b"content") {
                    if let Ok(s) = std::str::from_utf8(attr_val) {
                        content_attr = Some(s.to_string());
                    }
                }
            }
            if let Some(cs) = charset_attr {
                return Some(cs);
            }
            if http_equiv_ct {
                if let Some(content) = content_attr {
                    if let Some(cs) = extract_charset_param(&content) {
                        return Some(cs);
                    }
                }
            }
            continue;
        }
        i += 1;
    }
    None
}

fn charset_to_code_page(charset: &str) -> Option<u32> {
    match charset.trim().to_ascii_lowercase().as_str() {
        "windows-1252" | "cp1252" | "iso-8859-1" | "iso_8859-1" | "latin1" | "l1"
        | "iso8859-1" | "iso88591" => Some(1252),
        "windows-1258" | "cp1258" => Some(1258),
        "shift_jis" | "shift-jis" | "sjis" | "x-sjis" | "ms_kanji" | "csshiftjis" => Some(932),
        "euc-jp" | "x-euc-jp" | "cseucpkdfmtjapanese" => Some(20932),
        "gbk" | "gb2312" | "gb_2312" | "gb_2312-80" | "x-gbk" | "csgb2312" => Some(936),
        "gb18030" => Some(54936),
        "big5" | "big5-hkscs" | "cn-big5" | "csbig5" | "x-x-big5" => Some(950),
        "euc-kr" | "cseuckr" | "ks_c_5601-1987" | "korean" | "windows-949" => Some(949),
        "windows-1251" | "cp1251" | "x-cp1251" => Some(1251),
        "koi8-r" | "koi8" | "koi" | "cskoi8r" => Some(20866),
        "windows-1250" | "cp1250" | "x-cp1250" => Some(1250),
        "windows-1254" | "cp1254" | "iso-8859-9" | "latin5" => Some(1254),
        "windows-1256" | "cp1256" => Some(1256),
        "windows-874" | "tis-620" | "iso-8859-11" | "dos-874" => Some(874),
        "iso-8859-2" | "iso8859-2" | "latin2" => Some(28592),
        "iso-8859-15" | "iso8859-15" | "latin9" => Some(28605),
        _ => None,
    }
}

fn decode_multibyte_cp(cp: u32, bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    let len = i32::try_from(bytes.len()).ok()?;
    let needed = unsafe { MultiByteToWideChar(cp, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    let written = unsafe { MultiByteToWideChar(cp, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), needed) };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    Some(String::from_utf16_lossy(&wide))
}

impl HttpResponse {
    pub fn text(&self) -> String {
        let bytes = self.body.as_slice();
        if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            return String::from_utf8_lossy(rest).into_owned();
        }
        if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
            return decode_utf16_le(rest);
        }
        if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
            return decode_utf16_be(rest);
        }
        let charset = extract_charset_param(&self.content_type)
            .or_else(|| prescan_meta_charset(bytes));
        if let Some(cs) = charset {
            match cs.as_str() {
                "utf-8" | "utf8" | "us-ascii" | "ascii" | "csascii" => {}
                "utf-16le" | "utf-16" => return decode_utf16_le(bytes),
                "utf-16be" => return decode_utf16_be(bytes),
                _ => {
                    if let Some(cp) = charset_to_code_page(&cs) {
                        if let Some(decoded) = decode_multibyte_cp(cp, bytes) {
                            return decoded;
                        }
                    }
                }
            }
        }
        String::from_utf8_lossy(bytes).into_owned()
    }
}

pub fn is_likely_download_response(status: u16, ct: &str, cd: &str, url: &str) -> bool {
    if !(200..300).contains(&status) || status == 204 || status == 205 {
        return false;
    }
    if cd
        .split(';')
        .next()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("attachment"))
    {
        return true;
    }
    let base = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if base.is_empty() {
        let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
        const DL_EXTS: &[&str] = &[
            ".zip", ".exe", ".msi", ".7z", ".rar", ".crx", ".tar", ".gz", ".tgz", ".xz", ".bz2",
            ".iso", ".dmg", ".apk", ".cab", ".deb", ".rpm", ".pdf", ".doc", ".docx", ".xls",
            ".xlsx", ".ppt", ".pptx", ".bin",
        ];
        return DL_EXTS.iter().any(|ext| path.ends_with(ext));
    }
    if base.starts_with("text/")
        || base.starts_with("image/")
        || base.starts_with("video/")
        || base.starts_with("audio/")
        || base == "application/xhtml+xml"
        || base == "application/xml"
        || base == "application/json"
        || base == "application/javascript"
        || base == "application/x-javascript"
        || base.ends_with("+xml")
        || base.ends_with("+json")
    {
        return false;
    }
    true
}

#[derive(Clone, Debug)]
pub struct NetErr {
    pub code: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredCookie {
    pub domain: String,
    pub path: String,
    pub name: String,
    pub value: String,
    pub secure: bool,
    #[serde(default)]
    pub http_only: bool,
    #[serde(default)]
    pub same_site: Option<String>,
    #[serde(default)]
    pub host_only: bool,
    #[serde(default)]
    pub expires_epoch: Option<u64>,
}

type CookieChangeCallback = Arc<dyn Fn(Value) + Send + Sync>;

fn stored_cookie_to_row(c: &StoredCookie) -> CookieRow {
    CookieRow {
        partition: String::new(),
        domain: c.domain.clone(),
        path: c.path.clone(),
        name: c.name.clone(),
        value: c.value.clone(),
        host_only: c.host_only,
        secure: c.secure,
        http_only: c.http_only,
        same_site: c.same_site.clone().unwrap_or_default(),
        expires_unix: c.expires_epoch.map(|e| e.min(i64::MAX as u64) as i64),
    }
}

fn cookie_row_to_stored(r: CookieRow) -> StoredCookie {
    StoredCookie {
        domain: r.domain,
        path: r.path,
        name: r.name,
        value: r.value,
        secure: r.secure,
        http_only: r.http_only,
        same_site: if r.same_site.is_empty() { None } else { Some(r.same_site) },
        host_only: r.host_only,
        expires_epoch: r.expires_unix.and_then(|e| u64::try_from(e).ok()),
    }
}

fn cookie_sqlite_path(persist_path: &Path) -> PathBuf {
    persist_path.with_extension("sqlite")
}

#[derive(Default)]
pub struct CookieJar {
    cookies: Mutex<Vec<StoredCookie>>,
    file: Option<PathBuf>,
    db: Option<CookieDb>,
    on_change: Mutex<Option<CookieChangeCallback>>,
}

impl CookieJar {
    pub fn new(persist_path: Option<PathBuf>) -> Arc<Self> {
        let now = now_epoch_secs();
        let now_i64 = now.min(i64::MAX as u64) as i64;
        let mut db: Option<CookieDb> = None;
        let mut initial: Vec<StoredCookie> = Vec::new();

        if let Some(ref p) = persist_path {
            let sqlite_path = cookie_sqlite_path(p);
            if let Ok(opened) = CookieDb::open(&sqlite_path) {
                let _ = opened.purge_expired(now_i64);
                let db_rows = opened.load_all().unwrap_or_default();
                if db_rows.is_empty() && sqlite_path != *p && p.exists() {
                    if let Some(legacy) = std::fs::read(p)
                        .ok()
                        .and_then(|b| serde_json::from_slice::<Vec<StoredCookie>>(&b).ok())
                    {
                        let active: Vec<StoredCookie> =
                            legacy.into_iter().filter(|c| !is_expired(c, now)).collect();
                        let rows: Vec<CookieRow> = active
                            .iter()
                            .filter(|c| c.expires_epoch.is_some())
                            .map(stored_cookie_to_row)
                            .collect();
                        if opened.replace_all(&rows).is_ok() {
                            let _ = std::fs::remove_file(p);
                        }
                        initial = active;
                    }
                } else {
                    initial = db_rows
                        .into_iter()
                        .map(cookie_row_to_stored)
                        .filter(|c| !is_expired(c, now))
                        .collect();
                }
                db = Some(opened);
            } else {
                initial = std::fs::read(p)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Vec<StoredCookie>>(&b).ok())
                    .map(|list| list.into_iter().filter(|c| !is_expired(c, now)).collect())
                    .unwrap_or_default();
            }
        }

        Arc::new(Self {
            cookies: Mutex::new(initial),
            file: persist_path,
            db,
            on_change: Mutex::new(None),
        })
    }

    #[allow(dead_code)]
    pub fn set_on_change(&self, cb: Arc<dyn Fn(Value) + Send + Sync>) {
        if let Ok(mut slot) = self.on_change.lock() {
            *slot = Some(cb);
        }
    }

    fn emit_changes(&self, events: Vec<(bool, &'static str, StoredCookie)>) {
        if events.is_empty() {
            return;
        }
        let cb = self.on_change.lock().ok().and_then(|g| g.clone());
        let Some(cb) = cb else { return };
        for (removed, cause, cookie) in events {
            cb(json!({
                "removed": removed,
                "cause": cause,
                "cookie": cookie_to_json(&cookie),
            }));
        }
    }

    pub fn header_for(&self, url: &ParsedUrl) -> String {
        self.header_for_inner(url, true, None, true, true)
    }

    pub fn header_for_js(&self, url: &str) -> String {
        let Some(u) = ParsedUrl::parse(url) else { return String::new() };
        self.header_for_inner(&u, false, Some(&u), false, true)
    }

    fn header_for_inner(
        &self,
        url: &ParsedUrl,
        include_http_only: bool,
        initiator: Option<&ParsedUrl>,
        is_top_nav: bool,
        is_safe_method: bool,
    ) -> String {
        let mut events = Vec::new();
        let header = {
            let Ok(mut g) = self.cookies.lock() else { return String::new() };
            let expired = self.evict_expired(&mut g, now_epoch_secs());
            if !expired.is_empty() {
                self.save_locked(&g);
                for c in expired {
                    events.push((true, "expired", c));
                }
            }
            let secure = url.scheme == "https";
            let path = if url.path.is_empty() { "/" } else { &url.path };
            let mut matched: Vec<&StoredCookie> = g
                .iter()
                .filter(|c| {
                    cookie_domain_matches(&url.host, c)
                        && path_matches(path, &c.path)
                        && (!c.secure || secure)
                        && (include_http_only || !c.http_only)
                        && same_site_allows(c, url, initiator, is_top_nav, is_safe_method)
                })
                .collect();
            // Per RFC 6265 §5.4, longer paths are listed first; stable sort preserves creation order on ties.
            matched.sort_by(|a, b| b.path.len().cmp(&a.path.len()));
            matched
                .into_iter()
                .map(|c| format!("{}={}", c.name, c.value))
                .collect::<Vec<_>>()
                .join("; ")
        };
        self.emit_changes(events);
        header
    }

    pub fn set_from_document(&self, url: &str, raw: &str) {
        let Some(parsed) = ParsedUrl::parse(url) else { return };
        if raw.split(';').skip(1).any(|a| {
            let t = a.trim();
            t.eq_ignore_ascii_case("httponly")
                || (t.eq_ignore_ascii_case("secure") && !parsed.scheme.eq_ignore_ascii_case("https"))
        }) {
            return;
        }
        let Some(pair) = raw.split(';').next() else { return };
        let Some((name, _)) = pair.split_once('=') else { return };
        let name = name.trim();
        let req_path = if parsed.path.is_empty() { "/" } else { &parsed.path };
        let mut target_path = default_cookie_path(&parsed.path);
        for attr in raw.split(';').skip(1) {
            if let Some((k, v)) = attr.trim().split_once('=') {
                let vv = v.trim();
                if k.trim().eq_ignore_ascii_case("path") && vv.starts_with('/') {
                    target_path = vv.to_string();
                }
            }
        }
        let mut events = Vec::new();
        let mut blocked = false;
        if let Ok(mut g) = self.cookies.lock() {
            let expired = self.evict_expired(&mut g, now_epoch_secs());
            if !expired.is_empty() {
                self.save_locked(&g);
                for c in expired {
                    events.push((true, "expired", c));
                }
            }
            if g.iter().any(|c| {
                cookie_domain_matches(&parsed.host, c)
                    && c.name == name
                    && c.http_only
                    && (path_matches(req_path, &c.path) || path_matches(&target_path, &c.path))
            }) {
                blocked = true;
            }
        }
        self.emit_changes(events);
        if blocked {
            return;
        }
        self.ingest_set_cookie(&parsed, raw);
    }

    pub fn ext_get(&self, url: &str, name: &str) -> Option<Value> {
        let u = ParsedUrl::parse(url)?;
        let mut events = Vec::new();
        let found = {
            let mut g = self.cookies.lock().ok()?;
            let expired = self.evict_expired(&mut g, now_epoch_secs());
            if !expired.is_empty() {
                self.save_locked(&g);
                for c in expired {
                    events.push((true, "expired", c));
                }
            }
            let path = if u.path.is_empty() { "/" } else { &u.path };
            g.iter()
                .find(|c| {
                    cookie_domain_matches(&u.host, c)
                        && path_matches(path, &c.path)
                        && (!c.secure || u.scheme == "https")
                        && c.name == name
                })
                .map(cookie_to_json)
        };
        self.emit_changes(events);
        found
    }

    #[cfg(test)]
    pub fn ext_get_all(&self, url: Option<&str>, domain: Option<&str>, name: Option<&str>) -> Vec<Value> {
        self.ext_get_all_ext(url, domain, name, None, None, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ext_get_all_ext(
        &self,
        url: Option<&str>,
        domain: Option<&str>,
        name: Option<&str>,
        path: Option<&str>,
        secure: Option<bool>,
        session: Option<bool>,
        store_id: Option<&str>,
    ) -> Vec<Value> {
        if store_id.is_some_and(|s| s != "0") {
            return Vec::new();
        }
        let parsed_url = match url {
            Some(raw) => match ParsedUrl::parse(raw) {
                Some(u) => Some(u),
                None => return Vec::new(),
            },
            None => None,
        };
        let mut events = Vec::new();
        let list = {
            let Ok(mut g) = self.cookies.lock() else { return Vec::new() };
            let expired = self.evict_expired(&mut g, now_epoch_secs());
            if !expired.is_empty() {
                self.save_locked(&g);
                for c in expired {
                    events.push((true, "expired", c));
                }
            }
            g.iter()
                .filter(|c| {
                    parsed_url.as_ref().is_none_or(|u| {
                        let req_path = if u.path.is_empty() { "/" } else { &u.path };
                        cookie_domain_matches(&u.host, c)
                            && path_matches(req_path, &c.path)
                            && (!c.secure || u.scheme == "https")
                    }) && domain.is_none_or(|d| domain_matches(&c.domain, d))
                        && name.is_none_or(|n| c.name == n)
                        && path.is_none_or(|p| c.path == p)
                        && secure.is_none_or(|want| c.secure == want)
                        && session.is_none_or(|want| c.expires_epoch.is_none() == want)
                })
                .map(cookie_to_json)
                .collect()
        };
        self.emit_changes(events);
        list
    }

    pub fn ext_set(&self, val: &Value) {
        let url = val["url"].as_str().unwrap_or("");
        let parsed_host = ParsedUrl::parse(url).map(|u| u.host).unwrap_or_default();
        let explicit_domain = val["domain"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|d| d.trim_start_matches('.').to_ascii_lowercase());
        let (domain, host_only) = match explicit_domain {
            Some(d) => (d, false),
            None => (parsed_host, true),
        };
        if domain.is_empty() {
            return;
        }
        let expires_epoch = val["expirationDate"].as_f64().filter(|f| *f > 0.0).map(|f| f as u64);
        self.set(StoredCookie {
            domain,
            path: val["path"].as_str().filter(|s| !s.is_empty()).unwrap_or("/").to_string(),
            name: val["name"].as_str().unwrap_or("").to_string(),
            value: val["value"].as_str().unwrap_or("").to_string(),
            secure: val["secure"].as_bool().unwrap_or(url.starts_with("https://")),
            http_only: val["httpOnly"].as_bool().unwrap_or(false),
            same_site: val["sameSite"].as_str().map(String::from),
            host_only,
            expires_epoch,
        });
    }

    pub fn ext_remove(&self, url: &str, name: &str) -> Option<Value> {
        let u = ParsedUrl::parse(url)?;
        let req_path = if u.path.is_empty() { "/" } else { &u.path };
        let mut events = Vec::new();
        let mut removed_json = None;
        if let Ok(mut g) = self.cookies.lock() {
            for c in self.evict_expired(&mut g, now_epoch_secs()) {
                events.push((true, "expired", c));
            }
            let mut kept = Vec::with_capacity(g.len());
            for c in g.drain(..) {
                if cookie_domain_matches(&u.host, &c)
                    && path_matches(req_path, &c.path)
                    && (!c.secure || u.scheme == "https")
                    && c.name == name
                {
                    if removed_json.is_none() {
                        removed_json = Some(cookie_to_json(&c));
                    }
                    events.push((true, "explicit", c));
                } else {
                    kept.push(c);
                }
            }
            *g = kept;
            self.save_locked(&g);
        }
        self.emit_changes(events);
        removed_json
    }

    pub fn set(&self, cookie: StoredCookie) {
        let mut events = Vec::new();
        if let Ok(mut g) = self.cookies.lock() {
            let now = now_epoch_secs();
            let expired = self.evict_expired(&mut g, now);
            let had_expired = !expired.is_empty();
            for c in expired {
                events.push((true, "expired", c));
            }
            let mut kept = Vec::with_capacity(g.len());
            let mut replaced = Vec::new();
            for c in g.drain(..) {
                if c.domain == cookie.domain && c.path == cookie.path && c.name == cookie.name {
                    replaced.push(c);
                } else {
                    kept.push(c);
                }
            }
            *g = kept;
            let replaced_persistent = replaced.iter().any(|c| c.expires_epoch.is_some());
            let target_domain = cookie.domain.clone();
            let target_path = cookie.path.clone();
            let target_name = cookie.name.clone();
            let mut inserted_persistent: Option<StoredCookie> = None;
            if !cookie.name.is_empty() && !is_expired(&cookie, now) {
                for old in replaced {
                    events.push((true, "overwrite", old));
                }
                events.push((false, "explicit", cookie.clone()));
                if cookie.expires_epoch.is_some() {
                    inserted_persistent = Some(cookie.clone());
                }
                g.push(cookie);
            } else {
                for old in replaced {
                    events.push((true, "expired", old));
                }
            }
            if let Some(db) = &self.db {
                if had_expired {
                    let _ = db.purge_expired(now.min(i64::MAX as u64) as i64);
                }
                if let Some(ref persistent) = inserted_persistent {
                    let _ = db.upsert(&stored_cookie_to_row(persistent));
                } else if replaced_persistent {
                    let _ = db.delete("", &target_domain, &target_path, &target_name);
                }
            } else {
                self.save_locked(&g);
            }
        }
        self.emit_changes(events);
    }

    pub fn clear(&self) {
        let mut events = Vec::new();
        if let Ok(mut g) = self.cookies.lock() {
            for c in g.drain(..) {
                events.push((true, "explicit", c));
            }
            self.save_locked(&g);
        }
        self.emit_changes(events);
    }

    pub fn ingest_set_cookie(&self, url: &ParsedUrl, raw: &str) {
        let mut parts = raw.split(';');
        let Some(pair) = parts.next() else { return };
        let Some((name, val)) = pair.split_once('=') else { return };
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let now = now_epoch_secs();
        let is_https = url.scheme.eq_ignore_ascii_case("https");
        let mut domain = url.host.to_ascii_lowercase();
        let mut host_only = true;
        let mut path = default_cookie_path(&url.path);
        let mut has_path_attr = false;
        let mut secure = false;
        let mut http_only = false;
        let mut same_site = None;
        let mut max_age_exp: Option<u64> = None;
        let mut max_age_set = false;
        let mut expires_attr: Option<u64> = None;
        for attr in parts {
            let a = attr.trim();
            if a.eq_ignore_ascii_case("secure") {
                secure = true;
            } else if a.eq_ignore_ascii_case("httponly") {
                http_only = true;
            } else if let Some((k, v)) = a.split_once('=') {
                let kl = k.trim().to_ascii_lowercase();
                let vv = v.trim();
                if kl == "domain" && !vv.is_empty() {
                    if !is_valid_cookie_domain(&url.host, vv) {
                        return;
                    }
                    domain = vv.trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
                    host_only = false;
                } else if kl == "path" && vv.starts_with('/') {
                    path = vv.to_string();
                    has_path_attr = true;
                } else if kl == "samesite" && !vv.is_empty() {
                    same_site = Some(vv.to_ascii_lowercase());
                } else if kl == "max-age" {
                    if let Ok(n) = vv.parse::<i64>() {
                        max_age_set = true;
                        max_age_exp = if n <= 0 { Some(0) } else { Some(now.saturating_add(n as u64)) };
                    }
                } else if kl == "expires" {
                    if let Some(ts) = parse_http_date(vv) {
                        expires_attr = Some(ts);
                    }
                }
            }
        }
        // RFC 6265bis §5.4: reject `Secure` cookies from non-HTTPS origins and enforce prefixes.
        if secure && !is_https {
            return;
        }
        if name.get(..9).is_some_and(|p| p.eq_ignore_ascii_case("__secure-"))
            && (!secure || !is_https)
        {
            return;
        }
        if name.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("__host-"))
            && (!secure || !is_https || !host_only || !has_path_attr || path != "/")
        {
            return;
        }
        if same_site
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("no_restriction"))
            && !secure
        {
            return;
        }
        let expires_epoch = if max_age_set { max_age_exp } else { expires_attr };
        let expired = expires_epoch.is_some_and(|exp| exp <= now);
        if expired {
            let mut events = Vec::new();
            if let Ok(mut g) = self.cookies.lock() {
                let mut kept = Vec::with_capacity(g.len());
                for c in g.drain(..) {
                    if c.domain == domain && c.path == path && c.name == name {
                        events.push((true, "expired", c));
                    } else {
                        kept.push(c);
                    }
                }
                *g = kept;
                for c in self.evict_expired(&mut g, now) {
                    events.push((true, "expired", c));
                }
                self.save_locked(&g);
            }
            self.emit_changes(events);
        } else {
            self.set(StoredCookie {
                domain,
                path,
                name: name.to_string(),
                value: val.trim().to_string(),
                secure,
                http_only,
                same_site,
                host_only,
                expires_epoch,
            });
        }
    }

    fn evict_expired(&self, list: &mut Vec<StoredCookie>, now: u64) -> Vec<StoredCookie> {
        let mut expired = Vec::new();
        let mut kept = Vec::with_capacity(list.len());
        for c in list.drain(..) {
            if is_expired(&c, now) {
                expired.push(c);
            } else {
                kept.push(c);
            }
        }
        *list = kept;
        expired
    }

    fn save_locked(&self, list: &[StoredCookie]) {
        if let Some(db) = &self.db {
            let rows: Vec<CookieRow> = list
                .iter()
                .filter(|c| c.expires_epoch.is_some())
                .map(stored_cookie_to_row)
                .collect();
            let _ = db.replace_all(&rows);
            return;
        }
        if let Some(p) = &self.file {
            let persisted: Vec<&StoredCookie> = list.iter().filter(|c| c.expires_epoch.is_some()).collect();
            if let Ok(bytes) = serde_json::to_vec(&persisted) {
                let tmp = p.with_extension("tmp");
                if std::fs::write(&tmp, bytes).is_ok() {
                    let _ = std::fs::rename(&tmp, p);
                }
            }
        }
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_expired(c: &StoredCookie, now: u64) -> bool {
    c.expires_epoch.is_some_and(|exp| exp <= now)
}

fn cookie_to_json(c: &StoredCookie) -> Value {
    let domain = if c.host_only {
        c.domain.clone()
    } else {
        format!(".{}", c.domain.trim_start_matches('.'))
    };
    let mut obj = json!({
        "name": c.name,
        "value": c.value,
        "domain": domain,
        "path": c.path,
        "secure": c.secure,
        "httpOnly": c.http_only,
        "hostOnly": c.host_only,
        "sameSite": c.same_site.as_deref().unwrap_or("unspecified"),
        "session": c.expires_epoch.is_none(),
        "storeId": "0",
    });
    if let Some(exp) = c.expires_epoch {
        obj["expirationDate"] = json!(exp as f64);
    }
    obj
}

fn cookie_domain_matches(host: &str, c: &StoredCookie) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    let d = c.domain.trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    if c.host_only {
        h == d
    } else {
        domain_matches(&h, &d)
    }
}

fn is_valid_cookie_domain(host: &str, attr_domain: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    let d = attr_domain.trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    if d.is_empty() || !d.contains('.') || d.contains("..") {
        return false;
    }
    if h.parse::<IpAddr>().is_ok() || h.starts_with('[') {
        return h == d;
    }
    if is_public_suffix(&d) {
        return false;
    }
    domain_matches(&h, &d)
}

fn default_cookie_path(uri_path: &str) -> String {
    if uri_path.is_empty() || !uri_path.starts_with('/') {
        return "/".to_string();
    }
    match uri_path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => uri_path[..i].to_string(),
    }
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    if req_path == cookie_path {
        return true;
    }
    if let Some(rest) = req_path.strip_prefix(cookie_path) {
        return cookie_path.ends_with('/') || rest.starts_with('/');
    }
    false
}

fn parse_http_date(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let (day, month, year, hms) = if let Some((_, after_comma)) = s.split_once(',') {
        let toks: Vec<&str> = after_comma.split_ascii_whitespace().collect();
        if toks.len() >= 4 {
            let d = toks[0].parse::<u32>().ok()?;
            let m = parse_month(toks[1])?;
            let y = toks[2].parse::<i64>().ok()?;
            (d, m, y, toks[3])
        } else if toks.len() >= 3 && toks[0].contains('-') {
            let mut dmy = toks[0].split('-');
            let d = dmy.next()?.parse::<u32>().ok()?;
            let m = parse_month(dmy.next()?)?;
            let y_raw = dmy.next()?.parse::<i64>().ok()?;
            let y = if (0..100).contains(&y_raw) {
                if y_raw >= 70 { y_raw + 1900 } else { y_raw + 2000 }
            } else {
                y_raw
            };
            (d, m, y, toks[1])
        } else {
            return None;
        }
    } else {
        let toks: Vec<&str> = s.split_ascii_whitespace().collect();
        if toks.len() < 5 {
            return None;
        }
        let m = parse_month(toks[1])?;
        let d = toks[2].parse::<u32>().ok()?;
        let y = toks[4].parse::<i64>().ok()?;
        (d, m, y, toks[3])
    };
    if !(1..=12).contains(&month) || !(1970..=9999).contains(&year) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let (hour, min, sec) = parse_hms(hms)?;
    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add((hour as i64) * 3_600 + (min as i64) * 60 + sec as i64)?;
    Some(secs.max(0) as u64)
}

fn parse_month(m: &str) -> Option<u32> {
    match m.get(..3)?.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn parse_hms(t: &str) -> Option<(u32, u32, u32)> {
    let mut it = t.split(':');
    let h = it.next()?.parse::<u32>().ok()?;
    let m = it.next()?.parse::<u32>().ok()?;
    let s = it.next()?.parse::<u32>().ok()?;
    if it.next().is_some() || h > 23 || m > 59 || s > 60 {
        return None;
    }
    Some((h, m, s.min(59)))
}

fn days_in_month(y: i64, m: u32) -> u32 {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if leap { 29 } else { 28 },
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn domain_matches(host: &str, cookie_domain: &str) -> bool {
    let h = host.to_ascii_lowercase();
    let d = cookie_domain.trim_start_matches('.').to_ascii_lowercase();
    h == d || (h.len() > d.len() && h.ends_with(&d) && h.as_bytes()[h.len() - d.len() - 1] == b'.')
}

fn is_same_origin(a: &ParsedUrl, b: &ParsedUrl) -> bool {
    a.scheme == b.scheme && a.host.eq_ignore_ascii_case(&b.host) && a.effective_port() == b.effective_port()
}

fn is_multipart_public_suffix(suffix: &str) -> bool {
    matches!(
        suffix,
        "co.uk" | "org.uk" | "ac.uk" | "gov.uk" | "me.uk" | "ltd.uk" | "plc.uk" | "net.uk"
            | "com.au" | "net.au" | "org.au" | "edu.au" | "gov.au" | "asn.au" | "id.au"
            | "co.jp" | "ne.jp" | "or.jp" | "ac.jp" | "go.jp" | "ed.jp" | "gr.jp" | "lg.jp"
            | "com.cn" | "net.cn" | "org.cn" | "gov.cn" | "edu.cn"
            | "com.vn" | "net.vn" | "org.vn" | "edu.vn" | "gov.vn" | "biz.vn" | "info.vn"
            | "name.vn" | "pro.vn" | "int.vn" | "ac.vn" | "health.vn"
            | "co.kr" | "or.kr" | "ne.kr" | "go.kr" | "re.kr" | "ac.kr"
            | "com.br" | "net.br" | "org.br" | "gov.br" | "edu.br"
            | "com.mx" | "org.mx" | "gob.mx" | "edu.mx"
            | "co.in" | "net.in" | "org.in" | "gen.in" | "firm.in" | "ind.in" | "gov.in"
            | "ac.in" | "edu.in" | "nic.in"
            | "co.nz" | "net.nz" | "org.nz" | "govt.nz" | "ac.nz" | "school.nz"
            | "com.sg" | "net.sg" | "org.sg" | "gov.sg" | "edu.sg"
            | "com.tw" | "net.tw" | "org.tw" | "gov.tw" | "edu.tw"
            | "com.hk" | "net.hk" | "org.hk" | "gov.hk" | "edu.hk"
            | "com.my" | "net.my" | "org.my" | "gov.my" | "edu.my"
            | "com.tr" | "net.tr" | "org.tr" | "gov.tr" | "edu.tr"
            | "com.ua" | "net.ua" | "org.ua" | "gov.ua" | "edu.ua"
            | "com.ar" | "net.ar" | "org.ar" | "gov.ar" | "edu.ar"
            | "co.za" | "org.za" | "net.za" | "gov.za" | "ac.za" | "edu.za"
            | "co.il" | "org.il" | "net.il" | "ac.il" | "gov.il"
            | "com.pl" | "net.pl" | "org.pl" | "gov.pl" | "edu.pl"
            | "co.id" | "or.id" | "web.id" | "go.id" | "ac.id" | "my.id" | "biz.id"
            | "com.ph" | "net.ph" | "org.ph" | "gov.ph" | "edu.ph"
            | "co.th" | "in.th" | "ac.th" | "go.th" | "or.th"
            | "com.sa" | "com.eg" | "com.pk" | "com.ng" | "com.pe" | "com.co" | "com.ve"
            | "github.io" | "gitlab.io" | "pages.dev" | "workers.dev" | "web.app"
            | "firebaseapp.com" | "vercel.app" | "netlify.app" | "herokuapp.com"
            | "appspot.com" | "cloudfront.net" | "amazonaws.com" | "azurewebsites.net"
            | "blogspot.com" | "wordpress.com"
    )
}

fn is_public_suffix(domain: &str) -> bool {
    !domain.contains('.') || is_multipart_public_suffix(domain)
}

fn registrable_site(host: &str) -> String {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    let bare = h.trim_matches(|c| c == '[' || c == ']');
    if bare.is_empty() || bare == "localhost" || bare.parse::<IpAddr>().is_ok() {
        return h;
    }
    let labels: Vec<&str> = h.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 {
        return labels.join(".");
    }
    let last2 = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    let take = if is_multipart_public_suffix(&last2) && labels.len() >= 3 { 3 } else { 2 };
    labels[labels.len() - take..].join(".")
}

fn is_same_site(a: &ParsedUrl, b: &ParsedUrl) -> bool {
    a.scheme.eq_ignore_ascii_case(&b.scheme)
        && !a.host.is_empty()
        && !b.host.is_empty()
        && registrable_site(&a.host) == registrable_site(&b.host)
}

fn same_site_allows(
    c: &StoredCookie,
    url: &ParsedUrl,
    initiator: Option<&ParsedUrl>,
    is_top_nav: bool,
    is_safe_method: bool,
) -> bool {
    let same_site = initiator.is_none_or(|init| is_same_site(init, url));
    match c.same_site.as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("strict") => same_site,
        Some("none") | Some("no_restriction") => c.secure && url.scheme.eq_ignore_ascii_case("https"),
        _ => same_site || (is_top_nav && is_safe_method),
    }
}

fn build_fetch_metadata_headers(
    url: &ParsedUrl,
    method: &str,
    initiator: Option<&str>,
    resource_type: &str,
    extra_headers: &[(String, String)],
    removed_req: &HashSet<String>,
) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let init_parsed = initiator.and_then(ParsedUrl::parse);
    let rt = resource_type.to_ascii_lowercase();
    if let Some(ref init) = init_parsed {
        if matches!(init.scheme.as_str(), "http" | "https")
            && !(init.scheme == "https" && url.scheme == "http")
            && should_inject_default("referer", extra_headers, removed_req)
        {
            let referer = sanitize_hdr_val(init.raw.split('#').next().unwrap_or(&init.raw));
            if !referer.is_empty() {
                out.push(("Referer", referer));
            }
        }
        if !init.host.is_empty()
            && matches!(init.scheme.as_str(), "http" | "https" | "chrome-extension")
            && should_inject_default("origin", extra_headers, removed_req)
        {
            let is_get_or_head = method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD");
            let is_xhr_fetch = matches!(rt.as_str(), "fetch" | "xhr" | "xmlhttprequest");
            if !is_get_or_head || (is_xhr_fetch && !is_same_origin(init, url)) {
                let origin = sanitize_hdr_val(&init.origin());
                if !origin.is_empty() {
                    out.push(("Origin", origin));
                }
            }
        }
    }
    if should_inject_default("sec-fetch-site", extra_headers, removed_req) {
        let site = match init_parsed.as_ref() {
            None => "none",
            Some(init) if init.host.is_empty() => "none",
            Some(init) if is_same_origin(init, url) => "same-origin",
            Some(init) if is_same_site(init, url) => "same-site",
            Some(_) => "cross-site",
        };
        out.push(("Sec-Fetch-Site", site.to_string()));
    }
    if should_inject_default("sec-fetch-mode", extra_headers, removed_req) {
        let mode = match rt.as_str() {
            "main_frame" | "sub_frame" | "document" => "navigate",
            "xmlhttprequest" | "xhr" | "fetch" | "font" => "cors",
            _ => "no-cors",
        };
        out.push(("Sec-Fetch-Mode", mode.to_string()));
    }
    if should_inject_default("sec-fetch-dest", extra_headers, removed_req) {
        let dest = match rt.as_str() {
            "main_frame" | "sub_frame" | "document" => "document",
            "script" => "script",
            "stylesheet" | "style" => "style",
            "image" => "image",
            "font" => "font",
            "media" | "video" | "audio" => "media",
            _ => "empty",
        };
        out.push(("Sec-Fetch-Dest", dest.to_string()));
    }
    out
}

type WebRequestSink = Arc<dyn Fn(&str, Value) + Send + Sync>;
pub type WebRequestBlockingHook = Arc<dyn Fn(&str, Value) -> Option<Value> + Send + Sync>;

fn web_request_sink() -> &'static Mutex<Option<WebRequestSink>> {
    static SINK: OnceLock<Mutex<Option<WebRequestSink>>> = OnceLock::new();
    SINK.get_or_init(|| Mutex::new(None))
}

#[allow(dead_code)]
pub fn set_web_request_sink(sink: Option<Arc<dyn Fn(&str, Value) + Send + Sync>>) {
    if let Ok(mut g) = web_request_sink().lock() {
        *g = sink;
    }
}

fn web_request_blocking_hook() -> &'static Mutex<Option<WebRequestBlockingHook>> {
    static HOOK: OnceLock<Mutex<Option<WebRequestBlockingHook>>> = OnceLock::new();
    HOOK.get_or_init(|| Mutex::new(None))
}

#[allow(dead_code)]
pub fn set_web_request_blocking_hook(hook: Option<WebRequestBlockingHook>) {
    if let Ok(mut g) = web_request_blocking_hook().lock() {
        *g = hook;
    }
}

fn wr_tab_id(tab_id: Option<u64>) -> i64 {
    tab_id.map(|t| t as i64).unwrap_or(-1)
}

fn next_web_request_id() -> String {
    static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed).to_string()
}

fn now_epoch_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

fn headers_to_wr_json(headers: &[(String, String)]) -> Value {
    Value::Array(
        headers
            .iter()
            .map(|(k, v)| json!({ "name": k, "value": v }))
            .collect(),
    )
}

fn build_web_request_body(headers: &[(String, String)], body: &[u8]) -> Value {
    const MAX_WEB_REQUEST_BODY_BYTES: usize = 1024 * 1024;
    let is_form = header_value(headers, "content-type")
        .and_then(|ct| {
            ct.split(';')
                .next()
                .map(|m| m.trim().eq_ignore_ascii_case("application/x-www-form-urlencoded"))
        })
        .unwrap_or(false);
    if is_form && body.len() <= MAX_WEB_REQUEST_BODY_BYTES {
        if let Ok(text) = std::str::from_utf8(body) {
            let mut form_map = serde_json::Map::new();
            for (k, v) in parse_query(text) {
                match form_map.entry(k) {
                    serde_json::map::Entry::Occupied(mut occ) => {
                        if let Some(arr) = occ.get_mut().as_array_mut() {
                            arr.push(Value::String(v));
                        }
                    }
                    serde_json::map::Entry::Vacant(vac) => {
                        vac.insert(Value::Array(vec![Value::String(v)]));
                    }
                }
            }
            return json!({ "formData": Value::Object(form_map) });
        }
    }
    let capped = &body[..body.len().min(MAX_WEB_REQUEST_BODY_BYTES)];
    json!({ "raw": [{ "bytes": capped }] })
}

fn parse_wr_headers_json(val: &Value) -> Option<Vec<(String, String)>> {
    let arr = val.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let value = item
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        out.push((name.to_string(), value));
    }
    Some(out)
}

fn apply_wr_response_headers(resp: &mut HttpResponse, headers: Vec<(String, String)>) {
    resp.headers = headers
        .into_iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v))
        .collect();
    resp.content_type = header_value(&resp.headers, "content-type").unwrap_or_default();
    resp.content_disposition = header_value(&resp.headers, "content-disposition").unwrap_or_default();
    resp.content_length = header_value(&resp.headers, "content-length").and_then(|s| s.parse::<u64>().ok());
    resp.content_range = header_value(&resp.headers, "content-range").unwrap_or_default();
}

fn net_err_name(code: i32) -> &'static str {
    match code {
        ERR_DNS => "net::ERR_NAME_NOT_RESOLVED",
        ERR_TIMEOUT => "net::ERR_TIMED_OUT",
        ERR_TLS => "net::ERR_CERT_AUTHORITY_INVALID",
        ERR_BLOCKED => "net::ERR_BLOCKED_BY_CLIENT",
        _ => "net::ERR_FAILED",
    }
}

fn emit_web_request(
    ext: Option<&ExtRuntime>,
    event: &str,
    tab_id: Option<u64>,
    build_details: impl FnOnce() -> Value,
) {
    let Some(ext_rt) = ext else { return };
    if !ext_rt.has_web_request_listeners(event) {
        return;
    }
    let sink = web_request_sink().lock().ok().and_then(|g| g.clone());
    if let Some(cb) = sink {
        let mut details = build_details();
        if let Some(obj) = details.as_object_mut() {
            obj.entry("tabId").or_insert_with(|| json!(wr_tab_id(tab_id)));
            obj.entry("frameId").or_insert_with(|| json!(0));
        }
        cb(event, details);
    }
}

fn call_web_request_blocking(
    ext: Option<&ExtRuntime>,
    event: &str,
    tab_id: Option<u64>,
    build_details: impl FnOnce() -> Value,
) -> Option<Value> {
    let ext_rt = ext?;
    if !ext_rt.has_blocking_web_request_listeners(event) {
        return None;
    }
    let hook = web_request_blocking_hook().lock().ok().and_then(|g| g.clone())?;
    let mut details = build_details();
    if let Some(obj) = details.as_object_mut() {
        obj.entry("tabId").or_insert_with(|| json!(wr_tab_id(tab_id)));
        obj.entry("frameId").or_insert_with(|| json!(0));
    }
    hook(event, details)
}

fn preserve_redirect_fragment(from: &ParsedUrl, next: &mut ParsedUrl) {
    if next.fragment.is_none() {
        if let Some(ref frag) = from.fragment {
            next.fragment = Some(frag.clone());
            next.raw.push('#');
            next.raw.push_str(frag);
        }
    }
}

fn strip_cross_origin_redirect_headers(
    from: &ParsedUrl,
    to: &ParsedUrl,
    headers: &mut Vec<(String, String)>,
) {
    if !is_same_origin(from, to) {
        headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("authorization") && !k.eq_ignore_ascii_case("cookie")
        });
    }
}

fn apply_http_redirect_transition(
    status: u16,
    from: &ParsedUrl,
    next: &mut ParsedUrl,
    method: &mut String,
    body: &mut Option<Vec<u8>>,
    headers: &mut Vec<(String, String)>,
) {
    preserve_redirect_fragment(from, next);
    strip_cross_origin_redirect_headers(from, next, headers);
    let drop_body = match status {
        301 | 302 => method.eq_ignore_ascii_case("POST"),
        303 => !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD"),
        _ => false,
    };
    if drop_body {
        *method = "GET".into();
        *body = None;
        headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("content-type")
                && !k.eq_ignore_ascii_case("content-length")
                && !k.eq_ignore_ascii_case("content-encoding")
                && !k.eq_ignore_ascii_case("content-language")
        });
    }
}

fn apply_header_ops(headers: &mut Vec<(String, String)>, ops: &[DnrHeaderOp]) {
    for op in ops {
        let name = op.header.trim();
        if name.is_empty() {
            continue;
        }
        match op.operation.to_ascii_lowercase().as_str() {
            "remove" => {
                headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
            }
            "set" => {
                let val = op.value.clone().unwrap_or_default();
                headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
                headers.push((name.to_string(), val));
            }
            "append" => {
                let val = op.value.clone().unwrap_or_default();
                if name.eq_ignore_ascii_case("set-cookie") {
                    headers.push(("set-cookie".to_string(), val));
                } else if let Some((_, existing)) = headers.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
                    if !existing.is_empty() && !val.is_empty() {
                        existing.push_str(", ");
                    }
                    existing.push_str(&val);
                } else {
                    headers.push((name.to_string(), val));
                }
            }
            _ => {}
        }
    }
}

fn collect_removed_headers(ops: &[DnrHeaderOp]) -> HashSet<String> {
    let mut removed = HashSet::new();
    for op in ops {
        let name = op.header.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        match op.operation.to_ascii_lowercase().as_str() {
            "remove" => {
                removed.insert(name);
            }
            "set" | "append" => {
                removed.remove(&name);
            }
            _ => {}
        }
    }
    removed
}

fn should_inject_default(name: &str, extra_headers: &[(String, String)], removed_req: &HashSet<String>) -> bool {
    !removed_req.contains(name) && !extra_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
}

fn apply_resp_header_ops(resp: &mut HttpResponse, ops: &[DnrHeaderOp]) {
    if ops.is_empty() {
        return;
    }
    apply_header_ops(&mut resp.headers, ops);
    let touches = |name: &str| ops.iter().any(|op| op.header.trim().eq_ignore_ascii_case(name));
    if touches("content-type") {
        resp.content_type = header_value(&resp.headers, "content-type").unwrap_or_default();
    }
    if touches("content-disposition") {
        resp.content_disposition = header_value(&resp.headers, "content-disposition").unwrap_or_default();
    }
    if touches("content-length") {
        resp.content_length = header_value(&resp.headers, "content-length").and_then(|s| s.parse::<u64>().ok());
    }
    if touches("content-range") {
        resp.content_range = header_value(&resp.headers, "content-range").unwrap_or_default();
    }
}

const DNS_APP_SETTINGS_VERSION1: u32 = 1;
const DNS_APP_SETTINGS_EXCLUSIVE_SERVERS: u64 = 1;
const DNS_CUSTOM_SERVER_TYPE_DOH: u32 = 2;
const DOH_CACHE_MAX: usize = 512;

#[repr(C)]
struct DnsApplicationSettings {
    version: u32,
    flags: u64,
}

#[repr(C)]
struct DnsCustomServer {
    server_type: u32,
    flags: u64,
    template: *mut u16,
    max_sa: [u8; 32],
}

type DnsSetAppSettingsFn =
    unsafe extern "system" fn(u32, *const DnsCustomServer, *const DnsApplicationSettings) -> u32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DohAnswer {
    pub ips: Vec<IpAddr>,
    pub ttl_secs: u32,
    pub blocked: bool,
}

struct DohState {
    template: String,
    os_doh_active: bool,
    cache: HashMap<String, (Instant, DohAnswer)>,
}

fn doh_state() -> &'static Mutex<DohState> {
    static STATE: OnceLock<Mutex<DohState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(DohState {
            template: String::new(),
            os_doh_active: false,
            cache: HashMap::new(),
        })
    })
}

fn dns_set_app_settings_fn() -> Option<DnsSetAppSettingsFn> {
    static FN: OnceLock<Option<DnsSetAppSettingsFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        let h = LoadLibraryW(w!("dnsapi.dll")).ok()?;
        let proc = GetProcAddress(h, s!("DnsSetApplicationSettings"))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, DnsSetAppSettingsFn>(proc))
    })
}

fn encode_sockaddr_inet(ip: IpAddr) -> [u8; 32] {
    let mut out = [0u8; 32];
    match ip {
        IpAddr::V4(v4) => {
            out[0..2].copy_from_slice(&2u16.to_le_bytes());
            out[4..8].copy_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            out[0..2].copy_from_slice(&23u16.to_le_bytes());
            out[8..24].copy_from_slice(&v6.octets());
        }
    }
    out
}

fn bootstrap_ips(host: &str) -> Vec<IpAddr> {
    let low = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    match low.as_str() {
        "dns.google" => vec![IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), IpAddr::V4(Ipv4Addr::new(8, 8, 4, 4))],
        "cloudflare-dns.com" | "1.1.1.1" => vec![IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), IpAddr::V4(Ipv4Addr::new(1, 0, 0, 1))],
        "dns.quad9.net" => vec![IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)), IpAddr::V4(Ipv4Addr::new(149, 112, 112, 112))],
        "dns.adguard-dns.com" => vec![IpAddr::V4(Ipv4Addr::new(94, 140, 14, 14)), IpAddr::V4(Ipv4Addr::new(94, 140, 15, 15))],
        "doh.opendns.com" => vec![IpAddr::V4(Ipv4Addr::new(208, 67, 222, 222)), IpAddr::V4(Ipv4Addr::new(208, 67, 220, 220))],
        "doh.cleanbrowsing.org" => vec![IpAddr::V4(Ipv4Addr::new(185, 228, 168, 168)), IpAddr::V4(Ipv4Addr::new(185, 228, 169, 168))],
        _ => {
            if let Ok(ip) = low.parse::<IpAddr>() {
                return vec![ip];
            }
            (low.as_str(), 443u16)
                .to_socket_addrs()
                .map(|it| it.map(|sa| sa.ip()).take(4).collect())
                .unwrap_or_default()
        }
    }
}

fn apply_os_doh(template: &str) -> bool {
    let Some(func) = dns_set_app_settings_fn() else { return false };
    unsafe {
        let reset = DnsApplicationSettings {
            version: DNS_APP_SETTINGS_VERSION1,
            flags: 0,
        };
        let _ = func(0, std::ptr::null(), &reset);
        if template.is_empty() {
            return false;
        }
        let Some(parsed) = ParsedUrl::parse(template) else { return false };
        let ips = bootstrap_ips(&parsed.host);
        if ips.is_empty() {
            return false;
        }
        let mut wide: Vec<u16> = template.encode_utf16().chain(std::iter::once(0)).collect();
        let servers: Vec<DnsCustomServer> = ips
            .into_iter()
            .map(|ip| DnsCustomServer {
                server_type: DNS_CUSTOM_SERVER_TYPE_DOH,
                flags: 0,
                template: wide.as_mut_ptr(),
                max_sa: encode_sockaddr_inet(ip),
            })
            .collect();
        let settings = DnsApplicationSettings {
            version: DNS_APP_SETTINGS_VERSION1,
            flags: DNS_APP_SETTINGS_EXCLUSIVE_SERVERS,
        };
        let rc = func(servers.len() as u32, servers.as_ptr(), &settings);
        rc == 0
    }
}

pub fn configure_doh(template: &str) -> bool {
    let t = template.trim();
    let active = apply_os_doh(t);
    if let Ok(mut st) = doh_state().lock() {
        st.template = t.to_string();
        st.os_doh_active = active;
        st.cache.clear();
    }
    active
}

pub fn build_dns_query(host: &str, qtype: u16) -> Option<Vec<u8>> {
    let clean = host.trim().trim_end_matches('.');
    if clean.is_empty() || clean.len() > 253 {
        return None;
    }
    let mut pkt = Vec::with_capacity(clean.len() + 18);
    pkt.extend_from_slice(&0x1234u16.to_be_bytes());
    pkt.extend_from_slice(&0x0100u16.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    for label in clean.split('.') {
        let len = label.len();
        if len == 0 || len > 63 || !label.is_ascii() {
            return None;
        }
        pkt.push(len as u8);
        pkt.extend_from_slice(label.as_bytes());
    }
    pkt.push(0);
    pkt.extend_from_slice(&qtype.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes());
    Some(pkt)
}

fn skip_dns_name(pkt: &[u8], mut off: usize) -> Option<usize> {
    let mut jumps = 0u8;
    loop {
        let len = *pkt.get(off)?;
        if len == 0 {
            return Some(off + 1);
        }
        if len & 0xC0 == 0xC0 {
            jumps += 1;
            if jumps > 16 || off + 1 >= pkt.len() {
                return None;
            }
            return Some(off + 2);
        }
        if len & 0xC0 != 0 {
            return None;
        }
        off = off.checked_add(1 + len as usize)?;
        if off > pkt.len() {
            return None;
        }
    }
}

pub fn parse_dns_response(pkt: &[u8]) -> Result<DohAnswer, i32> {
    if pkt.len() < 12 || (pkt[2] & 0x80) == 0 || (pkt[2] & 0x02) != 0 {
        return Err(ERR_DNS);
    }
    let rcode = pkt[3] & 0x0F;
    if rcode == 3 || rcode == 5 {
        return Ok(DohAnswer { ips: Vec::new(), ttl_secs: 60, blocked: true });
    }
    if rcode != 0 {
        return Err(ERR_DNS);
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let mut off = 12usize;
    for _ in 0..qdcount {
        off = skip_dns_name(pkt, off).ok_or(ERR_DNS)?;
        off = off.checked_add(4).ok_or(ERR_DNS)?;
        if off > pkt.len() {
            return Err(ERR_DNS);
        }
    }
    let mut ips = Vec::new();
    let mut min_ttl: Option<u32> = None;
    let mut blocked = false;
    for _ in 0..ancount {
        off = skip_dns_name(pkt, off).ok_or(ERR_DNS)?;
        if off + 10 > pkt.len() {
            return Err(ERR_DNS);
        }
        let rtype = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let _rclass = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]);
        let ttl = u32::from_be_bytes([pkt[off + 4], pkt[off + 5], pkt[off + 6], pkt[off + 7]]);
        let rdlen = u16::from_be_bytes([pkt[off + 8], pkt[off + 9]]) as usize;
        off += 10;
        let rdata = pkt.get(off..off.checked_add(rdlen).ok_or(ERR_DNS)?).ok_or(ERR_DNS)?;
        off += rdlen;
        match (rtype, rdlen) {
            (1, 4) => {
                let ip = Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]);
                if ip.is_unspecified() {
                    blocked = true;
                } else {
                    ips.push(IpAddr::V4(ip));
                }
                min_ttl = Some(min_ttl.map_or(ttl, |m| m.min(ttl)));
            }
            (28, 16) => {
                let oct: [u8; 16] = rdata.try_into().map_err(|_| ERR_DNS)?;
                let ip = Ipv6Addr::from(oct);
                if ip.is_unspecified() {
                    blocked = true;
                } else {
                    ips.push(IpAddr::V6(ip));
                }
                min_ttl = Some(min_ttl.map_or(ttl, |m| m.min(ttl)));
            }
            _ => {}
        }
    }
    let ttl_secs = min_ttl.unwrap_or(60).clamp(30, 3600);
    Ok(DohAnswer { ips, ttl_secs, blocked })
}

fn resolve_doh_wire(doh_url: &str, host: &str, jar: &CookieJar) -> Result<DohAnswer, NetErr> {
    let parsed = ParsedUrl::parse(doh_url).ok_or(NetErr { code: ERR_DNS })?;
    let hdrs = [
        ("Content-Type".to_string(), "application/dns-message".to_string()),
        ("Accept".to_string(), "application/dns-message".to_string()),
    ];
    let empty_removed = HashSet::new();
    let query_qtype = |qtype: u16| -> Result<DohAnswer, NetErr> {
        let wire = build_dns_query(host, qtype).ok_or(NetErr { code: ERR_DNS })?;
        let (resp, _, _) = winhttp_once(&parsed, "POST", Some(&wire), &hdrs, &empty_removed, &[], jar, false, false, None, Some(6_000), None, "other", false)?;
        if resp.status != 200 {
            return Err(NetErr { code: ERR_DNS });
        }
        parse_dns_response(&resp.body).map_err(|code| NetErr { code })
    };
    let ans = query_qtype(1)?;
    if ans.ips.is_empty() && !ans.blocked {
        query_qtype(28)
    } else {
        Ok(ans)
    }
}

fn resolve_doh_cached(doh_url: &str, host: &str, jar: &CookieJar) -> Result<DohAnswer, NetErr> {
    let key = host.to_ascii_lowercase();
    let now = Instant::now();
    if let Ok(mut st) = doh_state().lock() {
        if let Some((exp, ans)) = st.cache.get(&key) {
            if *exp > now {
                return Ok(ans.clone());
            }
            st.cache.remove(&key);
        }
    }
    let ans = resolve_doh_wire(doh_url, &key, jar)?;
    if let Ok(mut st) = doh_state().lock() {
        if st.cache.len() >= DOH_CACHE_MAX {
            st.cache.retain(|_, (exp, _)| *exp > now);
            if st.cache.len() >= DOH_CACHE_MAX {
                st.cache.clear();
            }
        }
        st.cache.insert(key, (now + Duration::from_secs(ans.ttl_secs as u64), ans.clone()));
    }
    Ok(ans)
}

static NET_ADBLOCK: AtomicBool = AtomicBool::new(true);
static NET_BLOCKED_COUNT: AtomicU64 = AtomicU64::new(0);

#[allow(dead_code)]
pub fn set_adblock(on: bool) {
    NET_ADBLOCK.store(on, Ordering::Relaxed);
}

pub fn record_blocked() {
    NET_BLOCKED_COUNT.fetch_add(1, Ordering::Relaxed);
}

#[allow(dead_code)]
pub fn blocked_total() -> u64 {
    NET_BLOCKED_COUNT.load(Ordering::Relaxed)
}

fn doh_fallback_target(parsed: &ParsedUrl, jar: &CookieJar) -> Result<Option<String>, NetErr> {
    let doh_fallback = doh_state().lock().ok().and_then(|st| {
        (!st.template.is_empty() && !st.os_doh_active).then(|| st.template.clone())
    });
    let Some(doh_url) = doh_fallback else {
        return Ok(None);
    };
    let bare_host = parsed.host.trim_matches(|c| c == '[' || c == ']');
    let is_local = bare_host.eq_ignore_ascii_case("localhost") || bare_host.parse::<IpAddr>().is_ok();
    let same_doh_host = ParsedUrl::parse(&doh_url)
        .is_some_and(|du| du.host.eq_ignore_ascii_case(&parsed.host));
    if is_local || same_doh_host {
        return Ok(None);
    }
    let ans = resolve_doh_cached(&doh_url, &parsed.host, jar)?;
    if ans.blocked || ans.ips.is_empty() {
        return Err(NetErr { code: ERR_DNS });
    }
    Ok((parsed.scheme == "http" || parsed.scheme == "ws").then(|| ans.ips[0].to_string()))
}

const HTTP_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
const HTTP_CACHE_DISK_RAM_MAX_BYTES: usize = 8 * 1024 * 1024;
const HTTP_CACHE_DISK_RAM_MAX_ENTRY_BYTES: usize = 512 * 1024;
#[allow(dead_code)]
const HTTP_CACHE_DISK_MAX_BYTES: usize = 64 * 1024 * 1024;
const HTTP_CACHE_MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;
const MAX_CACHE_TTL_SECS: u64 = 31_536_000;

fn safe_instant_add_secs(now: Instant, secs: u64) -> Instant {
    let d = Duration::from_secs(secs.min(MAX_CACHE_TTL_SECS));
    now.checked_add(d).unwrap_or(now)
}

#[derive(Default)]
struct CacheDirectives {
    no_store: bool,
    no_cache: bool,
    max_age: Option<Duration>,
}

enum CacheLookup {
    Miss,
    Fresh(HttpResponse),
    Stale {
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

struct CachedEntry {
    resp: HttpResponse,
    etag: Option<String>,
    last_modified: Option<String>,
    expires_at: Option<Instant>,
    no_cache: bool,
    vary: Vec<(String, String)>,
    last_used: u64,
    size: usize,
}

struct HttpCache {
    entries: HashMap<(String, String), CachedEntry>,
    total_bytes: usize,
    seq: u64,
    max_bytes: usize,
    disk: Option<PartitionedHttpCacheDb>,
}

#[cfg(test)]
fn default_cache_partition(url: &str) -> String {
    ParsedUrl::parse(url)
        .map(|p| p.origin())
        .filter(|o| !o.is_empty())
        .unwrap_or_else(|| url.to_string())
}

fn cache_partition_key(initiator: Option<&str>, target: &ParsedUrl) -> String {
    if let Some(init) = initiator.and_then(ParsedUrl::parse) {
        if !init.host.is_empty()
            && matches!(init.scheme.as_str(), "http" | "https" | "chrome-extension")
        {
            let origin = init.origin();
            if !origin.is_empty() {
                return origin;
            }
        }
    }
    let origin = target.origin();
    if !origin.is_empty() {
        return origin;
    }
    target.raw.clone()
}

fn cached_entry_to_row(
    partition: &str,
    url: &str,
    entry: &CachedEntry,
    now: Instant,
    now_unix: i64,
) -> CachedHttpRow {
    let expires_at = if entry.no_cache {
        0
    } else if let Some(exp_inst) = entry.expires_at {
        let rem = exp_inst
            .saturating_duration_since(now)
            .as_secs()
            .min(MAX_CACHE_TTL_SECS);
        if rem > 0 {
            now_unix.saturating_add(rem as i64)
        } else {
            0
        }
    } else {
        0
    };
    CachedHttpRow {
        partition: partition.to_string(),
        url: url.to_string(),
        status: entry.resp.status,
        final_url: entry.resp.final_url.clone(),
        headers_json: serde_json::to_string(&entry.resp.headers).unwrap_or_else(|_| "[]".into()),
        body: entry.resp.body.clone(),
        stored_at: now_unix,
        expires_at,
        etag: entry.etag.clone(),
        last_modified: entry.last_modified.clone(),
        vary_json: serde_json::to_string(&entry.vary).unwrap_or_else(|_| "[]".into()),
        last_access: now_unix,
        byte_len: entry.resp.body.len(),
    }
}

fn cached_row_to_entry(row: CachedHttpRow, now: Instant, now_unix: i64, seq: u64) -> CachedEntry {
    let headers: Vec<(String, String)> =
        serde_json::from_str(&row.headers_json).unwrap_or_default();
    let vary: Vec<(String, String)> =
        serde_json::from_str(&row.vary_json).unwrap_or_default();
    let cc = parse_cache_control(&headers);
    let content_type = header_value(&headers, "content-type").unwrap_or_default();
    let content_disposition = header_value(&headers, "content-disposition").unwrap_or_default();
    let content_length = header_value(&headers, "content-length")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or(Some(row.body.len() as u64));
    let content_range = header_value(&headers, "content-range").unwrap_or_default();
    let size = row.body.len();
    let expires_at = if !cc.no_cache && row.expires_at > now_unix {
        let rem = (row.expires_at - now_unix) as u64;
        Some(safe_instant_add_secs(now, rem))
    } else {
        None
    };
    let resp = HttpResponse {
        final_url: row.final_url,
        status: row.status,
        status_text: if row.status == 200 {
            "OK".into()
        } else {
            String::new()
        },
        headers,
        content_type,
        content_disposition,
        content_length,
        content_range,
        redirected: false,
        body: row.body,
    };
    CachedEntry {
        resp,
        etag: row.etag,
        last_modified: row.last_modified,
        expires_at,
        no_cache: cc.no_cache,
        vary,
        last_used: seq,
        size,
    }
}

fn parse_vary_headers(headers: &[(String, String)]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("vary") {
            continue;
        }
        for token in v.split(',') {
            let name = token.trim().to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            if name == "*" {
                return None;
            }
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    Some(out)
}

fn request_header_normalized(req_headers: &[(String, String)], name_lower: &str) -> String {
    let vals: Vec<&str> = req_headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(name_lower))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
        .collect();
    vals.join(", ")
}

fn parse_expires_duration(headers: &[(String, String)], now_epoch: u64) -> Option<Duration> {
    let raw = header_value(headers, "expires")?;
    let exp_ts = parse_http_date(&raw)?;
    let base_ts = header_value(headers, "date")
        .and_then(|d| parse_http_date(&d))
        .unwrap_or(now_epoch);
    Some(Duration::from_secs(exp_ts.saturating_sub(base_ts)))
}

const DEFAULT_ACCEPT: &str = "text/html,application/xhtml+xml,*/*;q=0.8";
const DEFAULT_ACCEPT_ENCODING: &str = "gzip, deflate, zstd";
const DEFAULT_SEC_CH_UA: &str = "\"Chromium\";v=\"134\", \"Google Chrome\";v=\"134\", \"Madify\";v=\"1\"";
const DEFAULT_SEC_CH_UA_MOBILE: &str = "?0";
const DEFAULT_SEC_CH_UA_PLATFORM: &str = "\"Windows\"";

fn default_accept_language() -> String {
    let code = crate::lang::code();
    if code.is_empty() {
        "en-US,en;q=0.9".to_string()
    } else {
        format!("{code},en;q=0.9")
    }
}

#[allow(clippy::too_many_arguments)]
fn build_sent_request_headers(
    parsed: &ParsedUrl,
    method: &str,
    hdrs: &[(String, String)],
    rem: &HashSet<String>,
    jar: &CookieJar,
    send_creds: bool,
    initiator: Option<&str>,
    init_parsed: Option<&ParsedUrl>,
    resource_type: &str,
) -> Vec<(String, String)> {
    let mut sent_hdrs = hdrs.to_vec();
    let is_top_nav = resource_type.eq_ignore_ascii_case("main_frame");
    let is_safe_method = matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "OPTIONS" | "TRACE"
    );
    if send_creds && should_inject_default("cookie", hdrs, rem) {
        let cookie_hdr = jar.header_for_inner(parsed, true, init_parsed, is_top_nav, is_safe_method);
        if !cookie_hdr.is_empty() {
            sent_hdrs.push(("Cookie".into(), cookie_hdr));
        }
    }
    if should_inject_default("accept", hdrs, rem) {
        sent_hdrs.push(("Accept".into(), DEFAULT_ACCEPT.into()));
    }
    if should_inject_default("accept-language", hdrs, rem) {
        sent_hdrs.push(("Accept-Language".into(), default_accept_language()));
    }
    if should_inject_default("accept-encoding", hdrs, rem) {
        sent_hdrs.push(("Accept-Encoding".into(), DEFAULT_ACCEPT_ENCODING.into()));
    }
    if should_inject_default("sec-ch-ua", hdrs, rem) {
        sent_hdrs.push(("Sec-CH-UA".into(), DEFAULT_SEC_CH_UA.into()));
    }
    if should_inject_default("sec-ch-ua-mobile", hdrs, rem) {
        sent_hdrs.push(("Sec-CH-UA-Mobile".into(), DEFAULT_SEC_CH_UA_MOBILE.into()));
    }
    if should_inject_default("sec-ch-ua-platform", hdrs, rem) {
        sent_hdrs.push(("Sec-CH-UA-Platform".into(), DEFAULT_SEC_CH_UA_PLATFORM.into()));
    }
    for (k, v) in build_fetch_metadata_headers(
        parsed,
        method,
        initiator,
        resource_type,
        hdrs,
        rem,
    ) {
        sent_hdrs.push((k.to_string(), v));
    }
    sent_hdrs
}

enum HeadersReceivedOutcome {
    Continue,
    Cancel,
    Redirect(String),
}

#[allow(clippy::too_many_arguments)]
fn process_response_headers_and_cookies(
    resp: &mut HttpResponse,
    resp_header_ops: &[DnrHeaderOp],
    ext: Option<&ExtRuntime>,
    tab_id: Option<u64>,
    req_id: &str,
    event_url: &str,
    method: &str,
    resource_type: &str,
    parsed: &ParsedUrl,
    jar: &CookieJar,
    send_creds: bool,
    ingest_cookies: bool,
) -> HeadersReceivedOutcome {
    apply_resp_header_ops(resp, resp_header_ops);
    let mut forced_redirect: Option<String> = None;
    if let Some(action) = call_web_request_blocking(ext, "onHeadersReceived", tab_id, || {
        json!({
            "requestId": req_id,
            "url": event_url,
            "method": method,
            "type": resource_type,
            "timeStamp": now_epoch_ms(),
            "statusCode": resp.status,
            "responseHeaders": headers_to_wr_json(&resp.headers),
        })
    }) {
        if action.get("cancel").and_then(Value::as_bool) == Some(true) {
            return HeadersReceivedOutcome::Cancel;
        }
        if let Some(new_hdrs) = action.get("responseHeaders").and_then(parse_wr_headers_json) {
            apply_wr_response_headers(resp, new_hdrs);
        }
        if let Some(redir) = action.get("redirectUrl").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            forced_redirect = Some(redir.to_string());
        }
    }
    if ingest_cookies && send_creds && forced_redirect.is_none() {
        for (k, v) in &resp.headers {
            if k.eq_ignore_ascii_case("set-cookie") {
                jar.ingest_set_cookie(parsed, v);
            }
        }
    }
    match forced_redirect {
        Some(redir) => HeadersReceivedOutcome::Redirect(redir),
        None => HeadersReceivedOutcome::Continue,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_effective_cache_headers(
    parsed: &ParsedUrl,
    method: &str,
    req_headers: &[(String, String)],
    removed_req: &HashSet<String>,
    jar: &CookieJar,
    send_creds: bool,
    initiator: Option<&str>,
    resource_type: &str,
) -> Vec<(String, String)> {
    let mut out = req_headers.to_vec();
    let init_parsed = initiator.and_then(ParsedUrl::parse);
    let is_top_nav = resource_type.eq_ignore_ascii_case("main_frame");
    let is_safe_method = matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "OPTIONS" | "TRACE"
    );
    if send_creds && should_inject_default("cookie", req_headers, removed_req) {
        let cookie_hdr = jar.header_for_inner(parsed, true, init_parsed.as_ref(), is_top_nav, is_safe_method);
        if !cookie_hdr.is_empty() {
            out.push(("cookie".into(), cookie_hdr));
        }
    }
    if should_inject_default("accept", req_headers, removed_req) {
        out.push(("accept".into(), "text/html,application/xhtml+xml,*/*;q=0.8".into()));
    }
    if should_inject_default("accept-language", req_headers, removed_req) {
        out.push(("accept-language".into(), default_accept_language()));
    }
    if should_inject_default("accept-encoding", req_headers, removed_req) {
        out.push(("accept-encoding".into(), DEFAULT_ACCEPT_ENCODING.into()));
    }
    if should_inject_default("user-agent", req_headers, removed_req) {
        out.push(("user-agent".into(), DEFAULT_UA.to_string()));
    }
    for (k, v) in build_fetch_metadata_headers(parsed, method, initiator, resource_type, req_headers, removed_req) {
        out.push((k.to_ascii_lowercase(), v));
    }
    out
}

fn merge_304_headers(resp: &mut HttpResponse, headers_304: &[(String, String)]) {
    let updated_names: Vec<String> = headers_304
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("set-cookie"))
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    if updated_names.is_empty() {
        return;
    }
    resp.headers.retain(|(k, _)| {
        let kl = k.to_ascii_lowercase();
        !updated_names.iter().any(|u| u == &kl)
    });
    for (k, v) in headers_304 {
        if !k.eq_ignore_ascii_case("set-cookie") {
            resp.headers.push((k.to_ascii_lowercase(), v.clone()));
        }
    }
    if updated_names.iter().any(|u| u == "content-type") {
        resp.content_type = header_value(&resp.headers, "content-type").unwrap_or_default();
    }
    if updated_names.iter().any(|u| u == "content-disposition") {
        resp.content_disposition = header_value(&resp.headers, "content-disposition").unwrap_or_default();
    }
}

impl HttpCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            seq: 0,
            max_bytes,
            disk: None,
        }
    }

    #[cfg(test)]
    fn with_disk(max_bytes: usize, disk: PartitionedHttpCacheDb) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            seq: 0,
            max_bytes,
            disk: Some(disk),
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    fn evict_ram_key(&mut self, key: &(String, String)) {
        if let Some(old) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.size);
        }
    }

    fn remove_partitioned(&mut self, partition: &str, url: &str) {
        let key = (partition.to_string(), url.to_string());
        self.evict_ram_key(&key);
        if let Some(db) = &self.disk {
            let _ = db.delete(partition, url);
        }
    }

    fn ram_max_bytes(&self) -> usize {
        if self.disk.is_some() {
            self.max_bytes.min(HTTP_CACHE_DISK_RAM_MAX_BYTES)
        } else {
            self.max_bytes
        }
    }

    fn ram_max_entry_bytes(&self) -> usize {
        if self.disk.is_some() {
            self.ram_max_bytes().min(HTTP_CACHE_DISK_RAM_MAX_ENTRY_BYTES)
        } else {
            self.max_bytes.min(HTTP_CACHE_MAX_ENTRY_BYTES)
        }
    }

    fn evict(&mut self) {
        let limit = self.ram_max_bytes();
        while self.total_bytes > limit {
            let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.evict_ram_key(&victim);
        }
    }

    #[cfg(test)]
    fn lookup(&mut self, url: &str, now: Instant) -> CacheLookup {
        self.lookup_with_mode(url, &[], CacheMode::Default, now)
    }

    #[cfg(test)]
    fn lookup_with_mode(
        &mut self,
        url: &str,
        req_headers: &[(String, String)],
        mode: CacheMode,
        now: Instant,
    ) -> CacheLookup {
        let partition = default_cache_partition(url);
        self.lookup_partitioned(&partition, url, req_headers, mode, now)
    }

    fn lookup_partitioned(
        &mut self,
        partition: &str,
        url: &str,
        req_headers: &[(String, String)],
        mode: CacheMode,
        now: Instant,
    ) -> CacheLookup {
        if mode == CacheMode::Bypass {
            return CacheLookup::Miss;
        }
        let key = (partition.to_string(), url.to_string());
        if !self.entries.contains_key(&key) {
            let now_unix = now_epoch_secs().min(i64::MAX as u64) as i64;
            let disk_row = self
                .disk
                .as_ref()
                .and_then(|db| db.get(partition, url, now_unix).ok().flatten());
            if let Some(row) = disk_row {
                let seq = self.next_seq();
                let entry = cached_row_to_entry(row, now, now_unix, seq);
                let vary_ok = entry
                    .vary
                    .iter()
                    .all(|(hdr, cached_val)| request_header_normalized(req_headers, hdr) == *cached_val);
                if !vary_ok {
                    return CacheLookup::Miss;
                }
                let entry_fresh = !entry.no_cache && entry.expires_at.is_some_and(|exp| exp > now);
                let has_validator = entry.etag.is_some() || entry.last_modified.is_some();
                if !entry_fresh && !has_validator {
                    if let Some(db) = &self.disk {
                        let _ = db.delete(partition, url);
                    }
                    return CacheLookup::Miss;
                }
                let outcome = if entry_fresh && mode != CacheMode::Revalidate {
                    CacheLookup::Fresh(entry.resp.clone())
                } else {
                    CacheLookup::Stale {
                        etag: entry.etag.clone(),
                        last_modified: entry.last_modified.clone(),
                    }
                };
                if entry.size <= self.ram_max_entry_bytes() {
                    self.total_bytes = self.total_bytes.saturating_add(entry.size);
                    self.entries.insert(key, entry);
                    self.evict();
                }
                return outcome;
            }
            return CacheLookup::Miss;
        }
        let Some(entry) = self.entries.get(&key) else {
            return CacheLookup::Miss;
        };
        let vary_ok = entry
            .vary
            .iter()
            .all(|(hdr, cached_val)| request_header_normalized(req_headers, hdr) == *cached_val);
        if !vary_ok {
            return CacheLookup::Miss;
        }
        let entry_fresh = !entry.no_cache && entry.expires_at.is_some_and(|exp| exp > now);
        let has_validator = entry.etag.is_some() || entry.last_modified.is_some();
        if !entry_fresh && !has_validator {
            self.remove_partitioned(partition, url);
            return CacheLookup::Miss;
        }
        let seq = self.next_seq();
        let Some(entry) = self.entries.get_mut(&key) else {
            return CacheLookup::Miss;
        };
        entry.last_used = seq;
        if entry_fresh && mode != CacheMode::Revalidate {
            CacheLookup::Fresh(entry.resp.clone())
        } else {
            CacheLookup::Stale {
                etag: entry.etag.clone(),
                last_modified: entry.last_modified.clone(),
            }
        }
    }

    #[cfg(test)]
    fn store(&mut self, url: &str, resp: &HttpResponse, now: Instant) {
        self.store_with_req(url, &[], resp, CacheMode::Default, now);
    }

    #[cfg(test)]
    fn store_with_req(
        &mut self,
        url: &str,
        req_headers: &[(String, String)],
        resp: &HttpResponse,
        mode: CacheMode,
        now: Instant,
    ) {
        let partition = default_cache_partition(url);
        self.store_partitioned(&partition, url, req_headers, resp, mode, now);
    }

    fn store_partitioned(
        &mut self,
        partition: &str,
        url: &str,
        req_headers: &[(String, String)],
        resp: &HttpResponse,
        mode: CacheMode,
        now: Instant,
    ) {
        if mode == CacheMode::Bypass || resp.status != 200 {
            return;
        }
        let cc = parse_cache_control(&resp.headers);
        if cc.no_store {
            self.remove_partitioned(partition, url);
            return;
        }
        let Some(vary_names) = parse_vary_headers(&resp.headers) else {
            self.remove_partitioned(partition, url);
            return;
        };
        let etag = header_value(&resp.headers, "etag");
        let last_modified = header_value(&resp.headers, "last-modified");
        let fresh_dur = cc
            .max_age
            .or_else(|| parse_expires_duration(&resp.headers, now_epoch_secs()));
        let has_fresh_lifetime = fresh_dur.is_some_and(|d| !d.is_zero());
        if !has_fresh_lifetime && etag.is_none() && last_modified.is_none() {
            self.remove_partitioned(partition, url);
            return;
        }
        let size = resp.body.len();
        if size > HTTP_CACHE_MAX_ENTRY_BYTES || (self.disk.is_none() && size > self.max_bytes) {
            self.remove_partitioned(partition, url);
            return;
        }
        let vary: Vec<(String, String)> = vary_names
            .into_iter()
            .map(|h| {
                let val = request_header_normalized(req_headers, &h);
                (h, val)
            })
            .collect();
        let key = (partition.to_string(), url.to_string());
        self.evict_ram_key(&key);
        let seq = self.next_seq();
        let entry = CachedEntry {
            resp: resp.clone(),
            etag,
            last_modified,
            expires_at: fresh_dur.map(|d| safe_instant_add_secs(now, d.as_secs())),
            no_cache: cc.no_cache,
            vary,
            last_used: seq,
            size,
        };
        if let Some(db) = &self.disk {
            let now_unix = now_epoch_secs().min(i64::MAX as u64) as i64;
            let row = cached_entry_to_row(partition, url, &entry, now, now_unix);
            let _ = db.put(&row);
        }
        if size <= self.ram_max_entry_bytes() {
            self.entries.insert(key, entry);
            self.total_bytes = self.total_bytes.saturating_add(size);
            self.evict();
        }
    }

    #[cfg(test)]
    fn revalidate_304(
        &mut self,
        url: &str,
        req_headers: &[(String, String)],
        headers_304: &[(String, String)],
        now: Instant,
    ) -> Option<HttpResponse> {
        let partition = default_cache_partition(url);
        self.revalidate_304_partitioned(&partition, url, req_headers, headers_304, now)
    }

    fn revalidate_304_partitioned(
        &mut self,
        partition: &str,
        url: &str,
        req_headers: &[(String, String)],
        headers_304: &[(String, String)],
        now: Instant,
    ) -> Option<HttpResponse> {
        let key = (partition.to_string(), url.to_string());
        let now_unix = now_epoch_secs().min(i64::MAX as u64) as i64;
        let has_cc = headers_304.iter().any(|(k, _)| k.eq_ignore_ascii_case("cache-control"));
        let cc = parse_cache_control(headers_304);
        let vary_parsed = parse_vary_headers(headers_304);
        if cc.no_store || vary_parsed.is_none() {
            let mut old = if let Some(ram) = self.entries.remove(&key) {
                self.total_bytes = self.total_bytes.saturating_sub(ram.size);
                ram
            } else {
                let row = self
                    .disk
                    .as_ref()
                    .and_then(|db| db.get(partition, url, now_unix).ok().flatten())?;
                let seq = self.next_seq();
                cached_row_to_entry(row, now, now_unix, seq)
            };
            if let Some(db) = &self.disk {
                let _ = db.delete(partition, url);
            }
            merge_304_headers(&mut old.resp, headers_304);
            return Some(old.resp);
        }
        let mut from_disk: Option<CachedEntry> = None;
        if !self.entries.contains_key(&key) {
            let row = self
                .disk
                .as_ref()
                .and_then(|db| db.get(partition, url, now_unix).ok().flatten())?;
            let seq = self.next_seq();
            from_disk = Some(cached_row_to_entry(row, now, now_unix, seq));
        }
        let seq = self.next_seq();
        let entry = match from_disk.as_mut() {
            Some(e) => e,
            None => self.entries.get_mut(&key)?,
        };
        merge_304_headers(&mut entry.resp, headers_304);
        if let Some(max_age) = cc.max_age {
            entry.expires_at = Some(safe_instant_add_secs(now, max_age.as_secs()));
        } else if let Some(exp_dur) = parse_expires_duration(headers_304, now_epoch_secs()) {
            entry.expires_at = Some(safe_instant_add_secs(now, exp_dur.as_secs()));
        }
        if has_cc {
            entry.no_cache = cc.no_cache;
        }
        if let Some(etag) = header_value(headers_304, "etag") {
            entry.etag = Some(etag);
        }
        if let Some(lm) = header_value(headers_304, "last-modified") {
            entry.last_modified = Some(lm);
        }
        let has_vary = headers_304.iter().any(|(k, _)| k.eq_ignore_ascii_case("vary"));
        if has_vary {
            if let Some(vary_names) = vary_parsed {
                entry.vary = vary_names
                    .into_iter()
                    .map(|h| {
                        let val = request_header_normalized(req_headers, &h);
                        (h, val)
                    })
                    .collect();
            }
        }
        entry.last_used = seq;
        let result = entry.resp.clone();
        let updated_row = self
            .disk
            .as_ref()
            .map(|_| cached_entry_to_row(partition, url, entry, now, now_unix));
        if let (Some(db), Some(row)) = (&self.disk, updated_row) {
            let _ = db.put(&row);
        }
        if let Some(e) = from_disk {
            if e.size <= self.ram_max_entry_bytes() {
                self.total_bytes = self.total_bytes.saturating_add(e.size);
                self.entries.insert(key, e);
                self.evict();
            }
        }
        Some(result)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
        if let Some(db) = &self.disk {
            let _ = db.clear();
        }
    }
}

fn http_cache() -> &'static Mutex<HttpCache> {
    static CACHE: OnceLock<Mutex<HttpCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HttpCache::new(HTTP_CACHE_MAX_BYTES)))
}

fn cors_preflight_cache() -> &'static CorsPreflightCache {
    static CACHE: OnceLock<CorsPreflightCache> = OnceLock::new();
    CACHE.get_or_init(CorsPreflightCache::new)
}

#[allow(dead_code)]
pub fn init_persistent_http_cache(dir: &Path) {
    let db_path = dir.join("http_cache.sqlite");
    if let Ok(db) = PartitionedHttpCacheDb::open(&db_path, HTTP_CACHE_DISK_MAX_BYTES) {
        if let Ok(mut c) = http_cache().lock() {
            c.disk = Some(db);
            let max_entry = c.ram_max_entry_bytes();
            let oversized: Vec<(String, String)> = c
                .entries
                .iter()
                .filter(|(_, e)| e.size > max_entry)
                .map(|(k, _)| k.clone())
                .collect();
            for key in oversized {
                c.evict_ram_key(&key);
            }
            c.evict();
        }
    }
}

#[allow(dead_code)]
pub fn clear_http_cache() {
    if let Ok(mut c) = http_cache().lock() {
        c.clear();
    }
    cors_preflight_cache().clear();
}

fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn has_non_empty_auth(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && !v.trim().is_empty())
}

fn parse_cache_control(headers: &[(String, String)]) -> CacheDirectives {
    let mut out = CacheDirectives::default();
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("cache-control") {
            continue;
        }
        for token in v.split(',') {
            let t = token.trim();
            if t.eq_ignore_ascii_case("no-store") {
                out.no_store = true;
            } else if t.eq_ignore_ascii_case("no-cache") {
                out.no_cache = true;
            } else if let Some((name, val)) = t.split_once('=') {
                if name.trim().eq_ignore_ascii_case("max-age") {
                    if let Ok(secs) = val.trim().trim_matches('"').parse::<u64>() {
                        out.max_age = Some(Duration::from_secs(secs));
                    }
                }
            }
        }
    }
    out
}

fn strip_unsupported_accept_encoding(val: &str) -> Option<String> {
    let kept: Vec<&str> = val
        .split(',')
        .map(str::trim)
        .filter(|part| {
            let enc = part.split(';').next().unwrap_or("").trim();
            !enc.is_empty() && !enc.eq_ignore_ascii_case("br")
        })
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join(", "))
    }
}

fn header_has_in_process_encoding(ce: &str) -> bool {
    ce.split(',')
        .map(str::trim)
        .any(compress::is_supported_in_process_encoding)
}

fn decode_in_process_response(
    headers: &mut Vec<(String, String)>,
    content_length: &mut Option<u64>,
    body: &mut Vec<u8>,
    max_out: usize,
) -> Result<(), NetErr> {
    let ce_vals: Vec<String> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect();
    if ce_vals.is_empty() {
        return Ok(());
    }
    let combined_ce = ce_vals.join(", ");
    if !header_has_in_process_encoding(&combined_ce) {
        return Ok(());
    }
    if body.is_empty() {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-encoding"));
        *content_length = Some(0);
        return Ok(());
    }
    let decoded = compress::decompress_content_encoding(&combined_ce, body, max_out)
        .map_err(|_| NetErr { code: ERR_CONNECT })?;
    *body = decoded;
    let new_len = body.len() as u64;
    *content_length = Some(new_len);
    headers.retain(|(k, _)| {
        !k.eq_ignore_ascii_case("content-encoding") && !k.eq_ignore_ascii_case("content-length")
    });
    headers.push(("content-length".into(), new_len.to_string()));
    Ok(())
}

fn serialize_origin_header(origin: &str) -> String {
    let trimmed = origin.trim();
    if trimmed.eq_ignore_ascii_case("null") {
        return "null".to_string();
    }
    if let Some(parsed) = ParsedUrl::parse(trimmed) {
        if !parsed.host.is_empty()
            && matches!(parsed.scheme.as_str(), "http" | "https" | "chrome-extension")
        {
            return parsed.origin();
        }
    }
    "null".to_string()
}

fn filter_cors_exposed_headers(resp: &mut HttpResponse, expose_headers: Vec<String>) {
    let expose_set: HashSet<String> = expose_headers
        .into_iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    resp.headers.retain(|(k, _)| {
        let lower = k.trim().to_ascii_lowercase();
        if lower == "set-cookie" || lower == "set-cookie2" {
            return false;
        }
        security::is_cors_safelisted_response_header(&lower) || expose_set.contains(&lower)
    });
    resp.content_type = header_value(&resp.headers, "content-type").unwrap_or_default();
    resp.content_disposition =
        header_value(&resp.headers, "content-disposition").unwrap_or_default();
    resp.content_length = header_value(&resp.headers, "content-length")
        .and_then(|s| s.trim().parse::<u64>().ok());
    resp.content_range = header_value(&resp.headers, "content-range").unwrap_or_default();
}

fn apply_cors_response_policy_ex(
    resp: &mut HttpResponse,
    mode: RequestMode,
    cors_origin: Option<&str>,
    include_creds: bool,
) -> Result<bool, NetErr> {
    if mode == RequestMode::Navigate {
        return Ok(false);
    }
    let Some(origin) = cors_origin else {
        return Ok(false);
    };
    let target_url = resp.final_url.as_str();
    let check = security::validate_cors_response(
        mode,
        origin,
        target_url,
        &resp.headers,
        include_creds,
    );
    if !check.allowed {
        return Err(NetErr { code: ERR_BLOCKED });
    }
    if check.opaque {
        resp.status = 0;
        resp.status_text.clear();
        resp.headers.clear();
        resp.content_type.clear();
        resp.content_disposition.clear();
        resp.content_length = None;
        resp.content_range.clear();
        resp.body.clear();
        return Ok(true);
    }
    if mode == RequestMode::Cors && !security::is_same_origin(origin, target_url) {
        filter_cors_exposed_headers(resp, check.expose_headers);
    }
    Ok(false)
}

fn apply_cors_response_policy(
    resp: &mut HttpResponse,
    mode: RequestMode,
    cors_origin: Option<&str>,
    include_creds: bool,
) -> Result<(), NetErr> {
    apply_cors_response_policy_ex(resp, mode, cors_origin, include_creds).map(|_| ())
}

#[allow(clippy::too_many_arguments)]
fn run_cors_preflight(
    parsed: &ParsedUrl,
    origin: &str,
    method: &str,
    unsafe_headers: &[String],
    send_creds: bool,
    jar: &CookieJar,
    ext: Option<&ExtRuntime>,
    tab_id: Option<u64>,
    req_id: &str,
    cur_url: &str,
    initiator: Option<&str>,
    resource_type: &str,
) -> Result<(), NetErr> {
    let preflight_origin = serialize_origin_header(origin);
    let req_method_upper = method.trim().to_ascii_uppercase();
    let mut preflight_hdrs = vec![
        ("Origin".to_string(), preflight_origin),
        ("Access-Control-Request-Method".to_string(), req_method_upper),
        ("Sec-Fetch-Mode".to_string(), "cors".to_string()),
    ];
    if !unsafe_headers.is_empty() {
        preflight_hdrs.push((
            "Access-Control-Request-Headers".to_string(),
            unsafe_headers.join(","),
        ));
    }
    let empty_removed = HashSet::new();
    let preflight_ip = doh_fallback_target(parsed, jar)?;
    let (pf_resp, pf_redir, _) = winhttp_once(
        parsed,
        "OPTIONS",
        None,
        &preflight_hdrs,
        &empty_removed,
        &[],
        jar,
        false,
        false,
        preflight_ip.as_deref(),
        Some(10_000),
        initiator,
        resource_type,
        false,
    )?;
    if pf_redir.is_some() {
        emit_web_request(ext, "onErrorOccurred", tab_id, || {
            json!({
                "requestId": req_id,
                "url": cur_url,
                "method": method,
                "type": resource_type,
                "timeStamp": now_epoch_ms(),
                "error": net_err_name(ERR_BLOCKED),
            })
        });
        return Err(NetErr { code: ERR_BLOCKED });
    }
    match security::validate_cors_preflight(
        pf_resp.status,
        &pf_resp.headers,
        origin,
        method,
        unsafe_headers,
        send_creds,
    ) {
        Ok(max_age) => {
            cors_preflight_cache().insert(
                origin,
                cur_url,
                send_creds,
                method,
                unsafe_headers,
                max_age,
            );
            Ok(())
        }
        Err(_) => {
            emit_web_request(ext, "onErrorOccurred", tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": cur_url,
                    "method": method,
                    "type": resource_type,
                    "timeStamp": now_epoch_ms(),
                    "error": net_err_name(ERR_BLOCKED),
                })
            });
            Err(NetErr { code: ERR_BLOCKED })
        }
    }
}

pub fn fetch(
    req: &HttpRequest,
    jar: &CookieJar,
    ext: Option<&ExtRuntime>,
    adblock: bool,
    initiator: Option<&str>,
    resource_type: &str,
    on_blocked: &dyn Fn(),
) -> Result<HttpResponse, NetErr> {
    fetch_with_mode(
        req,
        RequestMode::Navigate,
        jar,
        ext,
        adblock,
        initiator,
        resource_type,
        on_blocked,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn fetch_with_mode(
    req: &HttpRequest,
    mode: RequestMode,
    jar: &CookieJar,
    ext: Option<&ExtRuntime>,
    adblock: bool,
    initiator: Option<&str>,
    resource_type: &str,
    on_blocked: &dyn Fn(),
) -> Result<HttpResponse, NetErr> {
    let mut cur_url = req.url.clone();
    let mut method = req.method.clone();
    let mut body = req.body.clone();
    let mut cur_headers = req.headers.clone();
    let mut redirected = false;
    let init_parsed = initiator.and_then(ParsedUrl::parse);
    let mut effective_cors_origin: Option<String> = initiator
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let req_id = next_web_request_id();
    let tab_id = req.tab_id;

    for _ in 0..=MAX_REDIRECTS {
        let parsed = ParsedUrl::parse(&cur_url).ok_or(NetErr { code: ERR_CONNECT })?;

        match parsed.scheme.as_str() {
            "about" => {
                let target = parsed.path.trim().to_ascii_lowercase();
                if target == "blank" || target == "srcdoc" {
                    return Ok(HttpResponse {
                        final_url: cur_url,
                        status: 200,
                        status_text: "OK".into(),
                        headers: vec![("content-type".into(), "text/html; charset=utf-8".into())],
                        content_type: "text/html; charset=utf-8".into(),
                        content_disposition: String::new(),
                        content_length: Some(0),
                        content_range: String::new(),
                        redirected,
                        body: Vec::new(),
                    });
                }
                return Err(NetErr { code: 404 });
            }
            "data" => {
                let (mime, bytes) = parsed.decode_data().ok_or(NetErr { code: ERR_CONNECT })?;
                return Ok(HttpResponse {
                    final_url: cur_url,
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![("content-type".into(), mime.clone())],
                    content_type: mime,
                    content_disposition: String::new(),
                    content_length: Some(bytes.len() as u64),
                    content_range: String::new(),
                    redirected,
                    body: bytes,
                });
            }
            "file" => {
                if mode != RequestMode::Navigate {
                    if let Some(orig) = effective_cors_origin.as_deref() {
                        if !security::is_same_origin(orig, &cur_url)
                            && matches!(mode, RequestMode::SameOrigin | RequestMode::Cors)
                        {
                            return Err(NetErr { code: ERR_BLOCKED });
                        }
                    }
                }
                let path = parsed.to_file_path().ok_or(NetErr { code: ERR_CONNECT })?;
                let bytes = std::fs::read(&path).map_err(|_| NetErr { code: 404 })?;
                let ct = crate::web::ext_runtime::mime_for(&path.to_string_lossy()).to_string();
                return Ok(HttpResponse {
                    final_url: cur_url,
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![("content-type".into(), ct.clone())],
                    content_type: ct,
                    content_disposition: String::new(),
                    content_length: Some(bytes.len() as u64),
                    content_range: String::new(),
                    redirected,
                    body: bytes,
                });
            }
            "chrome-extension" => {
                let ext_rt = ext.ok_or(NetErr { code: 404 })?;
                let ext_id = &parsed.host;
                let rel = percent_decode(parsed.path.trim_start_matches('/'));
                let self_ext = req
                    .caller_ext_id
                    .as_deref()
                    .is_some_and(|cid| cid.eq_ignore_ascii_case(ext_id));
                let eff_init = if self_ext { None } else { initiator };
                if !ext_rt.can_access_resource(ext_id, &rel, eff_init) {
                    return Err(NetErr { code: 403 });
                }
                let (raw_bytes, mime) = ext_rt.read_file(ext_id, &rel).ok_or(NetErr { code: 404 })?;
                let bytes = if mime == "text/css" || rel.to_ascii_lowercase().ends_with(".css") {
                    ext_rt.localize_css(ext_id, &String::from_utf8_lossy(&raw_bytes)).into_bytes()
                } else {
                    raw_bytes
                };
                return Ok(HttpResponse {
                    final_url: cur_url,
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![("content-type".into(), mime.to_string())],
                    content_type: mime.to_string(),
                    content_disposition: String::new(),
                    content_length: Some(bytes.len() as u64),
                    content_range: String::new(),
                    redirected,
                    body: bytes,
                });
            }
            "http" | "https" => {}
            _ => return Err(NetErr { code: ERR_CONNECT }),
        }

        let cross_origin = mode != RequestMode::Navigate
            && effective_cors_origin
                .as_deref()
                .is_some_and(|orig| !security::is_same_origin(orig, &cur_url));
        if mode == RequestMode::SameOrigin && cross_origin {
            emit_web_request(ext, "onErrorOccurred", tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": cur_url,
                    "method": method,
                    "type": resource_type,
                    "timeStamp": now_epoch_ms(),
                    "error": net_err_name(ERR_BLOCKED),
                })
            });
            return Err(NetErr { code: ERR_BLOCKED });
        }

        if let Some(action) = call_web_request_blocking(ext, "onBeforeRequest", tab_id, || {
            let mut obj = json!({
                "requestId": req_id,
                "url": cur_url,
                "method": method,
                "type": resource_type,
                "timeStamp": now_epoch_ms(),
            });
            if let Some(init) = initiator {
                obj["initiator"] = json!(init);
            }
            if ext.is_some_and(|ext_rt| ext_rt.wants_web_request_body("onBeforeRequest")) {
                if let Some(bytes) = body.as_deref().filter(|b| !b.is_empty()) {
                    obj["requestBody"] = build_web_request_body(&cur_headers, bytes);
                }
            }
            obj
        }) {
            if action.get("cancel").and_then(Value::as_bool) == Some(true) {
                on_blocked();
                emit_web_request(ext, "onErrorOccurred", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "error": net_err_name(ERR_BLOCKED),
                    })
                });
                return Err(NetErr { code: ERR_BLOCKED });
            }
            if let Some(redir) = action.get("redirectUrl").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                let next_url = if let Some(next_p) = parsed.resolve(redir) {
                    strip_cross_origin_redirect_headers(&parsed, &next_p, &mut cur_headers);
                    next_p.raw
                } else {
                    redir.to_string()
                };
                emit_web_request(ext, "onBeforeRedirect", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "statusCode": 307,
                        "redirectUrl": next_url,
                        "responseHeaders": [],
                    })
                });
                cur_url = next_url;
                redirected = true;
                continue;
            }
        }

        emit_web_request(ext, "onBeforeRequest", tab_id, || {
            let mut obj = json!({
                "requestId": req_id,
                "url": cur_url,
                "method": method,
                "type": resource_type,
                "timeStamp": now_epoch_ms(),
            });
            if let Some(init) = initiator {
                obj["initiator"] = json!(init);
            }
            if ext.is_some_and(|ext_rt| ext_rt.wants_web_request_body("onBeforeRequest")) {
                if let Some(bytes) = body.as_deref().filter(|b| !b.is_empty()) {
                    obj["requestBody"] = build_web_request_body(&cur_headers, bytes);
                }
            }
            obj
        });

        let mut req_headers = cur_headers.clone();
        let mut removed_req: HashSet<String> = HashSet::new();
        let mut resp_header_ops: Vec<DnrHeaderOp> = Vec::new();
        if let Some(ext_rt) = ext {
            let decision = ext_rt.evaluate_dnr_ext(&cur_url, initiator, resource_type, tab_id, &method);
            match decision.verdict {
                DnrVerdict::Block => {
                    on_blocked();
                    emit_web_request(ext, "onErrorOccurred", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": cur_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "error": net_err_name(ERR_BLOCKED),
                        })
                    });
                    return Err(NetErr { code: ERR_BLOCKED });
                }
                DnrVerdict::Redirect(next) => {
                    if let Some(next_p) = parsed.resolve(&next) {
                        strip_cross_origin_redirect_headers(&parsed, &next_p, &mut cur_headers);
                    }
                    emit_web_request(ext, "onBeforeRedirect", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": cur_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "statusCode": 307,
                            "redirectUrl": next,
                            "responseHeaders": [],
                        })
                    });
                    cur_url = next;
                    redirected = true;
                    continue;
                }
                DnrVerdict::Allow => {}
                DnrVerdict::None => {
                    if adblock && resource_type != "main_frame" && is_blocked(&cur_url) {
                        on_blocked();
                        emit_web_request(ext, "onErrorOccurred", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": cur_url,
                                "method": method,
                                "type": resource_type,
                                "timeStamp": now_epoch_ms(),
                                "error": net_err_name(ERR_BLOCKED),
                            })
                        });
                        return Err(NetErr { code: ERR_BLOCKED });
                    }
                }
            }
            if !decision.req_headers.is_empty() {
                removed_req = collect_removed_headers(&decision.req_headers);
                apply_header_ops(&mut req_headers, &decision.req_headers);
            }
            resp_header_ops = decision.resp_headers;
        } else if adblock && resource_type != "main_frame" && is_blocked(&cur_url) {
            on_blocked();
            return Err(NetErr { code: ERR_BLOCKED });
        }
        let send_creds = match req.credentials {
            CredentialsMode::Include => true,
            CredentialsMode::Omit => false,
            CredentialsMode::SameOrigin => {
                let same_init = init_parsed.as_ref().is_none_or(|ip| is_same_origin(ip, &parsed));
                let same_cors = effective_cors_origin
                    .as_deref()
                    .is_none_or(|orig| security::is_same_origin(orig, &cur_url));
                same_init && same_cors
            }
        };

        if let Some(origin) = effective_cors_origin.as_deref() {
            if security::needs_cors_preflight(mode, &method, &cur_headers, origin, &cur_url) {
                let unsafe_headers = security::cors_unsafe_request_header_names(&cur_headers);
                if !cors_preflight_cache().lookup(
                    origin,
                    &cur_url,
                    send_creds,
                    &method,
                    &unsafe_headers,
                ) {
                    run_cors_preflight(
                        &parsed,
                        origin,
                        &method,
                        &unsafe_headers,
                        send_creds,
                        jar,
                        ext,
                        tab_id,
                        &req_id,
                        &cur_url,
                        initiator,
                        resource_type,
                    )?;
                }
            }
            if mode == RequestMode::Cors
                && cross_origin
                && should_inject_default("origin", &req_headers, &removed_req)
            {
                req_headers.push(("Origin".into(), serialize_origin_header(origin)));
            }
        }
        if mode != RequestMode::Navigate
            && should_inject_default("sec-fetch-mode", &req_headers, &removed_req)
        {
            req_headers.push(("Sec-Fetch-Mode".into(), mode.as_sec_fetch_mode().into()));
        }

        let cache_partition = cache_partition_key(initiator, &parsed);
        let use_cache = ext.is_some()
            && req.cache_mode != CacheMode::Bypass
            && method.eq_ignore_ascii_case("GET")
            && !has_non_empty_auth(&req_headers);
        let cache_req_headers = if use_cache {
            build_effective_cache_headers(
                &parsed,
                &method,
                &req_headers,
                &removed_req,
                jar,
                send_creds,
                initiator,
                resource_type,
            )
        } else {
            Vec::new()
        };
        let mut sent_conditional = false;
        if use_cache {
            let lookup = http_cache().lock().ok().map(|mut c| {
                c.lookup_partitioned(
                    &cache_partition,
                    &parsed.raw,
                    &cache_req_headers,
                    req.cache_mode,
                    Instant::now(),
                )
            });
            match lookup {
                Some(CacheLookup::Fresh(mut cached)) => {
                    cached.final_url = parsed.raw.clone();
                    cached.redirected = redirected;
                    let event_url = cached.final_url.clone();
                    match process_response_headers_and_cookies(
                        &mut cached,
                        &resp_header_ops,
                        ext,
                        tab_id,
                        &req_id,
                        &event_url,
                        &method,
                        resource_type,
                        &parsed,
                        jar,
                        send_creds,
                        false,
                    ) {
                        HeadersReceivedOutcome::Cancel => {
                            on_blocked();
                            emit_web_request(ext, "onErrorOccurred", tab_id, || {
                                json!({
                                    "requestId": req_id,
                                    "url": cached.final_url,
                                    "method": method,
                                    "type": resource_type,
                                    "timeStamp": now_epoch_ms(),
                                    "error": net_err_name(ERR_BLOCKED),
                                })
                            });
                            return Err(NetErr { code: ERR_BLOCKED });
                        }
                        HeadersReceivedOutcome::Redirect(redir) => {
                            let next_url = if let Some(next_p) = parsed.resolve(&redir) {
                                strip_cross_origin_redirect_headers(&parsed, &next_p, &mut cur_headers);
                                next_p.raw
                            } else {
                                redir
                            };
                            emit_web_request(ext, "onHeadersReceived", tab_id, || {
                                json!({
                                    "requestId": req_id,
                                    "url": cached.final_url,
                                    "method": method,
                                    "type": resource_type,
                                    "timeStamp": now_epoch_ms(),
                                    "statusCode": cached.status,
                                    "responseHeaders": headers_to_wr_json(&cached.headers),
                                })
                            });
                            emit_web_request(ext, "onBeforeRedirect", tab_id, || {
                                json!({
                                    "requestId": req_id,
                                    "url": cur_url,
                                    "method": method,
                                    "type": resource_type,
                                    "timeStamp": now_epoch_ms(),
                                    "statusCode": 307,
                                    "redirectUrl": next_url,
                                    "responseHeaders": headers_to_wr_json(&cached.headers),
                                })
                            });
                            cur_url = next_url;
                            redirected = true;
                            continue;
                        }
                        HeadersReceivedOutcome::Continue => {}
                    }
                    if let Err(e) = apply_cors_response_policy(
                        &mut cached,
                        mode,
                        effective_cors_origin.as_deref(),
                        send_creds,
                    ) {
                        emit_web_request(ext, "onErrorOccurred", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": cached.final_url,
                                "method": method,
                                "type": resource_type,
                                "timeStamp": now_epoch_ms(),
                                "error": net_err_name(e.code),
                            })
                        });
                        return Err(e);
                    }
                    emit_web_request(ext, "onHeadersReceived", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": cached.final_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "statusCode": cached.status,
                            "responseHeaders": headers_to_wr_json(&cached.headers),
                        })
                    });
                    emit_web_request(ext, "onCompleted", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": cached.final_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "statusCode": cached.status,
                            "responseHeaders": headers_to_wr_json(&cached.headers),
                            "fromCache": true,
                        })
                    });
                    return Ok(cached);
                }
                Some(CacheLookup::Stale { etag, last_modified }) => {
                    let has_inm = req_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("if-none-match"));
                    let has_ims = req_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("if-modified-since"));
                    if let Some(tag) = etag {
                        if !has_inm {
                            req_headers.push(("If-None-Match".into(), tag));
                            sent_conditional = true;
                        }
                    }
                    if let Some(lm) = last_modified {
                        if !has_ims {
                            req_headers.push(("If-Modified-Since".into(), lm));
                            sent_conditional = true;
                        }
                    }
                }
                _ => {}
            }
        }

        let build_sent_hdrs = |hdrs: &[(String, String)], rem: &HashSet<String>| {
            build_sent_request_headers(
                &parsed,
                &method,
                hdrs,
                rem,
                jar,
                send_creds,
                initiator,
                init_parsed.as_ref(),
                resource_type,
            )
        };

        let mut sent_hdrs_before = None;
        if let Some(action) = call_web_request_blocking(ext, "onBeforeSendHeaders", tab_id, || {
            let sent = build_sent_hdrs(&req_headers, &removed_req);
            let details = json!({
                "requestId": req_id,
                "url": cur_url,
                "method": method,
                "type": resource_type,
                "timeStamp": now_epoch_ms(),
                "requestHeaders": headers_to_wr_json(&sent),
            });
            sent_hdrs_before = Some(sent);
            details
        }) {
            if action.get("cancel").and_then(Value::as_bool) == Some(true) {
                on_blocked();
                emit_web_request(ext, "onErrorOccurred", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "error": net_err_name(ERR_BLOCKED),
                    })
                });
                return Err(NetErr { code: ERR_BLOCKED });
            }
            if let Some(new_hdrs) = action.get("requestHeaders").and_then(parse_wr_headers_json) {
                if let Some(prev_hdrs) = sent_hdrs_before.as_ref() {
                    for (k, _) in prev_hdrs {
                        if !new_hdrs.iter().any(|(nk, _)| nk.eq_ignore_ascii_case(k)) {
                            removed_req.insert(k.to_ascii_lowercase());
                        }
                    }
                }
                for (nk, _) in &new_hdrs {
                    removed_req.remove(&nk.to_ascii_lowercase());
                }
                req_headers = new_hdrs;
            }
        }

        emit_web_request(ext, "onBeforeSendHeaders", tab_id, || {
            let sent_hdrs = build_sent_hdrs(&req_headers, &removed_req);
            json!({
                "requestId": req_id,
                "url": cur_url,
                "method": method,
                "type": resource_type,
                "timeStamp": now_epoch_ms(),
                "requestHeaders": headers_to_wr_json(&sent_hdrs),
            })
        });

        let connect_ip = match doh_fallback_target(&parsed, jar) {
            Ok(ip) => ip,
            Err(e) => {
                emit_web_request(ext, "onErrorOccurred", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "error": net_err_name(e.code),
                    })
                });
                return Err(e);
            }
        };

        match winhttp_once(
            &parsed,
            &method,
            body.as_deref(),
            &req_headers,
            &removed_req,
            &resp_header_ops,
            jar,
            send_creds,
            redirected,
            connect_ip.as_deref(),
            None,
            initiator,
            resource_type,
            req.stop_if_attachment,
        ) {
            Ok((mut resp, Some(mut loc), _)) => {
                let ingest_cookies = !matches!(req.redirect, RedirectMode::Error);
                let forced_redirect_url = match process_response_headers_and_cookies(
                    &mut resp,
                    &resp_header_ops,
                    ext,
                    tab_id,
                    &req_id,
                    &cur_url,
                    &method,
                    resource_type,
                    &parsed,
                    jar,
                    send_creds,
                    ingest_cookies,
                ) {
                    HeadersReceivedOutcome::Cancel => {
                        on_blocked();
                        emit_web_request(ext, "onErrorOccurred", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": cur_url,
                                "method": method,
                                "type": resource_type,
                                "timeStamp": now_epoch_ms(),
                                "error": net_err_name(ERR_BLOCKED),
                            })
                        });
                        return Err(NetErr { code: ERR_BLOCKED });
                    }
                    HeadersReceivedOutcome::Redirect(redir) => Some(redir),
                    HeadersReceivedOutcome::Continue => {
                        if let Some(new_loc) = header_value(&resp.headers, "location") {
                            loc = new_loc;
                        }
                        None
                    }
                };
                emit_web_request(ext, "onHeadersReceived", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "statusCode": resp.status,
                        "responseHeaders": headers_to_wr_json(&resp.headers),
                    })
                });
                if let Some(redir) = forced_redirect_url {
                    let next_url = if let Some(next_p) = parsed.resolve(&redir) {
                        strip_cross_origin_redirect_headers(&parsed, &next_p, &mut cur_headers);
                        next_p.raw
                    } else {
                        redir
                    };
                    emit_web_request(ext, "onBeforeRedirect", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": cur_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "statusCode": resp.status,
                            "redirectUrl": next_url,
                            "responseHeaders": headers_to_wr_json(&resp.headers),
                        })
                    });
                    cur_url = next_url;
                    redirected = true;
                    continue;
                }
                match req.redirect {
                    RedirectMode::Manual => {
                        if let Err(e) = apply_cors_response_policy(
                            &mut resp,
                            mode,
                            effective_cors_origin.as_deref(),
                            send_creds,
                        ) {
                            emit_web_request(ext, "onErrorOccurred", tab_id, || {
                                json!({
                                    "requestId": req_id,
                                    "url": resp.final_url,
                                    "method": method,
                                    "type": resource_type,
                                    "timeStamp": now_epoch_ms(),
                                    "error": net_err_name(e.code),
                                })
                            });
                            return Err(e);
                        }
                        emit_web_request(ext, "onCompleted", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": resp.final_url,
                                "method": method,
                                "type": resource_type,
                                "timeStamp": now_epoch_ms(),
                                "statusCode": resp.status,
                                "responseHeaders": headers_to_wr_json(&resp.headers),
                                "fromCache": false,
                            })
                        });
                        return Ok(resp);
                    }
                    RedirectMode::Error => {
                        emit_web_request(ext, "onErrorOccurred", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": cur_url,
                                "method": method,
                                "type": resource_type,
                                "timeStamp": now_epoch_ms(),
                                "error": net_err_name(ERR_CONNECT),
                            })
                        });
                        return Err(NetErr { code: ERR_CONNECT });
                    }
                    RedirectMode::Follow => {
                        if mode == RequestMode::Cors && cross_origin {
                            if let Some(orig) = effective_cors_origin.as_deref() {
                                let redir_cors = security::validate_cors_response(
                                    mode,
                                    orig,
                                    &cur_url,
                                    &resp.headers,
                                    send_creds,
                                );
                                if !redir_cors.allowed {
                                    emit_web_request(ext, "onErrorOccurred", tab_id, || {
                                        json!({
                                            "requestId": req_id,
                                            "url": cur_url,
                                            "method": method,
                                            "type": resource_type,
                                            "timeStamp": now_epoch_ms(),
                                            "error": net_err_name(ERR_BLOCKED),
                                        })
                                    });
                                    return Err(NetErr { code: ERR_BLOCKED });
                                }
                            }
                        }
                        let Some(mut next) = parsed.resolve(&loc) else {
                            emit_web_request(ext, "onErrorOccurred", tab_id, || {
                                json!({
                                    "requestId": req_id,
                                    "url": cur_url,
                                    "method": method,
                                    "type": resource_type,
                                    "timeStamp": now_epoch_ms(),
                                    "error": net_err_name(ERR_CONNECT),
                                })
                            });
                            return Err(NetErr { code: ERR_CONNECT });
                        };
                        if mode == RequestMode::Cors && cross_origin && !is_same_origin(&parsed, &next) {
                            effective_cors_origin = Some("null".to_string());
                        }
                        let orig_method = method.clone();
                        apply_http_redirect_transition(
                            resp.status,
                            &parsed,
                            &mut next,
                            &mut method,
                            &mut body,
                            &mut cur_headers,
                        );
                        emit_web_request(ext, "onBeforeRedirect", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": cur_url,
                                "method": orig_method,
                                "type": resource_type,
                                "timeStamp": now_epoch_ms(),
                                "statusCode": resp.status,
                                "redirectUrl": next.raw,
                                "responseHeaders": headers_to_wr_json(&resp.headers),
                            })
                        });
                        cur_url = next.raw;
                        redirected = true;
                    }
                }
            }
            Ok((mut resp, None, body_skipped)) => {
                let mut from_cache = false;
                if use_cache {
                    if sent_conditional && resp.status == 304 {
                        let sc_304: Vec<(String, String)> = resp
                            .headers
                            .iter()
                            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
                            .cloned()
                            .collect();
                        if let Some(mut cached) = http_cache()
                            .lock()
                            .ok()
                            .and_then(|mut c| {
                                c.revalidate_304_partitioned(
                                    &cache_partition,
                                    &parsed.raw,
                                    &cache_req_headers,
                                    &resp.headers,
                                    Instant::now(),
                                )
                            })
                        {
                            cached.final_url = parsed.raw.clone();
                            cached.redirected = redirected;
                            cached.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("set-cookie"));
                            cached.headers.extend(sc_304);
                            resp = cached;
                            from_cache = true;
                        }
                    } else if resp.status == 200 && !body_skipped {
                        if let Ok(mut c) = http_cache().lock() {
                            c.store_partitioned(
                                &cache_partition,
                                &parsed.raw,
                                &cache_req_headers,
                                &resp,
                                req.cache_mode,
                                Instant::now(),
                            );
                        }
                    }
                }
                let event_url = resp.final_url.clone();
                match process_response_headers_and_cookies(
                    &mut resp,
                    &resp_header_ops,
                    ext,
                    tab_id,
                    &req_id,
                    &event_url,
                    &method,
                    resource_type,
                    &parsed,
                    jar,
                    send_creds,
                    true,
                ) {
                    HeadersReceivedOutcome::Cancel => {
                        on_blocked();
                        emit_web_request(ext, "onErrorOccurred", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": resp.final_url,
                                "method": method,
                                "type": resource_type,
                                "timeStamp": now_epoch_ms(),
                                "error": net_err_name(ERR_BLOCKED),
                            })
                        });
                        return Err(NetErr { code: ERR_BLOCKED });
                    }
                    HeadersReceivedOutcome::Redirect(redir) => {
                        let next_url = if let Some(next_p) = parsed.resolve(&redir) {
                            strip_cross_origin_redirect_headers(&parsed, &next_p, &mut cur_headers);
                            next_p.raw
                        } else {
                            redir
                        };
                        emit_web_request(ext, "onHeadersReceived", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": resp.final_url,
                                "method": method,
                                "type": resource_type,
                                "timeStamp": now_epoch_ms(),
                                "statusCode": resp.status,
                                "responseHeaders": headers_to_wr_json(&resp.headers),
                            })
                        });
                        emit_web_request(ext, "onBeforeRedirect", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": cur_url,
                                "method": method,
                                "type": resource_type,
                                "timeStamp": now_epoch_ms(),
                                "statusCode": 307,
                                "redirectUrl": next_url,
                                "responseHeaders": headers_to_wr_json(&resp.headers),
                            })
                        });
                        cur_url = next_url;
                        redirected = true;
                        continue;
                    }
                    HeadersReceivedOutcome::Continue => {}
                }
                if let Err(e) = apply_cors_response_policy(
                    &mut resp,
                    mode,
                    effective_cors_origin.as_deref(),
                    send_creds,
                ) {
                    emit_web_request(ext, "onErrorOccurred", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": resp.final_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "error": net_err_name(e.code),
                        })
                    });
                    return Err(e);
                }
                emit_web_request(ext, "onHeadersReceived", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": resp.final_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "statusCode": resp.status,
                        "responseHeaders": headers_to_wr_json(&resp.headers),
                    })
                });
                emit_web_request(ext, "onCompleted", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": resp.final_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "statusCode": resp.status,
                        "responseHeaders": headers_to_wr_json(&resp.headers),
                        "fromCache": from_cache,
                    })
                });
                return Ok(resp);
            }
            Err(e) => {
                emit_web_request(ext, "onErrorOccurred", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "error": net_err_name(e.code),
                    })
                });
                return Err(e);
            }
        }
    }
    emit_web_request(ext, "onErrorOccurred", tab_id, || {
        json!({
            "requestId": req_id,
            "url": cur_url,
            "method": method,
            "type": resource_type,
            "timeStamp": now_epoch_ms(),
            "error": "net::ERR_TOO_MANY_REDIRECTS",
        })
    });
    Err(NetErr { code: ERR_CONNECT })
}

#[allow(dead_code, clippy::too_many_arguments)]
pub fn fetch_stream<F>(
    req: &HttpRequest,
    jar: &CookieJar,
    ext: Option<&ExtRuntime>,
    adblock: bool,
    initiator: Option<&str>,
    resource_type: &str,
    on_head: impl FnOnce(&HttpResponseHead) -> bool,
    on_chunk: F,
) -> Result<(), NetErr>
where
    F: FnMut(&[u8]) -> bool,
{
    let cancel = StreamCancel::new();
    fetch_stream_with_mode(
        req,
        RequestMode::Navigate,
        jar,
        ext,
        adblock,
        initiator,
        resource_type,
        &cancel,
        None,
        &|| {},
        on_head,
        on_chunk,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn fetch_stream_with_mode<F>(
    req: &HttpRequest,
    mode: RequestMode,
    jar: &CookieJar,
    ext: Option<&ExtRuntime>,
    adblock: bool,
    initiator: Option<&str>,
    resource_type: &str,
    cancel: &StreamCancel,
    recv_timeout_ms: Option<i32>,
    on_blocked: &dyn Fn(),
    on_head: impl FnOnce(&HttpResponseHead) -> bool,
    on_chunk: F,
) -> Result<(), NetErr>
where
    F: FnMut(&[u8]) -> bool,
{
    fetch_stream_inner(
        req,
        mode,
        jar,
        ext,
        adblock,
        initiator,
        resource_type,
        cancel,
        recv_timeout_ms,
        false,
        on_blocked,
        on_head,
        on_chunk,
    )
}

#[allow(clippy::too_many_arguments)]
fn fetch_stream_inner<F>(
    req: &HttpRequest,
    mode: RequestMode,
    jar: &CookieJar,
    ext: Option<&ExtRuntime>,
    adblock: bool,
    initiator: Option<&str>,
    resource_type: &str,
    cancel: &StreamCancel,
    recv_timeout_ms: Option<i32>,
    skip_preflight: bool,
    on_blocked: &dyn Fn(),
    on_head: impl FnOnce(&HttpResponseHead) -> bool,
    mut on_chunk: F,
) -> Result<(), NetErr>
where
    F: FnMut(&[u8]) -> bool,
{
    let mut cur_url = req.url.clone();
    let mut method = req.method.clone();
    let mut body = req.body.clone();
    let mut cur_headers = req.headers.clone();
    let mut redirected = false;
    let mut on_head = Some(on_head);
    let init_parsed = initiator.and_then(ParsedUrl::parse);
    let mut effective_cors_origin: Option<String> = initiator
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let req_id = next_web_request_id();
    let tab_id = req.tab_id;

    for _ in 0..=MAX_REDIRECTS {
        if cancel.is_cancelled() {
            return Err(NetErr { code: ERR_BLOCKED });
        }
        let parsed = ParsedUrl::parse(&cur_url).ok_or(NetErr { code: ERR_CONNECT })?;

        match parsed.scheme.as_str() {
            "about" => {
                let target = parsed.path.trim().to_ascii_lowercase();
                if target == "blank" || target == "srcdoc" {
                    let head = HttpResponseHead {
                        status: 200,
                        status_text: "OK".into(),
                        final_url: cur_url,
                        headers: vec![("content-type".into(), "text/html; charset=utf-8".into())],
                        content_type: "text/html; charset=utf-8".into(),
                        content_length: Some(0),
                        redirected,
                        is_opaque: false,
                    };
                    if let Some(cb) = on_head.take() {
                        let _ = cb(&head);
                    }
                    return Ok(());
                }
                return Err(NetErr { code: 404 });
            }
            "data" => {
                let (mime, bytes) = parsed.decode_data().ok_or(NetErr { code: ERR_CONNECT })?;
                let head = HttpResponseHead {
                    status: 200,
                    status_text: "OK".into(),
                    final_url: cur_url,
                    headers: vec![("content-type".into(), mime.clone())],
                    content_type: mime,
                    content_length: Some(bytes.len() as u64),
                    redirected,
                    is_opaque: false,
                };
                if let Some(cb) = on_head.take() {
                    if !cb(&head) {
                        return Ok(());
                    }
                }
                for chunk in bytes.chunks(STREAM_CHUNK_BYTES) {
                    if cancel.is_cancelled() {
                        return Err(NetErr { code: ERR_BLOCKED });
                    }
                    if !chunk.is_empty() && !on_chunk(chunk) {
                        break;
                    }
                }
                if cancel.is_cancelled() {
                    return Err(NetErr { code: ERR_BLOCKED });
                }
                return Ok(());
            }
            "file" => {
                if mode != RequestMode::Navigate {
                    if let Some(orig) = effective_cors_origin.as_deref() {
                        if !security::is_same_origin(orig, &cur_url) {
                            if matches!(mode, RequestMode::SameOrigin | RequestMode::Cors) {
                                return Err(NetErr { code: ERR_BLOCKED });
                            }
                            if mode == RequestMode::NoCors {
                                let head = HttpResponseHead {
                                    status: 0,
                                    status_text: String::new(),
                                    final_url: cur_url,
                                    headers: Vec::new(),
                                    content_type: String::new(),
                                    content_length: None,
                                    redirected,
                                    is_opaque: true,
                                };
                                if let Some(cb) = on_head.take() {
                                    let _ = cb(&head);
                                }
                                return Ok(());
                            }
                        }
                    }
                }
                let path = parsed.to_file_path().ok_or(NetErr { code: ERR_CONNECT })?;
                let mut file = std::fs::File::open(&path).map_err(|_| NetErr { code: 404 })?;
                let len = file.metadata().ok().map(|m| m.len());
                let ct = crate::web::ext_runtime::mime_for(&path.to_string_lossy()).to_string();
                let head = HttpResponseHead {
                    status: 200,
                    status_text: "OK".into(),
                    final_url: cur_url,
                    headers: vec![("content-type".into(), ct.clone())],
                    content_type: ct,
                    content_length: len,
                    redirected,
                    is_opaque: false,
                };
                if let Some(cb) = on_head.take() {
                    if !cb(&head) {
                        return Ok(());
                    }
                }
                let mut buf = [0u8; STREAM_CHUNK_BYTES];
                loop {
                    if cancel.is_cancelled() {
                        return Err(NetErr { code: ERR_BLOCKED });
                    }
                    let n = file.read(&mut buf).map_err(|_| NetErr { code: ERR_CONNECT })?;
                    if n == 0 {
                        break;
                    }
                    if !on_chunk(&buf[..n]) {
                        break;
                    }
                }
                if cancel.is_cancelled() {
                    return Err(NetErr { code: ERR_BLOCKED });
                }
                return Ok(());
            }
            "chrome-extension" => {
                let ext_rt = ext.ok_or(NetErr { code: 404 })?;
                let ext_id = &parsed.host;
                let rel = percent_decode(parsed.path.trim_start_matches('/'));
                let self_ext = req
                    .caller_ext_id
                    .as_deref()
                    .is_some_and(|cid| cid.eq_ignore_ascii_case(ext_id));
                let eff_init = if self_ext { None } else { initiator };
                if !ext_rt.can_access_resource(ext_id, &rel, eff_init) {
                    return Err(NetErr { code: 403 });
                }
                let (raw_bytes, mime) = ext_rt.read_file(ext_id, &rel).ok_or(NetErr { code: 404 })?;
                let bytes = if mime == "text/css" || rel.to_ascii_lowercase().ends_with(".css") {
                    ext_rt.localize_css(ext_id, &String::from_utf8_lossy(&raw_bytes)).into_bytes()
                } else {
                    raw_bytes
                };
                let head = HttpResponseHead {
                    status: 200,
                    status_text: "OK".into(),
                    final_url: cur_url,
                    headers: vec![("content-type".into(), mime.to_string())],
                    content_type: mime.to_string(),
                    content_length: Some(bytes.len() as u64),
                    redirected,
                    is_opaque: false,
                };
                if let Some(cb) = on_head.take() {
                    if !cb(&head) {
                        return Ok(());
                    }
                }
                for chunk in bytes.chunks(STREAM_CHUNK_BYTES) {
                    if cancel.is_cancelled() {
                        return Err(NetErr { code: ERR_BLOCKED });
                    }
                    if !chunk.is_empty() && !on_chunk(chunk) {
                        break;
                    }
                }
                if cancel.is_cancelled() {
                    return Err(NetErr { code: ERR_BLOCKED });
                }
                return Ok(());
            }
            "http" | "https" => {}
            _ => return Err(NetErr { code: ERR_CONNECT }),
        }

        let cross_origin = mode != RequestMode::Navigate
            && effective_cors_origin
                .as_deref()
                .is_some_and(|orig| !security::is_same_origin(orig, &cur_url));
        if mode == RequestMode::SameOrigin && cross_origin {
            emit_web_request(ext, "onErrorOccurred", tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": cur_url,
                    "method": method,
                    "type": resource_type,
                    "timeStamp": now_epoch_ms(),
                    "error": net_err_name(ERR_BLOCKED),
                })
            });
            return Err(NetErr { code: ERR_BLOCKED });
        }

        if let Some(action) = call_web_request_blocking(ext, "onBeforeRequest", tab_id, || {
            let mut obj = json!({
                "requestId": req_id,
                "url": cur_url,
                "method": method,
                "type": resource_type,
                "timeStamp": now_epoch_ms(),
            });
            if let Some(init) = initiator {
                obj["initiator"] = json!(init);
            }
            if ext.is_some_and(|ext_rt| ext_rt.wants_web_request_body("onBeforeRequest")) {
                if let Some(bytes) = body.as_deref().filter(|b| !b.is_empty()) {
                    obj["requestBody"] = build_web_request_body(&cur_headers, bytes);
                }
            }
            obj
        }) {
            if action.get("cancel").and_then(Value::as_bool) == Some(true) {
                on_blocked();
                emit_web_request(ext, "onErrorOccurred", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "error": net_err_name(ERR_BLOCKED),
                    })
                });
                return Err(NetErr { code: ERR_BLOCKED });
            }
            if let Some(redir) = action.get("redirectUrl").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                let next_url = if let Some(next_p) = parsed.resolve(redir) {
                    strip_cross_origin_redirect_headers(&parsed, &next_p, &mut cur_headers);
                    next_p.raw
                } else {
                    redir.to_string()
                };
                emit_web_request(ext, "onBeforeRedirect", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "statusCode": 307,
                        "redirectUrl": next_url,
                        "responseHeaders": [],
                    })
                });
                cur_url = next_url;
                redirected = true;
                continue;
            }
        }

        emit_web_request(ext, "onBeforeRequest", tab_id, || {
            let mut obj = json!({
                "requestId": req_id,
                "url": cur_url,
                "method": method,
                "type": resource_type,
                "timeStamp": now_epoch_ms(),
            });
            if let Some(init) = initiator {
                obj["initiator"] = json!(init);
            }
            obj
        });

        let mut req_headers = cur_headers.clone();
        let mut removed_req: HashSet<String> = HashSet::new();
        let mut resp_header_ops: Vec<DnrHeaderOp> = Vec::new();
        if let Some(ext_rt) = ext {
            let decision = ext_rt.evaluate_dnr_ext(&cur_url, initiator, resource_type, tab_id, &method);
            match decision.verdict {
                DnrVerdict::Block => {
                    on_blocked();
                    emit_web_request(ext, "onErrorOccurred", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": cur_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "error": net_err_name(ERR_BLOCKED),
                        })
                    });
                    return Err(NetErr { code: ERR_BLOCKED });
                }
                DnrVerdict::Redirect(next) => {
                    if let Some(next_p) = parsed.resolve(&next) {
                        strip_cross_origin_redirect_headers(&parsed, &next_p, &mut cur_headers);
                    }
                    emit_web_request(ext, "onBeforeRedirect", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": cur_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "statusCode": 307,
                            "redirectUrl": next,
                            "responseHeaders": [],
                        })
                    });
                    cur_url = next;
                    redirected = true;
                    continue;
                }
                DnrVerdict::Allow => {}
                DnrVerdict::None => {
                    if adblock && resource_type != "main_frame" && is_blocked(&cur_url) {
                        on_blocked();
                        emit_web_request(ext, "onErrorOccurred", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": cur_url,
                                "method": method,
                                "type": resource_type,
                                "timeStamp": now_epoch_ms(),
                                "error": net_err_name(ERR_BLOCKED),
                            })
                        });
                        return Err(NetErr { code: ERR_BLOCKED });
                    }
                }
            }
            if !decision.req_headers.is_empty() {
                removed_req = collect_removed_headers(&decision.req_headers);
                apply_header_ops(&mut req_headers, &decision.req_headers);
            }
            resp_header_ops = decision.resp_headers;
        } else if adblock && resource_type != "main_frame" && is_blocked(&cur_url) {
            on_blocked();
            return Err(NetErr { code: ERR_BLOCKED });
        }

        let send_creds = match req.credentials {
            CredentialsMode::Include => true,
            CredentialsMode::Omit => false,
            CredentialsMode::SameOrigin => {
                let same_init = init_parsed.as_ref().is_none_or(|ip| is_same_origin(ip, &parsed));
                let same_cors = effective_cors_origin
                    .as_deref()
                    .is_none_or(|orig| security::is_same_origin(orig, &cur_url));
                same_init && same_cors
            }
        };

        if let Some(origin) = effective_cors_origin.as_deref() {
            if !skip_preflight
                && security::needs_cors_preflight(mode, &method, &cur_headers, origin, &cur_url)
            {
                let unsafe_headers = security::cors_unsafe_request_header_names(&cur_headers);
                if !cors_preflight_cache().lookup(
                    origin,
                    &cur_url,
                    send_creds,
                    &method,
                    &unsafe_headers,
                ) {
                    if cancel.is_cancelled() {
                        return Err(NetErr { code: ERR_BLOCKED });
                    }
                    run_cors_preflight(
                        &parsed,
                        origin,
                        &method,
                        &unsafe_headers,
                        send_creds,
                        jar,
                        ext,
                        tab_id,
                        &req_id,
                        &cur_url,
                        initiator,
                        resource_type,
                    )?;
                }
            }
            if mode == RequestMode::Cors
                && cross_origin
                && should_inject_default("origin", &req_headers, &removed_req)
            {
                req_headers.push(("Origin".into(), serialize_origin_header(origin)));
            }
        }
        if mode != RequestMode::Navigate
            && should_inject_default("sec-fetch-mode", &req_headers, &removed_req)
        {
            req_headers.push(("Sec-Fetch-Mode".into(), mode.as_sec_fetch_mode().into()));
        }

        let build_sent_hdrs = |hdrs: &[(String, String)], rem: &HashSet<String>| {
            build_sent_request_headers(
                &parsed,
                &method,
                hdrs,
                rem,
                jar,
                send_creds,
                initiator,
                init_parsed.as_ref(),
                resource_type,
            )
        };

        let mut sent_hdrs_before = None;
        if let Some(action) = call_web_request_blocking(ext, "onBeforeSendHeaders", tab_id, || {
            let sent = build_sent_hdrs(&req_headers, &removed_req);
            let details = json!({
                "requestId": req_id,
                "url": cur_url,
                "method": method,
                "type": resource_type,
                "timeStamp": now_epoch_ms(),
                "requestHeaders": headers_to_wr_json(&sent),
            });
            sent_hdrs_before = Some(sent);
            details
        }) {
            if action.get("cancel").and_then(Value::as_bool) == Some(true) {
                on_blocked();
                emit_web_request(ext, "onErrorOccurred", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "error": net_err_name(ERR_BLOCKED),
                    })
                });
                return Err(NetErr { code: ERR_BLOCKED });
            }
            if let Some(new_hdrs) = action.get("requestHeaders").and_then(parse_wr_headers_json) {
                if let Some(prev_hdrs) = sent_hdrs_before.as_ref() {
                    for (k, _) in prev_hdrs {
                        if !new_hdrs.iter().any(|(nk, _)| nk.eq_ignore_ascii_case(k)) {
                            removed_req.insert(k.to_ascii_lowercase());
                        }
                    }
                }
                for (nk, _) in &new_hdrs {
                    removed_req.remove(&nk.to_ascii_lowercase());
                }
                req_headers = new_hdrs;
            }
        }

        emit_web_request(ext, "onBeforeSendHeaders", tab_id, || {
            let sent_hdrs = build_sent_hdrs(&req_headers, &removed_req);
            json!({
                "requestId": req_id,
                "url": cur_url,
                "method": method,
                "type": resource_type,
                "timeStamp": now_epoch_ms(),
                "requestHeaders": headers_to_wr_json(&sent_hdrs),
            })
        });

        if cancel.is_cancelled() {
            return Err(NetErr { code: ERR_BLOCKED });
        }

        let connect_ip = match doh_fallback_target(&parsed, jar) {
            Ok(ip) => ip,
            Err(e) => {
                emit_web_request(ext, "onErrorOccurred", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "error": net_err_name(e.code),
                    })
                });
                return Err(e);
            }
        };

        let opened = match unsafe {
            winhttp_open_and_send(
                &parsed,
                &method,
                body.as_deref(),
                &req_headers,
                &removed_req,
                jar,
                send_creds,
                connect_ip.as_deref(),
                None,
                recv_timeout_ms,
                Some(cancel),
                initiator,
                resource_type,
            )
        } {
            Ok(o) => o,
            Err(e) => {
                emit_web_request(ext, "onErrorOccurred", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "error": net_err_name(e.code),
                    })
                });
                return Err(e);
            }
        };

        let is_http_redir = matches!(opened.status, 301 | 302 | 303 | 307 | 308);
        let raw_loc = if is_http_redir {
            opened
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                .map(|(_, v)| v.clone())
                .or_else(|| unsafe { query_header(opened.req.as_raw(), WINHTTP_QUERY_LOCATION) })
        } else {
            None
        };

        let mut meta_resp = HttpResponse {
            final_url: parsed.raw.clone(),
            status: opened.status,
            status_text: opened.status_text,
            headers: opened.headers,
            content_type: opened.content_type,
            content_disposition: opened.content_disposition,
            content_length: opened.content_length,
            content_range: opened.content_range,
            redirected,
            body: Vec::new(),
        };
        let ingest_cookies = !(is_http_redir && matches!(req.redirect, RedirectMode::Error));
        let forced_redirect = match process_response_headers_and_cookies(
            &mut meta_resp,
            &resp_header_ops,
            ext,
            tab_id,
            &req_id,
            &cur_url,
            &method,
            resource_type,
            &parsed,
            jar,
            send_creds,
            ingest_cookies,
        ) {
            HeadersReceivedOutcome::Cancel => {
                on_blocked();
                emit_web_request(ext, "onErrorOccurred", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": cur_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "error": net_err_name(ERR_BLOCKED),
                    })
                });
                return Err(NetErr { code: ERR_BLOCKED });
            }
            HeadersReceivedOutcome::Redirect(redir) => Some(redir),
            HeadersReceivedOutcome::Continue => None,
        };

        if let Some(redir) = forced_redirect {
            let next_url = if let Some(next_p) = parsed.resolve(&redir) {
                strip_cross_origin_redirect_headers(&parsed, &next_p, &mut cur_headers);
                next_p.raw
            } else {
                redir
            };
            emit_web_request(ext, "onHeadersReceived", tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": cur_url,
                    "method": method,
                    "type": resource_type,
                    "timeStamp": now_epoch_ms(),
                    "statusCode": meta_resp.status,
                    "responseHeaders": headers_to_wr_json(&meta_resp.headers),
                })
            });
            emit_web_request(ext, "onBeforeRedirect", tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": cur_url,
                    "method": method,
                    "type": resource_type,
                    "timeStamp": now_epoch_ms(),
                    "statusCode": meta_resp.status,
                    "redirectUrl": next_url,
                    "responseHeaders": headers_to_wr_json(&meta_resp.headers),
                })
            });
            cur_url = next_url;
            redirected = true;
            continue;
        }

        let eff_loc = if is_http_redir {
            header_value(&meta_resp.headers, "location").or(raw_loc)
        } else {
            None
        };
        if let Some(loc) = eff_loc {
            emit_web_request(ext, "onHeadersReceived", tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": cur_url,
                    "method": method,
                    "type": resource_type,
                    "timeStamp": now_epoch_ms(),
                    "statusCode": meta_resp.status,
                    "responseHeaders": headers_to_wr_json(&meta_resp.headers),
                })
            });
            match req.redirect {
                RedirectMode::Manual => {
                    let is_opaque = match apply_cors_response_policy_ex(
                        &mut meta_resp,
                        mode,
                        effective_cors_origin.as_deref(),
                        send_creds,
                    ) {
                        Ok(opaque) => opaque,
                        Err(e) => {
                            emit_web_request(ext, "onErrorOccurred", tab_id, || {
                                json!({
                                    "requestId": req_id,
                                    "url": meta_resp.final_url,
                                    "method": method,
                                    "type": resource_type,
                                    "timeStamp": now_epoch_ms(),
                                    "error": net_err_name(e.code),
                                })
                            });
                            return Err(e);
                        }
                    };
                    let head = HttpResponseHead {
                        status: meta_resp.status,
                        status_text: meta_resp.status_text,
                        final_url: meta_resp.final_url.clone(),
                        headers: meta_resp.headers.clone(),
                        content_type: meta_resp.content_type.clone(),
                        content_length: meta_resp.content_length,
                        redirected,
                        is_opaque,
                    };
                    if let Some(cb) = on_head.take() {
                        let _ = cb(&head);
                    }
                    emit_web_request(ext, "onCompleted", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": meta_resp.final_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "statusCode": meta_resp.status,
                            "responseHeaders": headers_to_wr_json(&meta_resp.headers),
                            "fromCache": false,
                        })
                    });
                    return Ok(());
                }
                RedirectMode::Error => {
                    emit_web_request(ext, "onErrorOccurred", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": cur_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "error": net_err_name(ERR_CONNECT),
                        })
                    });
                    return Err(NetErr { code: ERR_CONNECT });
                }
                RedirectMode::Follow => {
                    if mode == RequestMode::Cors && cross_origin {
                        if let Some(orig) = effective_cors_origin.as_deref() {
                            let redir_cors = security::validate_cors_response(
                                mode,
                                orig,
                                &cur_url,
                                &meta_resp.headers,
                                send_creds,
                            );
                            if !redir_cors.allowed {
                                emit_web_request(ext, "onErrorOccurred", tab_id, || {
                                    json!({
                                        "requestId": req_id,
                                        "url": cur_url,
                                        "method": method,
                                        "type": resource_type,
                                        "timeStamp": now_epoch_ms(),
                                        "error": net_err_name(ERR_BLOCKED),
                                    })
                                });
                                return Err(NetErr { code: ERR_BLOCKED });
                            }
                        }
                    }
                    let Some(mut next) = parsed.resolve(&loc) else {
                        emit_web_request(ext, "onErrorOccurred", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": cur_url,
                                "method": method,
                                "type": resource_type,
                                "timeStamp": now_epoch_ms(),
                                "error": net_err_name(ERR_CONNECT),
                            })
                        });
                        return Err(NetErr { code: ERR_CONNECT });
                    };
                    if mode == RequestMode::Cors && cross_origin && !is_same_origin(&parsed, &next)
                    {
                        effective_cors_origin = Some("null".to_string());
                    }
                    let orig_method = method.clone();
                    apply_http_redirect_transition(
                        meta_resp.status,
                        &parsed,
                        &mut next,
                        &mut method,
                        &mut body,
                        &mut cur_headers,
                    );
                    emit_web_request(ext, "onBeforeRedirect", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": cur_url,
                            "method": orig_method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "statusCode": meta_resp.status,
                            "redirectUrl": next.raw,
                            "responseHeaders": headers_to_wr_json(&meta_resp.headers),
                        })
                    });
                    cur_url = next.raw;
                    redirected = true;
                    continue;
                }
            }
        }

        let mut cors_expose_headers: Option<Vec<String>> = None;
        if mode != RequestMode::Navigate {
            if let Some(origin) = effective_cors_origin.as_deref() {
                let check = security::validate_cors_response(
                    mode,
                    origin,
                    &meta_resp.final_url,
                    &meta_resp.headers,
                    send_creds,
                );
                if !check.allowed {
                    emit_web_request(ext, "onErrorOccurred", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": meta_resp.final_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "error": net_err_name(ERR_BLOCKED),
                        })
                    });
                    return Err(NetErr { code: ERR_BLOCKED });
                }
                if check.opaque {
                    meta_resp.status = 0;
                    meta_resp.status_text.clear();
                    meta_resp.headers.clear();
                    meta_resp.content_type.clear();
                    meta_resp.content_disposition.clear();
                    meta_resp.content_length = None;
                    meta_resp.content_range.clear();
                    emit_web_request(ext, "onHeadersReceived", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": meta_resp.final_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "statusCode": 0,
                            "responseHeaders": [],
                        })
                    });
                    let head = HttpResponseHead {
                        status: 0,
                        status_text: String::new(),
                        final_url: meta_resp.final_url.clone(),
                        headers: Vec::new(),
                        content_type: String::new(),
                        content_length: None,
                        redirected,
                        is_opaque: true,
                    };
                    if let Some(cb) = on_head.take() {
                        let _ = cb(&head);
                    }
                    emit_web_request(ext, "onCompleted", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": meta_resp.final_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "statusCode": 0,
                            "responseHeaders": [],
                            "fromCache": false,
                        })
                    });
                    return Ok(());
                }
                if mode == RequestMode::Cors
                    && !security::is_same_origin(origin, &meta_resp.final_url)
                {
                    cors_expose_headers = Some(check.expose_headers);
                }
            }
        }

        let has_in_process_ce = !method.eq_ignore_ascii_case("HEAD")
            && meta_resp.status != 204
            && meta_resp.status != 304
            && meta_resp
                .headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
                .any(|(_, v)| header_has_in_process_encoding(v));

        if has_in_process_ce {
            let mut raw_body = Vec::new();
            let mut buf = [0u8; STREAM_CHUNK_BYTES];
            loop {
                if cancel.is_cancelled() {
                    return Err(NetErr { code: ERR_BLOCKED });
                }
                let mut avail = 0u32;
                if unsafe { WinHttpQueryDataAvailable(opened.req.as_raw(), &mut avail) }.is_err() {
                    let e = if cancel.is_cancelled() {
                        NetErr { code: ERR_BLOCKED }
                    } else {
                        map_winhttp_err()
                    };
                    emit_web_request(ext, "onErrorOccurred", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": meta_resp.final_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "error": net_err_name(e.code),
                        })
                    });
                    return Err(e);
                }
                if avail == 0 {
                    break;
                }
                if cancel.is_cancelled() {
                    return Err(NetErr { code: ERR_BLOCKED });
                }
                let want = (avail as usize).min(buf.len()) as u32;
                let mut read_n = 0u32;
                if unsafe {
                    WinHttpReadData(
                        opened.req.as_raw(),
                        buf.as_mut_ptr() as *mut _,
                        want,
                        &mut read_n,
                    )
                }
                .is_err()
                {
                    let e = if cancel.is_cancelled() {
                        NetErr { code: ERR_BLOCKED }
                    } else {
                        map_winhttp_err()
                    };
                    emit_web_request(ext, "onErrorOccurred", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": meta_resp.final_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "error": net_err_name(e.code),
                        })
                    });
                    return Err(e);
                }
                if read_n == 0 {
                    break;
                }
                let space = MAX_STREAM_DECODE_BYTES.saturating_sub(raw_body.len());
                if space == 0 {
                    break;
                }
                raw_body.extend_from_slice(&buf[..(read_n as usize).min(space)]);
            }
            if let Err(e) = decode_in_process_response(
                &mut meta_resp.headers,
                &mut meta_resp.content_length,
                &mut raw_body,
                MAX_STREAM_DECODE_BYTES,
            ) {
                emit_web_request(ext, "onErrorOccurred", tab_id, || {
                    json!({
                        "requestId": req_id,
                        "url": meta_resp.final_url,
                        "method": method,
                        "type": resource_type,
                        "timeStamp": now_epoch_ms(),
                        "error": net_err_name(e.code),
                    })
                });
                return Err(e);
            }
            if let Some(expose) = cors_expose_headers {
                filter_cors_exposed_headers(&mut meta_resp, expose);
            }
            emit_web_request(ext, "onHeadersReceived", tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": meta_resp.final_url,
                    "method": method,
                    "type": resource_type,
                    "timeStamp": now_epoch_ms(),
                    "statusCode": meta_resp.status,
                    "responseHeaders": headers_to_wr_json(&meta_resp.headers),
                })
            });
            let head = HttpResponseHead {
                status: meta_resp.status,
                status_text: meta_resp.status_text,
                final_url: meta_resp.final_url.clone(),
                headers: meta_resp.headers.clone(),
                content_type: meta_resp.content_type.clone(),
                content_length: meta_resp.content_length,
                redirected,
                is_opaque: false,
            };
            let keep = on_head.take().is_none_or(|cb| cb(&head));
            if keep {
                for chunk in raw_body.chunks(STREAM_CHUNK_BYTES) {
                    if cancel.is_cancelled() {
                        return Err(NetErr { code: ERR_BLOCKED });
                    }
                    if !chunk.is_empty() && !on_chunk(chunk) {
                        break;
                    }
                }
            }
            if cancel.is_cancelled() {
                return Err(NetErr { code: ERR_BLOCKED });
            }
            emit_web_request(ext, "onCompleted", tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": meta_resp.final_url,
                    "method": method,
                    "type": resource_type,
                    "timeStamp": now_epoch_ms(),
                    "statusCode": meta_resp.status,
                    "responseHeaders": headers_to_wr_json(&meta_resp.headers),
                    "fromCache": false,
                })
            });
            return Ok(());
        }

        if let Some(expose) = cors_expose_headers {
            filter_cors_exposed_headers(&mut meta_resp, expose);
        }
        emit_web_request(ext, "onHeadersReceived", tab_id, || {
            json!({
                "requestId": req_id,
                "url": meta_resp.final_url,
                "method": method,
                "type": resource_type,
                "timeStamp": now_epoch_ms(),
                "statusCode": meta_resp.status,
                "responseHeaders": headers_to_wr_json(&meta_resp.headers),
            })
        });
        let head = HttpResponseHead {
            status: meta_resp.status,
            status_text: meta_resp.status_text,
            final_url: meta_resp.final_url.clone(),
            headers: meta_resp.headers.clone(),
            content_type: meta_resp.content_type.clone(),
            content_length: meta_resp.content_length,
            redirected,
            is_opaque: false,
        };
        let keep = on_head.take().is_none_or(|cb| cb(&head));
        if keep
            && meta_resp.status != 204
            && meta_resp.status != 304
            && !method.eq_ignore_ascii_case("HEAD")
        {
            let mut buf = [0u8; STREAM_CHUNK_BYTES];
            loop {
                if cancel.is_cancelled() {
                    return Err(NetErr { code: ERR_BLOCKED });
                }
                let mut avail = 0u32;
                if unsafe { WinHttpQueryDataAvailable(opened.req.as_raw(), &mut avail) }.is_err() {
                    let e = if cancel.is_cancelled() {
                        NetErr { code: ERR_BLOCKED }
                    } else {
                        map_winhttp_err()
                    };
                    emit_web_request(ext, "onErrorOccurred", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": meta_resp.final_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "error": net_err_name(e.code),
                        })
                    });
                    return Err(e);
                }
                if avail == 0 {
                    break;
                }
                if cancel.is_cancelled() {
                    return Err(NetErr { code: ERR_BLOCKED });
                }
                let want = (avail as usize).min(buf.len()) as u32;
                let mut read_n = 0u32;
                if unsafe {
                    WinHttpReadData(
                        opened.req.as_raw(),
                        buf.as_mut_ptr() as *mut _,
                        want,
                        &mut read_n,
                    )
                }
                .is_err()
                {
                    let e = if cancel.is_cancelled() {
                        NetErr { code: ERR_BLOCKED }
                    } else {
                        map_winhttp_err()
                    };
                    emit_web_request(ext, "onErrorOccurred", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": meta_resp.final_url,
                            "method": method,
                            "type": resource_type,
                            "timeStamp": now_epoch_ms(),
                            "error": net_err_name(e.code),
                        })
                    });
                    return Err(e);
                }
                if read_n == 0 {
                    break;
                }
                if cancel.is_cancelled() {
                    return Err(NetErr { code: ERR_BLOCKED });
                }
                if !on_chunk(&buf[..read_n as usize]) {
                    break;
                }
            }
        }
        if cancel.is_cancelled() {
            return Err(NetErr { code: ERR_BLOCKED });
        }
        emit_web_request(ext, "onCompleted", tab_id, || {
            json!({
                "requestId": req_id,
                "url": meta_resp.final_url,
                "method": method,
                "type": resource_type,
                "timeStamp": now_epoch_ms(),
                "statusCode": meta_resp.status,
                "responseHeaders": headers_to_wr_json(&meta_resp.headers),
                "fromCache": false,
            })
        });
        return Ok(());
    }

    emit_web_request(ext, "onErrorOccurred", tab_id, || {
        json!({
            "requestId": req_id,
            "url": cur_url,
            "method": method,
            "type": resource_type,
            "timeStamp": now_epoch_ms(),
            "error": "net::ERR_TOO_MANY_REDIRECTS",
        })
    });
    Err(NetErr { code: ERR_CONNECT })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SseEvent {
    Open,
    Message {
        event_type: String,
        data: String,
        last_event_id: String,
        origin: String,
    },
    Reconnecting,
    Closed,
}

const SSE_DEFAULT_RETRY_MS: u64 = 3000;

pub struct SseParser {
    origin: String,
    bom_checked: bool,
    bom_buf: Vec<u8>,
    utf8_buf: Vec<u8>,
    line_buf: String,
    pending_cr: bool,
    data_buf: String,
    event_type: String,
    last_event_id_buf: String,
    last_event_id: String,
    retry_ms: u64,
}

impl SseParser {
    pub fn new(origin: String) -> Self {
        Self {
            origin,
            bom_checked: false,
            bom_buf: Vec::new(),
            utf8_buf: Vec::new(),
            line_buf: String::new(),
            pending_cr: false,
            data_buf: String::new(),
            event_type: String::new(),
            last_event_id_buf: String::new(),
            last_event_id: String::new(),
            retry_ms: SSE_DEFAULT_RETRY_MS,
        }
    }

    fn with_state(origin: String, last_event_id: String, retry_ms: u64) -> Self {
        let mut parser = Self::new(origin);
        parser.last_event_id_buf.clone_from(&last_event_id);
        parser.last_event_id = last_event_id;
        parser.retry_ms = retry_ms;
        parser
    }

    pub fn last_event_id(&self) -> &str {
        &self.last_event_id
    }

    pub fn retry_ms(&self) -> u64 {
        self.retry_ms
    }

    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<SseEvent>) {
        if bytes.is_empty() {
            return;
        }
        let mut carry: Vec<u8> = Vec::new();
        let slice: &[u8] = if !self.bom_checked {
            const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
            let mut i = 0;
            let mut matched_all = false;
            while !self.bom_checked && i < bytes.len() {
                let idx = self.bom_buf.len();
                if bytes[i] == UTF8_BOM[idx] {
                    self.bom_buf.push(bytes[i]);
                    i += 1;
                    if self.bom_buf.len() == 3 {
                        self.bom_buf.clear();
                        self.bom_checked = true;
                        matched_all = true;
                    }
                } else {
                    self.bom_checked = true;
                    if !self.bom_buf.is_empty() {
                        carry = std::mem::take(&mut self.bom_buf);
                        carry.extend_from_slice(&bytes[i..]);
                    }
                    break;
                }
            }
            if !self.bom_checked {
                return;
            }
            if !carry.is_empty() {
                &carry
            } else if matched_all {
                &bytes[i..]
            } else {
                bytes
            }
        } else {
            bytes
        };

        if slice.is_empty() {
            return;
        }
        let mut decoded = String::new();
        self.decode_utf8_incremental(slice, &mut decoded);
        self.feed_chars(&decoded, out);
    }

    pub fn finish(&mut self, _out: &mut Vec<SseEvent>) {
        // Per WHATWG HTML §9.2.6, any incomplete event without a terminating blank line
        // at EOF is discarded, and any uncommitted last_event_id_buf is rolled back.
        self.bom_checked = true;
        self.bom_buf.clear();
        self.utf8_buf.clear();
        self.line_buf.clear();
        self.pending_cr = false;
        self.data_buf.clear();
        self.event_type.clear();
        self.last_event_id_buf.clone_from(&self.last_event_id);
    }

    fn decode_utf8_incremental(&mut self, incoming: &[u8], decoded: &mut String) {
        self.utf8_buf.extend_from_slice(incoming);
        let mut pos = 0;
        while pos < self.utf8_buf.len() {
            match std::str::from_utf8(&self.utf8_buf[pos..]) {
                Ok(valid) => {
                    decoded.push_str(valid);
                    pos = self.utf8_buf.len();
                    break;
                }
                Err(err) => {
                    let valid_len = err.valid_up_to();
                    if valid_len > 0 {
                        if let Ok(valid) =
                            std::str::from_utf8(&self.utf8_buf[pos..pos + valid_len])
                        {
                            decoded.push_str(valid);
                        }
                        pos += valid_len;
                    }
                    match err.error_len() {
                        Some(bad_len) => {
                            decoded.push('\u{FFFD}');
                            pos += bad_len;
                        }
                        None => break,
                    }
                }
            }
        }
        if pos > 0 {
            self.utf8_buf.drain(..pos);
        }
    }

    fn feed_chars(&mut self, text: &str, out: &mut Vec<SseEvent>) {
        for ch in text.chars() {
            if self.pending_cr {
                self.pending_cr = false;
                if ch == '\n' {
                    continue;
                }
            }
            match ch {
                '\r' => {
                    let line = std::mem::take(&mut self.line_buf);
                    self.process_line(&line, out);
                    self.pending_cr = true;
                }
                '\n' => {
                    let line = std::mem::take(&mut self.line_buf);
                    self.process_line(&line, out);
                }
                _ => self.line_buf.push(ch),
            }
        }
    }

    fn process_line(&mut self, line: &str, out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, raw_val)) => (f, raw_val.strip_prefix(' ').unwrap_or(raw_val)),
            None => (line, ""),
        };
        match field {
            "event" => {
                self.event_type.clear();
                self.event_type.push_str(value);
            }
            "data" => {
                self.data_buf.push_str(value);
                self.data_buf.push('\n');
            }
            "id" => {
                if !value.contains('\0') {
                    self.last_event_id_buf.clear();
                    self.last_event_id_buf.push_str(value);
                }
            }
            "retry" => {
                if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(ms) = value.parse::<u64>() {
                        self.retry_ms = ms;
                    }
                }
            }
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut Vec<SseEvent>) {
        self.last_event_id.clone_from(&self.last_event_id_buf);
        if self.data_buf.is_empty() {
            self.event_type.clear();
            return;
        }
        if self.data_buf.ends_with('\n') {
            self.data_buf.pop();
        }
        let event_type = if self.event_type.is_empty() {
            "message".to_string()
        } else {
            std::mem::take(&mut self.event_type)
        };
        let data = std::mem::take(&mut self.data_buf);
        out.push(SseEvent::Message {
            event_type,
            data,
            last_event_id: self.last_event_id.clone(),
            origin: self.origin.clone(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_sse(
    url: String,
    with_credentials: bool,
    jar: Arc<CookieJar>,
    ext: Option<Arc<ExtRuntime>>,
    adblock: bool,
    initiator: Option<String>,
    tab_id: Option<u64>,
    caller_ext_id: Option<String>,
    on_event: Box<dyn Fn(SseEvent) + Send>,
) -> StreamCancel {
    let cancel = StreamCancel::new();
    let cancel_worker = cancel.clone();
    let _ = std::thread::Builder::new()
        .name("madify-sse".to_string())
        .spawn(move || {
            let valid_scheme = ParsedUrl::parse(&url).is_some_and(|p| {
                matches!(
                    p.scheme.as_str(),
                    "http" | "https" | "data" | "file" | "chrome-extension"
                )
            });
            if !valid_scheme {
                if !cancel_worker.is_cancelled() {
                    on_event(SseEvent::Closed);
                }
                return;
            }

            let mut last_event_id = String::new();
            let mut retry_ms = SSE_DEFAULT_RETRY_MS;

            loop {
                if cancel_worker.is_cancelled() {
                    break;
                }
                let mut headers = vec![
                    ("Accept".to_string(), "text/event-stream".to_string()),
                    ("Cache-Control".to_string(), "no-cache".to_string()),
                    ("Accept-Encoding".to_string(), "gzip, deflate".to_string()),
                ];
                if !last_event_id.is_empty() {
                    headers.push(("Last-Event-ID".to_string(), sanitize_hdr_val(&last_event_id)));
                }
                let req = HttpRequest {
                    method: "GET".to_string(),
                    url: url.clone(),
                    body: None,
                    headers,
                    redirect: RedirectMode::Follow,
                    credentials: if with_credentials {
                        CredentialsMode::Include
                    } else {
                        CredentialsMode::SameOrigin
                    },
                    tab_id,
                    cache_mode: CacheMode::Bypass,
                    caller_ext_id: caller_ext_id.clone(),
                    stop_if_attachment: false,
                };

                let fatal_close = std::cell::Cell::new(false);
                let opened = std::cell::Cell::new(false);
                let parser: std::cell::RefCell<Option<SseParser>> = std::cell::RefCell::new(None);
                let saved_last_id = last_event_id.clone();
                let saved_retry_ms = retry_ms;

                let res = fetch_stream_inner(
                    &req,
                    RequestMode::Cors,
                    &jar,
                    ext.as_deref(),
                    adblock,
                    initiator.as_deref(),
                    "other",
                    &cancel_worker,
                    Some(0),
                    true,
                    &|| {},
                    |head| {
                        if cancel_worker.is_cancelled() {
                            return false;
                        }
                        let mime_essence = head
                            .content_type
                            .split(';')
                            .next()
                            .unwrap_or("")
                            .trim();
                        if head.is_opaque
                            || head.status != 200
                            || !mime_essence.eq_ignore_ascii_case("text/event-stream")
                        {
                            fatal_close.set(true);
                            return false;
                        }
                        let origin = ParsedUrl::parse(&head.final_url)
                            .map(|p| p.origin())
                            .unwrap_or_else(|| "null".to_string());
                        *parser.borrow_mut() = Some(SseParser::with_state(
                            origin,
                            saved_last_id,
                            saved_retry_ms,
                        ));
                        opened.set(true);
                        on_event(SseEvent::Open);
                        true
                    },
                    |chunk| {
                        if cancel_worker.is_cancelled() {
                            return false;
                        }
                        let mut batch = Vec::new();
                        if let Some(p) = parser.borrow_mut().as_mut() {
                            p.feed(chunk, &mut batch);
                        }
                        for ev in batch {
                            if cancel_worker.is_cancelled() {
                                return false;
                            }
                            on_event(ev);
                        }
                        !cancel_worker.is_cancelled()
                    },
                );

                if let Some(mut p) = parser.into_inner() {
                    let mut tail = Vec::new();
                    p.finish(&mut tail);
                    for ev in tail {
                        if cancel_worker.is_cancelled() {
                            break;
                        }
                        on_event(ev);
                    }
                    last_event_id = p.last_event_id().to_string();
                    retry_ms = p.retry_ms();
                }

                if cancel_worker.is_cancelled() {
                    break;
                }
                if fatal_close.get() {
                    on_event(SseEvent::Closed);
                    break;
                }
                match res {
                    Err(NetErr { code: ERR_BLOCKED }) => {
                        on_event(SseEvent::Closed);
                        break;
                    }
                    Ok(()) if !opened.get() => {
                        on_event(SseEvent::Closed);
                        break;
                    }
                    Ok(()) | Err(_) => {
                        on_event(SseEvent::Reconnecting);
                        if !cancel_worker.wait_interruptible(Duration::from_millis(retry_ms)) {
                            break;
                        }
                    }
                }
            }
        });
    cancel
}

struct OpenedWinHttpResponse {
    req: CancellableHttpHandle,
    _conn: HttpHandle,
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    content_type: String,
    content_disposition: String,
    content_length: Option<u64>,
    content_range: String,
}

#[allow(clippy::too_many_arguments)]
unsafe fn winhttp_open_and_send(
    url: &ParsedUrl,
    method: &str,
    body: Option<&[u8]>,
    extra_headers: &[(String, String)],
    removed_req: &HashSet<String>,
    jar: &CookieJar,
    send_creds: bool,
    connect_host_override: Option<&str>,
    timeout_ms: Option<i32>,
    recv_timeout_ms: Option<i32>,
    cancel: Option<&StreamCancel>,
    initiator: Option<&str>,
    resource_type: &str,
) -> Result<OpenedWinHttpResponse, NetErr> {
    if cancel.is_some_and(StreamCancel::is_cancelled) {
        return Err(NetErr { code: ERR_BLOCKED });
    }
    let session = shared_session()?;
    let target_host = connect_host_override.unwrap_or(url.host.as_str());
    let conn = WinHttpConnect(session, &HSTRING::from(target_host), url.effective_port(), 0);
    if conn.is_null() {
        return Err(map_winhttp_err());
    }
    let conn_handle = HttpHandle(conn);
    let flags = if url.scheme == "https" { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
    let req = WinHttpOpenRequest(
        conn,
        &HSTRING::from(method),
        &HSTRING::from(url.path_and_query()),
        PCWSTR::null(),
        PCWSTR::null(),
        std::ptr::null(),
        flags,
    );
    if req.is_null() {
        return Err(map_winhttp_err());
    }
    let req_handle = if let Some(c) = cancel {
        if !c.attach_handle(req) {
            return Err(NetErr { code: ERR_BLOCKED });
        }
        CancellableHttpHandle {
            raw: req,
            cancel: Some(c.clone()),
        }
    } else {
        CancellableHttpHandle {
            raw: req,
            cancel: None,
        }
    };

    let t_ms = timeout_ms.unwrap_or(15_000);
    let recv_ms = recv_timeout_ms.unwrap_or_else(|| timeout_ms.unwrap_or(30_000));
    let _ = WinHttpSetTimeouts(req, t_ms, t_ms, t_ms, recv_ms);
    let redir_never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes();
    let _ = WinHttpSetOption(Some(req as _), WINHTTP_OPTION_REDIRECT_POLICY, Some(&redir_never));
    let decomp = (WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE).to_le_bytes();
    let _ = WinHttpSetOption(Some(req as _), WINHTTP_OPTION_DECOMPRESSION, Some(&decomp));

    let has_header = |name: &str| extra_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    let mut hdr_block = String::new();
    if connect_host_override.is_some() && !has_header("host") {
        let port = url.effective_port();
        let default_port = if url.scheme == "https" { 443 } else { 80 };
        if port == default_port {
            hdr_block.push_str(&format!("Host: {}\r\n", url.host));
        } else {
            hdr_block.push_str(&format!("Host: {}:{port}\r\n", url.host));
        }
    }
    let init_parsed = initiator.and_then(ParsedUrl::parse);
    let is_top_nav = resource_type.eq_ignore_ascii_case("main_frame");
    let is_safe_method = matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "OPTIONS" | "TRACE"
    );
    if send_creds {
        let cookie_hdr = jar.header_for_inner(url, true, init_parsed.as_ref(), is_top_nav, is_safe_method);
        if !cookie_hdr.is_empty() && should_inject_default("cookie", extra_headers, removed_req) {
            hdr_block.push_str(&format!("Cookie: {cookie_hdr}\r\n"));
        }
    }
    if should_inject_default("accept", extra_headers, removed_req) {
        hdr_block.push_str(&format!("Accept: {DEFAULT_ACCEPT}\r\n"));
    }
    if should_inject_default("accept-language", extra_headers, removed_req) {
        hdr_block.push_str(&format!("Accept-Language: {}\r\n", default_accept_language()));
    }
    if should_inject_default("accept-encoding", extra_headers, removed_req) {
        hdr_block.push_str(&format!("Accept-Encoding: {DEFAULT_ACCEPT_ENCODING}\r\n"));
    }
    if should_inject_default("sec-ch-ua", extra_headers, removed_req) {
        hdr_block.push_str(&format!("Sec-CH-UA: {DEFAULT_SEC_CH_UA}\r\n"));
    }
    if should_inject_default("sec-ch-ua-mobile", extra_headers, removed_req) {
        hdr_block.push_str(&format!("Sec-CH-UA-Mobile: {DEFAULT_SEC_CH_UA_MOBILE}\r\n"));
    }
    if should_inject_default("sec-ch-ua-platform", extra_headers, removed_req) {
        hdr_block.push_str(&format!("Sec-CH-UA-Platform: {DEFAULT_SEC_CH_UA_PLATFORM}\r\n"));
    }
    for (k, v) in build_fetch_metadata_headers(
        url,
        method,
        initiator,
        resource_type,
        extra_headers,
        removed_req,
    ) {
        hdr_block.push_str(&format!("{k}: {v}\r\n"));
    }
    for (k, v) in extra_headers {
        if k.eq_ignore_ascii_case("accept-encoding") {
            if let Some(filtered) = strip_unsupported_accept_encoding(v) {
                hdr_block.push_str(&format!("{k}: {filtered}\r\n"));
            }
            continue;
        }
        hdr_block.push_str(&format!("{k}: {v}\r\n"));
    }
    if !hdr_block.is_empty() {
        let _ = WinHttpAddRequestHeaders(
            req,
            &HSTRING::from(hdr_block),
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        );
    }

    if cancel.is_some_and(StreamCancel::is_cancelled) {
        return Err(NetErr { code: ERR_BLOCKED });
    }
    let (ptr, len) = body.map_or((None, 0u32), |b| (Some(b.as_ptr() as *const _), b.len() as u32));
    let sent = WinHttpSendRequest(req, None, ptr, len, len, 0)
        .and_then(|_| WinHttpReceiveResponse(req, std::ptr::null_mut()));
    if sent.is_err() {
        if cancel.is_some_and(StreamCancel::is_cancelled) {
            return Err(NetErr { code: ERR_BLOCKED });
        }
        return Err(map_winhttp_err());
    }
    if cancel.is_some_and(StreamCancel::is_cancelled) {
        return Err(NetErr { code: ERR_BLOCKED });
    }

    let status = query_header(req, WINHTTP_QUERY_STATUS_CODE)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(200);
    let raw_hdrs = query_header(req, WINHTTP_QUERY_RAW_HEADERS_CRLF).unwrap_or_default();
    let (status_text, mut headers) = parse_raw_headers(&raw_hdrs);
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("set-cookie")) {
        for sc in query_all_set_cookies(req) {
            headers.push(("set-cookie".into(), sc));
        }
    }
    let content_type = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.clone())
        .or_else(|| query_header(req, WINHTTP_QUERY_CONTENT_TYPE))
        .unwrap_or_default();
    let content_disposition = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-disposition"))
        .map(|(_, v)| v.clone())
        .or_else(|| query_header(req, WINHTTP_QUERY_CONTENT_DISPOSITION))
        .unwrap_or_default();
    let content_length = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.clone())
        .or_else(|| query_header(req, WINHTTP_QUERY_CONTENT_LENGTH))
        .and_then(|s| s.trim().parse::<u64>().ok());
    let content_range = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-range"))
        .map(|(_, v)| v.clone())
        .or_else(|| query_header(req, WINHTTP_QUERY_CONTENT_RANGE))
        .unwrap_or_default();

    Ok(OpenedWinHttpResponse {
        req: req_handle,
        _conn: conn_handle,
        status,
        status_text,
        headers,
        content_type,
        content_disposition,
        content_length,
        content_range,
    })
}

#[allow(clippy::too_many_arguments)]
fn winhttp_once(
    url: &ParsedUrl,
    method: &str,
    body: Option<&[u8]>,
    extra_headers: &[(String, String)],
    removed_req: &HashSet<String>,
    dnr_resp_ops: &[DnrHeaderOp],
    jar: &CookieJar,
    send_creds: bool,
    redirected: bool,
    connect_host_override: Option<&str>,
    timeout_ms: Option<i32>,
    initiator: Option<&str>,
    resource_type: &str,
    stop_if_attachment: bool,
) -> Result<(HttpResponse, Option<String>, bool), NetErr> {
    unsafe {
        let mut opened = winhttp_open_and_send(
            url,
            method,
            body,
            extra_headers,
            removed_req,
            jar,
            send_creds,
            connect_host_override,
            timeout_ms,
            None,
            None,
            initiator,
            resource_type,
        )?;
        let eff_headers = if dnr_resp_ops.is_empty() {
            None
        } else {
            let mut cloned = opened.headers.clone();
            apply_header_ops(&mut cloned, dnr_resp_ops);
            Some(cloned)
        };

        if matches!(opened.status, 301 | 302 | 303 | 307 | 308) {
            let loc_hdrs = eff_headers.as_deref().unwrap_or(&opened.headers);
            let loc = loc_hdrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                .map(|(_, v)| v.clone())
                .or_else(|| query_header(opened.req.as_raw(), WINHTTP_QUERY_LOCATION));
            return Ok((
                HttpResponse {
                    final_url: url.raw.clone(),
                    status: opened.status,
                    status_text: opened.status_text,
                    headers: opened.headers,
                    content_type: opened.content_type,
                    content_disposition: opened.content_disposition,
                    content_length: opened.content_length,
                    content_range: opened.content_range,
                    redirected,
                    body: Vec::new(),
                },
                loc,
                false,
            ));
        }

        if opened.status == 304 {
            return Ok((
                HttpResponse {
                    final_url: url.raw.clone(),
                    status: opened.status,
                    status_text: opened.status_text,
                    headers: opened.headers,
                    content_type: opened.content_type,
                    content_disposition: opened.content_disposition,
                    content_length: opened.content_length,
                    content_range: opened.content_range,
                    redirected,
                    body: Vec::new(),
                },
                None,
                false,
            ));
        }

        let eff_ct = eff_headers
            .as_deref()
            .and_then(|h| header_value(h, "content-type"))
            .unwrap_or_else(|| opened.content_type.clone());
        let eff_cd = eff_headers
            .as_deref()
            .and_then(|h| header_value(h, "content-disposition"))
            .unwrap_or_else(|| opened.content_disposition.clone());
        if stop_if_attachment
            && method.eq_ignore_ascii_case("GET")
            && is_likely_download_response(opened.status, &eff_ct, &eff_cd, &url.raw)
        {
            return Ok((
                HttpResponse {
                    final_url: url.raw.clone(),
                    status: opened.status,
                    status_text: opened.status_text,
                    headers: opened.headers,
                    content_type: opened.content_type,
                    content_disposition: opened.content_disposition,
                    content_length: opened.content_length,
                    content_range: opened.content_range,
                    redirected,
                    body: Vec::new(),
                },
                None,
                true,
            ));
        }

        let mut out = Vec::new();
        let mut buf = [0u8; 32 * 1024];
        loop {
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(opened.req.as_raw(), &mut avail).is_err() {
                return Err(map_winhttp_err());
            }
            if avail == 0 {
                break;
            }
            let want = (avail as usize).min(buf.len()) as u32;
            let mut read_n = 0u32;
            if WinHttpReadData(
                opened.req.as_raw(),
                buf.as_mut_ptr() as *mut _,
                want,
                &mut read_n,
            )
            .is_err()
            {
                return Err(map_winhttp_err());
            }
            if read_n == 0 {
                break;
            }
            let space = MAX_RESPONSE_BYTES.saturating_sub(out.len());
            if space == 0 {
                break;
            }
            out.extend_from_slice(&buf[..(read_n as usize).min(space)]);
        }

        if !method.eq_ignore_ascii_case("HEAD") {
            decode_in_process_response(
                &mut opened.headers,
                &mut opened.content_length,
                &mut out,
                MAX_RESPONSE_BYTES,
            )?;
        }

        Ok((
            HttpResponse {
                final_url: url.raw.clone(),
                status: opened.status,
                status_text: opened.status_text,
                headers: opened.headers,
                content_type: opened.content_type,
                content_disposition: opened.content_disposition,
                content_length: opened.content_length,
                content_range: opened.content_range,
                redirected,
                body: out,
            },
            None,
            false,
        ))
    }
}

fn parse_raw_headers(raw: &str) -> (String, Vec<(String, String)>) {
    let mut status_text = String::new();
    let mut headers = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if idx == 0 && trimmed.starts_with("HTTP/") {
            let mut parts = trimmed.splitn(3, ' ');
            let _ = parts.next();
            let _ = parts.next();
            if let Some(reason) = parts.next() {
                status_text = reason.trim().to_string();
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    (status_text, headers)
}

unsafe fn query_header(req: *mut core::ffi::c_void, id: u32) -> Option<String> {
    let mut len = 0u32;
    let mut idx = 0u32;
    let _ = WinHttpQueryHeaders(req, id, PCWSTR::null(), None, &mut len, &mut idx);
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; (len as usize / 2) + 1];
    WinHttpQueryHeaders(req, id, PCWSTR::null(), Some(buf.as_mut_ptr() as *mut _), &mut len, &mut idx).ok()?;
    let n = (len as usize / 2).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]).trim_matches('\0').to_string())
}

unsafe fn query_custom_header(req: *mut core::ffi::c_void, name: &str) -> Option<String> {
    let w_name = HSTRING::from(name);
    let mut len = 0u32;
    let mut idx = 0u32;
    let _ = WinHttpQueryHeaders(req, WINHTTP_QUERY_CUSTOM, PCWSTR(w_name.as_ptr()), None, &mut len, &mut idx);
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; (len as usize / 2) + 1];
    WinHttpQueryHeaders(
        req,
        WINHTTP_QUERY_CUSTOM,
        PCWSTR(w_name.as_ptr()),
        Some(buf.as_mut_ptr() as *mut _),
        &mut len,
        &mut idx,
    )
    .ok()?;
    let n = (len as usize / 2).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]).trim_matches('\0').to_string())
}

fn sanitize_hdr_val(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '\r' | '\n')).collect()
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn emit_ws(cb: &Arc<Mutex<Box<dyn Fn(WsEvent) + Send>>>, evt: WsEvent) {
    if let Ok(f) = cb.lock() {
        f(evt);
    }
}

#[cfg(test)]
pub fn spawn_websocket(
    url: &str,
    protocols: &[String],
    origin: Option<&str>,
    cookie: Option<&str>,
    on_event: Box<dyn Fn(WsEvent) + Send>,
) -> mpsc::Sender<WsOut> {
    spawn_websocket_with_ext(url, protocols, origin, cookie, on_event, None, None)
}

pub fn spawn_websocket_with_ext(
    url: &str,
    protocols: &[String],
    origin: Option<&str>,
    cookie: Option<&str>,
    on_event: Box<dyn Fn(WsEvent) + Send>,
    ext: Option<Arc<ExtRuntime>>,
    tab_id: Option<u64>,
) -> mpsc::Sender<WsOut> {
    let mut parsed = match ParsedUrl::parse(url) {
        Some(p) if !p.host.is_empty() && matches!(p.scheme.as_str(), "ws" | "wss") => p,
        _ => {
            on_event(WsEvent::Error("Invalid WebSocket URL".into()));
            let (tx, _rx) = mpsc::channel();
            return tx;
        }
    };
    let req_id = next_web_request_id();
    emit_web_request(ext.as_deref(), "onBeforeRequest", tab_id, || {
        let mut obj = json!({
            "requestId": req_id,
            "url": parsed.raw,
            "method": "GET",
            "type": "websocket",
            "timeStamp": now_epoch_ms(),
        });
        if let Some(init) = origin {
            obj["initiator"] = json!(init);
        }
        obj
    });
    let mut dnr_allowed = false;
    let mut dnr_req_ops: Vec<DnrHeaderOp> = Vec::new();
    if let Some(ref ext_rt) = ext {
        let mut cur_url = parsed.raw.clone();
        let mut redirected_ok = false;
        for _ in 0..=MAX_REDIRECTS {
            let decision = ext_rt.evaluate_dnr_ext(&cur_url, origin, "websocket", tab_id, "GET");
            match decision.verdict {
                DnrVerdict::Block => {
                    record_blocked();
                    emit_web_request(Some(ext_rt.as_ref()), "onErrorOccurred", tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": cur_url,
                            "method": "GET",
                            "type": "websocket",
                            "timeStamp": now_epoch_ms(),
                            "error": net_err_name(ERR_BLOCKED),
                        })
                    });
                    on_event(WsEvent::Error("WebSocket blocked".into()));
                    let (tx, _rx) = mpsc::channel();
                    return tx;
                }
                DnrVerdict::Redirect(next) => match ParsedUrl::parse(&next) {
                    Some(p) if !p.host.is_empty() && matches!(p.scheme.as_str(), "ws" | "wss") => {
                        emit_web_request(Some(ext_rt.as_ref()), "onBeforeRedirect", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": cur_url,
                                "method": "GET",
                                "type": "websocket",
                                "timeStamp": now_epoch_ms(),
                                "statusCode": 307,
                                "redirectUrl": p.raw,
                                "responseHeaders": [],
                            })
                        });
                        cur_url = p.raw.clone();
                        parsed = p;
                        continue;
                    }
                    _ => {
                        emit_web_request(Some(ext_rt.as_ref()), "onErrorOccurred", tab_id, || {
                            json!({
                                "requestId": req_id,
                                "url": cur_url,
                                "method": "GET",
                                "type": "websocket",
                                "timeStamp": now_epoch_ms(),
                                "error": net_err_name(ERR_CONNECT),
                            })
                        });
                        on_event(WsEvent::Error("Invalid WebSocket redirect URL".into()));
                        let (tx, _rx) = mpsc::channel();
                        return tx;
                    }
                },
                DnrVerdict::Allow => {
                    dnr_allowed = true;
                    dnr_req_ops = decision.req_headers;
                    redirected_ok = true;
                    break;
                }
                DnrVerdict::None => {
                    dnr_req_ops = decision.req_headers;
                    redirected_ok = true;
                    break;
                }
            }
        }
        if !redirected_ok {
            emit_web_request(Some(ext_rt.as_ref()), "onErrorOccurred", tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": cur_url,
                    "method": "GET",
                    "type": "websocket",
                    "timeStamp": now_epoch_ms(),
                    "error": "net::ERR_TOO_MANY_REDIRECTS",
                })
            });
            on_event(WsEvent::Error("Too many WebSocket redirects".into()));
            let (tx, _rx) = mpsc::channel();
            return tx;
        }
    }
    if !dnr_allowed && NET_ADBLOCK.load(Ordering::Relaxed) && is_blocked(&parsed.raw) {
        record_blocked();
        emit_web_request(ext.as_deref(), "onErrorOccurred", tab_id, || {
            json!({
                "requestId": req_id,
                "url": parsed.raw,
                "method": "GET",
                "type": "websocket",
                "timeStamp": now_epoch_ms(),
                "error": net_err_name(ERR_BLOCKED),
            })
        });
        on_event(WsEvent::Error("WebSocket blocked".into()));
        let (tx, _rx) = mpsc::channel();
        return tx;
    }
    let is_secure = parsed.scheme == "wss";
    let port = parsed.port.unwrap_or(if is_secure { 443 } else { 80 });
    let proto_hdr: String = protocols
        .iter()
        .map(|p| sanitize_hdr_val(p.trim()))
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    let origin_hdr = origin.map(sanitize_hdr_val).filter(|s| !s.is_empty());
    let cookie_hdr = cookie.map(sanitize_hdr_val).filter(|s| !s.is_empty());
    let (tx, rx) = mpsc::channel::<WsOut>();
    let cb: Arc<Mutex<Box<dyn Fn(WsEvent) + Send>>> = Arc::new(Mutex::new(on_event));

    std::thread::spawn(move || {
        let emit_ws_err = |err_name: &str| {
            emit_web_request(ext.as_deref(), "onErrorOccurred", tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": parsed.raw,
                    "method": "GET",
                    "type": "websocket",
                    "timeStamp": now_epoch_ms(),
                    "error": err_name,
                })
            });
        };
        let session = match shared_session() {
            Ok(s) => s,
            Err(e) => {
                emit_ws_err(net_err_name(e.code));
                emit_ws(&cb, WsEvent::Error(format!("WebSocket session failed: {}", e.code)));
                return;
            }
        };
        let empty_jar = CookieJar::default();
        let connect_ip = match doh_fallback_target(&parsed, &empty_jar) {
            Ok(ip) => ip,
            Err(e) => {
                emit_ws_err(net_err_name(e.code));
                emit_ws(&cb, WsEvent::Error(format!("WebSocket DNS failed: {}", e.code)));
                return;
            }
        };
        let target_host = connect_ip.as_deref().unwrap_or(parsed.host.as_str());
        let (ws_handle, selected_proto) = unsafe {
            let conn = WinHttpConnect(session, &HSTRING::from(target_host), port, 0);
            if conn.is_null() {
                let code = windows::Win32::Foundation::GetLastError().0;
                emit_ws_err(net_err_name(ERR_CONNECT));
                emit_ws(&cb, WsEvent::Error(format!("WebSocket connect failed: {code}")));
                return;
            }
            let conn_guard = HttpHandle(conn);
            let flags = if is_secure {
                WINHTTP_FLAG_SECURE
            } else {
                WINHTTP_OPEN_REQUEST_FLAGS(0)
            };
            let req = WinHttpOpenRequest(
                conn_guard.0,
                &HSTRING::from("GET"),
                &HSTRING::from(parsed.path_and_query()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            );
            if req.is_null() {
                let code = windows::Win32::Foundation::GetLastError().0;
                emit_ws_err(net_err_name(ERR_CONNECT));
                emit_ws(&cb, WsEvent::Error(format!("WebSocket open request failed: {code}")));
                return;
            }
            let req_guard = HttpHandle(req);
            let _ = WinHttpSetTimeouts(req_guard.0, 15_000, 15_000, 15_000, 30_000);
            if WinHttpSetOption(Some(req_guard.0 as _), WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, None).is_err() {
                let code = windows::Win32::Foundation::GetLastError().0;
                emit_ws_err(net_err_name(ERR_CONNECT));
                emit_ws(&cb, WsEvent::Error(format!("WebSocket upgrade option failed: {code}")));
                return;
            }
            let mut hdrs = String::new();
            if connect_ip.is_some() {
                let default_port = if is_secure { 443 } else { 80 };
                if port == default_port {
                    hdrs.push_str(&format!("Host: {}\r\n", parsed.host));
                } else {
                    hdrs.push_str(&format!("Host: {}:{port}\r\n", parsed.host));
                }
            }
            let mut ws_hdrs: Vec<(String, String)> = Vec::new();
            if let Some(o) = &origin_hdr {
                ws_hdrs.push(("Origin".into(), o.clone()));
            }
            if let Some(c) = &cookie_hdr {
                ws_hdrs.push(("Cookie".into(), c.clone()));
            }
            if !proto_hdr.is_empty() {
                ws_hdrs.push(("Sec-WebSocket-Protocol".into(), proto_hdr.clone()));
            }
            if !dnr_req_ops.is_empty() {
                apply_header_ops(&mut ws_hdrs, &dnr_req_ops);
            }
            for (k, v) in &ws_hdrs {
                let sk = sanitize_hdr_val(k);
                let sv = sanitize_hdr_val(v);
                if !sk.is_empty() {
                    hdrs.push_str(&format!("{sk}: {sv}\r\n"));
                }
            }
            if !hdrs.is_empty() {
                let _ = WinHttpAddRequestHeaders(
                    req_guard.0,
                    &HSTRING::from(hdrs),
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                );
            }
            if WinHttpSendRequest(req_guard.0, None, None, 0, 0, 0)
                .and_then(|_| WinHttpReceiveResponse(req_guard.0, std::ptr::null_mut()))
                .is_err()
            {
                let code = windows::Win32::Foundation::GetLastError().0;
                emit_ws_err(net_err_name(map_winhttp_err().code));
                emit_ws(&cb, WsEvent::Error(format!("WebSocket handshake failed: {code}")));
                return;
            }
            let status = query_header(req_guard.0, WINHTTP_QUERY_STATUS_CODE)
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(0);
            if status != 101 {
                emit_ws_err(net_err_name(ERR_CONNECT));
                emit_ws(&cb, WsEvent::Error(format!("WebSocket upgrade rejected: HTTP {status}")));
                return;
            }
            let negotiated = query_custom_header(req_guard.0, "Sec-WebSocket-Protocol").unwrap_or_default();
            let ws = WinHttpWebSocketCompleteUpgrade(req_guard.0, None);
            drop(req_guard);
            if ws.is_null() {
                let code = windows::Win32::Foundation::GetLastError().0;
                emit_ws_err(net_err_name(ERR_CONNECT));
                emit_ws(&cb, WsEvent::Error(format!("WebSocket complete upgrade failed: {code}")));
                return;
            }
            let raw_conn = conn_guard.0;
            std::mem::forget(conn_guard);
            (Arc::new(WsHandle { ws, conn: raw_conn }), negotiated)
        };

        emit_web_request(ext.as_deref(), "onCompleted", tab_id, || {
            json!({
                "requestId": req_id,
                "url": parsed.raw,
                "method": "GET",
                "type": "websocket",
                "timeStamp": now_epoch_ms(),
                "statusCode": 101,
                "fromCache": false,
            })
        });

        let closed_by_us = Arc::new(AtomicBool::new(false));
        let close_emitted = Arc::new(AtomicBool::new(false));
        emit_ws(&cb, WsEvent::Open(selected_proto));

        let writer_handle = Arc::clone(&ws_handle);
        let writer_closed = Arc::clone(&closed_by_us);
        let writer_emitted = Arc::clone(&close_emitted);
        let writer_cb = Arc::clone(&cb);
        std::thread::spawn(move || {
            let mut sent_close = false;
            while let Ok(msg) = rx.recv() {
                match msg {
                    WsOut::Text(s) => {
                        let rc = unsafe {
                            WinHttpWebSocketSend(
                                writer_handle.ws,
                                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                                Some(s.as_bytes()),
                            )
                        };
                        if rc != 0 {
                            if !writer_closed.load(Ordering::Acquire) && !writer_emitted.load(Ordering::Acquire) {
                                emit_ws(&writer_cb, WsEvent::Error(format!("WebSocket send failed: {rc}")));
                            }
                            break;
                        }
                    }
                    WsOut::Binary(b) => {
                        let rc = unsafe {
                            WinHttpWebSocketSend(
                                writer_handle.ws,
                                WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE,
                                Some(&b),
                            )
                        };
                        if rc != 0 {
                            if !writer_closed.load(Ordering::Acquire) && !writer_emitted.load(Ordering::Acquire) {
                                emit_ws(&writer_cb, WsEvent::Error(format!("WebSocket send failed: {rc}")));
                            }
                            break;
                        }
                    }
                    WsOut::Close(code, reason) => {
                        let safe_code = if code == 1000 || (3000..=4999).contains(&code) {
                            code
                        } else {
                            WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS.0 as u16
                        };
                        let r = truncate_utf8(&reason, WINHTTP_WEB_SOCKET_MAX_CLOSE_REASON_LENGTH as usize);
                        let (r_ptr, r_len) = if r.is_empty() {
                            (None, 0u32)
                        } else {
                            (Some(r.as_ptr() as *const _), r.len() as u32)
                        };
                        writer_closed.store(true, Ordering::Release);
                        sent_close = true;
                        unsafe {
                            let _ = WinHttpWebSocketShutdown(writer_handle.ws, safe_code, r_ptr, r_len);
                        }
                        break;
                    }
                }
            }
            if !sent_close && !writer_emitted.load(Ordering::Acquire) {
                writer_closed.store(true, Ordering::Release);
                unsafe {
                    let _ = WinHttpWebSocketShutdown(
                        writer_handle.ws,
                        WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS.0 as u16,
                        None,
                        0,
                    );
                }
            }
        });

        let mut buf = vec![0u8; WS_BUF_BYTES];
        let mut accum: Vec<u8> = Vec::new();
        let mut accum_is_text: Option<bool> = None;

        let fail_close = |code: u16, msg: &str| {
            if !close_emitted.swap(true, Ordering::AcqRel) {
                emit_ws(&cb, WsEvent::Error(msg.to_string()));
                emit_ws(&cb, WsEvent::Close(code, msg.to_string(), false));
            }
            unsafe {
                let _ = WinHttpWebSocketShutdown(ws_handle.ws, code, None, 0);
            }
        };

        loop {
            let mut read_n = 0u32;
            let mut btype = WINHTTP_WEB_SOCKET_BUFFER_TYPE(0);
            let rc = unsafe {
                WinHttpWebSocketReceive(
                    ws_handle.ws,
                    buf.as_mut_ptr() as *mut _,
                    buf.len() as u32,
                    &mut read_n,
                    &mut btype,
                )
            };
            if rc != 0 {
                if !close_emitted.swap(true, Ordering::AcqRel) {
                    if !closed_by_us.load(Ordering::Acquire) {
                        emit_ws(&cb, WsEvent::Error(format!("WebSocket receive failed: {rc}")));
                    }
                    emit_ws(&cb, WsEvent::Close(1006, String::new(), false));
                }
                break;
            }
            let chunk = &buf[..read_n as usize];
            match btype {
                WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE => {
                    if accum_is_text == Some(false) {
                        fail_close(WINHTTP_WEB_SOCKET_PROTOCOL_ERROR_CLOSE_STATUS.0 as u16, "Mixed WebSocket frame type");
                        break;
                    }
                    if accum.len().saturating_add(chunk.len()) > WS_MAX_MSG_BYTES {
                        fail_close(WINHTTP_WEB_SOCKET_MESSAGE_TOO_BIG_CLOSE_STATUS.0 as u16, "WebSocket message too large");
                        break;
                    }
                    accum_is_text = Some(true);
                    accum.extend_from_slice(chunk);
                }
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE => {
                    if accum_is_text == Some(false) {
                        fail_close(WINHTTP_WEB_SOCKET_PROTOCOL_ERROR_CLOSE_STATUS.0 as u16, "Mixed WebSocket frame type");
                        break;
                    }
                    let text_res = if accum_is_text == Some(true) || !accum.is_empty() {
                        if accum.len().saturating_add(chunk.len()) > WS_MAX_MSG_BYTES {
                            fail_close(WINHTTP_WEB_SOCKET_MESSAGE_TOO_BIG_CLOSE_STATUS.0 as u16, "WebSocket message too large");
                            break;
                        }
                        accum.extend_from_slice(chunk);
                        accum_is_text = None;
                        String::from_utf8(std::mem::take(&mut accum))
                    } else {
                        std::str::from_utf8(chunk).map(str::to_string).map_err(|_| {
                            String::from_utf8(vec![0xff]).unwrap_err()
                        })
                    };
                    match text_res {
                        Ok(text) => emit_ws(&cb, WsEvent::Text(text)),
                        Err(_) => {
                            fail_close(WINHTTP_WEB_SOCKET_INVALID_PAYLOAD_CLOSE_STATUS.0 as u16, "Invalid UTF-8 payload");
                            break;
                        }
                    }
                }
                WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE => {
                    if accum_is_text == Some(true) {
                        fail_close(WINHTTP_WEB_SOCKET_PROTOCOL_ERROR_CLOSE_STATUS.0 as u16, "Mixed WebSocket frame type");
                        break;
                    }
                    if accum.len().saturating_add(chunk.len()) > WS_MAX_MSG_BYTES {
                        fail_close(WINHTTP_WEB_SOCKET_MESSAGE_TOO_BIG_CLOSE_STATUS.0 as u16, "WebSocket message too large");
                        break;
                    }
                    accum_is_text = Some(false);
                    accum.extend_from_slice(chunk);
                }
                WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE => {
                    if accum_is_text == Some(true) {
                        fail_close(WINHTTP_WEB_SOCKET_PROTOCOL_ERROR_CLOSE_STATUS.0 as u16, "Mixed WebSocket frame type");
                        break;
                    }
                    let payload = if accum_is_text == Some(false) || !accum.is_empty() {
                        if accum.len().saturating_add(chunk.len()) > WS_MAX_MSG_BYTES {
                            fail_close(WINHTTP_WEB_SOCKET_MESSAGE_TOO_BIG_CLOSE_STATUS.0 as u16, "WebSocket message too large");
                            break;
                        }
                        accum.extend_from_slice(chunk);
                        accum_is_text = None;
                        std::mem::take(&mut accum)
                    } else {
                        chunk.to_vec()
                    };
                    emit_ws(&cb, WsEvent::Binary(payload));
                }
                WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE => {
                    let mut status = 1005u16;
                    let mut reason_buf = [0u8; WINHTTP_WEB_SOCKET_MAX_CLOSE_REASON_LENGTH as usize];
                    let mut reason_len = 0u32;
                    let qrc = unsafe {
                        WinHttpWebSocketQueryCloseStatus(
                            ws_handle.ws,
                            &mut status,
                            Some(reason_buf.as_mut_ptr() as *mut _),
                            reason_buf.len() as u32,
                            &mut reason_len,
                        )
                    };
                    let (code, reason, clean) = if qrc == 0 {
                        let r = String::from_utf8_lossy(&reason_buf[..reason_len as usize]).into_owned();
                        (status, r, true)
                    } else {
                        (1005, String::new(), false)
                    };
                    if !closed_by_us.load(Ordering::Acquire) {
                        let reply_code = if matches!(code, 1005 | 1006) {
                            WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS.0 as u16
                        } else {
                            code
                        };
                        unsafe {
                            let _ = WinHttpWebSocketShutdown(ws_handle.ws, reply_code, None, 0);
                        }
                    }
                    if !close_emitted.swap(true, Ordering::AcqRel) {
                        emit_ws(&cb, WsEvent::Close(code, reason, clean));
                    }
                    break;
                }
                _ => {}
            }
        }
    });

    tx
}

unsafe fn query_all_set_cookies(req: *mut core::ffi::c_void) -> Vec<String> {
    let mut out = Vec::new();
    let mut idx = 0u32;
    loop {
        let mut len = 0u32;
        let _ = WinHttpQueryHeaders(req, WINHTTP_QUERY_SET_COOKIE, PCWSTR::null(), None, &mut len, &mut idx);
        if len == 0 {
            break;
        }
        let mut buf = vec![0u16; (len as usize / 2) + 1];
        if WinHttpQueryHeaders(req, WINHTTP_QUERY_SET_COOKIE, PCWSTR::null(), Some(buf.as_mut_ptr() as *mut _), &mut len, &mut idx).is_err() {
            break;
        }
        let n = (len as usize / 2).min(buf.len());
        out.push(String::from_utf16_lossy(&buf[..n]).trim_matches('\0').to_string());
        if idx > 64 {
            break;
        }
    }
    if out.is_empty() {
        if let Some(raw) = query_header(req, WINHTTP_QUERY_RAW_HEADERS_CRLF) {
            for line in raw.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("set-cookie") {
                        out.push(v.trim().to_string());
                    }
                }
            }
        }
    }
    out
}

fn map_winhttp_err() -> NetErr {
    let code = unsafe { windows::Win32::Foundation::GetLastError().0 };
    let mapped = match code {
        12007 => ERR_DNS,
        12002 => ERR_TIMEOUT,
        12037 | 12038 | 12044 | 12045 | 12057 | 12157 | 12175 | 12179 => ERR_TLS,
        _ => ERR_CONNECT,
    };
    NetErr { code: mapped }
}

const DL_RUN: u8 = 0;
const DL_PAUSED: u8 = 1;
const DL_DONE: u8 = 2;
const DL_STOPPED: u8 = 3;

struct NativeDl {
    url: String,
    path: Mutex<PathBuf>,
    got: AtomicI64,
    total: AtomicI64,
    state: AtomicU8,
    why: Mutex<&'static str>,
    paused: AtomicBool,
    canceled: AtomicBool,
    can_resume: AtomicBool,
    active: AtomicBool,
    jar: Option<Arc<CookieJar>>,
    referer: Option<String>,
    ext: Option<Arc<ExtRuntime>>,
    tab_id: Option<u64>,
}

#[derive(Clone)]
pub struct DlOp(Arc<NativeDl>);

impl DlOp {
    #[cfg(test)]
    pub fn start(url: &str, suggested: Option<&str>, jar: Option<Arc<CookieJar>>, referer: Option<String>) -> Self {
        Self::start_with_ext(url, suggested, jar, referer, None, None)
    }

    pub fn start_with_ext(
        url: &str,
        suggested: Option<&str>,
        jar: Option<Arc<CookieJar>>,
        referer: Option<String>,
        ext: Option<Arc<ExtRuntime>>,
        tab_id: Option<u64>,
    ) -> Self {
        let fname = suggested
            .filter(|s| !s.is_empty())
            .map(sanitize_name)
            .unwrap_or_else(|| {
                if url.trim_start().to_ascii_lowercase().starts_with("data:") {
                    return "download.bin".into();
                }
                url.split(['?', '#'])
                    .next()
                    .unwrap_or(url)
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .map(|s| sanitize_name(&percent_decode(s)))
                    .unwrap_or_else(|| "download.bin".into())
            });
        let dest = unique_path(&downloads_dir(), &fname);
        let dl = Arc::new(NativeDl {
            url: url.to_string(),
            path: Mutex::new(dest),
            got: AtomicI64::new(0),
            total: AtomicI64::new(0),
            state: AtomicU8::new(DL_RUN),
            why: Mutex::new(""),
            paused: AtomicBool::new(false),
            canceled: AtomicBool::new(false),
            can_resume: AtomicBool::new(true),
            active: AtomicBool::new(true),
            jar,
            referer,
            ext,
            tab_id,
        });
        spawn_dl(dl.clone(), false);
        Self(dl)
    }

    #[allow(dead_code)]
    pub fn start_bytes(url: &str, suggested: Option<&str>, bytes: Vec<u8>) -> Self {
        let fname = suggested
            .filter(|s| !s.is_empty())
            .map(sanitize_name)
            .unwrap_or_else(|| "download.bin".into());
        let dest = unique_path(&downloads_dir(), &fname);
        let len = bytes.len() as i64;
        let dl = Arc::new(NativeDl {
            url: url.to_string(),
            path: Mutex::new(dest),
            got: AtomicI64::new(0),
            total: AtomicI64::new(len),
            state: AtomicU8::new(DL_RUN),
            why: Mutex::new(""),
            paused: AtomicBool::new(false),
            canceled: AtomicBool::new(false),
            can_resume: AtomicBool::new(false),
            active: AtomicBool::new(false),
            jar: None,
            referer: None,
            ext: None,
            tab_id: None,
        });
        match write_bytes_dl(&dl, &bytes, "") {
            Ok(()) => dl.state.store(DL_DONE, Ordering::Release),
            Err(why) => {
                if let Ok(mut w) = dl.why.lock() {
                    *w = why;
                }
                dl.state.store(DL_STOPPED, Ordering::Release);
            }
        }
        Self(dl)
    }

    pub fn pause(&self) -> Result<(), ()> {
        if self
            .0
            .state
            .compare_exchange(DL_RUN, DL_PAUSED, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.0.paused.store(true, Ordering::Release);
        }
        Ok(())
    }

    pub fn resume(&self) -> Result<(), ()> {
        let st = self.0.state.load(Ordering::Acquire);
        if st == DL_PAUSED
            && self.0.active.load(Ordering::Acquire)
            && self
                .0
                .state
                .compare_exchange(DL_PAUSED, DL_RUN, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            self.0.paused.store(false, Ordering::Release);
            self.0.canceled.store(false, Ordering::Release);
            return Ok(());
        }
        let st = self.0.state.load(Ordering::Acquire);
        if st == DL_STOPPED || (st == DL_PAUSED && !self.0.active.load(Ordering::Acquire)) {
            if !self.0.can_resume.load(Ordering::Relaxed) {
                return Err(());
            }
            if self
                .0
                .active
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.0.paused.store(false, Ordering::Release);
                self.0.canceled.store(false, Ordering::Release);
                self.0.state.store(DL_RUN, Ordering::Release);
                spawn_dl(self.0.clone(), true);
                return Ok(());
            }
        }
        Err(())
    }

    pub fn cancel(&self) -> Result<(), ()> {
        self.0.can_resume.store(false, Ordering::Relaxed);
        self.0.canceled.store(true, Ordering::Relaxed);
        self.0.paused.store(false, Ordering::Relaxed);
        if !self.0.active.load(Ordering::Acquire) {
            if let Ok(dst) = self.0.path.lock() {
                let _ = std::fs::remove_file(crdownload_path(&dst));
            }
        }
        Ok(())
    }

    pub fn snapshot(&self) -> (PathBuf, i64, i64, u8, &'static str) {
        (
            self.0.path.lock().map(|p| p.clone()).unwrap_or_default(),
            self.0.got.load(Ordering::Relaxed),
            self.0.total.load(Ordering::Relaxed),
            self.0.state.load(Ordering::Relaxed),
            *self.0.why.lock().unwrap_or_else(|e| e.into_inner()),
        )
    }

    pub fn url(&self) -> String {
        self.0.url.clone()
    }

    pub fn can_resume(&self) -> bool {
        self.0.can_resume.load(Ordering::Relaxed)
    }
}

pub const DL_STATE_DONE: u8 = DL_DONE;
pub const DL_STATE_PAUSED: u8 = DL_PAUSED;
pub const DL_STATE_STOPPED: u8 = DL_STOPPED;

fn spawn_dl(dl: Arc<NativeDl>, resume: bool) {
    std::thread::spawn(move || {
        match run_dl(&dl, resume) {
            Ok(()) => dl.state.store(DL_DONE, Ordering::Release),
            Err(why) => {
                if let Ok(mut w) = dl.why.lock() {
                    *w = why;
                }
                dl.state.store(DL_STOPPED, Ordering::Release);
            }
        }
        dl.active.store(false, Ordering::Release);
    });
}

pub fn crdownload_path(dst: &Path) -> PathBuf {
    let mut os = dst.as_os_str().to_os_string();
    os.push(".crdownload");
    PathBuf::from(os)
}

fn accepts_byte_ranges(header: Option<&str>) -> bool {
    header.is_some_and(|v| v.split(',').any(|tok| tok.trim().eq_ignore_ascii_case("bytes")))
}

fn parse_content_range(header: &str) -> Option<(u64, u64, Option<u64>)> {
    let trimmed = header.trim();
    let (unit, rest) = trimmed.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range_part, total_part) = rest.trim().split_once('/')?;
    let (start_s, end_s) = range_part.trim().split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end = end_s.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    let total_s = total_part.trim();
    let total = if total_s == "*" {
        None
    } else {
        let t = total_s.parse::<u64>().ok()?;
        if t <= end {
            return None;
        }
        Some(t)
    };
    Some((start, end, total))
}

#[derive(Debug, PartialEq, Eq)]
enum Resume206Plan {
    AppendAt(i64),
    RestartFromZero,
    RetryWithoutRange,
}

fn plan_206_resume(offset: i64, cr: Option<(u64, u64, Option<u64>)>) -> Resume206Plan {
    if offset <= 0 {
        return Resume206Plan::RestartFromZero;
    }
    match cr {
        Some((start, _, _)) if start == offset as u64 => Resume206Plan::AppendAt(offset),
        Some((0, _, _)) => Resume206Plan::RestartFromZero,
        _ => Resume206Plan::RetryWithoutRange,
    }
}

fn resolve_resume_offset(
    part_exists: bool,
    dst_exists: bool,
    part_len: u64,
    dst_len: u64,
    _old_got: i64,
) -> i64 {
    if part_exists {
        part_len.min(i64::MAX as u64) as i64
    } else if dst_exists {
        dst_len.min(i64::MAX as u64) as i64
    } else {
        0
    }
}

fn finalize_dl_file(dl: &NativeDl, part_path: &Path, dst: PathBuf, source_host: &str) -> Result<(), &'static str> {
    write_zone_identifier(part_path, source_host);
    let final_dst = if dst.exists() {
        let parent = dst.parent().unwrap_or_else(|| Path::new("."));
        let fname = dst
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download.bin");
        let fresh = unique_path(parent, fname);
        if let Ok(mut p) = dl.path.lock() {
            *p = fresh.clone();
        }
        fresh
    } else {
        dst
    };
    std::fs::rename(part_path, &final_dst).map_err(|_| "Berkas gagal ditulis")
}

fn write_bytes_dl(dl: &NativeDl, bytes: &[u8], source_host: &str) -> Result<(), &'static str> {
    let dst = dl.path.lock().map_err(|_| "Berkas gagal ditulis")?.clone();
    let part_path = crdownload_path(&dst);
    let mut file = std::fs::File::create(&part_path).map_err(|_| "Berkas gagal ditulis")?;
    file.write_all(bytes).map_err(|_| "Berkas gagal ditulis")?;
    file.flush().map_err(|_| "Berkas gagal ditulis")?;
    drop(file);
    let len = bytes.len() as i64;
    dl.got.store(len, Ordering::Relaxed);
    dl.total.store(len, Ordering::Relaxed);
    finalize_dl_file(dl, &part_path, dst, source_host)
}

fn run_dl(dl: &NativeDl, resume: bool) -> Result<(), &'static str> {
    let parsed = ParsedUrl::parse(&dl.url).ok_or("Alamat tidak valid")?;
    match parsed.scheme.as_str() {
        "data" => {
            dl.can_resume.store(false, Ordering::Relaxed);
            let (_, bytes) = parsed.decode_data().ok_or("Alamat tidak valid")?;
            return write_bytes_dl(dl, &bytes, "");
        }
        "file" => {
            dl.can_resume.store(false, Ordering::Relaxed);
            let src = parsed.to_file_path().ok_or("Alamat tidak valid")?;
            let dst = dl.path.lock().map_err(|_| "Berkas gagal ditulis")?.clone();
            let part_path = crdownload_path(&dst);
            let copied = std::fs::copy(&src, &part_path).map_err(|_| "Berkas gagal ditulis")?;
            let len = copied.min(i64::MAX as u64) as i64;
            dl.got.store(len, Ordering::Relaxed);
            dl.total.store(len, Ordering::Relaxed);
            return finalize_dl_file(dl, &part_path, dst, "");
        }
        "http" | "https" => {}
        _ => {
            dl.can_resume.store(false, Ordering::Relaxed);
            return Err("Alamat tidak valid");
        }
    }

    let req_id = next_web_request_id();
    let mut cur_url = parsed.raw;
    let mut final_status: u16 = 200;
    emit_web_request(dl.ext.as_deref(), "onBeforeRequest", dl.tab_id, || {
        let mut obj = json!({
            "requestId": req_id,
            "url": cur_url,
            "method": "GET",
            "type": "other",
            "timeStamp": now_epoch_ms(),
        });
        if let Some(ref init) = dl.referer {
            if !init.is_empty() {
                obj["initiator"] = json!(init);
            }
        }
        obj
    });

    let res = run_dl_http(dl, resume, &req_id, &mut cur_url, &mut final_status);
    match &res {
        Ok(()) => {
            emit_web_request(dl.ext.as_deref(), "onCompleted", dl.tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": cur_url,
                    "method": "GET",
                    "type": "other",
                    "timeStamp": now_epoch_ms(),
                    "statusCode": final_status,
                    "fromCache": false,
                })
            });
        }
        Err(why) => {
            let err_name = match *why {
                "Unduhan diblokir" => net_err_name(ERR_BLOCKED),
                "Alamat ini tidak ditemukan" => net_err_name(ERR_DNS),
                "Dibatalkan" => "net::ERR_ABORTED",
                _ => "net::ERR_FAILED",
            };
            emit_web_request(dl.ext.as_deref(), "onErrorOccurred", dl.tab_id, || {
                json!({
                    "requestId": req_id,
                    "url": cur_url,
                    "method": "GET",
                    "type": "other",
                    "timeStamp": now_epoch_ms(),
                    "error": err_name,
                })
            });
        }
    }
    res
}

fn run_dl_http(
    dl: &NativeDl,
    resume: bool,
    req_id: &str,
    cur_url: &mut String,
    final_status: &mut u16,
) -> Result<(), &'static str> {
    let initial_dst = dl.path.lock().map_err(|_| "Berkas gagal ditulis")?.clone();
    let initial_part = crdownload_path(&initial_dst);
    let mut offset = if resume {
        let part_meta = std::fs::metadata(&initial_part).ok();
        let dst_meta = std::fs::metadata(&initial_dst).ok();
        let off = resolve_resume_offset(
            part_meta.is_some(),
            dst_meta.is_some(),
            part_meta.as_ref().map_or(0, |m| m.len()),
            dst_meta.as_ref().map_or(0, |m| m.len()),
            dl.got.load(Ordering::Relaxed),
        );
        if off == 0 {
            dl.got.store(0, Ordering::Relaxed);
        }
        off
    } else {
        0
    };
    let mut retried_full = false;
    let mut redirects = 0usize;
    let empty_jar = CookieJar::default();
    let jar_ref = dl.jar.as_deref().unwrap_or(&empty_jar);
    let mut cur_referer = dl.referer.clone();
    let session = shared_session().map_err(|_| "Koneksi terputus")?;

    loop {
        let parsed = ParsedUrl::parse(cur_url)
            .filter(|p| matches!(p.scheme.as_str(), "http" | "https"))
            .ok_or_else(|| {
                dl.can_resume.store(false, Ordering::Relaxed);
                "Alamat tidak valid"
            })?;

        let mut dnr_req_ops: Vec<DnrHeaderOp> = Vec::new();
        if let Some(ref ext_rt) = dl.ext {
            let decision = ext_rt.evaluate_dnr_ext(&parsed.raw, cur_referer.as_deref(), "other", dl.tab_id, "GET");
            match decision.verdict {
                DnrVerdict::Block => {
                    record_blocked();
                    dl.can_resume.store(false, Ordering::Relaxed);
                    return Err("Unduhan diblokir");
                }
                DnrVerdict::Redirect(next) => {
                    let next_p = ParsedUrl::parse(&next)
                        .filter(|p| matches!(p.scheme.as_str(), "http" | "https"))
                        .ok_or_else(|| {
                            dl.can_resume.store(false, Ordering::Relaxed);
                            "Alamat tidak valid"
                        })?;
                    if !is_same_origin(&parsed, &next_p) {
                        cur_referer = None;
                    }
                    emit_web_request(Some(ext_rt.as_ref()), "onBeforeRedirect", dl.tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": parsed.raw,
                            "method": "GET",
                            "type": "other",
                            "timeStamp": now_epoch_ms(),
                            "statusCode": 307,
                            "redirectUrl": next_p.raw,
                            "responseHeaders": [],
                        })
                    });
                    *cur_url = next_p.raw;
                    redirects += 1;
                    if redirects > MAX_REDIRECTS {
                        break;
                    }
                    continue;
                }
                DnrVerdict::Allow | DnrVerdict::None => {
                    dnr_req_ops = decision.req_headers;
                }
            }
        }

        let connect_ip = doh_fallback_target(&parsed, jar_ref).map_err(|_| "Alamat ini tidak ditemukan")?;
        let target_host = connect_ip.as_deref().unwrap_or(parsed.host.as_str());
        unsafe {
            let conn = WinHttpConnect(session, &HSTRING::from(target_host), parsed.effective_port(), 0);
            if conn.is_null() {
                return Err("Koneksi terputus");
            }
            let _conn = HttpHandle(conn);
            let flags = if parsed.scheme == "https" {
                WINHTTP_FLAG_SECURE
            } else {
                WINHTTP_OPEN_REQUEST_FLAGS(0)
            };
            let req = WinHttpOpenRequest(
                conn,
                &HSTRING::from("GET"),
                &HSTRING::from(parsed.path_and_query()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            );
            if req.is_null() {
                return Err("Koneksi terputus");
            }
            let _req = HttpHandle(req);
            let _ = WinHttpSetTimeouts(req, 15_000, 15_000, 15_000, 30_000);
            let redir_never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes();
            let _ = WinHttpSetOption(Some(req as _), WINHTTP_OPTION_REDIRECT_POLICY, Some(&redir_never));

            let mut hdrs = String::new();
            if connect_ip.is_some() {
                let port = parsed.effective_port();
                let default_port = if parsed.scheme == "https" { 443 } else { 80 };
                if port == default_port {
                    hdrs.push_str(&format!("Host: {}\r\n", parsed.host));
                } else {
                    hdrs.push_str(&format!("Host: {}:{port}\r\n", parsed.host));
                }
            }
            if offset > 0 {
                hdrs.push_str(&format!("Range: bytes={offset}-\r\n"));
            }
            let mut dl_hdrs: Vec<(String, String)> = Vec::new();
            let init_parsed = cur_referer.as_deref().and_then(ParsedUrl::parse);
            if let Some(jar) = &dl.jar {
                let cookie_hdr = jar.header_for_inner(&parsed, true, init_parsed.as_ref(), true, true);
                if !cookie_hdr.is_empty() {
                    dl_hdrs.push(("Cookie".into(), cookie_hdr));
                }
            }
            if let Some(ref ref_url) = cur_referer {
                let downgrade = init_parsed
                    .as_ref()
                    .is_some_and(|rp| rp.scheme == "https" && parsed.scheme == "http");
                if !ref_url.is_empty() && !downgrade {
                    dl_hdrs.push(("Referer".into(), ref_url.clone()));
                }
            }
            if !dnr_req_ops.is_empty() {
                apply_header_ops(&mut dl_hdrs, &dnr_req_ops);
            }
            for (k, v) in &dl_hdrs {
                let sk = sanitize_hdr_val(k);
                let sv = sanitize_hdr_val(v);
                if !sk.is_empty() {
                    hdrs.push_str(&format!("{sk}: {sv}\r\n"));
                }
            }
            if !hdrs.is_empty() {
                let _ = WinHttpAddRequestHeaders(
                    req,
                    &HSTRING::from(hdrs),
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                );
            }
            if WinHttpSendRequest(req, None, None, 0, 0, 0)
                .and_then(|_| WinHttpReceiveResponse(req, std::ptr::null_mut()))
                .is_err()
            {
                return Err("Koneksi terputus");
            }
            if let Some(jar) = &dl.jar {
                for sc in query_all_set_cookies(req) {
                    jar.ingest_set_cookie(&parsed, &sc);
                }
            }
            let status = query_header(req, WINHTTP_QUERY_STATUS_CODE)
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(0);
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = query_header(req, WINHTTP_QUERY_LOCATION) {
                    let mut next_p = parsed
                        .resolve(&loc)
                        .filter(|p| matches!(p.scheme.as_str(), "http" | "https"))
                        .ok_or_else(|| {
                            dl.can_resume.store(false, Ordering::Relaxed);
                            "Alamat tidak valid"
                        })?;
                    preserve_redirect_fragment(&parsed, &mut next_p);
                    if !is_same_origin(&parsed, &next_p) {
                        cur_referer = None;
                    }
                    emit_web_request(dl.ext.as_deref(), "onBeforeRedirect", dl.tab_id, || {
                        json!({
                            "requestId": req_id,
                            "url": parsed.raw,
                            "method": "GET",
                            "type": "other",
                            "timeStamp": now_epoch_ms(),
                            "statusCode": status,
                            "redirectUrl": next_p.raw,
                            "responseHeaders": [],
                        })
                    });
                    *cur_url = next_p.raw;
                    redirects += 1;
                    if redirects > MAX_REDIRECTS {
                        break;
                    }
                    continue;
                }
            }
            if status == 416 && offset > 0 && !retried_full {
                retried_full = true;
                offset = 0;
                dl.got.store(0, Ordering::Relaxed);
                continue;
            }
            if status >= 400 {
                dl.can_resume.store(false, Ordering::Relaxed);
                return Err("Server menolak unduhan ini");
            }
            let cr_parsed = if status == 206 {
                query_header(req, WINHTTP_QUERY_CONTENT_RANGE)
                    .as_deref()
                    .and_then(parse_content_range)
            } else {
                None
            };
            let write_offset = if offset > 0 && status == 206 {
                match plan_206_resume(offset, cr_parsed) {
                    Resume206Plan::AppendAt(off) => off,
                    Resume206Plan::RestartFromZero => 0,
                    Resume206Plan::RetryWithoutRange => {
                        if !retried_full {
                            retried_full = true;
                            offset = 0;
                            dl.got.store(0, Ordering::Relaxed);
                            continue;
                        }
                        dl.can_resume.store(false, Ordering::Relaxed);
                        return Err("Server menolak unduhan ini");
                    }
                }
            } else {
                0
            };
            *final_status = status;
            if status == 200 && offset > 0 {
                let ar = query_custom_header(req, "Accept-Ranges");
                if !accepts_byte_ranges(ar.as_deref()) {
                    dl.can_resume.store(false, Ordering::Relaxed);
                }
            }
            let cl = query_header(req, WINHTTP_QUERY_CONTENT_LENGTH)
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            if status == 206 {
                if cl > 0 {
                    dl.total.store(write_offset + cl, Ordering::Relaxed);
                } else if let Some(total) = cr_parsed.and_then(|(_, _, t)| t) {
                    dl.total.store(total.min(i64::MAX as u64) as i64, Ordering::Relaxed);
                }
            } else if cl > 0 {
                dl.total.store(cl, Ordering::Relaxed);
            }
            if write_offset == 0 || status == 200 {
                if let Some(cd) = query_header(req, WINHTTP_QUERY_CONTENT_DISPOSITION) {
                    if let Some(name) = parse_cd_name(&cd) {
                        let safe = sanitize_name(&name);
                        if let Ok(mut p) = dl.path.lock() {
                            let same = p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n == safe);
                            if write_offset == 0 || !same {
                                *p = unique_path(&downloads_dir(), &safe);
                            }
                        }
                    }
                }
            }
            let dst = dl.path.lock().map_err(|_| "Berkas gagal ditulis")?.clone();
            let part_path = crdownload_path(&dst);
            let mut file = if write_offset > 0 && status == 206 {
                if !part_path.exists() && dst.exists() {
                    let _ = std::fs::rename(&dst, &part_path);
                }
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .open(&part_path)
                    .map_err(|_| "Berkas gagal ditulis")?;
                let _ = f.set_len(write_offset as u64);
                f.seek(SeekFrom::Start(write_offset as u64)).map_err(|_| "Berkas gagal ditulis")?;
                dl.got.store(write_offset, Ordering::Relaxed);
                f
            } else {
                dl.got.store(0, Ordering::Relaxed);
                std::fs::File::create(&part_path).map_err(|_| "Berkas gagal ditulis")?
            };
            let mut buf = [0u8; 32 * 1024];
            loop {
                if dl.canceled.load(Ordering::Relaxed) {
                    dl.can_resume.store(false, Ordering::Relaxed);
                    drop(file);
                    let _ = std::fs::remove_file(&part_path);
                    return Err("Dibatalkan");
                }
                while dl.paused.load(Ordering::Relaxed) {
                    if dl.canceled.load(Ordering::Relaxed) {
                        dl.can_resume.store(false, Ordering::Relaxed);
                        drop(file);
                        let _ = std::fs::remove_file(&part_path);
                        return Err("Dibatalkan");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(80));
                }
                let mut avail = 0u32;
                if WinHttpQueryDataAvailable(req, &mut avail).is_err() {
                    return Err("Koneksi terputus");
                }
                if avail == 0 {
                    break;
                }
                let want = (avail as usize).min(buf.len()) as u32;
                let mut got = 0u32;
                if WinHttpReadData(req, buf.as_mut_ptr() as *mut _, want, &mut got).is_err() {
                    return Err("Koneksi terputus");
                }
                if got == 0 {
                    break;
                }
                file.write_all(&buf[..got as usize]).map_err(|_| "Berkas gagal ditulis")?;
                dl.got.fetch_add(got as i64, Ordering::Relaxed);
            }
            file.flush().map_err(|_| "Berkas gagal ditulis")?;
            drop(file);
            return finalize_dl_file(dl, &part_path, dst, &parsed.host);
        }
    }
    dl.can_resume.store(false, Ordering::Relaxed);
    Err("Koneksi terputus")
}

fn write_zone_identifier(path: &Path, host: &str) {
    let h = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if h.is_empty() || h == "localhost" || h.starts_with("127.") || h == "::1" {
        return;
    }
    let mut ads = path.as_os_str().to_os_string();
    ads.push(":Zone.Identifier");
    let _ = std::fs::write(PathBuf::from(ads), b"[ZoneTransfer]\r\nZoneId=3\r\n");
}

fn split_cd_params(cd: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut start = 0;
    for (i, b) in cd.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quotes && b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            in_quotes = !in_quotes;
        } else if b == b';' && !in_quotes {
            out.push(cd[start..i].trim());
            start = i + 1;
        }
    }
    out.push(cd[start..].trim());
    out
}

fn unquote_cd_value(raw: &str) -> String {
    let s = raw.trim();
    let inner = s
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .unwrap_or(s);
    if !inner.contains('\\') {
        return inner.to_string();
    }
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn parse_cd_name(cd: &str) -> Option<String> {
    let mut ext_name: Option<String> = None;
    let mut plain_name: Option<String> = None;
    for param in split_cd_params(cd) {
        let Some((k, v)) = param.split_once('=') else { continue };
        let kl = k.trim().to_ascii_lowercase();
        let vt = v.trim();
        if kl == "filename*" {
            let unq = vt.trim_matches('"');
            if let Some((_, rest)) = unq.split_once('\'') {
                let encoded = rest.split_once('\'').map_or(rest, |(_, e)| e);
                let decoded = percent_decode(encoded);
                if !decoded.trim().is_empty() {
                    ext_name = Some(decoded);
                }
            }
        } else if kl == "filename" {
            let name = unquote_cd_value(vt);
            if !name.trim().is_empty() {
                plain_name = Some(name);
            }
        }
    }
    ext_name.or(plain_name)
}

pub fn downloads_dir() -> PathBuf {
    unsafe {
        if let Ok(pw) = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) {
            let s = pw.to_string().ok();
            CoTaskMemFree(Some(pw.0 as _));
            if let Some(p) = s {
                let pb = PathBuf::from(p);
                let _ = std::fs::create_dir_all(&pb);
                return pb;
            }
        }
    }
    let fb = std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Downloads")).unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&fb);
    fb
}

fn sanitize_name(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let t = s.trim().trim_end_matches(['.', ' ']);
    if t.is_empty() {
        return "download.bin".into();
    }
    let stem = t.split('.').next().unwrap_or(t).to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    );
    if reserved {
        format!("_{t}")
    } else {
        t.to_string()
    }
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() && !crdownload_path(&p).exists() {
        return p;
    }
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("download");
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
    for i in 1..1000 {
        let cand = if ext.is_empty() {
            dir.join(format!("{stem} ({i})"))
        } else {
            dir.join(format!("{stem} ({i}).{ext}"))
        };
        if !cand.exists() && !crdownload_path(&cand).exists() {
            return cand;
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doh_abi_and_wire_codec() {
        assert_eq!(std::mem::size_of::<DnsApplicationSettings>(), 16);
        assert_eq!(std::mem::size_of::<DnsCustomServer>(), 56);

        let sa4 = encode_sockaddr_inet(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)));
        assert_eq!(&sa4[0..2], &2u16.to_le_bytes());
        assert_eq!(&sa4[4..8], &[1, 1, 1, 1]);

        let sa6 = encode_sockaddr_inet(IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111)));
        assert_eq!(&sa6[0..2], &23u16.to_le_bytes());
        assert_eq!(&sa6[8..12], &[0x26, 0x06, 0x47, 0x00]);
        assert_eq!(&sa6[22..24], &[0x11, 0x11]);

        let q = build_dns_query("example.com", 1).unwrap();
        assert_eq!(&q[0..4], &[0x12, 0x34, 0x01, 0x00]);
        assert_eq!(&q[12..25], b"\x07example\x03com\x00");
        assert_eq!(&q[25..29], &[0, 1, 0, 1]);

        // Compressed A record: 93.184.216.34, TTL 300
        let mut resp_a = q.clone();
        resp_a[2] = 0x81;
        resp_a[3] = 0x80;
        resp_a[7] = 1;
        resp_a.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1]);
        resp_a.extend_from_slice(&300u32.to_be_bytes());
        resp_a.extend_from_slice(&[0, 4, 93, 184, 216, 34]);
        let ans_a = parse_dns_response(&resp_a).unwrap();
        assert!(!ans_a.blocked);
        assert_eq!(ans_a.ttl_secs, 300);
        assert_eq!(ans_a.ips, vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]);

        // Compressed AAAA record: 2606:2800:220:1:248:1893:25c8:1946
        let mut resp_aaaa = q.clone();
        resp_aaaa[2] = 0x81;
        resp_aaaa[3] = 0x80;
        resp_aaaa[7] = 1;
        resp_aaaa.extend_from_slice(&[0xC0, 0x0C, 0, 28, 0, 1]);
        resp_aaaa.extend_from_slice(&120u32.to_be_bytes());
        resp_aaaa.extend_from_slice(&[0, 16]);
        let v6 = Ipv6Addr::new(0x2606, 0x2800, 0x220, 0x1, 0x248, 0x1893, 0x25c8, 0x1946);
        resp_aaaa.extend_from_slice(&v6.octets());
        let ans_aaaa = parse_dns_response(&resp_aaaa).unwrap();
        assert!(!ans_aaaa.blocked);
        assert_eq!(ans_aaaa.ttl_secs, 120);
        assert_eq!(ans_aaaa.ips, vec![IpAddr::V6(v6)]);

        // NXDOMAIN
        let mut resp_nx = q.clone();
        resp_nx[2] = 0x81;
        resp_nx[3] = 0x83;
        let ans_nx = parse_dns_response(&resp_nx).unwrap();
        assert!(ans_nx.blocked);
        assert!(ans_nx.ips.is_empty());

        // Sinkhole 0.0.0.0
        let mut resp_sink = q.clone();
        resp_sink[2] = 0x81;
        resp_sink[3] = 0x80;
        resp_sink[7] = 1;
        resp_sink.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1]);
        resp_sink.extend_from_slice(&60u32.to_be_bytes());
        resp_sink.extend_from_slice(&[0, 4, 0, 0, 0, 0]);
        let ans_sink = parse_dns_response(&resp_sink).unwrap();
        assert!(ans_sink.blocked);
        assert!(ans_sink.ips.is_empty());

        // Reject query packet (QR=0) and truncated packet (TC=1)
        assert!(parse_dns_response(&q).is_err());
        let mut resp_tc = resp_a;
        resp_tc[2] |= 0x02;
        assert!(parse_dns_response(&resp_tc).is_err());
    }

    #[test]
    fn cookie_jar_security_expiry_and_path_boundary() {
        let tmp = std::env::temp_dir().join(format!("madify-cookie-test-{}.json", std::process::id()));
        let sqlite = cookie_sqlite_path(&tmp);
        let sqlite_wal = PathBuf::from(format!("{}-wal", sqlite.display()));
        let sqlite_shm = PathBuf::from(format!("{}-shm", sqlite.display()));
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(&sqlite);
        let _ = std::fs::remove_file(&sqlite_wal);
        let _ = std::fs::remove_file(&sqlite_shm);

        let jar = CookieJar::new(Some(tmp.clone()));
        let app_url = ParsedUrl::parse("https://sub.example.com/app/page").unwrap();
        let application_url = ParsedUrl::parse("https://sub.example.com/application").unwrap();
        let deep_url = ParsedUrl::parse("https://deep.sub.example.com/app/x").unwrap();
        let http_url = ParsedUrl::parse("http://sub.example.com/app/page").unwrap();

        // Cross-site and single-label TLD rejected
        jar.ingest_set_cookie(&app_url, "evil=1; Domain=other.com");
        jar.ingest_set_cookie(&app_url, "tld=1; Domain=com");
        assert!(jar.header_for(&app_url).is_empty());

        // host_only cookie must not leak to subdomain; default Path is /app
        jar.ingest_set_cookie(&app_url, "ho=1");
        assert_eq!(jar.header_for(&app_url), "ho=1");
        assert!(jar.header_for(&deep_url).is_empty());
        assert!(jar.header_for(&application_url).is_empty());

        // Domain cookie matches subdomain; session cookies not persisted
        jar.ingest_set_cookie(&app_url, "dom=2; Domain=.example.com; Path=/");
        assert!(jar.header_for(&deep_url).contains("dom=2"));
        let reloaded_sess = CookieJar::new(Some(tmp.clone()));
        assert!(reloaded_sess.header_for(&deep_url).is_empty());
        drop(reloaded_sess);

        // Expires (IMF-fixdate / RFC 850 / asctime) and Max-Age
        assert_eq!(parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(parse_http_date("Sun Nov  6 08:49:37 1994"), Some(784_111_777));

        jar.ingest_set_cookie(&app_url, "perm=3; Expires=Wed, 21 Oct 2099 07:28:00 GMT; Path=/");
        let reloaded_perm = CookieJar::new(Some(tmp.clone()));
        assert!(reloaded_perm.header_for(&app_url).contains("perm=3"));
        drop(reloaded_perm);
        jar.ingest_set_cookie(&app_url, "old=4; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=/");
        assert!(!jar.header_for(&app_url).contains("old="));
        jar.ingest_set_cookie(&app_url, "perm=3; Max-Age=0; Path=/");
        assert!(!jar.header_for(&app_url).contains("perm="));

        // Secure cookie rejected via set_from_document on http://
        jar.set_from_document(&http_url.raw, "sec=9; Secure");
        assert!(!jar.header_for(&app_url).contains("sec="));
        jar.set_from_document(&app_url.raw, "sec=9; Secure");
        assert!(jar.header_for(&app_url).contains("sec=9"));

        drop(jar);
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(&sqlite);
        let _ = std::fs::remove_file(&sqlite_wal);
        let _ = std::fs::remove_file(&sqlite_shm);
    }

    #[test]
    fn cd_name_and_sanitize_name() {
        assert_eq!(
            parse_cd_name(r#"attachment; filename="old.txt"; filename*=UTF-8''caf%C3%A9.pdf"#).as_deref(),
            Some("café.pdf")
        );
        assert_eq!(
            parse_cd_name(r#"attachment; *filename="decoy.txt"; filename="a;b.txt""#).as_deref(),
            Some("a;b.txt")
        );
        assert_eq!(parse_cd_name(r#"attachment; *filename="decoy.txt""#), None);

        assert_eq!(sanitize_name("CON"), "_CON");
        assert_eq!(sanitize_name("lpt1.txt"), "_lpt1.txt");
        assert_eq!(sanitize_name(".."), "download.bin");
        assert_eq!(sanitize_name("."), "download.bin");
        assert_eq!(sanitize_name("report.pdf. ."), "report.pdf");
    }

    #[test]
    fn shared_session_reuses_handle() {
        let a = shared_session().expect("shared_session first call");
        let b = shared_session().expect("shared_session second call");
        assert!(!a.is_null());
        assert_eq!(a, b);
    }

    #[test]
    fn crdownload_path_appends_suffix() {
        assert_eq!(
            crdownload_path(Path::new("foo.zip")),
            PathBuf::from("foo.zip.crdownload")
        );
        assert_eq!(
            crdownload_path(Path::new("file")),
            PathBuf::from("file.crdownload")
        );
    }

    #[test]
    fn spawn_websocket_rejects_invalid_scheme() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_c = Arc::clone(&seen);
        let tx = spawn_websocket(
            "http://example.com",
            &[],
            None,
            None,
            Box::new(move |ev| {
                if let WsEvent::Error(msg) = ev {
                    seen_c.lock().unwrap().push(msg);
                }
            }),
        );
        assert!(tx.send(WsOut::Text("ping".into())).is_err());
        let errs = seen.lock().unwrap();
        assert_eq!(errs.len(), 1);
    }

    fn make_dl(state: u8, active: bool) -> DlOp {
        DlOp(Arc::new(NativeDl {
            url: "https://example.com/file.bin".into(),
            path: Mutex::new(std::env::temp_dir().join("madify-test-nonexistent.bin")),
            got: AtomicI64::new(0),
            total: AtomicI64::new(0),
            state: AtomicU8::new(state),
            why: Mutex::new(""),
            paused: AtomicBool::new(state == DL_PAUSED),
            canceled: AtomicBool::new(false),
            can_resume: AtomicBool::new(true),
            active: AtomicBool::new(active),
            jar: None,
            referer: None,
            ext: None,
            tab_id: None,
        }))
    }

    fn make_resp(url: &str, status: u16, headers: Vec<(&str, &str)>, body: &[u8]) -> HttpResponse {
        HttpResponse {
            final_url: url.into(),
            status,
            status_text: if status == 200 { "OK".into() } else { "Not Modified".into() },
            headers: headers.into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
            content_type: "text/plain".into(),
            content_disposition: String::new(),
            content_length: Some(body.len() as u64),
            content_range: String::new(),
            redirected: false,
            body: body.to_vec(),
        }
    }

    #[test]
    fn dl_cancel_disables_can_resume() {
        let op = make_dl(DL_STOPPED, false);
        assert!(op.can_resume());
        let _ = op.cancel();
        assert!(!op.can_resume());
        assert!(op.resume().is_err());
    }

    #[test]
    fn dl_pause_cannot_overwrite_done() {
        let op = make_dl(DL_DONE, false);
        let _ = op.pause();
        assert_eq!(op.snapshot().3, DL_DONE);
        assert!(!op.0.paused.load(Ordering::Relaxed));

        let stopped = make_dl(DL_STOPPED, false);
        let _ = stopped.pause();
        assert_eq!(stopped.snapshot().3, DL_STOPPED);
        assert!(!stopped.0.paused.load(Ordering::Relaxed));
    }

    #[test]
    fn resolve_resume_offset_never_falls_back_to_old_got() {
        assert_eq!(resolve_resume_offset(false, false, 0, 0, 65_536), 0);
        assert_eq!(resolve_resume_offset(true, false, 0, 1024, 65_536), 0);
        assert_eq!(resolve_resume_offset(true, true, 512, 1024, 65_536), 512);
        assert_eq!(resolve_resume_offset(false, true, 0, 1024, 65_536), 1024);
    }

    #[test]
    fn unique_path_skips_crdownload_sibling() {
        let dir = std::env::temp_dir().join(format!("madify-uniq-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let part = crdownload_path(&dir.join("archive.zip"));
        std::fs::write(&part, b"partial").unwrap();
        assert_eq!(unique_path(&dir, "archive.zip"), dir.join("archive (1).zip"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_unsupported_accept_encoding_removes_br_and_zstd() {
        assert_eq!(
            strip_unsupported_accept_encoding("gzip, deflate, br, zstd").as_deref(),
            Some("gzip, deflate, zstd")
        );
        assert_eq!(strip_unsupported_accept_encoding("BR"), None);
        assert_eq!(
            strip_unsupported_accept_encoding("BR, ZSTD").as_deref(),
            Some("ZSTD")
        );
        assert_eq!(
            strip_unsupported_accept_encoding("gzip;q=1.0, br;q=0.8, deflate;q=0.5, zstd;q=0.3").as_deref(),
            Some("gzip;q=1.0, deflate;q=0.5, zstd;q=0.3")
        );
    }

    #[test]
    fn http_cache_max_age_no_store_etag_304_lru_and_clear() {
        let now = Instant::now();
        let mut cache = HttpCache::new(10);

        let url_a = "https://example.com/a";
        let resp_a = make_resp(url_a, 200, vec![("cache-control", "max-age=60"), ("etag", "\"v1\"")], b"123456");
        cache.store(url_a, &resp_a, now);
        assert!(matches!(cache.lookup(url_a, now + Duration::from_secs(10)), CacheLookup::Fresh(r) if r.body == b"123456"));

        let url_ns = "https://example.com/nostore";
        let resp_ns = make_resp(url_ns, 200, vec![("cache-control", "no-store, max-age=60")], b"12");
        cache.store(url_ns, &resp_ns, now);
        assert!(matches!(cache.lookup(url_ns, now), CacheLookup::Miss));

        let stale = cache.lookup(url_a, now + Duration::from_secs(61));
        assert!(matches!(stale, CacheLookup::Stale { etag: Some(ref t), .. } if t == "\"v1\""));

        let refreshed = cache
            .revalidate_304(url_a, &[], &[("cache-control".into(), "max-age=120".into())], now + Duration::from_secs(61))
            .unwrap();
        assert_eq!(refreshed.status, 200);
        assert_eq!(refreshed.body, b"123456");
        assert!(matches!(cache.lookup(url_a, now + Duration::from_secs(100)), CacheLookup::Fresh(_)));

        let url_b = "https://example.com/b";
        let resp_b = make_resp(url_b, 200, vec![("cache-control", "max-age=60")], b"abcd");
        cache.store(url_b, &resp_b, now);
        assert!(matches!(cache.lookup(url_a, now), CacheLookup::Fresh(_)));
        assert!(matches!(cache.lookup(url_b, now), CacheLookup::Fresh(_)));

        let url_c = "https://example.com/c";
        let resp_c = make_resp(url_c, 200, vec![("cache-control", "max-age=60")], b"xyz12");
        cache.store(url_c, &resp_c, now);
        assert!(matches!(cache.lookup(url_a, now), CacheLookup::Miss));
        assert!(matches!(cache.lookup(url_b, now), CacheLookup::Fresh(_)));
        assert!(matches!(cache.lookup(url_c, now), CacheLookup::Fresh(_)));

        let g_url = "https://example.com/global-clear";
        http_cache().lock().unwrap().store(g_url, &resp_b, now);
        assert!(matches!(http_cache().lock().unwrap().lookup(g_url, now), CacheLookup::Fresh(_)));
        clear_http_cache();
        assert!(matches!(http_cache().lock().unwrap().lookup(g_url, now), CacheLookup::Miss));
    }

    #[test]
    fn spawn_websocket_blocks_adblock_host() {
        set_adblock(true);
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_c = Arc::clone(&seen);
        let tx = spawn_websocket(
            "wss://doubleclick.net/pixel",
            &[],
            None,
            None,
            Box::new(move |ev| {
                if let WsEvent::Error(msg) = ev {
                    seen_c.lock().unwrap().push(msg);
                }
            }),
        );
        assert!(tx.send(WsOut::Text("ping".into())).is_err());
        let errs = seen.lock().unwrap();
        assert_eq!(errs.as_slice(), ["WebSocket blocked"]);
    }

    #[test]
    fn fetch_supports_about_blank_and_srcdoc() {
        let jar = CookieJar::new(None);
        for url in ["about:blank", "about:srcdoc", "ABOUT:BLANK#top"] {
            let resp = fetch(&HttpRequest::get(url), &jar, None, false, None, "main_frame", &|| {}).unwrap();
            assert_eq!(resp.status, 200);
            assert_eq!(resp.content_type, "text/html; charset=utf-8");
            assert!(resp.body.is_empty());
        }
        assert_eq!(fetch(&HttpRequest::get("about:unknown"), &jar, None, false, None, "main_frame", &|| {}).unwrap_err().code, 404);
    }

    #[test]
    fn dnr_remove_blocks_winhttp_default_injection() {
        let ops = vec![
            DnrHeaderOp { header: "Cookie".into(), operation: "remove".into(), value: None },
            DnrHeaderOp { header: "Accept-Language".into(), operation: "remove".into(), value: None },
            DnrHeaderOp { header: "Sec-CH-UA".into(), operation: "remove".into(), value: None },
            DnrHeaderOp { header: "Accept".into(), operation: "remove".into(), value: None },
            DnrHeaderOp { header: "Accept".into(), operation: "set".into(), value: Some("application/json".into()) },
        ];
        let removed = collect_removed_headers(&ops);
        let mut req_headers = vec![("Cookie".into(), "sid=1".into())];
        apply_header_ops(&mut req_headers, &ops);
        assert!(!should_inject_default("cookie", &req_headers, &removed));
        assert!(!should_inject_default("accept-language", &req_headers, &removed));
        assert!(!should_inject_default("sec-ch-ua", &req_headers, &removed));
        assert!(!should_inject_default("accept", &req_headers, &removed));
        assert!(should_inject_default("sec-ch-ua-platform", &req_headers, &removed));
    }

    #[test]
    fn dnr_resp_headers_apply_on_cache_hit_without_polluting_cache() {
        let now = Instant::now();
        let mut cache = HttpCache::new(4096);
        let url = "https://example.com/cached.txt";
        let raw = make_resp(url, 200, vec![("cache-control", "max-age=60"), ("content-type", "text/plain")], b"ok");
        cache.store(url, &raw, now);

        let ops = vec![
            DnrHeaderOp { header: "X-Frame-Options".into(), operation: "set".into(), value: Some("DENY".into()) },
            DnrHeaderOp { header: "Content-Type".into(), operation: "set".into(), value: Some("text/html".into()) },
        ];
        let CacheLookup::Fresh(mut hit) = cache.lookup(url, now + Duration::from_secs(5)) else {
            panic!("expected fresh cache hit");
        };
        apply_resp_header_ops(&mut hit, &ops);
        assert_eq!(hit.content_type, "text/html");
        assert_eq!(header_value(&hit.headers, "x-frame-options").as_deref(), Some("DENY"));

        let CacheLookup::Fresh(raw_again) = cache.lookup(url, now + Duration::from_secs(6)) else {
            panic!("expected unmutated fresh cache hit");
        };
        assert_eq!(raw_again.content_type, "text/plain");
        assert_eq!(header_value(&raw_again.headers, "x-frame-options"), None);
    }

    #[test]
    fn cookie_jar_http_only_is_path_scoped_for_document_writes() {
        let jar = CookieJar::new(None);
        let admin = ParsedUrl::parse("https://example.com/admin/panel").unwrap();
        jar.ingest_set_cookie(&admin, "sid=secret; Path=/admin; HttpOnly");
        jar.set_from_document("https://example.com/", "sid=public");
        let root_hdr = jar.header_for(&ParsedUrl::parse("https://example.com/").unwrap());
        assert!(root_hdr.contains("sid=public"));
        jar.set_from_document("https://example.com/", "sid=hijack; Path=/admin");
        jar.set_from_document("https://example.com/admin/settings", "sid=hijack2");
        let admin_hdr = jar.header_for(&admin);
        assert!(admin_hdr.contains("sid=secret"));
        assert!(!admin_hdr.contains("hijack"));
    }

    #[test]
    fn dl_start_bytes_and_data_url_download() {
        let unique = format!("madify-bytes-{}.txt", std::process::id());
        let op = DlOp::start_bytes("blob:https://example.com/1", Some(&unique), b"hello bytes".to_vec());
        let (path, got, total, state, why) = op.snapshot();
        assert_eq!(state, DL_STATE_DONE, "why={why}");
        assert_eq!((got, total), (11, 11));
        assert_eq!(std::fs::read(&path).unwrap(), b"hello bytes");
        let _ = std::fs::remove_file(&path);

        let data_name = format!("madify-data-{}.txt", std::process::id());
        let data_op = DlOp::start("data:text/plain;base64,SGVsbG8h", Some(&data_name), None, None);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && data_op.snapshot().3 == DL_RUN {
            std::thread::sleep(Duration::from_millis(10));
        }
        let (dpath, dgot, dtotal, dstate, dwhy) = data_op.snapshot();
        assert_eq!(dstate, DL_STATE_DONE, "why={dwhy}");
        assert_eq!((dgot, dtotal), (6, 6));
        assert_eq!(std::fs::read(&dpath).unwrap(), b"Hello!");
        let _ = std::fs::remove_file(&dpath);
    }

    #[test]
    fn blocked_counter_increments_on_ws_block() {
        set_adblock(true);
        let before = blocked_total();
        let _ = spawn_websocket("wss://doubleclick.net/pixel", &[], None, None, Box::new(|_| {}));
        assert!(blocked_total() > before);
    }

    #[test]
    fn same_site_cookie_enforcement() {
        let jar = CookieJar::new(None);
        let target = ParsedUrl::parse("https://app.example.com/path").unwrap();
        let http_target = ParsedUrl::parse("http://app.example.com/path").unwrap();
        let same_site_init = ParsedUrl::parse("https://sub.example.com/home").unwrap();
        let cross_site_init = ParsedUrl::parse("https://evil.org/attack").unwrap();

        jar.ingest_set_cookie(&target, "bad_none=1; SameSite=None; Path=/");
        assert!(!jar.header_for(&target).contains("bad_none="));

        jar.ingest_set_cookie(&target, "s_strict=1; SameSite=Strict; Path=/");
        jar.ingest_set_cookie(&target, "s_lax=2; SameSite=Lax; Path=/");
        jar.ingest_set_cookie(&target, "s_default=3; Path=/");
        jar.ingest_set_cookie(&target, "s_none=4; SameSite=None; Secure; Path=/");

        let h_none_init = jar.header_for_inner(&target, true, None, true, true);
        assert!(h_none_init.contains("s_strict=1"));
        assert!(h_none_init.contains("s_lax=2"));
        assert!(h_none_init.contains("s_default=3"));
        assert!(h_none_init.contains("s_none=4"));

        let h_same_site = jar.header_for_inner(&target, true, Some(&same_site_init), false, false);
        assert!(h_same_site.contains("s_strict=1"));
        assert!(h_same_site.contains("s_lax=2"));
        assert!(h_same_site.contains("s_default=3"));
        assert!(h_same_site.contains("s_none=4"));

        let h_cross_nav_get = jar.header_for_inner(&target, true, Some(&cross_site_init), true, true);
        assert!(!h_cross_nav_get.contains("s_strict=1"));
        assert!(h_cross_nav_get.contains("s_lax=2"));
        assert!(h_cross_nav_get.contains("s_default=3"));
        assert!(h_cross_nav_get.contains("s_none=4"));

        let h_cross_nav_post = jar.header_for_inner(&target, true, Some(&cross_site_init), true, false);
        assert!(!h_cross_nav_post.contains("s_strict=1"));
        assert!(!h_cross_nav_post.contains("s_lax=2"));
        assert!(!h_cross_nav_post.contains("s_default=3"));
        assert!(h_cross_nav_post.contains("s_none=4"));

        let h_cross_sub = jar.header_for_inner(&target, true, Some(&cross_site_init), false, true);
        assert!(!h_cross_sub.contains("s_strict=1"));
        assert!(!h_cross_sub.contains("s_lax=2"));
        assert!(!h_cross_sub.contains("s_default=3"));
        assert!(h_cross_sub.contains("s_none=4"));

        let h_http = jar.header_for_inner(&http_target, true, Some(&cross_site_init), false, true);
        assert!(!h_http.contains("s_none=4"));
    }

    #[test]
    fn fetch_metadata_referer_origin_and_sec_fetch_headers() {
        let find = |hdrs: &[(&str, String)], key: &str| -> Option<String> {
            hdrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.clone())
        };
        let empty = HashSet::new();

        let dst_https = ParsedUrl::parse("https://app.example.com/api").unwrap();
        let dst_http = ParsedUrl::parse("http://app.example.com/api").unwrap();
        let dst_sub = ParsedUrl::parse("https://api.example.com/v1").unwrap();

        let h1 = build_fetch_metadata_headers(
            &dst_https,
            "GET",
            Some("https://app.example.com/page?a=1#frag"),
            "main_frame",
            &[],
            &empty,
        );
        assert_eq!(find(&h1, "referer").as_deref(), Some("https://app.example.com/page?a=1"));
        assert_eq!(find(&h1, "origin"), None);
        assert_eq!(find(&h1, "sec-fetch-site").as_deref(), Some("same-origin"));
        assert_eq!(find(&h1, "sec-fetch-mode").as_deref(), Some("navigate"));
        assert_eq!(find(&h1, "sec-fetch-dest").as_deref(), Some("document"));

        let h_down = build_fetch_metadata_headers(
            &dst_http,
            "GET",
            Some("https://app.example.com/secure"),
            "image",
            &[],
            &empty,
        );
        assert_eq!(find(&h_down, "referer"), None);
        assert_eq!(find(&h_down, "sec-fetch-site").as_deref(), Some("cross-site"));
        assert_eq!(find(&h_down, "sec-fetch-mode").as_deref(), Some("no-cors"));
        assert_eq!(find(&h_down, "sec-fetch-dest").as_deref(), Some("image"));

        let h_xhr = build_fetch_metadata_headers(
            &dst_https,
            "GET",
            Some("https://other.org/index.html#x"),
            "xmlhttprequest",
            &[],
            &empty,
        );
        assert_eq!(find(&h_xhr, "origin").as_deref(), Some("https://other.org"));
        assert_eq!(find(&h_xhr, "sec-fetch-site").as_deref(), Some("cross-site"));
        assert_eq!(find(&h_xhr, "sec-fetch-mode").as_deref(), Some("cors"));
        assert_eq!(find(&h_xhr, "sec-fetch-dest").as_deref(), Some("empty"));

        let h_post = build_fetch_metadata_headers(
            &dst_sub,
            "POST",
            Some("https://app.example.com/form"),
            "script",
            &[],
            &empty,
        );
        assert_eq!(find(&h_post, "origin").as_deref(), Some("https://app.example.com"));
        assert_eq!(find(&h_post, "sec-fetch-site").as_deref(), Some("same-site"));
        assert_eq!(find(&h_post, "sec-fetch-dest").as_deref(), Some("script"));

        let h_none = build_fetch_metadata_headers(&dst_https, "GET", None, "font", &[], &empty);
        assert_eq!(find(&h_none, "referer"), None);
        assert_eq!(find(&h_none, "origin"), None);
        assert_eq!(find(&h_none, "sec-fetch-site").as_deref(), Some("none"));
        assert_eq!(find(&h_none, "sec-fetch-mode").as_deref(), Some("cors"));
        assert_eq!(find(&h_none, "sec-fetch-dest").as_deref(), Some("font"));

        let mut removed = HashSet::new();
        removed.insert("referer".to_string());
        let caller = vec![("Sec-Fetch-Site".to_string(), "custom".to_string())];
        let h_skip = build_fetch_metadata_headers(
            &dst_https,
            "GET",
            Some("https://app.example.com/a"),
            "stylesheet",
            &caller,
            &removed,
        );
        assert_eq!(find(&h_skip, "referer"), None);
        assert_eq!(find(&h_skip, "sec-fetch-site"), None);
        assert_eq!(find(&h_skip, "sec-fetch-dest").as_deref(), Some("style"));
    }

    #[test]
    fn cookie_jar_on_change_and_ext_remove_path_scoping() {
        let jar = CookieJar::new(None);
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let events_c = Arc::clone(&events);
        let jar_c = Arc::clone(&jar);
        jar.set_on_change(Arc::new(move |ev| {
            let _ = jar_c.ext_get("https://example.com/", "sid");
            events_c.lock().unwrap().push(ev);
        }));

        let root_url = ParsedUrl::parse("https://example.com/").unwrap();
        let admin_url = ParsedUrl::parse("https://example.com/admin/panel").unwrap();
        jar.ingest_set_cookie(&root_url, "sid=root; Path=/");
        jar.ingest_set_cookie(&admin_url, "sid=admin; Path=/admin");
        jar.set_from_document("https://example.com/", "sid=root2; Path=/");
        jar.ext_set(&json!({
            "url": "https://example.com/",
            "name": "extk",
            "value": "1",
            "path": "/"
        }));

        let removed = jar.ext_remove("https://example.com/", "sid").expect("removed root sid");
        assert_eq!(removed["name"], "sid");
        assert_eq!(removed["value"], "root2");
        assert_eq!(removed["path"], "/");
        assert_eq!(removed["storeId"], "0");
        assert_eq!(jar.ext_get("https://example.com/admin/panel", "sid").unwrap()["value"], "admin");
        assert!(jar.ext_get("https://example.com/", "sid").is_none());

        jar.clear();
        assert!(jar.ext_get_all(None, None, None).is_empty());

        let log = events.lock().unwrap();
        assert!(log.iter().any(|e| e["removed"] == false && e["cause"] == "explicit" && e["cookie"]["storeId"] == "0"));
        assert!(log.iter().any(|e| e["removed"] == true && e["cause"] == "overwrite" && e["cookie"]["value"] == "root"));
        assert!(log.iter().any(|e| e["removed"] == true && e["cause"] == "explicit" && e["cookie"]["value"] == "root2"));
        assert!(log.iter().any(|e| e["removed"] == true && e["cause"] == "explicit" && e["cookie"]["value"] == "admin"));
    }

    #[test]
    fn dnr_append_set_cookie_adds_separate_headers() {
        let mut hdrs = vec![
            ("set-cookie".to_string(), "a=1; Path=/".to_string()),
            ("vary".to_string(), "Accept-Encoding".to_string()),
        ];
        let ops = vec![
            DnrHeaderOp { header: "Set-Cookie".into(), operation: "append".into(), value: Some("b=2; Path=/".into()) },
            DnrHeaderOp { header: "set-cookie".into(), operation: "append".into(), value: Some("c=3; Path=/".into()) },
            DnrHeaderOp { header: "Vary".into(), operation: "append".into(), value: Some("Origin".into()) },
        ];
        apply_header_ops(&mut hdrs, &ops);
        let cookies: Vec<&str> = hdrs
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(cookies, vec!["a=1; Path=/", "b=2; Path=/", "c=3; Path=/"]);
        assert_eq!(header_value(&hdrs, "vary").as_deref(), Some("Accept-Encoding, Origin"));
    }

    #[test]
    fn is_likely_download_response_cases() {
        assert!(!is_likely_download_response(404, "application/octet-stream", "attachment; filename=a.zip", "https://ex.com/a.zip"));
        assert!(!is_likely_download_response(302, "application/octet-stream", "attachment", "https://ex.com/a.zip"));
        assert!(is_likely_download_response(200, "text/plain", "Attachment; filename=\"note.txt\"", "https://ex.com/note.txt"));
        assert!(is_likely_download_response(200, "application/octet-stream", "", "https://ex.com/dl"));
        assert!(is_likely_download_response(200, "application/zip; charset=binary", "", "https://ex.com/dl"));
        assert!(is_likely_download_response(200, "", "", "https://ex.com/release/app.zip?v=1#top"));
        assert!(!is_likely_download_response(200, "", "", "https://ex.com/home"));
        assert!(!is_likely_download_response(200, "image/png", "", "https://ex.com/pic.png"));
        assert!(!is_likely_download_response(200, "video/mp4", "", "https://ex.com/clip.mp4"));
        assert!(!is_likely_download_response(200, "audio/mpeg", "", "https://ex.com/song.mp3"));
        assert!(!is_likely_download_response(200, "text/plain; charset=utf-8", "", "https://ex.com/readme.txt"));
        assert!(!is_likely_download_response(200, "application/ld+json", "", "https://ex.com/data"));
        assert!(!is_likely_download_response(200, "image/svg+xml", "", "https://ex.com/icon.svg"));
        assert!(!is_likely_download_response(200, "text/html", "inline; filename=\"email-attachment.html\"", "https://ex.com/mail"));
        assert!(!is_likely_download_response(204, "application/octet-stream", "attachment; filename=a.zip", "https://ex.com/a.zip"));
        assert!(!is_likely_download_response(205, "application/octet-stream", "attachment; filename=a.zip", "https://ex.com/a.zip"));
    }

    #[test]
    fn http_response_text_bom_and_non_utf8_decoding() {
        let mut resp = make_resp("https://example.com/", 200, vec![], &[0xEF, 0xBB, 0xBF, b'H', b'i']);
        assert_eq!(resp.text(), "Hi");

        resp.body = vec![0xFF, 0xFE, b'O', 0x00, b'K', 0x00, 0xE9, 0x00];
        assert_eq!(resp.text(), "OKé");

        resp.body = vec![0xFE, 0xFF, 0x00, b'O', 0x00, b'K', 0x00, 0xE9];
        assert_eq!(resp.text(), "OKé");

        resp.content_type = "text/html; charset=windows-1252".into();
        resp.body = b"caf\xe9 \x80".to_vec();
        assert_eq!(resp.text(), "café €");

        resp.content_type = "text/html".into();
        let mut sjis_html = b"<html><head><meta charset=\"shift_jis\"></head><body>".to_vec();
        sjis_html.extend_from_slice(&[0x93, 0xFA, 0x96, 0x7B, 0x8C, 0xEA]);
        sjis_html.extend_from_slice(b"</body></html>");
        resp.body = sjis_html;
        assert!(resp.text().contains("日本語"));

        let mut sjis_equiv = b"<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=Shift_JIS\"></head><body>".to_vec();
        sjis_equiv.extend_from_slice(&[0x93, 0xFA, 0x96, 0x7B, 0x8C, 0xEA]);
        sjis_equiv.extend_from_slice(b"</body></html>");
        resp.body = sjis_equiv;
        assert!(resp.text().contains("日本語"));
    }

    #[test]
    fn http_cache_vary_expires_and_cache_modes() {
        let now = Instant::now();
        let mut cache = HttpCache::new(8192);

        let url_v = "https://example.com/api";
        let resp_v = make_resp(
            url_v,
            200,
            vec![("cache-control", "max-age=60"), ("etag", "\"e1\""), ("vary", "Origin, Cookie")],
            b"user-a",
        );
        let req_a = vec![
            ("Origin".into(), "https://app.example".into()),
            ("Cookie".into(), "sid=aaa".into()),
        ];
        let req_b = vec![
            ("Origin".into(), "https://app.example".into()),
            ("Cookie".into(), "sid=bbb".into()),
        ];
        cache.store_with_req(url_v, &req_a, &resp_v, CacheMode::Default, now);
        assert!(matches!(
            cache.lookup_with_mode(url_v, &req_a, CacheMode::Default, now + Duration::from_secs(5)),
            CacheLookup::Fresh(ref r) if r.body == b"user-a"
        ));
        assert!(matches!(
            cache.lookup_with_mode(url_v, &req_b, CacheMode::Default, now + Duration::from_secs(5)),
            CacheLookup::Miss
        ));

        assert!(matches!(
            cache.lookup_with_mode(url_v, &req_a, CacheMode::Revalidate, now + Duration::from_secs(5)),
            CacheLookup::Stale { etag: Some(ref t), .. } if t == "\"e1\""
        ));
        assert!(matches!(
            cache.lookup_with_mode(url_v, &req_a, CacheMode::Bypass, now + Duration::from_secs(5)),
            CacheLookup::Miss
        ));

        let url_star = "https://example.com/vary-star";
        let resp_star = make_resp(
            url_star,
            200,
            vec![("cache-control", "max-age=60"), ("vary", "*")],
            b"secret",
        );
        cache.store_with_req(url_star, &[], &resp_star, CacheMode::Default, now);
        assert!(matches!(
            cache.lookup_with_mode(url_star, &[], CacheMode::Default, now),
            CacheLookup::Miss
        ));

        let url_bypass = "https://example.com/bypass-store";
        let resp_bypass = make_resp(url_bypass, 200, vec![("cache-control", "max-age=60")], b"data");
        cache.store_with_req(url_bypass, &[], &resp_bypass, CacheMode::Bypass, now);
        assert!(matches!(
            cache.lookup_with_mode(url_bypass, &[], CacheMode::Default, now),
            CacheLookup::Miss
        ));

        let url_exp = "https://example.com/expires";
        let resp_exp = make_resp(
            url_exp,
            200,
            vec![("expires", "Wed, 21 Oct 2099 07:28:00 GMT")],
            b"future",
        );
        cache.store_with_req(url_exp, &[], &resp_exp, CacheMode::Default, now);
        assert!(matches!(
            cache.lookup_with_mode(url_exp, &[], CacheMode::Default, now + Duration::from_secs(10)),
            CacheLookup::Fresh(ref r) if r.body == b"future"
        ));

        let url_past = "https://example.com/expired";
        let resp_past = make_resp(
            url_past,
            200,
            vec![("expires", "Thu, 01 Jan 1970 00:00:00 GMT")],
            b"old",
        );
        cache.store_with_req(url_past, &[], &resp_past, CacheMode::Default, now);
        assert!(matches!(
            cache.lookup_with_mode(url_past, &[], CacheMode::Default, now),
            CacheLookup::Miss
        ));
    }

    #[test]
    fn redirect_transition_rfc9110_and_header_stripping() {
        let from = ParsedUrl::parse("https://a.example/start#sec1").unwrap();
        let mut to_cross = ParsedUrl::parse("https://b.example/next").unwrap();
        let mut method = "POST".to_string();
        let mut body = Some(b"payload".to_vec());
        let mut headers = vec![
            ("Authorization".into(), "Bearer tok".into()),
            ("Cookie".into(), "sid=1".into()),
            ("Content-Type".into(), "application/json".into()),
            ("Content-Length".into(), "7".into()),
            ("Content-Encoding".into(), "gzip".into()),
            ("Content-Language".into(), "en".into()),
            ("X-Keep".into(), "yes".into()),
        ];

        apply_http_redirect_transition(302, &from, &mut to_cross, &mut method, &mut body, &mut headers);
        assert_eq!(method, "GET");
        assert!(body.is_none());
        assert_eq!(to_cross.fragment.as_deref(), Some("sec1"));
        assert_eq!(to_cross.raw, "https://b.example/next#sec1");
        assert_eq!(headers, vec![("X-Keep".into(), "yes".into())]);

        let mut to_same = ParsedUrl::parse("https://a.example/put-target#override").unwrap();
        let mut put_method = "PUT".to_string();
        let mut put_body = Some(b"data".to_vec());
        let mut put_headers = vec![
            ("Authorization".into(), "Bearer tok".into()),
            ("Content-Type".into(), "text/plain".into()),
        ];
        apply_http_redirect_transition(301, &from, &mut to_same, &mut put_method, &mut put_body, &mut put_headers);
        assert_eq!(put_method, "PUT");
        assert_eq!(put_body.as_deref(), Some(b"data".as_slice()));
        assert_eq!(to_same.fragment.as_deref(), Some("override"));
        assert_eq!(to_same.raw, "https://a.example/put-target#override");
        assert_eq!(put_headers.len(), 2);

        let mut to_303 = ParsedUrl::parse("https://a.example/after").unwrap();
        apply_http_redirect_transition(303, &from, &mut to_303, &mut put_method, &mut put_body, &mut put_headers);
        assert_eq!(put_method, "GET");
        assert!(put_body.is_none());
        assert_eq!(put_headers, vec![("Authorization".into(), "Bearer tok".into())]);

        let mut to_307 = ParsedUrl::parse("https://a.example/keep").unwrap();
        let mut post_method = "POST".to_string();
        let mut post_body = Some(b"abc".to_vec());
        let mut post_headers = vec![("Content-Type".into(), "text/plain".into())];
        apply_http_redirect_transition(307, &from, &mut to_307, &mut post_method, &mut post_body, &mut post_headers);
        assert_eq!(post_method, "POST");
        assert_eq!(post_body.as_deref(), Some(b"abc".as_slice()));
        assert_eq!(post_headers.len(), 1);
    }

    static WR_HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn caller_ext_id_and_web_request_blocking_hook_with_tab_id() {
        let _lock = WR_HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct ResetHooks;
        impl Drop for ResetHooks {
            fn drop(&mut self) {
                set_web_request_blocking_hook(None);
                set_web_request_sink(None);
            }
        }
        let _guard = ResetHooks;

        let dir = std::env::temp_dir().join(format!("madify-net-ext-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ext_dir = dir.join("ext_self");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"SelfTest","version":"1.0"}"#,
        )
        .unwrap();
        std::fs::write(ext_dir.join("secret.txt"), b"top-secret").unwrap();

        let jar = CookieJar::new(None);
        let rt = ExtRuntime::new(dir.clone(), "en", Arc::clone(&jar));
        rt.reload_one("ext_self", &ext_dir, true).unwrap();

        let mut ext_req = HttpRequest::get("chrome-extension://ext_self/secret.txt");
        assert_eq!(
            fetch(&ext_req, &jar, Some(&rt), false, Some("https://site.example/"), "xmlhttprequest", &|| {})
                .unwrap_err()
                .code,
            403
        );
        ext_req.caller_ext_id = Some("ext_self".into());
        let ok_resp = fetch(&ext_req, &jar, Some(&rt), false, Some("https://site.example/"), "xmlhttprequest", &|| {})
            .unwrap();
        assert_eq!(ok_resp.body, b"top-secret");

        rt.add_web_request_listener_id("ext_self", "onBeforeRequest", vec!["<all_urls>".into()], vec![], None, true);
        rt.add_web_request_listener_id("ext_self", "onBeforeSendHeaders", vec!["<all_urls>".into()], vec![], None, true);
        rt.add_web_request_listener_id("ext_self", "onBeforeRedirect", vec!["<all_urls>".into()], vec![], None, false);
        rt.add_web_request_listener_id("ext_self", "onErrorOccurred", vec!["<all_urls>".into()], vec![], None, false);

        let seen_events = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let seen_c = Arc::clone(&seen_events);
        set_web_request_sink(Some(Arc::new(move |ev, details| {
            seen_c.lock().unwrap().push((ev.to_string(), details));
        })));

        let seen_send_hdrs = Arc::new(Mutex::new(Vec::<String>::new()));
        let send_hdrs_c = Arc::clone(&seen_send_hdrs);
        set_web_request_blocking_hook(Some(Arc::new(move |ev, details| {
            if ev == "onBeforeRequest" && details["url"].as_str() == Some("https://blocked.example/x") {
                return Some(json!({ "cancel": true }));
            }
            if ev == "onBeforeRequest" && details["url"].as_str() == Some("https://redir.example/x") {
                return Some(json!({ "redirectUrl": "data:text/plain,intercepted" }));
            }
            if ev == "onBeforeSendHeaders" && details["url"].as_str() == Some("https://pass.example/x") {
                if let Some(arr) = details["requestHeaders"].as_array() {
                    let mut names = send_hdrs_c.lock().unwrap();
                    for h in arr {
                        if let Some(n) = h["name"].as_str() {
                            names.push(n.to_ascii_lowercase());
                        }
                    }
                }
                return Some(json!({ "cancel": true }));
            }
            None
        })));

        let mut cancel_req = HttpRequest::get("https://blocked.example/x");
        cancel_req.tab_id = Some(42);
        let err = fetch(&cancel_req, &jar, Some(&rt), false, None, "xmlhttprequest", &|| {}).unwrap_err();
        assert_eq!(err.code, ERR_BLOCKED);

        let mut redir_req = HttpRequest::get("https://redir.example/x");
        redir_req.tab_id = Some(77);
        let redir_resp = fetch(&redir_req, &jar, Some(&rt), false, None, "xmlhttprequest", &|| {}).unwrap();
        assert_eq!(redir_resp.text(), "intercepted");
        assert!(redir_resp.redirected);

        let mut cont_req = HttpRequest::get("https://pass.example/x");
        cont_req.tab_id = Some(88);
        let cont_err = fetch(&cont_req, &jar, Some(&rt), false, None, "xmlhttprequest", &|| {}).unwrap_err();
        assert_eq!(cont_err.code, ERR_BLOCKED);

        let events = seen_events.lock().unwrap();
        assert!(!events.iter().any(|(ev, d)| ev == "onBeforeRequest" && d["tabId"] == 42));
        assert!(events.iter().any(|(ev, d)| ev == "onErrorOccurred" && d["tabId"] == 42 && d["frameId"] == 0));
        assert!(!events.iter().any(|(ev, d)| ev == "onBeforeRequest" && d["tabId"] == 77));
        assert!(events.iter().any(|(ev, d)| ev == "onBeforeRedirect" && d["tabId"] == 77 && d["frameId"] == 0));
        assert!(events.iter().any(|(ev, d)| ev == "onBeforeRequest" && d["tabId"] == 88 && d["frameId"] == 0));

        let hdr_names = seen_send_hdrs.lock().unwrap();
        for expected in ["accept", "accept-language", "sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform"] {
            assert!(hdr_names.iter().any(|n| n == expected), "missing default header {expected}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_content_range_and_resume_plan_cases() {
        assert_eq!(parse_content_range("bytes 100-199/500"), Some((100, 199, Some(500))));
        assert_eq!(parse_content_range("BYTES 0-99/*"), Some((0, 99, None)));
        assert_eq!(parse_content_range("bytes 0-0/1"), Some((0, 0, Some(1))));
        assert_eq!(parse_content_range("bytes */500"), None);
        assert_eq!(parse_content_range("bytes 200-100/500"), None);
        assert_eq!(parse_content_range("bytes 0-500/500"), None);
        assert_eq!(parse_content_range("items 0-9/10"), None);
        assert_eq!(parse_content_range(""), None);

        assert_eq!(plan_206_resume(100, Some((100, 199, Some(500)))), Resume206Plan::AppendAt(100));
        assert_eq!(plan_206_resume(100, Some((0, 499, Some(500)))), Resume206Plan::RestartFromZero);
        assert_eq!(plan_206_resume(100, Some((50, 199, Some(500)))), Resume206Plan::RetryWithoutRange);
        assert_eq!(plan_206_resume(100, None), Resume206Plan::RetryWithoutRange);
        assert_eq!(plan_206_resume(0, Some((0, 99, Some(100)))), Resume206Plan::RestartFromZero);
    }

    #[test]
    fn cookie_jar_ext_get_all_ext_and_security_filters() {
        let jar = CookieJar::new(None);
        let https_url = ParsedUrl::parse("https://app.example.com/admin/index").unwrap();
        jar.ingest_set_cookie(&https_url, "sec_tok=s1; Path=/admin; Secure; Max-Age=3600");
        jar.ingest_set_cookie(&https_url, "pub_sess=p1; Domain=example.com; Path=/");

        assert!(jar.ext_get("http://app.example.com/admin/index", "sec_tok").is_none());
        let sec_https = jar.ext_get("https://app.example.com/admin/index", "sec_tok").expect("https sees secure cookie");
        assert_eq!(sec_https["domain"], "app.example.com");
        assert_eq!(sec_https["hostOnly"], true);

        let dom_cookie = jar.ext_get("http://app.example.com/", "pub_sess").expect("domain cookie visible");
        assert_eq!(dom_cookie["domain"], ".example.com");
        assert_eq!(dom_cookie["hostOnly"], false);

        assert!(jar.ext_remove("http://app.example.com/admin/index", "sec_tok").is_none());
        assert!(jar.ext_get("https://app.example.com/admin/index", "sec_tok").is_some());

        assert!(jar.ext_get_all_ext(Some(":::not-a-url"), None, None, None, None, None, None).is_empty());
        assert!(jar.ext_get_all_ext(None, None, None, None, None, None, Some("1")).is_empty());
        assert_eq!(jar.ext_get_all_ext(None, None, None, None, None, None, Some("0")).len(), 2);

        let over_http = jar.ext_get_all_ext(Some("http://app.example.com/admin/index"), None, None, None, None, None, None);
        assert_eq!(over_http.len(), 1);
        assert_eq!(over_http[0]["name"], "pub_sess");

        let by_path = jar.ext_get_all_ext(None, None, None, Some("/admin"), None, None, None);
        assert_eq!(by_path.len(), 1);
        assert_eq!(by_path[0]["name"], "sec_tok");

        let only_secure = jar.ext_get_all_ext(None, None, None, None, Some(true), None, None);
        assert_eq!(only_secure.len(), 1);
        assert_eq!(only_secure[0]["name"], "sec_tok");

        let only_session = jar.ext_get_all_ext(None, None, None, None, None, Some(true), None);
        assert_eq!(only_session.len(), 1);
        assert_eq!(only_session[0]["name"], "pub_sess");

        let only_persistent = jar.ext_get_all_ext(None, None, None, None, None, Some(false), None);
        assert_eq!(only_persistent.len(), 1);
        assert_eq!(only_persistent[0]["name"], "sec_tok");

        assert!(jar.ext_remove("https://app.example.com/admin/index", "sec_tok").is_some());
        assert!(jar.ext_get("https://app.example.com/admin/index", "sec_tok").is_none());
    }

    #[test]
    fn set_cookie_deferred_after_blocking_on_headers_received() {
        let _lock = WR_HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct ResetHooks;
        impl Drop for ResetHooks {
            fn drop(&mut self) {
                set_web_request_blocking_hook(None);
                set_web_request_sink(None);
            }
        }
        let _guard = ResetHooks;

        let dir = std::env::temp_dir().join(format!("madify-net-sc-defer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ext_dir = dir.join("ext_sc");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"ScDefer","version":"1.0"}"#,
        )
        .unwrap();

        let jar = CookieJar::new(None);
        let rt = ExtRuntime::new(dir.clone(), "en", Arc::clone(&jar));
        rt.reload_one("ext_sc", &ext_dir, true).unwrap();
        rt.add_web_request_listener_id("ext_sc", "onHeadersReceived", vec!["<all_urls>".into()], vec![], None, true);

        let url = "https://cookies.example/login";
        let parsed = ParsedUrl::parse(url).unwrap();

        set_web_request_blocking_hook(Some(Arc::new(|ev, details| {
            if ev == "onHeadersReceived" && details["url"].as_str() == Some("https://cookies.example/cancel") {
                return Some(json!({ "cancel": true }));
            }
            if ev == "onHeadersReceived" && details["url"].as_str() == Some("https://cookies.example/strip") {
                return Some(json!({
                    "responseHeaders": [
                        { "name": "content-type", "value": "text/plain" },
                        { "name": "set-cookie", "value": "kept=ok; Path=/" }
                    ]
                }));
            }
            None
        })));

        let mut resp_cancel = make_resp(
            "https://cookies.example/cancel",
            200,
            vec![("set-cookie", "blocked_sid=secret; Path=/")],
            b"ok",
        );
        let parsed_cancel = ParsedUrl::parse("https://cookies.example/cancel").unwrap();
        let out_cancel = process_response_headers_and_cookies(
            &mut resp_cancel,
            &[],
            Some(&rt),
            Some(1),
            "r1",
            "https://cookies.example/cancel",
            "GET",
            "main_frame",
            &parsed_cancel,
            &jar,
            true,
            true,
        );
        assert!(matches!(out_cancel, HeadersReceivedOutcome::Cancel));
        assert!(jar.ext_get("https://cookies.example/", "blocked_sid").is_none());

        let mut resp_strip = make_resp(
            "https://cookies.example/strip",
            200,
            vec![("set-cookie", "stripped_sid=nope; Path=/"), ("content-type", "text/plain")],
            b"ok",
        );
        let parsed_strip = ParsedUrl::parse("https://cookies.example/strip").unwrap();
        let out_strip = process_response_headers_and_cookies(
            &mut resp_strip,
            &[],
            Some(&rt),
            Some(1),
            "r2",
            "https://cookies.example/strip",
            "GET",
            "main_frame",
            &parsed_strip,
            &jar,
            true,
            true,
        );
        assert!(matches!(out_strip, HeadersReceivedOutcome::Continue));
        assert!(jar.ext_get("https://cookies.example/", "stripped_sid").is_none());
        assert_eq!(jar.ext_get("https://cookies.example/", "kept").unwrap()["value"], "ok");

        let mut resp_redir = make_resp(
            url,
            302,
            vec![("location", "https://cookies.example/home"), ("set-cookie", "redir_sid=yes; Path=/")],
            b"",
        );
        let out_redir = process_response_headers_and_cookies(
            &mut resp_redir,
            &[],
            Some(&rt),
            Some(1),
            "r3",
            url,
            "GET",
            "main_frame",
            &parsed,
            &jar,
            true,
            true,
        );
        assert!(matches!(out_redir, HeadersReceivedOutcome::Continue));
        assert_eq!(jar.ext_get("https://cookies.example/", "redir_sid").unwrap()["value"], "yes");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_cache_revalidate_304_merges_headers_vary_and_no_store() {
        let now = Instant::now();
        let mut cache = HttpCache::new(4096);
        let url = "https://example.com/resource";
        let mut resp = make_resp(
            url,
            200,
            vec![
                ("cache-control", "max-age=10"),
                ("etag", "\"v1\""),
                ("content-type", "text/html"),
                ("content-disposition", "inline"),
                ("x-keep", "orig"),
                ("x-update", "old"),
                ("vary", "accept-encoding"),
            ],
            b"cached-body-200",
        );
        resp.content_type = "text/html".into();
        resp.content_disposition = "inline".into();
        let init_req = vec![("accept-encoding".into(), "gzip".into())];
        cache.store_with_req(url, &init_req, &resp, CacheMode::Default, now);
        assert_eq!(cache.total_bytes, b"cached-body-200".len());

        let reval_req = vec![("Accept-Language".into(), "vi-VN".into())];
        let headers_304 = vec![
            ("Cache-Control".into(), "max-age=120".into()),
            ("Content-Type".into(), "text/plain; charset=utf-8".into()),
            ("Content-Disposition".into(), "attachment; filename=\"doc.txt\"".into()),
            ("X-Update".into(), "new".into()),
            ("X-Added".into(), "fresh".into()),
            ("Set-Cookie".into(), "sid=ephemeral".into()),
            ("Vary".into(), "Accept-Language".into()),
        ];
        let merged = cache
            .revalidate_304(url, &reval_req, &headers_304, now + Duration::from_secs(15))
            .expect("304 should return merged 200 response");
        assert_eq!(merged.status, 200);
        assert_eq!(merged.body, b"cached-body-200");
        assert_eq!(merged.content_type, "text/plain; charset=utf-8");
        assert_eq!(merged.content_disposition, "attachment; filename=\"doc.txt\"");
        assert_eq!(header_value(&merged.headers, "x-keep").as_deref(), Some("orig"));
        assert_eq!(header_value(&merged.headers, "x-update").as_deref(), Some("new"));
        assert_eq!(merged.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("x-update")).count(), 1);
        assert_eq!(header_value(&merged.headers, "x-added").as_deref(), Some("fresh"));
        assert!(merged.headers.iter().all(|(k, _)| !k.eq_ignore_ascii_case("set-cookie")));

        assert!(matches!(
            cache.lookup_with_mode(url, &reval_req, CacheMode::Default, now + Duration::from_secs(20)),
            CacheLookup::Fresh(r) if r.body == b"cached-body-200" && r.content_type == "text/plain; charset=utf-8"
        ));
        assert!(matches!(
            cache.lookup_with_mode(
                url,
                &[("Accept-Language".into(), "en-US".into())],
                CacheMode::Default,
                now + Duration::from_secs(20),
            ),
            CacheLookup::Miss
        ));

        let evicted = cache
            .revalidate_304(
                url,
                &reval_req,
                &[
                    ("Cache-Control".into(), "no-store".into()),
                    ("X-Evicted".into(), "yes".into()),
                ],
                now + Duration::from_secs(25),
            )
            .expect("304 no-store must still return 200 body");
        assert_eq!(evicted.status, 200);
        assert_eq!(evicted.body, b"cached-body-200");
        assert_eq!(header_value(&evicted.headers, "x-evicted").as_deref(), Some("yes"));
        assert_eq!(cache.total_bytes, 0);
        assert!(matches!(
            cache.lookup_with_mode(url, &reval_req, CacheMode::Default, now + Duration::from_secs(25)),
            CacheLookup::Miss
        ));

        cache.store_with_req(url, &init_req, &resp, CacheMode::Default, now);
        assert_eq!(cache.total_bytes, b"cached-body-200".len());
        let vary_star = cache
            .revalidate_304(url, &init_req, &[("Vary".into(), "*".into())], now + Duration::from_secs(15))
            .expect("304 Vary:* must still return 200 body");
        assert_eq!(vary_star.status, 200);
        assert_eq!(vary_star.body, b"cached-body-200");
        assert_eq!(cache.total_bytes, 0);
        assert!(matches!(
            cache.lookup_with_mode(url, &init_req, CacheMode::Default, now + Duration::from_secs(15)),
            CacheLookup::Miss
        ));
    }

    #[test]
    fn web_request_body_payload_form_data_and_raw_bytes() {
        let form_hdrs = vec![(
            "Content-Type".into(),
            "application/x-www-form-urlencoded; charset=UTF-8".into(),
        )];
        let form_val = build_web_request_body(&form_hdrs, b"a=1&b=hello+world&a=2%2F3&flag");
        assert_eq!(form_val["formData"]["a"], json!(["1", "2/3"]));
        assert_eq!(form_val["formData"]["b"], json!(["hello world"]));
        assert_eq!(form_val["formData"]["flag"], json!([""]));

        let json_hdrs = vec![("content-type".into(), "application/json".into())];
        let raw_val = build_web_request_body(&json_hdrs, b"{\"k\":1}");
        assert_eq!(raw_val["raw"][0]["bytes"], json!([123, 34, 107, 34, 58, 49, 125]));

        let invalid_utf8 = build_web_request_body(&form_hdrs, &[0xFF, 0xFE, 0x01]);
        assert_eq!(invalid_utf8["raw"][0]["bytes"], json!([255, 254, 1]));

        let huge = vec![0x5Au8; 1024 * 1024 + 128];
        let capped = build_web_request_body(&[], &huge);
        let bytes_arr = capped["raw"][0]["bytes"].as_array().unwrap();
        assert_eq!(bytes_arr.len(), 1024 * 1024);
        assert_eq!(bytes_arr[0], json!(0x5A));
    }

    #[test]
    fn http_cache_clamps_huge_max_age_and_far_future_expires_without_panic() {
        let now = Instant::now();
        let mut cache = HttpCache::new(4096);

        let url_max = "https://example.com/huge-max-age";
        let resp_max = make_resp(
            url_max,
            200,
            vec![("cache-control", "max-age=18446744073709551615"), ("etag", "\"v1\"")],
            b"huge-max-age",
        );
        cache.store_with_req(url_max, &[], &resp_max, CacheMode::Default, now);
        assert!(matches!(
            cache.lookup(url_max, now + Duration::from_secs(60)),
            CacheLookup::Fresh(r) if r.body == b"huge-max-age"
        ));
        assert!(matches!(
            cache.lookup(url_max, now + Duration::from_secs(MAX_CACHE_TTL_SECS + 1)),
            CacheLookup::Stale { .. }
        ));

        let url_exp = "https://example.com/far-future-expires";
        let resp_exp = make_resp(
            url_exp,
            200,
            vec![("expires", "Fri, 31 Dec 9999 23:59:59 GMT")],
            b"far-future",
        );
        cache.store_with_req(url_exp, &[], &resp_exp, CacheMode::Default, now);
        assert!(matches!(
            cache.lookup(url_exp, now + Duration::from_secs(60)),
            CacheLookup::Fresh(r) if r.body == b"far-future"
        ));
        assert!(matches!(
            cache.lookup(url_exp, now + Duration::from_secs(MAX_CACHE_TTL_SECS + 1)),
            CacheLookup::Miss
        ));

        let reval_max = cache.revalidate_304(
            url_max,
            &[],
            &[("cache-control".into(), "max-age=18446744073709551615".into())],
            now,
        );
        assert!(reval_max.is_some());
        assert!(matches!(
            cache.lookup(url_max, now + Duration::from_secs(MAX_CACHE_TTL_SECS + 1)),
            CacheLookup::Stale { .. }
        ));

        let reval_exp = cache.revalidate_304(
            url_max,
            &[],
            &[("expires".into(), "Fri, 31 Dec 9999 23:59:59 GMT".into())],
            now,
        );
        assert!(reval_exp.is_some());
        assert!(matches!(
            cache.lookup(url_max, now + Duration::from_secs(MAX_CACHE_TTL_SECS + 1)),
            CacheLookup::Stale { .. }
        ));

        assert_eq!(parse_http_date("Thu, 01 Jan 9223372036854775807 00:00:00 GMT"), None);
        assert_eq!(parse_http_date("Thu, 01 Jan 10000 00:00:00 GMT"), None);
        assert_eq!(parse_http_date("Wed, 31 Dec 1969 23:59:59 GMT"), None);
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert!(parse_http_date("Fri, 31 Dec 9999 23:59:59 GMT").is_some());
    }

    #[test]
    fn phase4a_net_sqlite_cookie_persistence_and_partitioned_http_cache() {
        let dir = std::env::temp_dir().join(format!("madify-phase4a-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let legacy_json = dir.join("cookies.json");
        let sqlite_cookies = dir.join("cookies.sqlite");
        let legacy_cookies = vec![
            StoredCookie {
                domain: "example.com".into(),
                path: "/".into(),
                name: "legacy_tok".into(),
                value: "migrated_val".into(),
                secure: true,
                http_only: true,
                same_site: Some("lax".into()),
                host_only: true,
                expires_epoch: Some(4_102_444_800),
            },
            StoredCookie {
                domain: "example.com".into(),
                path: "/".into(),
                name: "expired_tok".into(),
                value: "stale".into(),
                secure: false,
                http_only: false,
                same_site: None,
                host_only: true,
                expires_epoch: Some(100),
            },
        ];
        std::fs::write(&legacy_json, serde_json::to_vec(&legacy_cookies).unwrap()).unwrap();

        let url = ParsedUrl::parse("https://example.com/account").unwrap();
        let jar1 = CookieJar::new(Some(legacy_json.clone()));
        assert!(sqlite_cookies.exists(), "cookies.sqlite should be created in WAL mode");
        assert!(!legacy_json.exists(), "one-time migration should retire legacy cookies.json");
        let h1 = jar1.header_for(&url);
        assert!(h1.contains("legacy_tok=migrated_val"));
        assert!(!h1.contains("expired_tok="));

        jar1.ingest_set_cookie(&url, "session_only=ephemeral; Path=/");
        jar1.ingest_set_cookie(
            &url,
            "durable=keep_me; Expires=Wed, 21 Oct 2099 07:28:00 GMT; Path=/; Secure; HttpOnly",
        );
        drop(jar1);

        let jar2 = CookieJar::new(Some(legacy_json.clone()));
        let h2 = jar2.header_for(&url);
        assert!(h2.contains("legacy_tok=migrated_val"));
        assert!(h2.contains("durable=keep_me"));
        assert!(!h2.contains("session_only="));
        jar2.clear();
        drop(jar2);

        let jar3 = CookieJar::new(Some(legacy_json.clone()));
        assert!(jar3.header_for(&url).is_empty());
        drop(jar3);

        let cache_db_path = dir.join("partitioned_cache.sqlite");
        let db1 = PartitionedHttpCacheDb::open(&cache_db_path, 1024 * 1024).unwrap();
        let mut cache1 = HttpCache::with_disk(128, db1);
        let now = Instant::now();
        let shared_url = "https://cdn.example/shared.js";
        let resp_a = make_resp(
            shared_url,
            200,
            vec![("cache-control", "max-age=120"), ("content-type", "application/javascript")],
            b"site-a-payload",
        );
        let resp_b = make_resp(
            shared_url,
            200,
            vec![("cache-control", "max-age=120"), ("content-type", "application/javascript")],
            b"site-b-payload",
        );

        cache1.store_partitioned(
            "https://site-a.example",
            shared_url,
            &[],
            &resp_a,
            CacheMode::Default,
            now,
        );
        cache1.store_partitioned(
            "https://site-b.example",
            shared_url,
            &[],
            &resp_b,
            CacheMode::Default,
            now,
        );

        assert!(matches!(
            cache1.lookup_partitioned("https://site-a.example", shared_url, &[], CacheMode::Default, now),
            CacheLookup::Fresh(r) if r.body == b"site-a-payload"
        ));
        assert!(matches!(
            cache1.lookup_partitioned("https://site-b.example", shared_url, &[], CacheMode::Default, now),
            CacheLookup::Fresh(r) if r.body == b"site-b-payload"
        ));
        assert!(matches!(
            cache1.lookup_partitioned("https://site-c.example", shared_url, &[], CacheMode::Default, now),
            CacheLookup::Miss
        ));
        drop(cache1);

        let db2 = PartitionedHttpCacheDb::open(&cache_db_path, 1024 * 1024).unwrap();
        let mut cache2 = HttpCache::with_disk(128, db2);
        assert!(matches!(
            cache2.lookup_partitioned("https://site-a.example", shared_url, &[], CacheMode::Default, now),
            CacheLookup::Fresh(r) if r.body == b"site-a-payload"
        ));
        assert!(matches!(
            cache2.lookup_partitioned("https://site-b.example", shared_url, &[], CacheMode::Default, now),
            CacheLookup::Fresh(r) if r.body == b"site-b-payload"
        ));
        cache2.clear();
        assert!(matches!(
            cache2.lookup_partitioned("https://site-a.example", shared_url, &[], CacheMode::Default, now),
            CacheLookup::Miss
        ));
        drop(cache2);

        let db3 = PartitionedHttpCacheDb::open(&cache_db_path, 1024 * 1024).unwrap();
        assert_eq!(db3.total_bytes().unwrap(), 0);
        drop(db3);

        let global_dir = dir.join("global");
        struct ResetGlobalCacheDisk;
        impl Drop for ResetGlobalCacheDisk {
            fn drop(&mut self) {
                if let Ok(mut c) = http_cache().lock() {
                    c.disk = None;
                }
            }
        }
        let _guard = ResetGlobalCacheDisk;
        init_persistent_http_cache(&global_dir);
        assert!(global_dir.join("http_cache.sqlite").exists());
        clear_http_cache();
        drop(_guard);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase4a_net_zstd_response_decoding_and_cors_enforcement() {
        use std::net::{Shutdown, TcpListener, TcpStream};
        use std::sync::atomic::AtomicUsize;

        const ZSTD_HELLO_FRAME: &[u8] = &[
            0x28, 0xb5, 0x2f, 0xfd, 0x24, 0x0b, 0x59, 0x00, 0x00, 0x68, 0x65, 0x6c, 0x6c, 0x6f,
            0x20, 0x77, 0x6f, 0x72, 0x6c, 0x64, 0x68, 0x69, 0x1e, 0xb2,
        ];

        assert_eq!(
            strip_unsupported_accept_encoding("gzip, deflate, br, zstd").as_deref(),
            Some("gzip, deflate, zstd")
        );
        let parsed_probe = ParsedUrl::parse("https://example.com/resource").unwrap();
        let jar = CookieJar::new(None);
        let eff_hdrs = build_effective_cache_headers(
            &parsed_probe,
            "GET",
            &[],
            &HashSet::new(),
            &jar,
            false,
            None,
            "other",
        );
        assert_eq!(
            header_value(&eff_hdrs, "accept-encoding").as_deref(),
            Some("gzip, deflate, zstd")
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let stop = Arc::new(AtomicBool::new(false));
        let options_count = Arc::new(AtomicUsize::new(0));
        let put_count = Arc::new(AtomicUsize::new(0));
        let same_origin_hits = Arc::new(AtomicUsize::new(0));
        let seen_zstd_ae = Arc::new(Mutex::new(String::new()));
        let big_stream_payload = vec![0xABu8; 80 * 1024];

        let stop_t = Arc::clone(&stop);
        let options_t = Arc::clone(&options_count);
        let put_t = Arc::clone(&put_count);
        let so_t = Arc::clone(&same_origin_hits);
        let ae_t = Arc::clone(&seen_zstd_ae);
        let big_t = big_stream_payload.clone();

        let server = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_t.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut conn) = stream else { break };
                let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
                let mut req_buf = Vec::new();
                let mut chunk = [0u8; 2048];
                let mut header_end = None;
                while header_end.is_none() {
                    let Ok(n) = conn.read(&mut chunk) else { break };
                    if n == 0 {
                        break;
                    }
                    req_buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                    }
                }
                let Some(hdr_end) = header_end else { continue };
                let head_str = String::from_utf8_lossy(&req_buf[..hdr_end]).into_owned();
                let mut lines = head_str.lines();
                let first = lines.next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let req_method = parts.next().unwrap_or("").to_string();
                let req_path = parts.next().unwrap_or("").to_string();
                let mut req_hdrs: HashMap<String, String> = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        req_hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let content_len = req_hdrs
                    .get("content-length")
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(0);
                while req_buf.len() < hdr_end + content_len {
                    let Ok(n) = conn.read(&mut chunk) else { break };
                    if n == 0 {
                        break;
                    }
                    req_buf.extend_from_slice(&chunk[..n]);
                }

                match (req_method.as_str(), req_path.as_str()) {
                    ("GET", "/zstd") => {
                        if let Some(ae) = req_hdrs.get("accept-encoding") {
                            *ae_t.lock().unwrap() = ae.clone();
                        }
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Encoding: zstd\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            ZSTD_HELLO_FRAME.len()
                        );
                        let _ = conn.write_all(head.as_bytes());
                        let _ = conn.write_all(ZSTD_HELLO_FRAME);
                    }
                    ("GET", "/same-origin-blocked") => {
                        so_t.fetch_add(1, Ordering::SeqCst);
                        let _ = conn.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        );
                    }
                    ("GET", "/nocors") => {
                        let _ = conn.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Private: secret\r\nContent-Length: 11\r\nConnection: close\r\n\r\nopaque-body",
                        );
                    }
                    ("OPTIONS", "/cors-ok") => {
                        options_t.fetch_add(1, Ordering::SeqCst);
                        let origin_ok = req_hdrs.get("origin").map(String::as_str) == Some("https://app.example");
                        let method_ok = req_hdrs
                            .get("access-control-request-method")
                            .is_some_and(|m| m.eq_ignore_ascii_case("PUT"));
                        let hdr_ok = req_hdrs
                            .get("access-control-request-headers")
                            .is_some_and(|h| h.to_ascii_lowercase().contains("x-custom"));
                        if origin_ok && method_ok && hdr_ok {
                            let _ = conn.write_all(
                                b"HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: https://app.example\r\nAccess-Control-Allow-Methods: PUT, GET\r\nAccess-Control-Allow-Headers: x-custom\r\nAccess-Control-Max-Age: 60\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        } else {
                            let _ = conn.write_all(
                                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        }
                    }
                    ("PUT", "/cors-ok") => {
                        put_t.fetch_add(1, Ordering::SeqCst);
                        let body = b"{\"ok\":true}";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: https://app.example\r\nAccess-Control-Expose-Headers: X-Exposed\r\nContent-Type: application/json\r\nX-Exposed: visible\r\nX-Secret: hidden\r\nSet-Cookie: sid=1; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = conn.write_all(resp.as_bytes());
                        let _ = conn.write_all(body);
                    }
                    ("GET", "/cors-deny") => {
                        let _ = conn.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 6\r\nConnection: close\r\n\r\ndenied",
                        );
                    }
                    ("GET", "/stream-big") => {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            big_t.len()
                        );
                        let _ = conn.write_all(head.as_bytes());
                        let _ = conn.write_all(&big_t);
                    }
                    _ => {
                        let _ = conn.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
                let _ = conn.flush();
                let _ = conn.shutdown(Shutdown::Both);
            }
        });

        // 1. Live Zstd Content-Encoding decoding via WinHTTP
        let zstd_resp = fetch(
            &HttpRequest::get(&format!("{base_url}/zstd")),
            &jar,
            None,
            false,
            None,
            "fetch",
            &|| {},
        )
        .unwrap();
        assert_eq!(zstd_resp.status, 200);
        assert_eq!(zstd_resp.body, b"hello world");
        assert!(header_value(&zstd_resp.headers, "content-encoding").is_none());
        assert_eq!(zstd_resp.content_length, Some(11));
        let sent_ae = seen_zstd_ae.lock().unwrap().to_ascii_lowercase();
        assert!(sent_ae.contains("zstd"), "expected zstd in Accept-Encoding, got: {sent_ae}");
        assert!(!sent_ae.contains("br"), "br must not be advertised in Accept-Encoding: {sent_ae}");

        // 2. SameOrigin blocks cross-origin before hitting the network
        let so_err = fetch_with_mode(
            &HttpRequest::get(&format!("{base_url}/same-origin-blocked")),
            RequestMode::SameOrigin,
            &jar,
            None,
            false,
            Some("https://app.example/page"),
            "fetch",
            &|| {},
        )
        .unwrap_err();
        assert_eq!(so_err.code, ERR_BLOCKED);
        assert_eq!(same_origin_hits.load(Ordering::SeqCst), 0);

        // 3. NoCors returns opaque response for cross-origin targets
        let mut nocors_req = HttpRequest::get(&format!("{base_url}/nocors"));
        nocors_req.credentials = CredentialsMode::SameOrigin;
        let nocors_resp = fetch_with_mode(
            &nocors_req,
            RequestMode::NoCors,
            &jar,
            None,
            false,
            Some("https://app.example/page"),
            "fetch",
            &|| {},
        )
        .unwrap();
        assert_eq!(nocors_resp.status, 0);
        assert!(nocors_resp.headers.is_empty());
        assert!(nocors_resp.body.is_empty());

        // 4. Cors preflight + cache hit + response header filtering
        let mut cors_put = HttpRequest::get(&format!("{base_url}/cors-ok"));
        cors_put.method = "PUT".into();
        cors_put.headers = vec![("X-Custom".into(), "1".into())];
        cors_put.body = Some(b"ping".to_vec());
        cors_put.credentials = CredentialsMode::SameOrigin;
        let cors_resp1 = fetch_with_mode(
            &cors_put,
            RequestMode::Cors,
            &jar,
            None,
            false,
            Some("https://app.example/page"),
            "fetch",
            &|| {},
        )
        .unwrap();
        assert_eq!(cors_resp1.status, 200);
        assert_eq!(cors_resp1.body, b"{\"ok\":true}");
        assert_eq!(options_count.load(Ordering::SeqCst), 1);
        assert_eq!(put_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            header_value(&cors_resp1.headers, "content-type").as_deref(),
            Some("application/json")
        );
        assert_eq!(
            header_value(&cors_resp1.headers, "x-exposed").as_deref(),
            Some("visible")
        );
        assert!(header_value(&cors_resp1.headers, "x-secret").is_none());
        assert!(header_value(&cors_resp1.headers, "set-cookie").is_none());

        // Second identical PUT reuses CorsPreflightCache (no second OPTIONS request)
        let cors_resp2 = fetch_with_mode(
            &cors_put,
            RequestMode::Cors,
            &jar,
            None,
            false,
            Some("https://app.example/page"),
            "fetch",
            &|| {},
        )
        .unwrap();
        assert_eq!(cors_resp2.status, 200);
        assert_eq!(options_count.load(Ordering::SeqCst), 1);
        assert_eq!(put_count.load(Ordering::SeqCst), 2);

        // 5. Missing Access-Control-Allow-Origin fails Cors validation
        let mut cors_deny = HttpRequest::get(&format!("{base_url}/cors-deny"));
        cors_deny.credentials = CredentialsMode::SameOrigin;
        let deny_err = fetch_with_mode(
            &cors_deny,
            RequestMode::Cors,
            &jar,
            None,
            false,
            Some("https://app.example/page"),
            "fetch",
            &|| {},
        )
        .unwrap_err();
        assert_eq!(deny_err.code, ERR_BLOCKED);

        // 6. fetch_stream streams multi-chunk data: payloads and supports early stop
        let data_payload: Vec<u8> = (0..(70 * 1024)).map(|i| (i % 251) as u8).collect();
        let data_url = format!(
            "data:application/octet-stream;base64,{}",
            crate::web::url::b64_encode(&data_payload)
        );
        let mut streamed_data = Vec::new();
        let mut data_chunks = 0usize;
        let mut seen_head_len = None;
        fetch_stream(
            &HttpRequest::get(&data_url),
            &jar,
            None,
            false,
            None,
            "other",
            |head| {
                assert_eq!(head.status, 200);
                seen_head_len = head.content_length;
                true
            },
            |chunk| {
                data_chunks += 1;
                streamed_data.extend_from_slice(chunk);
                true
            },
        )
        .unwrap();
        assert_eq!(seen_head_len, Some(data_payload.len() as u64));
        assert!(data_chunks >= 3, "expected >= 3 chunks, got {data_chunks}");
        assert_eq!(streamed_data, data_payload);

        let mut stopped_chunks = 0usize;
        fetch_stream(
            &HttpRequest::get(&data_url),
            &jar,
            None,
            false,
            None,
            "other",
            |_| true,
            |_| {
                stopped_chunks += 1;
                false
            },
        )
        .unwrap();
        assert_eq!(stopped_chunks, 1);

        let mut aborted_chunks = 0usize;
        fetch_stream(
            &HttpRequest::get(&data_url),
            &jar,
            None,
            false,
            None,
            "other",
            |_| false,
            |_| {
                aborted_chunks += 1;
                true
            },
        )
        .unwrap();
        assert_eq!(aborted_chunks, 0);

        // 7. fetch_stream over live HTTP (identity multi-chunk + zstd fallback)
        let mut http_streamed = Vec::new();
        fetch_stream(
            &HttpRequest::get(&format!("{base_url}/stream-big")),
            &jar,
            None,
            false,
            None,
            "other",
            |head| {
                assert_eq!(head.status, 200);
                assert_eq!(head.content_length, Some(big_stream_payload.len() as u64));
                true
            },
            |chunk| {
                http_streamed.extend_from_slice(chunk);
                true
            },
        )
        .unwrap();
        assert_eq!(http_streamed, big_stream_payload);

        let mut zstd_streamed = Vec::new();
        fetch_stream(
            &HttpRequest::get(&format!("{base_url}/zstd")),
            &jar,
            None,
            false,
            None,
            "other",
            |head| {
                assert_eq!(head.status, 200);
                assert_eq!(head.content_length, Some(11));
                true
            },
            |chunk| {
                zstd_streamed.extend_from_slice(chunk);
                true
            },
        )
        .unwrap();
        assert_eq!(zstd_streamed, b"hello world");

        stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(addr);
        let _ = server.join();
    }

    #[test]
    fn phase8_rfc6265bis_cookies_public_suffix_longest_path_and_http_cache_ram_cap() {
        let jar = CookieJar::new(None);
        let https_url = ParsedUrl::parse("https://app.example.com/a/b/page").unwrap();
        let http_url = ParsedUrl::parse("http://app.example.com/a/b/page").unwrap();

        // 1. Secure cookies rejected from non-HTTPS origins (both HTTP Set-Cookie and document.cookie).
        jar.ingest_set_cookie(&http_url, "sec_http=1; Secure; Path=/");
        jar.set_from_document(&http_url.raw, "sec_doc=1; Secure; Path=/");
        assert!(jar.header_for(&https_url).is_empty());

        // 2. `__Secure-` prefix requires both `Secure` and HTTPS.
        jar.ingest_set_cookie(&https_url, "__Secure-noflag=1; Path=/");
        jar.ingest_set_cookie(&http_url, "__Secure-http=1; Secure; Path=/");
        jar.set_from_document(&https_url.raw, "__Secure-doc_noflag=1; Path=/");
        assert!(jar.header_for(&https_url).is_empty());
        jar.ingest_set_cookie(&https_url, "__Secure-ok=yes; Secure; Path=/");
        assert_eq!(jar.header_for(&https_url), "__Secure-ok=yes");

        // 3. `__Host-` prefix requires `Secure`, HTTPS, NO `Domain` (host-only), and `Path=/`.
        jar.ingest_set_cookie(&https_url, "__Host-noflag=1; Path=/");
        jar.ingest_set_cookie(&http_url, "__Host-http=1; Secure; Path=/");
        jar.ingest_set_cookie(&https_url, "__Host-dom=1; Secure; Path=/; Domain=app.example.com");
        jar.ingest_set_cookie(&https_url, "__Host-subpath=1; Secure; Path=/a");
        jar.ingest_set_cookie(&https_url, "__Host-nopath=1; Secure");
        jar.set_from_document(&https_url.raw, "__Host-doc_dom=1; Secure; Path=/; Domain=example.com");
        assert!(!jar.header_for(&https_url).contains("__Host-"));

        jar.ingest_set_cookie(&https_url, "__Host-valid=ok; Secure; Path=/");
        let sub_url = ParsedUrl::parse("https://sub.app.example.com/").unwrap();
        assert!(jar.header_for(&https_url).contains("__Host-valid=ok"));
        assert!(jar.header_for(&sub_url).is_empty());

        // 4. Public suffix rejection prevents supercookies across multi-part TLDs & hosting suffixes.
        for (host, bad_domain, good_domain) in [
            ("shop.co.uk", "co.uk", "shop.co.uk"),
            ("news.com.vn", "com.vn", "news.com.vn"),
            ("charity.org.uk", "org.uk", "charity.org.uk"),
            ("bank.com.au", "com.au", "bank.com.au"),
            ("site.co.jp", "co.jp", "site.co.jp"),
            ("alice.github.io", "github.io", "alice.github.io"),
        ] {
            assert!(!is_valid_cookie_domain(host, bad_domain), "must reject {bad_domain}");
            assert!(is_valid_cookie_domain(host, good_domain), "must allow {good_domain}");
            let u = ParsedUrl::parse(&format!("https://{host}/")).unwrap();
            jar.ingest_set_cookie(&u, &format!("super=1; Domain={bad_domain}; Path=/"));
            assert!(jar.header_for(&u).is_empty(), "supercookie leaked for {bad_domain}");
        }

        // 5. RFC 6265 §5.4 longest-path-first ordering in Cookie header.
        let sort_jar = CookieJar::new(None);
        let deep = ParsedUrl::parse("https://sort.example.com/a/b/c").unwrap();
        sort_jar.ingest_set_cookie(&deep, "root=1; Path=/");
        sort_jar.ingest_set_cookie(&deep, "deep=3; Path=/a/b/c");
        sort_jar.ingest_set_cookie(&deep, "mid=2; Path=/a");
        sort_jar.ingest_set_cookie(&deep, "root2=4; Path=/");
        assert_eq!(
            sort_jar.header_for(&deep),
            "deep=3; mid=2; root=1; root2=4"
        );

        // 6. Disk-backed HttpCache caps RAM tier to 8 MB & single RAM entry to 512 KB while persisting <= 4 MB in SQLite.
        let dir = std::env::temp_dir().join(format!("madify-phase8-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = PartitionedHttpCacheDb::open(&dir.join("cache.sqlite"), 16 * 1024 * 1024).unwrap();
        let mut cache = HttpCache::with_disk(HTTP_CACHE_MAX_BYTES, db);
        assert_eq!(cache.ram_max_bytes(), 8 * 1024 * 1024);
        assert_eq!(cache.ram_max_entry_bytes(), 512 * 1024);

        let now = Instant::now();
        let big_body = vec![b'x'; 600 * 1024]; // 600 KB (> 512 KB RAM entry cap, <= 4 MB disk cap)
        let big_url = "https://cdn.example.com/bundle.js";
        let big_resp = make_resp(big_url, 200, vec![("cache-control", "max-age=600")], &big_body);
        cache.store_partitioned("https://app.example.com", big_url, &[], &big_resp, CacheMode::Default, now);
        assert_eq!(cache.total_bytes, 0, "600 KB entry must bypass RAM tier when disk-backed");
        assert!(matches!(
            cache.lookup_partitioned("https://app.example.com", big_url, &[], CacheMode::Default, now),
            CacheLookup::Fresh(r) if r.body.len() == 600 * 1024
        ));
        assert_eq!(cache.total_bytes, 0, "600 KB disk hit must not be promoted into RAM tier");

        let small_body = vec![b'y'; 64 * 1024];
        let small_url = "https://cdn.example.com/small.js";
        let small_resp = make_resp(small_url, 200, vec![("cache-control", "max-age=600")], &small_body);
        cache.store_partitioned("https://app.example.com", small_url, &[], &small_resp, CacheMode::Default, now);
        assert_eq!(cache.total_bytes, 64 * 1024);
        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase8_cors_same_origin_creds_not_leaked_on_cross_origin_bounce_redirect() {
        use std::net::{Shutdown, TcpListener, TcpStream};

        let listener_a = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_a = listener_a.local_addr().unwrap();
        let listener_b = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_b = listener_b.local_addr().unwrap();
        let origin_a = format!("http://127.0.0.1:{}", addr_a.port());
        let origin_b = format!("http://127.0.0.1:{}", addr_b.port());

        let stop = Arc::new(AtomicBool::new(false));
        let seen_a_requests: Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>> =
            Arc::new(Mutex::new(Vec::new()));

        let read_req = |stream: &mut TcpStream| -> Option<(String, Option<String>, Option<String>)> {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 2048];
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            loop {
                match stream.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            if buf.is_empty() {
                return None;
            }
            let text = String::from_utf8_lossy(&buf);
            let mut lines = text.split("\r\n");
            let first = lines.next().unwrap_or("");
            let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
            let mut cookie = None;
            let mut origin = None;
            for line in lines {
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("cookie") {
                        cookie = Some(v.trim().to_string());
                    } else if k.trim().eq_ignore_ascii_case("origin") {
                        origin = Some(v.trim().to_string());
                    }
                }
            }
            Some((path, cookie, origin))
        };

        let stop_a = Arc::clone(&stop);
        let seen_a = Arc::clone(&seen_a_requests);
        let server_a = std::thread::spawn(move || {
            for incoming in listener_a.incoming() {
                if stop_a.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = incoming else { break };
                let Some((path, cookie, origin)) = read_req(&mut stream) else { continue };
                seen_a.lock().unwrap().push((path, cookie, origin));
                let body = b"secret-ok";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.shutdown(Shutdown::Both);
            }
        });

        let stop_b = Arc::clone(&stop);
        let origin_a_for_b = origin_a.clone();
        let server_b = std::thread::spawn(move || {
            for incoming in listener_b.incoming() {
                if stop_b.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = incoming else { break };
                let Some(_) = read_req(&mut stream) else { continue };
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nAccess-Control-Allow-Origin: {origin_a_for_b}\r\nLocation: {origin_a_for_b}/after-bounce\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.shutdown(Shutdown::Both);
            }
        });

        let jar = CookieJar::new(None);
        let url_a = ParsedUrl::parse(&format!("{origin_a}/")).unwrap();
        jar.ingest_set_cookie(&url_a, "p8_bounce_sid=topsecret; Path=/");

        // Direct same-origin request sends cookie.
        let mut direct_req = HttpRequest::get(&format!("{origin_a}/direct"));
        direct_req.credentials = CredentialsMode::SameOrigin;
        let direct_resp = fetch_with_mode(
            &direct_req,
            RequestMode::Cors,
            &jar,
            None,
            false,
            Some(&format!("{origin_a}/page.html")),
            "xmlhttprequest",
            &|| {},
        )
        .unwrap();
        assert_eq!(direct_resp.status, 200);

        // Cross-origin bounce A -> B -> A must taint `effective_cors_origin` to "null" and omit cookies.
        let mut bounce_req = HttpRequest::get(&format!("{origin_b}/bounce"));
        bounce_req.credentials = CredentialsMode::SameOrigin;
        let bounce_resp = fetch_with_mode(
            &bounce_req,
            RequestMode::Cors,
            &jar,
            None,
            false,
            Some(&format!("{origin_a}/page.html")),
            "xmlhttprequest",
            &|| {},
        )
        .unwrap();
        assert_eq!(bounce_resp.status, 200);

        let recorded = seen_a_requests.lock().unwrap();
        let direct_hit = recorded.iter().find(|(p, _, _)| p == "/direct").unwrap();
        assert!(
            direct_hit.1.as_deref().unwrap_or("").contains("p8_bounce_sid=topsecret"),
            "direct same-origin request must carry cookie, got {:?}",
            direct_hit.1
        );
        let bounce_hit = recorded.iter().find(|(p, _, _)| p == "/after-bounce").unwrap();
        assert!(
            !bounce_hit.1.as_deref().unwrap_or("").contains("p8_bounce_sid"),
            "cookie must NOT leak on A -> B -> A CORS redirect, got {:?}",
            bounce_hit.1
        );
        assert_eq!(bounce_hit.2.as_deref(), Some("null"));

        stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(addr_a);
        let _ = TcpStream::connect(addr_b);
        let _ = server_a.join();
        let _ = server_b.join();
    }

    #[test]
    fn phase9_sse_parser_bom_utf8_split_crlf_retry_last_id_and_stream_cancel() {
        use std::net::{Shutdown, TcpListener, TcpStream};
        use std::sync::atomic::AtomicUsize;

        // 1. SseParser edge cases (split BOM, double BOM, non-BOM 0xEF, split UTF-8, split CRLF,
        //    comments, single space stripping, event/id/retry/null-id, EOF discard)
        let origin = "https://stream.example".to_string();
        let mut p = SseParser::new(origin.clone());
        assert_eq!(p.retry_ms(), 3000);
        assert_eq!(p.last_event_id(), "");

        let mut evs = Vec::new();
        p.feed(&[0xEF], &mut evs);
        p.feed(&[0xBB], &mut evs);
        p.feed(&[0xBF], &mut evs);
        p.feed(b": keepalive comment\r\n", &mut evs);
        p.feed(b"retry: 120\r\n", &mut evs);
        p.feed(b"retry: -5\nretry: 50ms\nretry: \n", &mut evs);
        assert_eq!(p.retry_ms(), 120);
        p.feed(b"id: ev-1\n", &mut evs);
        p.feed(b"data:  two\r", &mut evs);
        p.feed(b"\ndata:\ttab\r", &mut evs);
        p.feed(b"data\r\r", &mut evs);
        assert_eq!(
            evs,
            vec![SseEvent::Message {
                event_type: "message".into(),
                data: " two\n\ttab\n".into(),
                last_event_id: "ev-1".into(),
                origin: origin.clone(),
            }]
        );
        assert_eq!(p.last_event_id(), "ev-1");

        // Split multi-byte UTF-8 byte-by-byte + custom event + NUL in id ignored
        evs.clear();
        let utf8_event = "event: custom\nid: bad\0id\ndata: 🚀 tiếng Việt\n\n";
        for b in utf8_event.as_bytes() {
            p.feed(&[*b], &mut evs);
        }
        assert_eq!(
            evs,
            vec![SseEvent::Message {
                event_type: "custom".into(),
                data: "🚀 tiếng Việt".into(),
                last_event_id: "ev-1".into(),
                origin: origin.clone(),
            }]
        );

        // Next event resets event_type to "message"; bare `id:\n\n` resets last_event_id without emitting
        evs.clear();
        p.feed(b"data: back-to-default\n\n", &mut evs);
        assert_eq!(evs.len(), 1);
        assert_eq!(
            evs[0],
            SseEvent::Message {
                event_type: "message".into(),
                data: "back-to-default".into(),
                last_event_id: "ev-1".into(),
                origin: origin.clone(),
            }
        );
        evs.clear();
        p.feed(b"id:\n\n", &mut evs);
        assert!(evs.is_empty());
        assert_eq!(p.last_event_id(), "");

        // Incomplete trailing event discarded at EOF (including uncommitted id)
        p.feed(b"id: uncommitted\ndata: partial", &mut evs);
        p.finish(&mut evs);
        assert!(evs.is_empty());
        assert_eq!(p.last_event_id(), "");

        // Only a single leading BOM is stripped
        let mut p_double_bom = SseParser::new(origin.clone());
        let mut evs2 = Vec::new();
        p_double_bom.feed(b"\xEF\xBB\xBF\xEF\xBB\xBFdata: ignored\ndata: kept\n\n", &mut evs2);
        assert_eq!(
            evs2,
            vec![SseEvent::Message {
                event_type: "message".into(),
                data: "kept".into(),
                last_event_id: String::new(),
                origin: origin.clone(),
            }]
        );

        // Non-BOM starting with 0xEF is preserved
        let mut p_non_bom = SseParser::new(origin);
        let mut evs3 = Vec::new();
        p_non_bom.feed(&[0xEF], &mut evs3);
        p_non_bom.feed(&[0xBC, 0x81], &mut evs3);
        p_non_bom.feed(b"\ndata: after\n\n", &mut evs3);
        assert_eq!(evs3.len(), 1);

        // 2. Real loopback server for CORS fetch_stream_with_mode, StreamCancel, and spawn_sse
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://127.0.0.1:{}", addr.port());
        let stop = Arc::new(AtomicBool::new(false));
        let sse_hits = Arc::new(AtomicUsize::new(0));
        let sse_headers_ok = Arc::new(AtomicBool::new(true));
        let seen_last_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let stop_srv = Arc::clone(&stop);
        let sse_hits_srv = Arc::clone(&sse_hits);
        let sse_headers_ok_srv = Arc::clone(&sse_headers_ok);
        let seen_last_id_srv = Arc::clone(&seen_last_id);
        let server = std::thread::spawn(move || {
            let mut conns = Vec::new();
            for incoming in listener.incoming() {
                if stop_srv.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = incoming else { break };
                let stop_c = Arc::clone(&stop_srv);
                let hits_c = Arc::clone(&sse_hits_srv);
                let hdrs_ok_c = Arc::clone(&sse_headers_ok_srv);
                let last_id_c = Arc::clone(&seen_last_id_srv);
                conns.push(std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    let mut req_buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    loop {
                        match stream.read(&mut tmp) {
                            Ok(0) => break,
                            Ok(n) => {
                                req_buf.extend_from_slice(&tmp[..n]);
                                if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    if req_buf.is_empty() {
                        return;
                    }
                    let req_text = String::from_utf8_lossy(&req_buf);
                    let mut lines = req_text.split("\r\n");
                    let first = lines.next().unwrap_or("");
                    let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let mut hdrs: Vec<(String, String)> = Vec::new();
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            hdrs.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
                        }
                    }
                    let find_hdr = |name: &str| -> Option<String> {
                        hdrs.iter()
                            .find(|(k, _)| k == name)
                            .map(|(_, v)| v.clone())
                    };

                    match path.as_str() {
                        "/cors-deny" => {
                            let body = b"secret";
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.write_all(body);
                            let _ = stream.shutdown(Shutdown::Both);
                        }
                        "/cors-allow" => {
                            let body = b"cors-stream-ok";
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: X-Stream-Id\r\nX-Stream-Id: s42\r\nX-Secret: hidden\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.write_all(body);
                            let _ = stream.shutdown(Shutdown::Both);
                        }
                        "/hold-stream" => {
                            let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes());
                            let payload = b"chunk-one";
                            let chunk = format!("{:x}\r\n", payload.len());
                            let _ = stream.write_all(chunk.as_bytes());
                            let _ = stream.write_all(payload);
                            let _ = stream.write_all(b"\r\n");
                            let _ = stream.flush();
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while !stop_c.load(Ordering::SeqCst) && Instant::now() < deadline {
                                std::thread::sleep(Duration::from_millis(15));
                            }
                            let _ = stream.shutdown(Shutdown::Both);
                        }
                        "/sse" => {
                            let accept_ok = find_hdr("accept")
                                .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"));
                            let cc_ok = find_hdr("cache-control")
                                .is_some_and(|v| v.to_ascii_lowercase().contains("no-cache"));
                            let ae_ok = find_hdr("accept-encoding").is_none_or(|v| {
                                let lower = v.to_ascii_lowercase();
                                !lower.contains("zstd") && !lower.contains("br")
                            });
                            if !(accept_ok && cc_ok && ae_ok) {
                                hdrs_ok_c.store(false, Ordering::SeqCst);
                            }
                            let hit = hits_c.fetch_add(1, Ordering::SeqCst);
                            if hit == 0 {
                                let body = b"retry: 60\nid: e1\ndata: alpha\n\n";
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Type: text/event-stream; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let _ = stream.write_all(resp.as_bytes());
                                let _ = stream.write_all(body);
                                let _ = stream.flush();
                                let _ = stream.shutdown(Shutdown::Both);
                            } else {
                                if let Some(lid) = find_hdr("last-event-id") {
                                    *last_id_c.lock().unwrap() = Some(lid);
                                }
                                let resp = "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
                                let _ = stream.write_all(resp.as_bytes());
                                let payload = b"event: ping\ndata: beta\n\n";
                                let chunk = format!("{:x}\r\n", payload.len());
                                let _ = stream.write_all(chunk.as_bytes());
                                let _ = stream.write_all(payload);
                                let _ = stream.write_all(b"\r\n");
                                let _ = stream.flush();
                                let deadline = Instant::now() + Duration::from_secs(5);
                                while !stop_c.load(Ordering::SeqCst) && Instant::now() < deadline {
                                    std::thread::sleep(Duration::from_millis(15));
                                }
                                let _ = stream.shutdown(Shutdown::Both);
                            }
                        }
                        "/sse-204" => {
                            let resp = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.shutdown(Shutdown::Both);
                        }
                        "/sse-bad-mime" => {
                            let resp = "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.shutdown(Shutdown::Both);
                        }
                        "/sse-cors-deny" => {
                            let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: nope\n\n";
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.shutdown(Shutdown::Both);
                        }
                        _ => {
                            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                            let _ = stream.shutdown(Shutdown::Both);
                        }
                    }
                }));
            }
            for c in conns {
                let _ = c.join();
            }
        });

        let jar = CookieJar::new(None);

        // 2a. CORS deny in fetch_stream_with_mode blocks before on_head
        let mut head_seen = false;
        let deny_res = fetch_stream_with_mode(
            &HttpRequest::get(&format!("{base_url}/cors-deny")),
            RequestMode::Cors,
            &jar,
            None,
            false,
            Some("https://app.example/page"),
            "fetch",
            &StreamCancel::new(),
            None,
            &|| {},
            |_| {
                head_seen = true;
                true
            },
            |_| true,
        );
        assert_eq!(deny_res.unwrap_err().code, ERR_BLOCKED);
        assert!(!head_seen);

        // 2b. NoCors cross-origin yields opaque head (status 0, empty headers, is_opaque=true) and 0 chunks
        let mut opaque_head: Option<HttpResponseHead> = None;
        let mut opaque_chunks = 0usize;
        fetch_stream_with_mode(
            &HttpRequest::get(&format!("{base_url}/cors-deny")),
            RequestMode::NoCors,
            &jar,
            None,
            false,
            Some("https://app.example/page"),
            "fetch",
            &StreamCancel::new(),
            None,
            &|| {},
            |h| {
                opaque_head = Some(h.clone());
                true
            },
            |_| {
                opaque_chunks += 1;
                true
            },
        )
        .unwrap();
        let oh = opaque_head.expect("expected opaque head");
        assert_eq!(oh.status, 0);
        assert!(oh.headers.is_empty());
        assert!(oh.is_opaque);
        assert_eq!(opaque_chunks, 0);

        // 2c. Cors allow filters unexposed headers and streams body
        let mut cors_head: Option<HttpResponseHead> = None;
        let mut cors_body = Vec::new();
        let mut cors_req = HttpRequest::get(&format!("{base_url}/cors-allow"));
        cors_req.credentials = CredentialsMode::SameOrigin;
        fetch_stream_with_mode(
            &cors_req,
            RequestMode::Cors,
            &jar,
            None,
            false,
            Some("https://app.example/page"),
            "fetch",
            &StreamCancel::new(),
            None,
            &|| {},
            |h| {
                cors_head = Some(h.clone());
                true
            },
            |c| {
                cors_body.extend_from_slice(c);
                true
            },
        )
        .unwrap();
        let ch = cors_head.expect("expected cors head");
        assert_eq!(ch.status, 200);
        assert!(!ch.is_opaque);
        assert!(ch.headers.iter().any(|(k, v)| k == "x-stream-id" && v == "s42"));
        assert!(!ch.headers.iter().any(|(k, _)| k == "x-secret"));
        assert_eq!(cors_body, b"cors-stream-ok");

        // 2d. Mid-stream StreamCancel::cancel() interrupts infinite-timeout WinHTTP read
        let hold_cancel = StreamCancel::new();
        let hold_cancel_worker = hold_cancel.clone();
        let jar_hold = Arc::clone(&jar);
        let hold_url = format!("{base_url}/hold-stream");
        let (chunk_tx, chunk_rx) = mpsc::channel();
        let hold_thread = std::thread::spawn(move || {
            fetch_stream_with_mode(
                &HttpRequest::get(&hold_url),
                RequestMode::Navigate,
                &jar_hold,
                None,
                false,
                None,
                "other",
                &hold_cancel_worker,
                Some(0),
                &|| {},
                |h| h.status == 200,
                |chunk| {
                    let _ = chunk_tx.send(chunk.to_vec());
                    true
                },
            )
        });
        let first_chunk = chunk_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("did not receive first streaming chunk");
        assert_eq!(first_chunk, b"chunk-one");
        let t_cancel = Instant::now();
        hold_cancel.cancel();
        let hold_res = hold_thread.join().expect("hold_thread panicked");
        assert!(hold_res.is_err());
        assert!(hold_cancel.is_cancelled());
        assert!(
            t_cancel.elapsed() < Duration::from_secs(3),
            "StreamCancel did not interrupt WinHTTP read promptly"
        );

        // 3. spawn_sse: live stream, retry + Last-Event-ID reconnect, cancel, and fatal close cases
        let (sse_tx, sse_rx) = mpsc::channel();
        let sse_cancel = spawn_sse(
            format!("{base_url}/sse"),
            false,
            Arc::clone(&jar),
            None,
            false,
            Some("https://app.example/page".to_string()),
            None,
            None,
            Box::new(move |ev| {
                let _ = sse_tx.send(ev);
            }),
        );
        let mut received = Vec::new();
        let sse_deadline = Instant::now() + Duration::from_secs(5);
        while received.len() < 5 && Instant::now() < sse_deadline {
            let rem = sse_deadline.saturating_duration_since(Instant::now());
            match sse_rx.recv_timeout(rem) {
                Ok(ev) => received.push(ev),
                Err(_) => break,
            }
        }
        sse_cancel.cancel();
        assert!(sse_cancel.is_cancelled());
        assert!(sse_headers_ok.load(Ordering::SeqCst), "SSE request headers invalid");
        assert_eq!(
            received,
            vec![
                SseEvent::Open,
                SseEvent::Message {
                    event_type: "message".into(),
                    data: "alpha".into(),
                    last_event_id: "e1".into(),
                    origin: base_url.clone(),
                },
                SseEvent::Reconnecting,
                SseEvent::Open,
                SseEvent::Message {
                    event_type: "ping".into(),
                    data: "beta".into(),
                    last_event_id: "e1".into(),
                    origin: base_url.clone(),
                },
            ]
        );
        assert_eq!(seen_last_id.lock().unwrap().as_deref(), Some("e1"));

        for fatal_path in ["/sse-204", "/sse-bad-mime", "/sse-cors-deny"] {
            let (tx, rx) = mpsc::channel();
            let c = spawn_sse(
                format!("{base_url}{fatal_path}"),
                false,
                Arc::clone(&jar),
                None,
                false,
                Some("https://app.example/page".to_string()),
                None,
                None,
                Box::new(move |ev| {
                    let _ = tx.send(ev);
                }),
            );
            let ev = rx
                .recv_timeout(Duration::from_secs(3))
                .unwrap_or_else(|_| panic!("expected Closed for {fatal_path}"));
            assert_eq!(ev, SseEvent::Closed, "expected Closed for {fatal_path}");
            c.cancel();
        }

        stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(addr);
        let _ = server.join();
    }
}
