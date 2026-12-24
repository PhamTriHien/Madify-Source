use crate::store::is_blocked;
use crate::web::ext_runtime::{DnrHeaderOp, DnrVerdict, ExtRuntime};
use crate::web::url::{percent_decode, ParsedUrl};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_DECOMPRESSION_FLAG_DEFLATE,
    WINHTTP_DECOMPRESSION_FLAG_GZIP, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_OPTION_DECOMPRESSION, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_CONTENT_DISPOSITION,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_CONTENT_RANGE, WINHTTP_QUERY_CONTENT_TYPE,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_RAW_HEADERS_CRLF, WINHTTP_QUERY_SET_COOKIE,
    WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;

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

#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub body: Option<Vec<u8>>,
    pub headers: Vec<(String, String)>,
    pub redirect: RedirectMode,
    pub credentials: CredentialsMode,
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

impl HttpResponse {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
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
}

#[derive(Default)]
pub struct CookieJar {
    cookies: Mutex<Vec<StoredCookie>>,
    file: Option<PathBuf>,
}

impl CookieJar {
    pub fn new(persist_path: Option<PathBuf>) -> Arc<Self> {
        let initial = persist_path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Vec<StoredCookie>>(&b).ok())
            .unwrap_or_default();
        Arc::new(Self {
            cookies: Mutex::new(initial),
            file: persist_path,
        })
    }

    pub fn header_for(&self, url: &ParsedUrl) -> String {
        self.header_for_inner(url, true)
    }

    pub fn header_for_js(&self, url: &str) -> String {
        let Some(u) = ParsedUrl::parse(url) else { return String::new() };
        self.header_for_inner(&u, false)
    }

    fn header_for_inner(&self, url: &ParsedUrl, include_http_only: bool) -> String {
        let Ok(g) = self.cookies.lock() else { return String::new() };
        let secure = url.scheme == "https";
        let path = if url.path.is_empty() { "/" } else { &url.path };
        g.iter()
            .filter(|c| {
                domain_matches(&url.host, &c.domain)
                    && path.starts_with(&c.path)
                    && (!c.secure || secure)
                    && (include_http_only || !c.http_only)
            })
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn set_from_document(&self, url: &str, raw: &str) {
        let Some(parsed) = ParsedUrl::parse(url) else { return };
        if raw.split(';').skip(1).any(|a| a.trim().eq_ignore_ascii_case("httponly")) {
            return;
        }
        let Some(pair) = raw.split(';').next() else { return };
        let Some((name, _)) = pair.split_once('=') else { return };
        let name = name.trim();
        if let Ok(g) = self.cookies.lock() {
            if g.iter().any(|c| domain_matches(&parsed.host, &c.domain) && c.name == name && c.http_only) {
                return;
            }
        }
        self.ingest_set_cookie(&parsed, raw);
    }

    pub fn ext_get(&self, url: &str, name: &str) -> Option<Value> {
        let u = ParsedUrl::parse(url)?;
        let g = self.cookies.lock().ok()?;
        let path = if u.path.is_empty() { "/" } else { &u.path };
        g.iter()
            .find(|c| domain_matches(&u.host, &c.domain) && path.starts_with(&c.path) && c.name == name)
            .map(cookie_to_json)
    }

    pub fn ext_get_all(&self, url: Option<&str>, domain: Option<&str>, name: Option<&str>) -> Vec<Value> {
        let parsed_url = url.and_then(ParsedUrl::parse);
        let Ok(g) = self.cookies.lock() else { return Vec::new() };
        g.iter()
            .filter(|c| {
                parsed_url.as_ref().is_none_or(|u| {
                    let path = if u.path.is_empty() { "/" } else { &u.path };
                    domain_matches(&u.host, &c.domain) && path.starts_with(&c.path)
                }) && domain.is_none_or(|d| domain_matches(&c.domain, d))
                    && name.is_none_or(|n| c.name == n)
            })
            .map(cookie_to_json)
            .collect()
    }

    pub fn ext_set(&self, val: &Value) {
        let url = val["url"].as_str().unwrap_or("");
        let parsed_host = ParsedUrl::parse(url).map(|u| u.host).unwrap_or_default();
        let domain = val["domain"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|d| d.trim_start_matches('.').to_ascii_lowercase())
            .unwrap_or(parsed_host);
        if domain.is_empty() {
            return;
        }
        self.set(StoredCookie {
            domain,
            path: val["path"].as_str().filter(|s| !s.is_empty()).unwrap_or("/").to_string(),
            name: val["name"].as_str().unwrap_or("").to_string(),
            value: val["value"].as_str().unwrap_or("").to_string(),
            secure: val["secure"].as_bool().unwrap_or(url.starts_with("https://")),
            http_only: val["httpOnly"].as_bool().unwrap_or(false),
            same_site: val["sameSite"].as_str().map(String::from),
        });
    }

    pub fn ext_remove(&self, url: &str, name: &str) {
        let Some(u) = ParsedUrl::parse(url) else { return };
        if let Ok(mut g) = self.cookies.lock() {
            g.retain(|c| !(domain_matches(&u.host, &c.domain) && c.name == name));
            self.save_locked(&g);
        }
    }

    pub fn set(&self, cookie: StoredCookie) {
        if let Ok(mut g) = self.cookies.lock() {
            g.retain(|c| !(c.domain == cookie.domain && c.path == cookie.path && c.name == cookie.name));
            if !cookie.name.is_empty() {
                g.push(cookie);
            }
            self.save_locked(&g);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.cookies.lock() {
            g.clear();
            self.save_locked(&g);
        }
    }

    pub fn ingest_set_cookie(&self, url: &ParsedUrl, raw: &str) {
        let mut parts = raw.split(';');
        let Some(pair) = parts.next() else { return };
        let Some((name, val)) = pair.split_once('=') else { return };
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let mut domain = url.host.clone();
        let mut path = "/".to_string();
        let mut secure = false;
        let mut http_only = false;
        let mut same_site = None;
        let mut expired = false;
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
                    domain = vv.trim_start_matches('.').to_ascii_lowercase();
                } else if kl == "path" && !vv.is_empty() {
                    path = vv.to_string();
                } else if kl == "samesite" && !vv.is_empty() {
                    same_site = Some(vv.to_ascii_lowercase());
                } else if kl == "max-age" && vv.parse::<i64>().is_ok_and(|n| n <= 0) {
                    expired = true;
                }
            }
        }
        if expired {
            if let Ok(mut g) = self.cookies.lock() {
                g.retain(|c| !(c.domain == domain && c.path == path && c.name == name));
                self.save_locked(&g);
            }
        } else {
            self.set(StoredCookie {
                domain,
                path,
                name: name.to_string(),
                value: val.trim().to_string(),
                secure,
                http_only,
                same_site,
            });
        }
    }

    fn save_locked(&self, list: &[StoredCookie]) {
        if let Some(p) = &self.file {
            if let Ok(bytes) = serde_json::to_vec(list) {
                let tmp = p.with_extension("tmp");
                if std::fs::write(&tmp, bytes).is_ok() {
                    let _ = std::fs::rename(&tmp, p);
                }
            }
        }
    }
}

fn cookie_to_json(c: &StoredCookie) -> Value {
    json!({
        "name": c.name,
        "value": c.value,
        "domain": c.domain,
        "path": c.path,
        "secure": c.secure,
        "httpOnly": c.http_only,
        "hostOnly": !c.domain.starts_with('.'),
        "sameSite": c.same_site.as_deref().unwrap_or("unspecified"),
        "session": true,
    })
}

fn domain_matches(host: &str, cookie_domain: &str) -> bool {
    let h = host.to_ascii_lowercase();
    let d = cookie_domain.trim_start_matches('.').to_ascii_lowercase();
    h == d || (h.len() > d.len() && h.ends_with(&d) && h.as_bytes()[h.len() - d.len() - 1] == b'.')
}

fn is_same_origin(a: &ParsedUrl, b: &ParsedUrl) -> bool {
    a.scheme == b.scheme && a.host.eq_ignore_ascii_case(&b.host) && a.effective_port() == b.effective_port()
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
                if let Some((_, existing)) = headers.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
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

pub fn fetch(
    req: &HttpRequest,
    jar: &CookieJar,
    ext: &ExtRuntime,
    adblock: bool,
    initiator: Option<&str>,
    resource_type: &str,
    on_blocked: &dyn Fn(),
) -> Result<HttpResponse, NetErr> {
    let mut cur_url = req.url.clone();
    let mut method = req.method.clone();
    let mut body = req.body.clone();
    let mut redirected = false;
    let init_parsed = initiator.and_then(ParsedUrl::parse);

    for _ in 0..=MAX_REDIRECTS {
        let parsed = ParsedUrl::parse(&cur_url).ok_or(NetErr { code: ERR_CONNECT })?;

        match parsed.scheme.as_str() {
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
                let ext_id = &parsed.host;
                let rel = percent_decode(parsed.path.trim_start_matches('/'));
                let (bytes, mime) = ext.read_file(ext_id, &rel).ok_or(NetErr { code: 404 })?;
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

        let decision = ext.evaluate_dnr(&cur_url, initiator, resource_type);
        match decision.verdict {
            DnrVerdict::Block => {
                on_blocked();
                return Err(NetErr { code: ERR_BLOCKED });
            }
            DnrVerdict::Redirect(next) => {
                cur_url = next;
                redirected = true;
                continue;
            }
            DnrVerdict::Allow => {}
            DnrVerdict::None => {
                if adblock && resource_type != "main_frame" && is_blocked(&cur_url) {
                    on_blocked();
                    return Err(NetErr { code: ERR_BLOCKED });
                }
            }
        }

        let mut req_headers = req.headers.clone();
        if !decision.req_headers.is_empty() {
            apply_header_ops(&mut req_headers, &decision.req_headers);
        }
        let send_creds = match req.credentials {
            CredentialsMode::Include => true,
            CredentialsMode::Omit => false,
            CredentialsMode::SameOrigin => init_parsed.as_ref().is_none_or(|ip| is_same_origin(ip, &parsed)),
        };

        match winhttp_once(
            &parsed,
            &method,
            body.as_deref(),
            &req_headers,
            &decision.resp_headers,
            jar,
            send_creds,
            redirected,
        ) {
            Ok((resp, Some(loc))) => match req.redirect {
                RedirectMode::Manual => return Ok(resp),
                RedirectMode::Error => return Err(NetErr { code: ERR_CONNECT }),
                RedirectMode::Follow => {
                    let next = parsed.resolve(&loc).ok_or(NetErr { code: ERR_CONNECT })?;
                    cur_url = next.raw;
                    redirected = true;
                    if matches!(resp.status, 301 | 302 | 303) && !matches!(method.as_str(), "GET" | "HEAD") {
                        method = "GET".into();
                        body = None;
                    }
                }
            },
            Ok((resp, None)) => return Ok(resp),
            Err(e) => return Err(e),
        }
    }
    Err(NetErr { code: ERR_CONNECT })
}

#[allow(clippy::too_many_arguments)]
fn winhttp_once(
    url: &ParsedUrl,
    method: &str,
    body: Option<&[u8]>,
    extra_headers: &[(String, String)],
    dnr_resp_ops: &[DnrHeaderOp],
    jar: &CookieJar,
    send_creds: bool,
    redirected: bool,
) -> Result<(HttpResponse, Option<String>), NetErr> {
    unsafe {
        let ua = format!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Madify/{}", env!("CARGO_PKG_VERSION"));
        let session = WinHttpOpen(
            &HSTRING::from(ua),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(map_winhttp_err());
        }
        let conn = WinHttpConnect(session, &HSTRING::from(url.host.as_str()), url.effective_port(), 0);
        if conn.is_null() {
            let err = map_winhttp_err();
            let _ = WinHttpCloseHandle(session);
            return Err(err);
        }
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
            let err = map_winhttp_err();
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(err);
        }

        let _ = WinHttpSetTimeouts(req, 15_000, 15_000, 15_000, 30_000);
        let redir_never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes();
        let _ = WinHttpSetOption(Some(req as _), WINHTTP_OPTION_REDIRECT_POLICY, Some(&redir_never));
        let decomp = (WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE).to_le_bytes();
        let _ = WinHttpSetOption(Some(req as _), WINHTTP_OPTION_DECOMPRESSION, Some(&decomp));

        let mut hdr_block = String::new();
        if send_creds {
            let cookie_hdr = jar.header_for(url);
            if !cookie_hdr.is_empty() && !extra_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie")) {
                hdr_block.push_str(&format!("Cookie: {cookie_hdr}\r\n"));
            }
        }
        if !extra_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept")) {
            hdr_block.push_str("Accept: text/html,application/xhtml+xml,*/*;q=0.8\r\n");
        }
        for (k, v) in extra_headers {
            hdr_block.push_str(&format!("{k}: {v}\r\n"));
        }
        if !hdr_block.is_empty() {
            let _ = WinHttpAddRequestHeaders(
                req,
                &HSTRING::from(hdr_block),
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            );
        }

        let (ptr, len) = body.map_or((None, 0u32), |b| (Some(b.as_ptr() as *const _), b.len() as u32));
        let sent = WinHttpSendRequest(req, None, ptr, len, len, 0)
            .and_then(|_| WinHttpReceiveResponse(req, std::ptr::null_mut()));
        if sent.is_err() {
            let err = map_winhttp_err();
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(err);
        }

        let status = query_header(req, WINHTTP_QUERY_STATUS_CODE)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(200);
        let raw_hdrs = query_header(req, WINHTTP_QUERY_RAW_HEADERS_CRLF).unwrap_or_default();
        let (status_text, mut headers) = parse_raw_headers(&raw_hdrs);
        if !dnr_resp_ops.is_empty() {
            apply_header_ops(&mut headers, dnr_resp_ops);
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

        if send_creds {
            let set_cookies: Vec<String> = if !dnr_resp_ops.is_empty() {
                headers
                    .iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
                    .map(|(_, v)| v.clone())
                    .collect()
            } else {
                query_all_set_cookies(req)
            };
            for sc in set_cookies {
                jar.ingest_set_cookie(url, &sc);
            }
        }

        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                .map(|(_, v)| v.clone())
                .or_else(|| query_header(req, WINHTTP_QUERY_LOCATION));
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Ok((
                HttpResponse {
                    final_url: url.raw.clone(),
                    status,
                    status_text,
                    headers,
                    content_type,
                    content_disposition,
                    content_length,
                    content_range,
                    redirected,
                    body: Vec::new(),
                },
                loc,
            ));
        }

        let mut out = Vec::new();
        let mut buf = [0u8; 32 * 1024];
        loop {
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(req, &mut avail).is_err() || avail == 0 {
                break;
            }
            let want = (avail as usize).min(buf.len()) as u32;
            let mut read_n = 0u32;
            if WinHttpReadData(req, buf.as_mut_ptr() as *mut _, want, &mut read_n).is_err() || read_n == 0 {
                break;
            }
            let space = MAX_RESPONSE_BYTES.saturating_sub(out.len());
            if space == 0 {
                break;
            }
            out.extend_from_slice(&buf[..(read_n as usize).min(space)]);
        }

        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(conn);
        let _ = WinHttpCloseHandle(session);
        Ok((
            HttpResponse {
                final_url: url.raw.clone(),
                status,
                status_text,
                headers,
                content_type,
                content_disposition,
                content_length,
                content_range,
                redirected,
                body: out,
            },
            None,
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
        12037 | 12038 | 12044 | 12045 | 12057 | 12175 => ERR_TLS,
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
}

#[derive(Clone)]
pub struct DlOp(Arc<NativeDl>);

impl DlOp {
    pub fn start(url: &str, suggested: Option<&str>) -> Self {
        let fname = suggested
            .filter(|s| !s.is_empty())
            .map(sanitize_name)
            .unwrap_or_else(|| {
                url.split(['?', '#']).next().unwrap_or(url).rsplit('/').next().filter(|s| !s.is_empty()).map(sanitize_name).unwrap_or_else(|| "download.bin".into())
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
        });
        spawn_dl(dl.clone(), false);
        Self(dl)
    }

    pub fn pause(&self) -> Result<(), ()> {
        self.0.paused.store(true, Ordering::Relaxed);
        self.0.state.store(DL_PAUSED, Ordering::Relaxed);
        Ok(())
    }

    pub fn resume(&self) -> Result<(), ()> {
        let restart = self.0.state.load(Ordering::Relaxed) == DL_STOPPED;
        self.0.paused.store(false, Ordering::Relaxed);
        self.0.canceled.store(false, Ordering::Relaxed);
        self.0.state.store(DL_RUN, Ordering::Relaxed);
        if restart {
            spawn_dl(self.0.clone(), true);
        }
        Ok(())
    }

    pub fn cancel(&self) -> Result<(), ()> {
        self.0.canceled.store(true, Ordering::Relaxed);
        self.0.paused.store(false, Ordering::Relaxed);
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
            Ok(()) => dl.state.store(DL_DONE, Ordering::Relaxed),
            Err(why) => {
                if let Ok(mut w) = dl.why.lock() {
                    *w = why;
                }
                dl.state.store(DL_STOPPED, Ordering::Relaxed);
            }
        }
    });
}

fn run_dl(dl: &NativeDl, resume: bool) -> Result<(), &'static str> {
    let parsed = ParsedUrl::parse(&dl.url).ok_or("Alamat tidak valid")?;
    unsafe {
        let session = WinHttpOpen(
            &HSTRING::from(format!("Madify/{}", env!("CARGO_PKG_VERSION"))),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("Koneksi terputus");
        }
        let conn = WinHttpConnect(session, &HSTRING::from(parsed.host.as_str()), parsed.effective_port(), 0);
        if conn.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err("Koneksi terputus");
        }
        let flags = if parsed.scheme == "https" { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let req = WinHttpOpenRequest(conn, &HSTRING::from("GET"), &HSTRING::from(parsed.path_and_query()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags);
        if req.is_null() {
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err("Koneksi terputus");
        }
        let offset = if resume { dl.got.load(Ordering::Relaxed) } else { 0 };
        if offset > 0 {
            let _ = WinHttpAddRequestHeaders(req, &HSTRING::from(format!("Range: bytes={offset}-\r\n")), WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE);
        }
        if WinHttpSendRequest(req, None, None, 0, 0, 0).and_then(|_| WinHttpReceiveResponse(req, std::ptr::null_mut())).is_err() {
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err("Koneksi terputus");
        }
        let status = query_header(req, WINHTTP_QUERY_STATUS_CODE).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
        if status >= 400 {
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err("Server menolak unduhan ini");
        }
        let cl = query_header(req, WINHTTP_QUERY_CONTENT_LENGTH).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
        if status == 206 && cl > 0 {
            dl.total.store(offset + cl, Ordering::Relaxed);
        } else if cl > 0 {
            dl.total.store(cl, Ordering::Relaxed);
        }
        if offset == 0 {
            if let Some(cd) = query_header(req, WINHTTP_QUERY_CONTENT_DISPOSITION) {
                if let Some(name) = parse_cd_name(&cd) {
                    if let Ok(mut p) = dl.path.lock() {
                        *p = unique_path(&downloads_dir(), &sanitize_name(&name));
                    }
                }
            }
        }
        let dst = dl.path.lock().map_err(|_| "Berkas gagal ditulis")?.clone();
        let mut file = if offset > 0 && status == 206 {
            let mut f = std::fs::OpenOptions::new().create(true).write(true).open(&dst).map_err(|_| "Berkas gagal ditulis")?;
            f.seek(SeekFrom::Start(offset as u64)).map_err(|_| "Berkas gagal ditulis")?;
            f
        } else {
            dl.got.store(0, Ordering::Relaxed);
            std::fs::File::create(&dst).map_err(|_| "Berkas gagal ditulis")?
        };
        let mut buf = [0u8; 32 * 1024];
        loop {
            if dl.canceled.load(Ordering::Relaxed) {
                let _ = WinHttpCloseHandle(req);
                let _ = WinHttpCloseHandle(conn);
                let _ = WinHttpCloseHandle(session);
                return Err("Dibatalkan");
            }
            while dl.paused.load(Ordering::Relaxed) {
                if dl.canceled.load(Ordering::Relaxed) {
                    let _ = WinHttpCloseHandle(req);
                    let _ = WinHttpCloseHandle(conn);
                    let _ = WinHttpCloseHandle(session);
                    return Err("Dibatalkan");
                }
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(req, &mut avail).is_err() {
                let _ = WinHttpCloseHandle(req);
                let _ = WinHttpCloseHandle(conn);
                let _ = WinHttpCloseHandle(session);
                return Err("Koneksi terputus");
            }
            if avail == 0 {
                break;
            }
            let want = (avail as usize).min(buf.len()) as u32;
            let mut got = 0u32;
            if WinHttpReadData(req, buf.as_mut_ptr() as *mut _, want, &mut got).is_err() {
                let _ = WinHttpCloseHandle(req);
                let _ = WinHttpCloseHandle(conn);
                let _ = WinHttpCloseHandle(session);
                return Err("Koneksi terputus");
            }
            if got == 0 {
                break;
            }
            file.write_all(&buf[..got as usize]).map_err(|_| "Berkas gagal ditulis")?;
            dl.got.fetch_add(got as i64, Ordering::Relaxed);
        }
        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(conn);
        let _ = WinHttpCloseHandle(session);
        Ok(())
    }
}

fn parse_cd_name(cd: &str) -> Option<String> {
    let idx = cd.to_ascii_lowercase().find("filename=")?;
    let rest = cd[idx + 9..].trim().trim_start_matches('"');
    let name = rest.split(['"', ';']).next()?.trim();
    (!name.is_empty()).then(|| name.to_string())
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
    let s: String = raw.chars().map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    let t = s.trim();
    if t.is_empty() { "download.bin".into() } else { t.to_string() }
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("download");
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
    for i in 1..1000 {
        let cand = if ext.is_empty() { dir.join(format!("{stem} ({i})")) } else { dir.join(format!("{stem} ({i}).{ext}")) };
        if !cand.exists() {
            return cand;
        }
    }
    p
}
