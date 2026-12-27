use crate::web::url::{b64_encode, ParsedUrl};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const MAX_CORS_SAFELIST_VALUE_LEN: usize = 128;
const MAX_CORS_SAFELIST_TOTAL_LEN: usize = 1024;
const MAX_PREFLIGHT_AGE_SECS: u64 = 86_400;
const DEFAULT_PREFLIGHT_AGE_SECS: u64 = 5;
const PREFLIGHT_CACHE_CAPACITY: usize = 512;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RequestMode {
    #[default]
    Cors,
    NoCors,
    SameOrigin,
    Navigate,
}

impl RequestMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "no-cors" | "nocors" => Self::NoCors,
            "same-origin" | "sameorigin" => Self::SameOrigin,
            "navigate" => Self::Navigate,
            _ => Self::Cors,
        }
    }

    pub fn as_sec_fetch_mode(self) -> &'static str {
        match self {
            Self::Cors => "cors",
            Self::NoCors => "no-cors",
            Self::SameOrigin => "same-origin",
            Self::Navigate => "navigate",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorsCheckResult {
    pub allowed: bool,
    pub opaque: bool,
    pub expose_headers: Vec<String>,
    pub error: Option<String>,
}

fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    match scheme {
        "https" | "wss" => Some(443),
        "http" | "ws" => Some(80),
        "ftp" => Some(21),
        _ => None,
    }
}

fn effective_port(url: &ParsedUrl) -> u16 {
    url.port
        .unwrap_or_else(|| default_port_for_scheme(&url.scheme).unwrap_or_else(|| url.effective_port()))
}

fn is_default_port(url: &ParsedUrl) -> bool {
    match (url.port, default_port_for_scheme(&url.scheme)) {
        (None, _) => true,
        (Some(p), Some(def)) => p == def,
        (Some(_), None) => false,
    }
}

fn origin_tuple(raw: &str) -> Option<(String, String, u16)> {
    let parsed = ParsedUrl::parse(raw)?;
    if parsed.scheme == "blob" {
        let inner = ParsedUrl::parse(&parsed.path)?;
        if matches!(inner.scheme.as_str(), "http" | "https") && !inner.host.is_empty() {
            let port = effective_port(&inner);
            return Some((inner.scheme, inner.host, port));
        }
        return None;
    }
    if parsed.scheme == "file" || parsed.host.is_empty() {
        return None;
    }
    let port = effective_port(&parsed);
    Some((parsed.scheme, parsed.host, port))
}

fn serialize_origin(origin: &str) -> Option<String> {
    let trimmed = origin.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "null" {
        return Some("null".to_string());
    }
    if let Some((scheme, host, port)) = origin_tuple(trimmed) {
        let is_default = default_port_for_scheme(&scheme).is_some_and(|d| d == port) || port == 0;
        if is_default {
            Some(format!("{scheme}://{host}"))
        } else {
            Some(format!("{scheme}://{host}:{port}"))
        }
    } else if ParsedUrl::parse(trimmed).is_some() {
        Some("null".to_string())
    } else {
        None
    }
}

pub fn is_same_origin(origin_a: &str, url_b: &str) -> bool {
    match (origin_tuple(origin_a), origin_tuple(url_b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

fn normalize_method(method: &str) -> String {
    let m = method.trim();
    let upper = m.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "DELETE" | "GET" | "HEAD" | "OPTIONS" | "PATCH" | "POST" | "PUT"
    ) {
        upper
    } else {
        m.to_string()
    }
}

pub fn is_cors_safelisted_method(method: &str) -> bool {
    let m = method.trim();
    m.eq_ignore_ascii_case("GET")
        || m.eq_ignore_ascii_case("HEAD")
        || m.eq_ignore_ascii_case("POST")
}

fn is_cors_unsafe_request_header_byte(b: u8) -> bool {
    (b < 0x20 && b != 0x09)
        || matches!(
            b,
            0x22 | 0x28 | 0x29 | 0x3A | 0x3C | 0x3E | 0x3F | 0x40 | 0x5B | 0x5C | 0x5D | 0x7B
                | 0x7D
                | 0x7F
        )
}

fn is_language_header_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(b, b' ' | b'*' | b',' | b'-' | b'.' | b';' | b'=')
}

pub fn is_cors_safelisted_request_header(name: &str, value: &str) -> bool {
    if value.len() > MAX_CORS_SAFELIST_VALUE_LEN {
        return false;
    }
    match name.trim().to_ascii_lowercase().as_str() {
        "accept" => !value.bytes().any(is_cors_unsafe_request_header_byte),
        "accept-language" | "content-language" => value.bytes().all(is_language_header_byte),
        "content-type" => {
            if value.bytes().any(is_cors_unsafe_request_header_byte) {
                return false;
            }
            let essence = value
                .split(';')
                .next()
                .unwrap_or("")
                .trim_matches(|c: char| matches!(c, ' ' | '\t'));
            essence.eq_ignore_ascii_case("application/x-www-form-urlencoded")
                || essence.eq_ignore_ascii_case("multipart/form-data")
                || essence.eq_ignore_ascii_case("text/plain")
        }
        _ => false,
    }
}

pub fn cors_unsafe_request_header_names(headers: &[(String, String)]) -> Vec<String> {
    let mut combined: Vec<(String, String)> = Vec::new();
    for (name, value) in headers {
        let lower = name.trim().to_ascii_lowercase();
        if lower.is_empty() {
            continue;
        }
        if let Some((_, existing)) = combined.iter_mut().find(|(k, _)| *k == lower) {
            existing.push_str(", ");
            existing.push_str(value);
        } else {
            combined.push((lower, value.clone()));
        }
    }

    let mut unsafe_names: BTreeSet<String> = BTreeSet::new();
    let mut potentially_unsafe: Vec<String> = Vec::new();
    let mut safelist_value_size: usize = 0;

    for (name, value) in &combined {
        if !is_cors_safelisted_request_header(name, value) {
            unsafe_names.insert(name.clone());
        } else {
            potentially_unsafe.push(name.clone());
            safelist_value_size = safelist_value_size.saturating_add(value.len());
        }
    }

    if safelist_value_size > MAX_CORS_SAFELIST_TOTAL_LEN {
        for name in potentially_unsafe {
            unsafe_names.insert(name);
        }
    }

    unsafe_names.into_iter().collect()
}

pub fn needs_cors_preflight(
    mode: RequestMode,
    method: &str,
    headers: &[(String, String)],
    origin: &str,
    target_url: &str,
) -> bool {
    if mode != RequestMode::Cors {
        return false;
    }
    if is_same_origin(origin, target_url) {
        return false;
    }
    !is_cors_safelisted_method(method) || !cors_unsafe_request_header_names(headers).is_empty()
}

fn get_single_header<'a>(headers: &'a [(String, String)], name: &str) -> Result<Option<&'a str>, ()> {
    let mut found: Option<&'a str> = None;
    for (k, v) in headers {
        if k.trim().eq_ignore_ascii_case(name) {
            if found.is_some() {
                return Err(());
            }
            found = Some(v.trim());
        }
    }
    Ok(found)
}

fn get_header_list(headers: &[(String, String)], name: &str) -> Vec<String> {
    let mut items = Vec::new();
    for (k, v) in headers {
        if k.trim().eq_ignore_ascii_case(name) {
            for part in v.split(',') {
                let item = part.trim();
                if !item.is_empty() {
                    items.push(item.to_string());
                }
            }
        }
    }
    items
}

fn check_acao_and_credentials(
    resp_headers: &[(String, String)],
    origin: &str,
    include_credentials: bool,
) -> Result<(), String> {
    let allow_origin = match get_single_header(resp_headers, "access-control-allow-origin") {
        Ok(Some(v)) if !v.is_empty() => v,
        Ok(_) => return Err("Missing Access-Control-Allow-Origin header".to_string()),
        Err(()) => return Err("Multiple Access-Control-Allow-Origin headers are not allowed".to_string()),
    };

    if allow_origin == "*" {
        if include_credentials {
            return Err(
                "Wildcard Access-Control-Allow-Origin '*' is not allowed when credentials are included"
                    .to_string(),
            );
        }
        return Ok(());
    }

    let Some(expected_origin) = serialize_origin(origin) else {
        return Err(format!("Invalid request origin '{origin}'"));
    };

    if allow_origin != expected_origin {
        return Err(format!(
            "Access-Control-Allow-Origin '{allow_origin}' does not match origin '{expected_origin}'"
        ));
    }

    if include_credentials {
        let allow_creds = get_single_header(resp_headers, "access-control-allow-credentials")
            .ok()
            .flatten();
        if allow_creds != Some("true") {
            return Err(
                "Access-Control-Allow-Credentials must be 'true' when credentials are included"
                    .to_string(),
            );
        }
    }

    Ok(())
}

fn parse_max_age(headers: &[(String, String)]) -> u64 {
    match get_single_header(headers, "access-control-max-age") {
        Ok(None) => DEFAULT_PREFLIGHT_AGE_SECS,
        Err(()) => 0,
        Ok(Some(raw)) => {
            if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
                raw.parse::<u64>()
                    .unwrap_or(MAX_PREFLIGHT_AGE_SECS)
                    .min(MAX_PREFLIGHT_AGE_SECS)
            } else {
                0
            }
        }
    }
}

pub fn validate_cors_preflight(
    resp_status: u16,
    resp_headers: &[(String, String)],
    origin: &str,
    req_method: &str,
    unsafe_headers: &[String],
    include_credentials: bool,
) -> Result<u64, String> {
    if !(200..=299).contains(&resp_status) {
        return Err(format!(
            "CORS preflight failed with HTTP status {resp_status}"
        ));
    }

    check_acao_and_credentials(resp_headers, origin, include_credentials)?;

    let req_method_norm = normalize_method(req_method);
    if !is_cors_safelisted_method(&req_method_norm) {
        let allowed_methods = get_header_list(resp_headers, "access-control-allow-methods");
        let method_wildcard = !include_credentials && allowed_methods.iter().any(|m| m == "*");
        let req_method_upper = req_method_norm.to_ascii_uppercase();
        if !method_wildcard
            && !allowed_methods.iter().any(|m| {
                let m_norm = normalize_method(m);
                m_norm == req_method_norm || m_norm == req_method_upper
            })
        {
            return Err(format!(
                "Method '{req_method_norm}' is not allowed by Access-Control-Allow-Methods"
            ));
        }
    }

    if !unsafe_headers.is_empty() {
        let allowed_headers: Vec<String> = get_header_list(resp_headers, "access-control-allow-headers")
            .into_iter()
            .map(|h| h.to_ascii_lowercase())
            .collect();
        let header_wildcard = !include_credentials && allowed_headers.iter().any(|h| h == "*");

        for raw_hdr in unsafe_headers {
            let hdr = raw_hdr.trim().to_ascii_lowercase();
            if hdr.is_empty() {
                continue;
            }
            // Per Fetch Standard, `authorization` is never matched by wildcard `*`.
            let allowed = allowed_headers.iter().any(|a| a == &hdr)
                || (header_wildcard && hdr != "authorization");
            if !allowed {
                return Err(format!(
                    "Request header '{hdr}' is not allowed by Access-Control-Allow-Headers"
                ));
            }
        }
    }

    Ok(parse_max_age(resp_headers))
}

fn is_forbidden_response_header(lower_name: &str) -> bool {
    matches!(lower_name, "set-cookie" | "set-cookie2")
}

pub fn validate_cors_response(
    mode: RequestMode,
    origin: &str,
    target_url: &str,
    resp_headers: &[(String, String)],
    include_credentials: bool,
) -> CorsCheckResult {
    if mode == RequestMode::Navigate || is_same_origin(origin, target_url) {
        return CorsCheckResult {
            allowed: true,
            opaque: false,
            expose_headers: Vec::new(),
            error: None,
        };
    }

    match mode {
        RequestMode::SameOrigin => CorsCheckResult {
            allowed: false,
            opaque: false,
            expose_headers: Vec::new(),
            error: Some(format!(
                "Cross-origin request from '{origin}' to '{target_url}' blocked in same-origin mode"
            )),
        },
        RequestMode::NoCors => CorsCheckResult {
            allowed: true,
            opaque: true,
            expose_headers: Vec::new(),
            error: None,
        },
        RequestMode::Cors => {
            if let Err(err) = check_acao_and_credentials(resp_headers, origin, include_credentials) {
                return CorsCheckResult {
                    allowed: false,
                    opaque: false,
                    expose_headers: Vec::new(),
                    error: Some(err),
                };
            }

            let raw_expose = get_header_list(resp_headers, "access-control-expose-headers");
            let mut exposed: BTreeSet<String> = BTreeSet::new();
            let mut has_wildcard = false;

            for name in raw_expose {
                let lower = name.to_ascii_lowercase();
                if lower == "*" {
                    if !include_credentials {
                        has_wildcard = true;
                        exposed.insert("*".to_string());
                    }
                } else if !is_forbidden_response_header(&lower) {
                    exposed.insert(lower);
                }
            }

            if has_wildcard {
                for (k, _) in resp_headers {
                    let lower = k.trim().to_ascii_lowercase();
                    if !lower.is_empty() && !is_forbidden_response_header(&lower) {
                        exposed.insert(lower);
                    }
                }
            }

            CorsCheckResult {
                allowed: true,
                opaque: false,
                expose_headers: exposed.into_iter().collect(),
                error: None,
            }
        }
        RequestMode::Navigate => unreachable!(),
    }
}

pub fn is_cors_safelisted_response_header(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "cache-control"
            | "content-language"
            | "content-length"
            | "content-type"
            | "expires"
            | "last-modified"
            | "pragma"
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum PreflightEntryKind {
    Method(String),
    Header(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PreflightCacheKey {
    origin: String,
    url: String,
    include_credentials: bool,
    kind: PreflightEntryKind,
}

#[derive(Clone, Copy, Debug)]
struct PreflightCacheValue {
    expires_at: Instant,
    last_used: u64,
}

#[derive(Debug, Default)]
struct PreflightCacheInner {
    entries: HashMap<PreflightCacheKey, PreflightCacheValue>,
    tick: u64,
}

impl PreflightCacheInner {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn evict_if_needed(&mut self, now: Instant) {
        if self.entries.len() <= PREFLIGHT_CACHE_CAPACITY {
            return;
        }
        self.entries.retain(|_, v| now < v.expires_at);
        while self.entries.len() > PREFLIGHT_CACHE_CAPACITY {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.entries.remove(&k);
                }
                None => break,
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct CorsPreflightCache {
    inner: Mutex<PreflightCacheInner>,
}

impl CorsPreflightCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn lookup(
        &self,
        origin: &str,
        url: &str,
        include_credentials: bool,
        method: &str,
        unsafe_headers: &[String],
    ) -> bool {
        let origin_key = serialize_origin(origin).unwrap_or_else(|| origin.trim().to_string());
        let method_norm = normalize_method(method);
        let now = Instant::now();

        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);

        let method_key = PreflightCacheKey {
            origin: origin_key.clone(),
            url: url.to_string(),
            include_credentials,
            kind: PreflightEntryKind::Method(method_norm.clone()),
        };

        let method_ok = match guard.entries.get(&method_key).copied() {
            Some(val) if now < val.expires_at => {
                let tick = guard.next_tick();
                if let Some(entry) = guard.entries.get_mut(&method_key) {
                    entry.last_used = tick;
                }
                true
            }
            Some(_) => {
                guard.entries.remove(&method_key);
                false
            }
            None => false,
        };

        if unsafe_headers.is_empty() {
            return method_ok;
        }

        if !method_ok && !is_cors_safelisted_method(&method_norm) {
            return false;
        }

        for raw_hdr in unsafe_headers {
            let hdr = raw_hdr.trim().to_ascii_lowercase();
            if hdr.is_empty() {
                continue;
            }
            let hdr_key = PreflightCacheKey {
                origin: origin_key.clone(),
                url: url.to_string(),
                include_credentials,
                kind: PreflightEntryKind::Header(hdr),
            };
            match guard.entries.get(&hdr_key).copied() {
                Some(val) if now < val.expires_at => {
                    let tick = guard.next_tick();
                    if let Some(entry) = guard.entries.get_mut(&hdr_key) {
                        entry.last_used = tick;
                    }
                }
                Some(_) => {
                    guard.entries.remove(&hdr_key);
                    return false;
                }
                None => return false,
            }
        }

        true
    }

    pub fn insert(
        &self,
        origin: &str,
        url: &str,
        include_credentials: bool,
        method: &str,
        unsafe_headers: &[String],
        max_age_secs: u64,
    ) {
        let origin_key = serialize_origin(origin).unwrap_or_else(|| origin.trim().to_string());
        let method_norm = normalize_method(method);
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);

        let method_key = PreflightCacheKey {
            origin: origin_key.clone(),
            url: url.to_string(),
            include_credentials,
            kind: PreflightEntryKind::Method(method_norm),
        };

        let clamped_secs = max_age_secs.min(MAX_PREFLIGHT_AGE_SECS);
        if clamped_secs == 0 {
            guard.entries.remove(&method_key);
            for raw_hdr in unsafe_headers {
                let hdr = raw_hdr.trim().to_ascii_lowercase();
                if !hdr.is_empty() {
                    guard.entries.remove(&PreflightCacheKey {
                        origin: origin_key.clone(),
                        url: url.to_string(),
                        include_credentials,
                        kind: PreflightEntryKind::Header(hdr),
                    });
                }
            }
            return;
        }

        let now = Instant::now();
        let expires_at = now + Duration::from_secs(clamped_secs);
        let tick = guard.next_tick();
        guard.entries.insert(
            method_key,
            PreflightCacheValue {
                expires_at,
                last_used: tick,
            },
        );

        for raw_hdr in unsafe_headers {
            let hdr = raw_hdr.trim().to_ascii_lowercase();
            if hdr.is_empty() {
                continue;
            }
            let tick = guard.next_tick();
            guard.entries.insert(
                PreflightCacheKey {
                    origin: origin_key.clone(),
                    url: url.to_string(),
                    include_credentials,
                    kind: PreflightEntryKind::Header(hdr),
                },
                PreflightCacheValue {
                    expires_at,
                    last_used: tick,
                },
            );
        }

        guard.evict_if_needed(now);
    }

    pub fn clear(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.entries.clear();
        guard.tick = 0;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CspDirective {
    DefaultSrc,
    ScriptSrc,
    ScriptSrcElem,
    StyleSrc,
    StyleSrcElem,
    ImgSrc,
    ConnectSrc,
    FontSrc,
    MediaSrc,
    FrameSrc,
    ChildSrc,
    ObjectSrc,
    BaseUri,
    FormAction,
    FrameAncestors,
    WorkerSrc,
}

impl CspDirective {
    fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "default-src" => Some(Self::DefaultSrc),
            "script-src" => Some(Self::ScriptSrc),
            "script-src-elem" => Some(Self::ScriptSrcElem),
            "style-src" => Some(Self::StyleSrc),
            "style-src-elem" => Some(Self::StyleSrcElem),
            "img-src" => Some(Self::ImgSrc),
            "connect-src" => Some(Self::ConnectSrc),
            "font-src" => Some(Self::FontSrc),
            "media-src" => Some(Self::MediaSrc),
            "frame-src" => Some(Self::FrameSrc),
            "child-src" => Some(Self::ChildSrc),
            "object-src" => Some(Self::ObjectSrc),
            "base-uri" => Some(Self::BaseUri),
            "form-action" => Some(Self::FormAction),
            "frame-ancestors" => Some(Self::FrameAncestors),
            "worker-src" => Some(Self::WorkerSrc),
            _ => None,
        }
    }

    fn fallback_chain(self) -> &'static [CspDirective] {
        match self {
            Self::ScriptSrcElem => &[Self::ScriptSrcElem, Self::ScriptSrc, Self::DefaultSrc],
            Self::ScriptSrc => &[Self::ScriptSrc, Self::DefaultSrc],
            Self::StyleSrcElem => &[Self::StyleSrcElem, Self::StyleSrc, Self::DefaultSrc],
            Self::StyleSrc => &[Self::StyleSrc, Self::DefaultSrc],
            Self::FrameSrc => &[Self::FrameSrc, Self::ChildSrc, Self::DefaultSrc],
            Self::ChildSrc => &[Self::ChildSrc, Self::DefaultSrc],
            Self::WorkerSrc => &[
                Self::WorkerSrc,
                Self::ChildSrc,
                Self::ScriptSrc,
                Self::DefaultSrc,
            ],
            Self::ImgSrc => &[Self::ImgSrc, Self::DefaultSrc],
            Self::ConnectSrc => &[Self::ConnectSrc, Self::DefaultSrc],
            Self::FontSrc => &[Self::FontSrc, Self::DefaultSrc],
            Self::MediaSrc => &[Self::MediaSrc, Self::DefaultSrc],
            Self::ObjectSrc => &[Self::ObjectSrc, Self::DefaultSrc],
            Self::DefaultSrc => &[Self::DefaultSrc],
            Self::BaseUri => &[Self::BaseUri],
            Self::FormAction => &[Self::FormAction],
            Self::FrameAncestors => &[Self::FrameAncestors],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PortSpec {
    Default,
    Wildcard,
    Exact(u16),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HostSource {
    scheme: Option<String>,
    host: String,
    port: PortSpec,
    path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HashAlg {
    Sha256,
    Sha384,
    Sha512,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SourceExpr {
    None,
    SelfOrigin,
    Wildcard,
    UnsafeInline,
    UnsafeEval,
    WasmUnsafeEval,
    UnsafeHashes,
    StrictDynamic,
    Scheme(String),
    Host(HostSource),
    Nonce(String),
    Hash(HashAlg, String),
}

fn is_valid_scheme(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn is_valid_base64_value(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_' | b'='))
}

fn parse_source_expr(token: &str) -> Option<SourceExpr> {
    let t = token.trim();
    if t.is_empty() {
        return None;
    }

    if t.starts_with('\'') {
        if t.len() < 2 || !t.ends_with('\'') {
            return None;
        }
        let inner = &t[1..t.len() - 1];
        if inner.eq_ignore_ascii_case("none") {
            return Some(SourceExpr::None);
        }
        if inner.eq_ignore_ascii_case("self") {
            return Some(SourceExpr::SelfOrigin);
        }
        if inner.eq_ignore_ascii_case("unsafe-inline") {
            return Some(SourceExpr::UnsafeInline);
        }
        if inner.eq_ignore_ascii_case("unsafe-eval") {
            return Some(SourceExpr::UnsafeEval);
        }
        if inner.eq_ignore_ascii_case("wasm-unsafe-eval") {
            return Some(SourceExpr::WasmUnsafeEval);
        }
        if inner.eq_ignore_ascii_case("unsafe-hashes") {
            return Some(SourceExpr::UnsafeHashes);
        }
        if inner.eq_ignore_ascii_case("strict-dynamic") {
            return Some(SourceExpr::StrictDynamic);
        }
        if let Some((prefix, val)) = inner.split_once('-') {
            if prefix.eq_ignore_ascii_case("nonce") {
                return (!val.is_empty()).then(|| SourceExpr::Nonce(val.to_string()));
            }
            if prefix.eq_ignore_ascii_case("sha256") && is_valid_base64_value(val) {
                return Some(SourceExpr::Hash(HashAlg::Sha256, val.to_string()));
            }
            if prefix.eq_ignore_ascii_case("sha384") && is_valid_base64_value(val) {
                return Some(SourceExpr::Hash(HashAlg::Sha384, val.to_string()));
            }
            if prefix.eq_ignore_ascii_case("sha512") && is_valid_base64_value(val) {
                return Some(SourceExpr::Hash(HashAlg::Sha512, val.to_string()));
            }
        }
        return None;
    }

    if t == "*" {
        return Some(SourceExpr::Wildcard);
    }

    if let Some(scheme_part) = t.strip_suffix(':') {
        if !scheme_part.contains('/') && is_valid_scheme(scheme_part) {
            return Some(SourceExpr::Scheme(scheme_part.to_ascii_lowercase()));
        }
    }

    let (scheme, rest) = if let Some((s, r)) = t.split_once("://") {
        if !is_valid_scheme(s) {
            return None;
        }
        (Some(s.to_ascii_lowercase()), r)
    } else {
        (None, t)
    };

    let (authority, path) = match rest.find('/') {
        Some(idx) => {
            let raw_path = &rest[idx..];
            let clean_path = raw_path.split(['?', '#']).next().unwrap_or(raw_path);
            (&rest[..idx], Some(clean_path.to_string()))
        }
        None => (rest, None),
    };

    if authority.is_empty() {
        return None;
    }

    let (host_raw, port) = if authority.starts_with('[') {
        let end = authority.find(']')?;
        let h = &authority[..=end];
        let tail = &authority[end + 1..];
        let p = if tail.is_empty() {
            PortSpec::Default
        } else if let Some(ps) = tail.strip_prefix(':') {
            if ps == "*" {
                PortSpec::Wildcard
            } else {
                PortSpec::Exact(ps.parse::<u16>().ok()?)
            }
        } else {
            return None;
        };
        (h, p)
    } else if let Some((h, ps)) = authority.split_once(':') {
        let p = if ps == "*" {
            PortSpec::Wildcard
        } else {
            PortSpec::Exact(ps.parse::<u16>().ok()?)
        };
        (h, p)
    } else {
        (authority, PortSpec::Default)
    };

    let host = host_raw.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    if host != "*" {
        let check_part = host.strip_prefix("*.").unwrap_or(&host);
        if check_part.is_empty()
            || check_part.contains('*')
            || check_part.bytes().any(|b| b.is_ascii_whitespace() || b == b'\'')
        {
            return None;
        }
    }

    Some(SourceExpr::Host(HostSource {
        scheme,
        host,
        port,
        path,
    }))
}

fn scheme_matches(expected: &str, actual: &str) -> bool {
    expected == actual
        || (expected == "http" && actual == "https")
        || (expected == "ws" && actual == "wss")
}

fn matches_self(url: &ParsedUrl, page_origin: &str) -> bool {
    if url.host.is_empty()
        || matches!(
            url.scheme.as_str(),
            "data" | "blob" | "filesystem" | "javascript" | "about" | "file"
        )
    {
        return false;
    }
    let Some(page) = ParsedUrl::parse(page_origin) else {
        return false;
    };
    if page.host.is_empty() || url.host != page.host {
        return false;
    }

    let scheme_ok = url.scheme == page.scheme
        || (page.scheme == "http" && matches!(url.scheme.as_str(), "https" | "ws" | "wss"))
        || (page.scheme == "https" && url.scheme == "wss")
        || (page.scheme == "ws" && url.scheme == "wss");
    if !scheme_ok {
        return false;
    }

    if is_default_port(url) && is_default_port(&page) {
        return true;
    }
    effective_port(url) == effective_port(&page)
}

fn matches_wildcard(url: &ParsedUrl, page_origin: &str) -> bool {
    if matches!(url.scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp") {
        return true;
    }
    if matches!(
        url.scheme.as_str(),
        "data" | "blob" | "filesystem" | "javascript" | "mediastream"
    ) {
        return false;
    }
    ParsedUrl::parse(page_origin).is_some_and(|p| p.scheme == url.scheme)
}

fn matches_host_source(expr: &HostSource, url: &ParsedUrl, page_origin: &str) -> bool {
    if url.host.is_empty() {
        return false;
    }

    let scheme_ok = match &expr.scheme {
        Some(s) => scheme_matches(s, &url.scheme),
        None => match ParsedUrl::parse(page_origin) {
            Some(page) => scheme_matches(&page.scheme, &url.scheme),
            None => false,
        },
    };
    if !scheme_ok {
        return false;
    }

    let host_ok = if expr.host == "*" {
        true
    } else if let Some(domain) = expr.host.strip_prefix("*.") {
        url.host.len() > domain.len() + 1
            && url.host.ends_with(domain)
            && url.host.as_bytes()[url.host.len() - domain.len() - 1] == b'.'
    } else {
        url.host == expr.host
    };
    if !host_ok {
        return false;
    }

    let port_ok = match expr.port {
        PortSpec::Wildcard => true,
        PortSpec::Exact(p) => effective_port(url) == p,
        PortSpec::Default => is_default_port(url),
    };
    if !port_ok {
        return false;
    }

    if let Some(expr_path) = &expr.path {
        if expr_path.ends_with('/') {
            if !url.path.starts_with(expr_path.as_str()) {
                return false;
            }
        } else if url.path != *expr_path {
            return false;
        }
    }

    true
}

fn normalize_b64_token(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'-' => '+',
            b'_' => '/',
            _ => b as char,
        })
        .collect::<String>()
        .trim_end_matches('=')
        .to_string()
}

fn hash_matches(alg: HashAlg, expected_b64: &str, data: &[u8]) -> bool {
    let actual_b64 = match alg {
        HashAlg::Sha256 => b64_encode(&sha256_bytes(data)),
        HashAlg::Sha384 => b64_encode(&sha384_bytes(data)),
        HashAlg::Sha512 => b64_encode(&sha512_bytes(data)),
    };
    normalize_b64_token(expected_b64) == actual_b64.trim_end_matches('=')
}

#[derive(Clone, Debug)]
pub struct CspPolicy {
    pub report_only: bool,
    directives: HashMap<CspDirective, Vec<SourceExpr>>,
}

impl CspPolicy {
    pub fn parse(header: &str, report_only: bool) -> Self {
        let mut directives: HashMap<CspDirective, Vec<SourceExpr>> = HashMap::new();
        for raw_directive in header.split(';') {
            let trimmed = raw_directive.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut tokens = trimmed.split_ascii_whitespace();
            let Some(name) = tokens.next() else {
                continue;
            };
            let Some(directive) = CspDirective::parse(name) else {
                continue;
            };
            // Per CSP3, duplicate directive names within a single policy are ignored.
            if directives.contains_key(&directive) {
                continue;
            }
            let sources: Vec<SourceExpr> = tokens.filter_map(parse_source_expr).collect();
            directives.insert(directive, sources);
        }
        Self {
            report_only,
            directives,
        }
    }

    pub fn parse_header_list(header: &str, report_only: bool) -> Vec<Self> {
        header
            .split(',')
            .filter_map(|segment| {
                let policy = Self::parse(segment, report_only);
                (!policy.is_empty()).then_some(policy)
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.directives.is_empty()
    }

    fn effective_sources(&self, directive: CspDirective) -> Option<&[SourceExpr]> {
        for candidate in directive.fallback_chain() {
            if let Some(sources) = self.directives.get(candidate) {
                return Some(sources.as_slice());
            }
        }
        None
    }

    fn source_list_allows_url(
        sources: &[SourceExpr],
        url: &ParsedUrl,
        page_origin: &str,
        nonce: Option<&str>,
        check_strict_dynamic: bool,
        parser_inserted: bool,
    ) -> bool {
        if sources.is_empty() {
            return false;
        }
        if sources.len() == 1 && matches!(sources[0], SourceExpr::None) {
            return false;
        }
        if let Some(n) = nonce.filter(|n| !n.is_empty()) {
            if sources
                .iter()
                .any(|expr| matches!(expr, SourceExpr::Nonce(v) if v == n))
            {
                return true;
            }
        }
        if check_strict_dynamic
            && sources
                .iter()
                .any(|expr| matches!(expr, SourceExpr::StrictDynamic))
        {
            // Per W3C CSP3 §6.6.2.1, `'strict-dynamic'` propagates trust to non-parser-inserted
            // scripts created by trusted scripts while ignoring host/scheme/`'self'`/`*` allowlists
            // for parser-inserted scripts without a matching nonce/hash.
            return !parser_inserted;
        }
        for expr in sources {
            let matched = match expr {
                SourceExpr::None
                | SourceExpr::UnsafeInline
                | SourceExpr::UnsafeEval
                | SourceExpr::WasmUnsafeEval
                | SourceExpr::UnsafeHashes
                | SourceExpr::StrictDynamic
                | SourceExpr::Nonce(_)
                | SourceExpr::Hash(_, _) => false,
                SourceExpr::SelfOrigin => matches_self(url, page_origin),
                SourceExpr::Wildcard => matches_wildcard(url, page_origin),
                SourceExpr::Scheme(s) => scheme_matches(s, &url.scheme),
                SourceExpr::Host(h) => matches_host_source(h, url, page_origin),
            };
            if matched {
                return true;
            }
        }
        false
    }

    pub fn allows_script_url(
        &self,
        directive: CspDirective,
        target_url: &str,
        page_origin: &str,
        nonce: Option<&str>,
        parser_inserted: bool,
    ) -> bool {
        let Some(sources) = self.effective_sources(directive) else {
            return true;
        };
        let parsed_url = ParsedUrl::parse(target_url)
            .or_else(|| ParsedUrl::parse(page_origin).and_then(|base| base.resolve(target_url)));
        let Some(parsed_url) = parsed_url else {
            return false;
        };
        let check_strict_dynamic = matches!(
            directive,
            CspDirective::ScriptSrc | CspDirective::ScriptSrcElem | CspDirective::DefaultSrc
        );
        Self::source_list_allows_url(
            sources,
            &parsed_url,
            page_origin,
            nonce,
            check_strict_dynamic,
            parser_inserted,
        )
    }

    #[cfg(test)]
    pub fn allows_url_with_nonce(
        &self,
        directive: CspDirective,
        target_url: &str,
        page_origin: &str,
        nonce: Option<&str>,
    ) -> bool {
        self.allows_script_url(directive, target_url, page_origin, nonce, true)
    }

    #[cfg(test)]
    pub fn allows_url(&self, directive: CspDirective, url: &str, page_origin: &str) -> bool {
        self.allows_url_with_nonce(directive, url, page_origin, None)
    }

    fn allows_inline_for_directive(
        &self,
        directive: CspDirective,
        nonce: Option<&str>,
        text: &str,
        check_strict_dynamic: bool,
    ) -> bool {
        let Some(sources) = self.effective_sources(directive) else {
            return true;
        };
        if sources.is_empty() {
            return false;
        }

        if let Some(n) = nonce.filter(|n| !n.is_empty()) {
            if sources
                .iter()
                .any(|expr| matches!(expr, SourceExpr::Nonce(v) if v == n))
            {
                return true;
            }
        }

        let bytes = text.as_bytes();
        if sources
            .iter()
            .any(|expr| matches!(expr, SourceExpr::Hash(alg, b64) if hash_matches(*alg, b64, bytes)))
        {
            return true;
        }

        let unsafe_inline_suppressed = sources.iter().any(|expr| {
            matches!(expr, SourceExpr::Nonce(_) | SourceExpr::Hash(_, _))
                || (check_strict_dynamic && matches!(expr, SourceExpr::StrictDynamic))
        });

        !unsafe_inline_suppressed
            && sources
                .iter()
                .any(|expr| matches!(expr, SourceExpr::UnsafeInline))
    }

    pub fn allows_inline_script(&self, nonce: Option<&str>, script_text: &str) -> bool {
        self.allows_inline_for_directive(CspDirective::ScriptSrcElem, nonce, script_text, true)
    }

    pub fn allows_inline_style(&self, nonce: Option<&str>, style_text: &str) -> bool {
        self.allows_inline_for_directive(CspDirective::StyleSrcElem, nonce, style_text, false)
    }

    pub fn allows_eval(&self) -> bool {
        let Some(sources) = self.effective_sources(CspDirective::ScriptSrc) else {
            return true;
        };
        sources
            .iter()
            .any(|expr| matches!(expr, SourceExpr::UnsafeEval))
    }

    pub fn allows_frame_ancestor(&self, ancestor_origin: &str, frame_origin: &str) -> bool {
        let Some(sources) = self.directives.get(&CspDirective::FrameAncestors) else {
            return true;
        };
        let Some(parsed_ancestor) = ParsedUrl::parse(ancestor_origin) else {
            return false;
        };
        Self::source_list_allows_url(sources, &parsed_ancestor, frame_origin, None, false, true)
    }

    pub fn has_frame_ancestors(&self) -> bool {
        self.directives.contains_key(&CspDirective::FrameAncestors)
    }
}

#[derive(Clone, Debug, Default)]
pub struct CspPolicySet {
    policies: Vec<CspPolicy>,
}

impl CspPolicySet {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_header(&mut self, header: &str, report_only: bool) {
        self.policies
            .extend(CspPolicy::parse_header_list(header, report_only));
    }

    pub fn add_meta(&mut self, content: &str) {
        for mut policy in CspPolicy::parse_header_list(content, false) {
            // Per CSP3, `<meta>` policies must ignore `frame-ancestors` (and `report-uri`).
            policy.directives.remove(&CspDirective::FrameAncestors);
            if !policy.is_empty() {
                self.policies.push(policy);
            }
        }
    }

    pub fn allows_script_url(
        &self,
        directive: CspDirective,
        target_url: &str,
        page_origin: &str,
        nonce: Option<&str>,
        parser_inserted: bool,
    ) -> bool {
        self.policies
            .iter()
            .filter(|p| !p.report_only)
            .all(|p| p.allows_script_url(directive, target_url, page_origin, nonce, parser_inserted))
    }

    #[cfg(test)]
    pub fn allows_url_with_nonce(
        &self,
        directive: CspDirective,
        target_url: &str,
        page_origin: &str,
        nonce: Option<&str>,
    ) -> bool {
        self.allows_script_url(directive, target_url, page_origin, nonce, true)
    }

    pub fn allows_url(&self, directive: CspDirective, url: &str, page_origin: &str) -> bool {
        self.allows_script_url(directive, url, page_origin, None, true)
    }

    pub fn allows_inline_script(&self, nonce: Option<&str>, script_text: &str) -> bool {
        self.policies
            .iter()
            .filter(|p| !p.report_only)
            .all(|p| p.allows_inline_script(nonce, script_text))
    }

    pub fn allows_inline_style(&self, nonce: Option<&str>, style_text: &str) -> bool {
        self.policies
            .iter()
            .filter(|p| !p.report_only)
            .all(|p| p.allows_inline_style(nonce, style_text))
    }

    pub fn allows_eval(&self) -> bool {
        self.policies
            .iter()
            .filter(|p| !p.report_only)
            .all(CspPolicy::allows_eval)
    }

    pub fn allows_frame_ancestor(&self, ancestor_origin: &str, frame_origin: &str) -> bool {
        self.policies
            .iter()
            .filter(|p| !p.report_only)
            .all(|p| p.allows_frame_ancestor(ancestor_origin, frame_origin))
    }

    pub fn has_enforced_frame_ancestors(&self) -> bool {
        self.policies
            .iter()
            .any(|p| !p.report_only && p.has_frame_ancestors())
    }

    pub fn is_empty(&self) -> bool {
        self.policies.is_empty()
    }
}

pub fn check_x_frame_options(header_val: &str, parent_origin: &str, frame_origin: &str) -> bool {
    let mut require_same_origin = false;
    for part in header_val.split(',') {
        let token = part.trim();
        if token.eq_ignore_ascii_case("deny") {
            return false;
        }
        if token.eq_ignore_ascii_case("sameorigin") {
            require_same_origin = true;
        }
    }
    if require_same_origin {
        is_same_origin(parent_origin, frame_origin)
    } else {
        true
    }
}

const SHA256_IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_compress(state: &mut [u32; 8], block: &[u8]) {
    let mut w = [0u32; 64];
    for (i, word) in w[..16].iter_mut().enumerate() {
        let j = i * 4;
        *word = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut state = SHA256_IV;
    let full_len = (data.len() / 64) * 64;
    for chunk in data[..full_len].chunks_exact(64) {
        sha256_compress(&mut state, chunk);
    }

    let rem = &data[full_len..];
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total_tail = if rem.len() < 56 { 64 } else { 128 };
    let bit_len = (data.len() as u64).wrapping_mul(8);
    tail[total_tail - 8..total_tail].copy_from_slice(&bit_len.to_be_bytes());
    for chunk in tail[..total_tail].chunks_exact(64) {
        sha256_compress(&mut state, chunk);
    }

    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

const SHA384_IV: [u64; 8] = [
    0xcbbb9d5dc1059ed8, 0x629a292a367cd507, 0x9159015a3070dd17, 0x152fecd8f70e5939,
    0x67332667ffc00b31, 0x8eb44a8768581511, 0xdb0c2e0d64f98fa7, 0x47b5481dbefa4fa4,
];

const SHA512_IV: [u64; 8] = [
    0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
    0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
];

const SHA512_K: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
    0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
    0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
    0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
    0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
    0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
    0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
    0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
    0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
    0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
    0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
    0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
    0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

fn sha512_compress(state: &mut [u64; 8], block: &[u8]) {
    let mut w = [0u64; 80];
    for (i, word) in w[..16].iter_mut().enumerate() {
        let j = i * 8;
        *word = u64::from_be_bytes([
            block[j],
            block[j + 1],
            block[j + 2],
            block[j + 3],
            block[j + 4],
            block[j + 5],
            block[j + 6],
            block[j + 7],
        ]);
    }
    for i in 16..80 {
        let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
        let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..80 {
        let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA512_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

fn sha512_core(mut state: [u64; 8], data: &[u8]) -> [u64; 8] {
    let full_len = (data.len() / 128) * 128;
    for chunk in data[..full_len].chunks_exact(128) {
        sha512_compress(&mut state, chunk);
    }

    let rem = &data[full_len..];
    let mut tail = [0u8; 256];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total_tail = if rem.len() < 112 { 128 } else { 256 };
    let bit_len = (data.len() as u128).wrapping_mul(8);
    tail[total_tail - 16..total_tail].copy_from_slice(&bit_len.to_be_bytes());
    for chunk in tail[..total_tail].chunks_exact(128) {
        sha512_compress(&mut state, chunk);
    }
    state
}

fn sha384_bytes(data: &[u8]) -> [u8; 48] {
    let state = sha512_core(SHA384_IV, data);
    let mut out = [0u8; 48];
    for (i, word) in state[..6].iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn sha512_bytes(data: &[u8]) -> [u8; 64] {
    let state = sha512_core(SHA512_IV, data);
    let mut out = [0u8; 64];
    for (i, word) in state.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdrs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn phase4a_cors_wpt_preflight_credentials_opaque_and_cache() {
        assert_eq!(RequestMode::parse("cors"), RequestMode::Cors);
        assert_eq!(RequestMode::parse("NO-CORS"), RequestMode::NoCors);
        assert_eq!(RequestMode::parse("same-origin"), RequestMode::SameOrigin);
        assert_eq!(RequestMode::parse("navigate"), RequestMode::Navigate);
        assert_eq!(RequestMode::parse("unknown"), RequestMode::Cors);
        assert_eq!(RequestMode::Cors.as_sec_fetch_mode(), "cors");
        assert_eq!(RequestMode::NoCors.as_sec_fetch_mode(), "no-cors");
        assert_eq!(RequestMode::SameOrigin.as_sec_fetch_mode(), "same-origin");
        assert_eq!(RequestMode::Navigate.as_sec_fetch_mode(), "navigate");

        assert!(is_same_origin("https://Example.COM:443", "https://example.com/api"));
        assert!(is_same_origin("http://localhost:80/a", "http://localhost/b"));
        assert!(is_same_origin(
            "https://example.com",
            "blob:https://example.com/550e8400-e29b-41d4-a716-446655440000"
        ));
        assert!(!is_same_origin("http://example.com", "https://example.com"));
        assert!(!is_same_origin("https://example.com:8443", "https://example.com"));
        assert!(!is_same_origin("https://a.example.com", "https://example.com"));
        assert!(!is_same_origin("null", "null"));
        assert!(!is_same_origin("data:text/html,a", "data:text/html,b"));

        assert!(is_cors_safelisted_method("GET"));
        assert!(is_cors_safelisted_method("head"));
        assert!(is_cors_safelisted_method("POST"));
        assert!(!is_cors_safelisted_method("PUT"));
        assert!(!is_cors_safelisted_method("DELETE"));
        assert!(!is_cors_safelisted_method("PATCH"));

        assert!(is_cors_safelisted_request_header("Accept", "application/json, */*;q=0.8"));
        assert!(is_cors_safelisted_request_header("Accept-Language", "en-US, en;q=0.9"));
        assert!(is_cors_safelisted_request_header("Content-Language", "vi-VN"));
        assert!(is_cors_safelisted_request_header("Content-Type", "text/plain; charset=utf-8"));
        assert!(is_cors_safelisted_request_header(
            "content-type",
            "application/x-www-form-urlencoded"
        ));
        assert!(is_cors_safelisted_request_header("content-type", "multipart/form-data; boundary=abc"));
        assert!(!is_cors_safelisted_request_header("Content-Type", "application/json"));
        assert!(!is_cors_safelisted_request_header(
            "Content-Type",
            "text/plain; charset=\"utf-8\""
        ));
        assert!(!is_cors_safelisted_request_header("Accept-Language", &"a".repeat(129)));
        assert!(!is_cors_safelisted_request_header("Accept-Language", "en-US (bad)"));
        assert!(!is_cors_safelisted_request_header("Authorization", "Bearer tok"));

        let req_hdrs = hdrs(&[
            ("Accept", "*/*"),
            ("X-Custom", "1"),
            ("Authorization", "Bearer xyz"),
            ("x-custom", "2"),
            ("Content-Type", "application/json"),
        ]);
        assert_eq!(
            cors_unsafe_request_header_names(&req_hdrs),
            vec!["authorization", "content-type", "x-custom"]
        );

        let origin = "https://app.example.com";
        let api = "https://api.other.test/v1/items";
        assert!(!needs_cors_preflight(RequestMode::Cors, "GET", &hdrs(&[("Accept", "*/*")]), origin, api));
        assert!(!needs_cors_preflight(
            RequestMode::Cors,
            "POST",
            &hdrs(&[("Content-Type", "text/plain; charset=utf-8")]),
            origin,
            api
        ));
        assert!(needs_cors_preflight(RequestMode::Cors, "PUT", &[], origin, api));
        assert!(needs_cors_preflight(
            RequestMode::Cors,
            "POST",
            &hdrs(&[("Content-Type", "application/json")]),
            origin,
            api
        ));
        assert!(!needs_cors_preflight(
            RequestMode::Cors,
            "DELETE",
            &hdrs(&[("Authorization", "Bearer x")]),
            origin,
            "https://app.example.com/local"
        ));
        assert!(!needs_cors_preflight(RequestMode::NoCors, "PUT", &req_hdrs, origin, api));
        assert!(!needs_cors_preflight(RequestMode::SameOrigin, "PUT", &req_hdrs, origin, api));
        assert!(!needs_cors_preflight(RequestMode::Navigate, "PUT", &req_hdrs, origin, api));

        let preflight_ok = hdrs(&[
            ("Access-Control-Allow-Origin", "*"),
            ("Access-Control-Allow-Methods", "PUT, DELETE"),
            ("Access-Control-Allow-Headers", "*"),
            ("Access-Control-Max-Age", "999999"),
        ]);
        assert_eq!(
            validate_cors_preflight(204, &preflight_ok, origin, "PUT", &["x-custom".into()], false),
            Ok(86_400)
        );
        assert!(validate_cors_preflight(302, &preflight_ok, origin, "PUT", &[], false).is_err());
        assert!(validate_cors_preflight(
            200,
            &preflight_ok,
            origin,
            "PUT",
            &["authorization".into()],
            false
        )
        .is_err());
        assert!(validate_cors_preflight(200, &preflight_ok, origin, "PUT", &[], true).is_err());

        let preflight_creds = hdrs(&[
            ("Access-Control-Allow-Origin", "https://app.example.com"),
            ("Access-Control-Allow-Credentials", "true"),
            ("Access-Control-Allow-Methods", "PUT"),
            ("Access-Control-Allow-Headers", "Authorization, X-Custom"),
            ("Access-Control-Max-Age", "600"),
        ]);
        assert_eq!(
            validate_cors_preflight(
                200,
                &preflight_creds,
                origin,
                "PUT",
                &["authorization".into(), "x-custom".into()],
                true
            ),
            Ok(600)
        );

        let preflight_bad_creds_case = hdrs(&[
            ("Access-Control-Allow-Origin", "https://app.example.com"),
            ("Access-Control-Allow-Credentials", "TRUE"),
            ("Access-Control-Allow-Methods", "PUT"),
        ]);
        assert!(validate_cors_preflight(200, &preflight_bad_creds_case, origin, "PUT", &[], true).is_err());

        let preflight_zero = hdrs(&[
            ("Access-Control-Allow-Origin", "*"),
            ("Access-Control-Allow-Methods", "*"),
            ("Access-Control-Max-Age", "-1"),
        ]);
        assert_eq!(
            validate_cors_preflight(200, &preflight_zero, origin, "DELETE", &[], false),
            Ok(0)
        );

        let nav = validate_cors_response(RequestMode::Navigate, origin, api, &[], true);
        assert!(nav.allowed && !nav.opaque);

        let same = validate_cors_response(
            RequestMode::SameOrigin,
            origin,
            "https://app.example.com/data",
            &[],
            true,
        );
        assert!(same.allowed && !same.opaque);

        let blocked_same = validate_cors_response(RequestMode::SameOrigin, origin, api, &[], false);
        assert!(!blocked_same.allowed && blocked_same.error.is_some());

        let opaque = validate_cors_response(RequestMode::NoCors, origin, api, &[], false);
        assert!(opaque.allowed && opaque.opaque && opaque.expose_headers.is_empty());

        let star_resp = hdrs(&[
            ("Access-Control-Allow-Origin", "*"),
            ("Access-Control-Expose-Headers", "*"),
            ("X-Trace-Id", "abc"),
            ("Set-Cookie", "sid=secret"),
        ]);
        let ok_star = validate_cors_response(RequestMode::Cors, origin, api, &star_resp, false);
        assert!(ok_star.allowed && !ok_star.opaque);
        assert!(ok_star.expose_headers.iter().any(|h| h == "x-trace-id"));
        assert!(!ok_star.expose_headers.iter().any(|h| h == "set-cookie"));

        let bad_star_creds = validate_cors_response(RequestMode::Cors, origin, api, &star_resp, true);
        assert!(!bad_star_creds.allowed && bad_star_creds.error.is_some());

        let cred_resp = hdrs(&[
            ("Access-Control-Allow-Origin", "https://app.example.com"),
            ("Access-Control-Allow-Credentials", "true"),
            ("Access-Control-Expose-Headers", "*, X-Rate-Limit, Set-Cookie"),
            ("X-Hidden", "nope"),
        ]);
        let ok_cred = validate_cors_response(RequestMode::Cors, origin, api, &cred_resp, true);
        assert!(ok_cred.allowed && !ok_cred.opaque);
        assert_eq!(ok_cred.expose_headers, vec!["x-rate-limit"]);

        for h in [
            "Cache-Control",
            "Content-Language",
            "Content-Length",
            "Content-Type",
            "Expires",
            "Last-Modified",
            "Pragma",
        ] {
            assert!(is_cors_safelisted_response_header(h));
        }
        assert!(!is_cors_safelisted_response_header("X-Custom"));
        assert!(!is_cors_safelisted_response_header("Set-Cookie"));

        let cache = CorsPreflightCache::new();
        assert!(!cache.lookup(origin, api, false, "PUT", &["x-a".into()]));
        cache.insert(origin, api, false, "PUT", &["x-a".into(), "x-b".into()], 60);
        assert!(cache.lookup(origin, api, false, "PUT", &["x-a".into(), "x-b".into()]));
        assert!(cache.lookup(origin, api, false, "PUT", &["x-a".into()]));
        assert!(!cache.lookup(origin, api, false, "PUT", &["x-c".into()]));
        assert!(!cache.lookup(origin, api, false, "DELETE", &["x-a".into()]));
        assert!(!cache.lookup(origin, api, true, "PUT", &["x-a".into()]));
        cache.insert(origin, api, false, "PUT", &["x-a".into()], 0);
        assert!(!cache.lookup(origin, api, false, "PUT", &["x-a".into()]));
        cache.insert(origin, api, false, "PATCH", &[], 60);
        assert!(cache.lookup(origin, api, false, "PATCH", &[]));
        cache.clear();
        assert!(!cache.lookup(origin, api, false, "PATCH", &[]));
    }

    #[test]
    fn phase4a_csp3_directives_nonces_sha256_eval_meta_and_frame_ancestors() {
        assert_eq!(
            b64_encode(&sha256_bytes(b"")),
            "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="
        );
        assert_eq!(
            b64_encode(&sha256_bytes(b"abc")),
            "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0="
        );
        let alert_sha256 = b64_encode(&sha256_bytes(b"alert(1)"));
        assert_eq!(alert_sha256, "bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI=");
        assert_eq!(
            b64_encode(&sha384_bytes(b"alert(1)")),
            "HT2E9NfWiuQ/w1PRai+hTyqW16NIoCGA/m8VQDUopfAtcz6YQjtsMmQd5uRbVDpW"
        );
        assert_eq!(
            b64_encode(&sha512_bytes(b"body{color:red}")),
            "fmZ7KIvKJWaEORLQ2z2++C7Hlc1fyYRXraeMLFwi38W00+Az3xZ+yFQsve16eKZwL0+yPrJQ0W/s+IT2XZ3i0Q=="
        );

        let page = "https://app.example.com/index.html";

        let policy = CspPolicy::parse(
            "default-src 'self'; \
             script-src https://*.cdn.example.com:*/js/ https://exact.test/app.js; \
             img-src * data:; \
             connect-src wss: https://api.example.com:8443; \
             child-src https://child.example.com; \
             object-src 'none'; \
             default-src *",
            false,
        );
        assert!(!policy.is_empty());

        // Duplicate `default-src *` must be ignored (first `default-src 'self'` wins).
        assert!(policy.allows_url(CspDirective::FontSrc, "https://app.example.com/a.woff2", page));
        assert!(!policy.allows_url(CspDirective::FontSrc, "https://other.test/a.woff2", page));

        // ScriptSrcElem -> ScriptSrc fallback, wildcards, ports, and path matching.
        assert!(policy.allows_url(
            CspDirective::ScriptSrcElem,
            "https://v1.cdn.example.com:8443/js/main.js",
            page
        ));
        assert!(!policy.allows_url(
            CspDirective::ScriptSrcElem,
            "https://cdn.example.com/js/main.js",
            page
        ));
        assert!(!policy.allows_url(
            CspDirective::ScriptSrcElem,
            "https://v1.cdn.example.com/js2/main.js",
            page
        ));
        assert!(policy.allows_url(
            CspDirective::ScriptSrcElem,
            "https://exact.test/app.js?v=2",
            page
        ));
        assert!(!policy.allows_url(
            CspDirective::ScriptSrcElem,
            "https://exact.test/app.js.bak",
            page
        ));

        // Wildcard `*` allows network schemes, NOT `blob:`, while explicit `data:` is allowed.
        assert!(policy.allows_url(CspDirective::ImgSrc, "https://any.example/pic.png", page));
        assert!(policy.allows_url(CspDirective::ImgSrc, "data:image/png;base64,AA==", page));
        assert!(!policy.allows_url(
            CspDirective::ImgSrc,
            "blob:https://app.example.com/1234",
            page
        ));

        // FrameSrc -> ChildSrc and WorkerSrc -> ChildSrc -> ScriptSrc fallback.
        assert!(policy.allows_url(CspDirective::FrameSrc, "https://child.example.com/f", page));
        assert!(!policy.allows_url(CspDirective::FrameSrc, "https://app.example.com/f", page));
        assert!(policy.allows_url(CspDirective::WorkerSrc, "https://child.example.com/w.js", page));

        // ObjectSrc `'none'` blocks everything including `'self'`.
        assert!(!policy.allows_url(CspDirective::ObjectSrc, "https://app.example.com/a.swf", page));

        // ConnectSrc scheme and explicit port.
        assert!(policy.allows_url(CspDirective::ConnectSrc, "wss://stream.test/ws", page));
        assert!(!policy.allows_url(CspDirective::ConnectSrc, "ws://stream.test/ws", page));
        assert!(policy.allows_url(CspDirective::ConnectSrc, "https://api.example.com:8443/v1", page));
        assert!(!policy.allows_url(CspDirective::ConnectSrc, "https://api.example.com/v1", page));

        // BaseUri, FormAction, and FrameAncestors NEVER fall back to `default-src`.
        assert!(policy.allows_url(CspDirective::BaseUri, "https://other.test/", page));
        assert!(policy.allows_url(CspDirective::FormAction, "https://other.test/post", page));
        assert!(!policy.has_frame_ancestors());
        assert!(policy.allows_frame_ancestor("https://other.test", page));

        // Nonce & SHA-256 suppress `'unsafe-inline'`.
        let inline_policy = CspPolicy::parse(
            &format!(
                "script-src 'unsafe-inline' 'nonce-Secret123' 'sha256-{alert_sha256}'; \
                 style-src 'unsafe-inline'"
            ),
            false,
        );
        assert!(!inline_policy.allows_inline_script(None, "evil()"));
        assert!(inline_policy.allows_inline_script(Some("Secret123"), "evil()"));
        assert!(!inline_policy.allows_inline_script(Some("secret123"), "evil()"));
        assert!(inline_policy.allows_inline_script(None, "alert(1)"));
        assert!(inline_policy.allows_inline_style(None, "body{color:red}"));
        assert!(!inline_policy.allows_eval());

        let eval_policy = CspPolicy::parse("default-src 'self' 'unsafe-eval'", false);
        assert!(eval_policy.allows_eval());
        let eval_override = CspPolicy::parse("default-src 'unsafe-eval'; script-src 'self'", false);
        assert!(!eval_override.allows_eval());

        // CspPolicySet intersection, report-only non-enforcement, `<meta>` frame-ancestors ignore.
        let mut set = CspPolicySet::new();
        assert!(set.is_empty());
        set.add_header("default-src 'self' https://a.test, script-src 'self' https://b.test", false);
        set.add_header("default-src 'none'; frame-ancestors 'none'", true);
        assert!(set.allows_url(CspDirective::ScriptSrc, "https://app.example.com/a.js", page));
        assert!(!set.allows_url(CspDirective::ScriptSrc, "https://a.test/a.js", page));
        assert!(!set.allows_url(CspDirective::ScriptSrc, "https://b.test/b.js", page));
        assert!(!set.has_enforced_frame_ancestors());

        set.add_meta("frame-ancestors 'none'; report-uri /report; img-src 'self'");
        assert!(!set.has_enforced_frame_ancestors());
        assert!(set.allows_frame_ancestor("https://embedder.test", page));
        assert!(!set.allows_url(CspDirective::ImgSrc, "https://a.test/img.png", page));
        assert!(set.allows_url(CspDirective::ImgSrc, "https://app.example.com/img.png", page));

        set.add_header("frame-ancestors 'self' https://trusted.parent", false);
        assert!(set.has_enforced_frame_ancestors());
        assert!(set.allows_frame_ancestor("https://app.example.com", page));
        assert!(set.allows_frame_ancestor("https://trusted.parent", page));
        assert!(!set.allows_frame_ancestor("https://evil.parent", page));

        assert!(!check_x_frame_options("DENY", "https://app.example.com", page));
        assert!(check_x_frame_options("SAMEORIGIN", "https://app.example.com", page));
        assert!(!check_x_frame_options("SAMEORIGIN", "https://evil.parent", page));
        assert!(!check_x_frame_options("SAMEORIGIN, DENY", "https://app.example.com", page));
        assert!(check_x_frame_options("", "https://evil.parent", page));
    }

    #[test]
    fn phase8_csp3_strict_dynamic_nonced_external_and_cors_method_casing() {
        let page = "https://app.example.com/index.html";

        // CSP3 §6.6.2.1: `'strict-dynamic'` ignores host/scheme/`'self'`/`*` allowlists and requires nonce.
        let strict_policy = CspPolicy::parse(
            "script-src 'strict-dynamic' 'nonce-Tok42' 'wasm-unsafe-eval' 'unsafe-hashes' 'self' https: * https://cdn.example.com",
            false,
        );
        assert!(!strict_policy.allows_eval());
        assert!(!strict_policy.allows_url(
            CspDirective::ScriptSrcElem,
            "https://app.example.com/local.js",
            page
        ));
        assert!(!strict_policy.allows_url(
            CspDirective::ScriptSrc,
            "https://cdn.example.com/lib.js",
            page
        ));
        assert!(strict_policy.allows_url_with_nonce(
            CspDirective::ScriptSrcElem,
            "https://unlisted.third-party.test/boot.js",
            page,
            Some("Tok42")
        ));
        assert!(!strict_policy.allows_url_with_nonce(
            CspDirective::ScriptSrcElem,
            "https://unlisted.third-party.test/boot.js",
            page,
            Some("tok42")
        ));
        assert!(!strict_policy.allows_url_with_nonce(
            CspDirective::ScriptSrcElem,
            "https://app.example.com/local.js",
            page,
            None
        ));

        // `'strict-dynamic'` in `default-src` applies to scripts but does not break `img-src`.
        let default_strict = CspPolicy::parse(
            "default-src 'self' 'strict-dynamic' 'nonce-Def99'",
            false,
        );
        assert!(!default_strict.allows_url(
            CspDirective::ScriptSrcElem,
            "https://app.example.com/app.js",
            page
        ));
        assert!(default_strict.allows_url_with_nonce(
            CspDirective::ScriptSrcElem,
            "https://cdn.other/app.js",
            page,
            Some("Def99")
        ));
        assert!(default_strict.allows_url(
            CspDirective::ImgSrc,
            "https://app.example.com/logo.png",
            page
        ));

        // Without `'strict-dynamic'`, matching nonce still allows external scripts and stylesheets.
        let nonced_policy = CspPolicy::parse(
            "script-src 'self' 'nonce-Scr1'; style-src 'self' 'nonce-Sty2'",
            false,
        );
        assert!(nonced_policy.allows_url(
            CspDirective::ScriptSrcElem,
            "https://app.example.com/a.js",
            page
        ));
        assert!(!nonced_policy.allows_url(
            CspDirective::ScriptSrcElem,
            "https://other.test/a.js",
            page
        ));
        assert!(nonced_policy.allows_url_with_nonce(
            CspDirective::ScriptSrcElem,
            "https://other.test/a.js",
            page,
            Some("Scr1")
        ));
        assert!(nonced_policy.allows_url_with_nonce(
            CspDirective::StyleSrcElem,
            "https://fonts.other.test/a.css",
            page,
            Some("Sty2")
        ));
        assert!(!nonced_policy.allows_url_with_nonce(
            CspDirective::StyleSrcElem,
            "https://fonts.other.test/a.css",
            page,
            None
        ));

        // CspPolicySet intersection with nonces and report-only exclusion.
        let mut set = CspPolicySet::new();
        set.add_header("script-src 'strict-dynamic' 'nonce-Shared' https://a.test", false);
        set.add_header("script-src 'nonce-Shared' https://b.test", false);
        set.add_header("script-src 'none'", true);
        assert!(!set.allows_url_with_nonce(
            CspDirective::ScriptSrcElem,
            "https://a.test/x.js",
            page,
            None
        ));
        assert!(set.allows_url_with_nonce(
            CspDirective::ScriptSrcElem,
            "https://c.test/x.js",
            page,
            Some("Shared")
        ));

        // CORS preflight method casing: lowercase `patch`/`delete` match uppercased ACAM and vice versa.
        let origin = "https://app.example.com";
        let acam_upper = hdrs(&[
            ("Access-Control-Allow-Origin", origin),
            ("Access-Control-Allow-Methods", "GET, POST, PATCH, DELETE, CUSTOM"),
        ]);
        assert!(validate_cors_preflight(204, &acam_upper, origin, "patch", &[], false).is_ok());
        assert!(validate_cors_preflight(204, &acam_upper, origin, "PATCH", &[], false).is_ok());
        assert!(validate_cors_preflight(204, &acam_upper, origin, "delete", &[], false).is_ok());
        assert!(validate_cors_preflight(204, &acam_upper, origin, "custom", &[], false).is_ok());
        assert!(validate_cors_preflight(204, &acam_upper, origin, "PUT", &[], false).is_err());

        let acam_lower = hdrs(&[
            ("Access-Control-Allow-Origin", origin),
            ("Access-Control-Allow-Methods", "patch, delete"),
        ]);
        assert!(validate_cors_preflight(200, &acam_lower, origin, "PATCH", &[], false).is_ok());
        assert!(validate_cors_preflight(200, &acam_lower, origin, "DELETE", &[], false).is_ok());
    }
}
