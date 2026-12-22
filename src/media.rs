use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

pub const STATE_RUN: u8 = 0;
pub const STATE_PAUSED: u8 = 1;
pub const STATE_DONE: u8 = 2;
pub const STATE_STOPPED: u8 = 3;

const MIN_VIDEO_BYTES: i64 = 262_144;
const MAX_PLAYLIST_BYTES: usize = 512 * 1024;
const MAX_ITEMS: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Video,
    Audio,
    Hls,
}

#[derive(Clone, Debug)]
pub struct MediaItem {
    pub url: String,
    pub canonical: String,
    pub kind: Kind,
    pub ext: String,
    pub title: String,
    pub quality: String,
    pub size: i64,
    pub duration: f64,
    pub referer: String,
    pub origin: String,
    pub ua: String,
}

impl MediaItem {
    pub fn display_label(&self) -> String {
        let mut meta = Vec::new();
        if !self.quality.is_empty() {
            meta.push(self.quality.clone());
        }
        if self.size > 0 {
            meta.push(crate::app::dl::size(self.size as f64));
        } else if self.duration > 0.0 {
            meta.push(fmt_dur(self.duration));
        }
        let name = if self.title.is_empty() {
            url_title(&self.url)
        } else {
            self.title.clone()
        };
        if meta.is_empty() {
            name
        } else {
            format!("{}  ·  {name}", meta.join(" · "))
        }
    }

    pub fn badge(&self) -> &'static str {
        if self.kind == Kind::Hls {
            return "HLS";
        }
        match self.ext.as_str() {
            "mp4" => "MP4",
            "webm" => "WEBM",
            "mkv" => "MKV",
            "mov" => "MOV",
            "m4v" => "M4V",
            "mp3" => "MP3",
            "m4a" => "M4A",
            "aac" => "AAC",
            "ogg" => "OGG",
            "flac" => "FLAC",
            "wav" => "WAV",
            "ts" => "TS",
            _ => "MEDIA",
        }
    }
}

pub struct Job {
    pub got: AtomicI64,
    pub total: AtomicI64,
    pub state: AtomicU8,
    pub paused: AtomicBool,
    pub canceled: AtomicBool,
    pub path: PathBuf,
    pub host: String,
    pub why: Mutex<&'static str>,
}

impl Job {
    pub fn set_why(&self, msg: &'static str) {
        if let Ok(mut w) = self.why.lock() {
            *w = msg;
        }
    }
    pub fn why(&self) -> &'static str {
        self.why.lock().map(|w| *w).unwrap_or("Koneksi terputus")
    }
}

#[derive(Clone, Debug)]
pub struct DomMedia {
    pub src: String,
    pub kind: Kind,
    pub height: u32,
    pub duration: f64,
}

#[derive(Clone, Debug)]
pub struct HlsMedia {
    pub segments: Vec<String>,
    pub init_map: Option<String>,
    pub duration: f64,
    pub encrypted: bool,
}

fn fmt_dur(secs: f64) -> String {
    let t = secs.round().max(0.0) as u64;
    let (h, m, s) = (t / 3600, (t % 3600) / 60, t % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn split_url_parts(url: &str) -> (&str, &str) {
    let no_frag = url.split('#').next().unwrap_or(url);
    match no_frag.split_once('?') {
        Some((p, q)) => (p, q),
        None => (no_frag, ""),
    }
}

fn url_ext(url: &str) -> String {
    let (path, _) = split_url_parts(url);
    let seg = path.rsplit('/').next().unwrap_or("");
    match seg.rsplit_once('.') {
        Some((_, e)) => e.to_ascii_lowercase(),
        None => String::new(),
    }
}

fn url_title(url: &str) -> String {
    let (path, _) = split_url_parts(url);
    let seg = path.rsplit('/').next().unwrap_or("").trim();
    let stem = seg.rsplit_once('.').map_or(seg, |(s, _)| s);
    let decoded = percent_decode(stem);
    let clean = decoded.trim();
    if clean.is_empty() || clean == "videoplayback" || clean.len() < 2 {
        crate::store::host_of(url).to_string()
    } else {
        clean.chars().take(72).collect()
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(hex) = std::str::from_utf8(&b[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query
        .split('&')
        .find_map(|p| p.strip_prefix(name)?.strip_prefix('='))
        .map(percent_decode)
}

fn strip_range_params(url: &str) -> (String, String) {
    let (base, query) = split_url_parts(url);
    if query.is_empty() {
        return (base.to_string(), base.to_string());
    }
    let kept: Vec<&str> = query
        .split('&')
        .filter(|p| {
            let k = p.split('=').next().unwrap_or("").to_ascii_lowercase();
            !matches!(k.as_str(), "range" | "rn" | "rbuf")
        })
        .collect();
    let clean_url = if kept.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
    let host = crate::store::host_of(url).to_ascii_lowercase();
    let canonical = if host.contains("googlevideo.com") && base.contains("/videoplayback") {
        let id = query_param(query, "id").unwrap_or_default();
        let itag = query_param(query, "itag").unwrap_or_default();
        let mime = query_param(query, "mime").unwrap_or_default();
        format!("gv:{id}:{itag}:{mime}")
    } else {
        clean_url.clone()
    };
    (clean_url, canonical)
}

fn parse_total_size(content_range: &str, content_length: &str, query: &str) -> i64 {
    if let Some((_, total)) = content_range.rsplit_once('/') {
        if let Ok(n) = total.trim().parse::<i64>() {
            if n > 0 {
                return n;
            }
        }
    }
    if let Ok(n) = content_length.trim().parse::<i64>() {
        if n > 0 {
            return n;
        }
    }
    if let Some(clen) = query_param(query, "clen") {
        if let Ok(n) = clen.trim().parse::<i64>() {
            if n > 0 {
                return n;
            }
        }
    }
    0
}

fn disposition_filename(header: &str) -> Option<String> {
    let low = header.to_ascii_lowercase();
    if let Some(pos) = low.find("filename*=") {
        let rest = &header[pos + 10..];
        let val = rest.split(';').next().unwrap_or("").trim().trim_matches('"');
        let encoded = val.split_once("''").map_or(val, |(_, v)| v);
        let decoded = percent_decode(encoded);
        if !decoded.trim().is_empty() {
            return Some(decoded.trim().to_string());
        }
    }
    if let Some(pos) = low.find("filename=") {
        let rest = &header[pos + 9..];
        let val = rest.split(';').next().unwrap_or("").trim().trim_matches('"');
        if !val.is_empty() {
            return Some(val.to_string());
        }
    }
    None
}

fn ext_for_mime(mime: &str, fallback_ext: &str, kind: Kind) -> String {
    let m = mime.to_ascii_lowercase();
    if kind == Kind::Hls {
        return "ts".into();
    }
    let from_mime = if m.contains("webm") {
        "webm"
    } else if m.contains("mp4") || m.contains("m4v") {
        if kind == Kind::Audio { "m4a" } else { "mp4" }
    } else if m.contains("quicktime") {
        "mov"
    } else if m.contains("matroska") {
        "mkv"
    } else if m.contains("mpeg") && kind == Kind::Audio {
        "mp3"
    } else if m.contains("aac") {
        "aac"
    } else if m.contains("ogg") {
        "ogg"
    } else if m.contains("flac") {
        "flac"
    } else if m.contains("wav") {
        "wav"
    } else {
        ""
    };
    if !from_mime.is_empty() {
        return from_mime.into();
    }
    match fallback_ext {
        "mp4" | "webm" | "mkv" | "mov" | "m4v" | "mp3" | "m4a" | "aac" | "ogg" | "flac" | "wav" => {
            fallback_ext.into()
        }
        _ if kind == Kind::Audio => "m4a".into(),
        _ => "mp4".into(),
    }
}

fn parse_itag_quality(itag: &str) -> &'static str {
    match itag {
        "18" => "360p",
        "22" => "720p",
        "37" | "137" | "248" | "299" | "399" => "1080p",
        "136" | "247" | "298" | "398" => "720p",
        "135" | "244" | "397" => "480p",
        "134" | "243" | "396" => "360p",
        "133" | "242" | "395" => "240p",
        "160" | "278" | "394" => "144p",
        "271" | "313" | "400" => "1440p",
        "315" | "401" => "2160p",
        _ => "",
    }
}

#[allow(clippy::too_many_arguments)]
pub fn classify_response(
    url: &str,
    status: i32,
    content_type: &str,
    content_length: &str,
    content_range: &str,
    content_disp: &str,
    referer: &str,
    origin: &str,
    ua: &str,
) -> Option<MediaItem> {
    if !(status == 200 || status == 206) {
        return None;
    }
    let low_url = url.to_ascii_lowercase();
    if !(low_url.starts_with("http://") || low_url.starts_with("https://")) {
        return None;
    }
    let (_, query) = split_url_parts(url);
    let path_ext = url_ext(url);
    if matches!(path_ext.as_str(), "ts" | "m4s" | "vtt" | "srt" | "key" | "jpg" | "jpeg" | "png" | "webp" | "gif" | "svg" | "js" | "css" | "json" | "html" | "wasm") {
        return None;
    }
    let ct_raw = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if ct_raw == "video/mp2t" || ct_raw.starts_with("text/") || ct_raw.starts_with("image/") {
        return None;
    }
    let is_gv = low_url.contains("googlevideo.com/videoplayback");
    let effective_mime = if is_gv {
        query_param(query, "mime").unwrap_or(ct_raw.clone()).to_ascii_lowercase()
    } else {
        ct_raw.clone()
    };

    let is_hls = path_ext == "m3u8"
        || effective_mime.contains("mpegurl")
        || ct_raw.contains("mpegurl");

    let kind = if is_hls {
        Kind::Hls
    } else if effective_mime.starts_with("video/")
        || (matches!(ct_raw.as_str(), "" | "application/octet-stream")
            && matches!(path_ext.as_str(), "mp4" | "webm" | "mkv" | "mov" | "m4v"))
    {
        Kind::Video
    } else if effective_mime.starts_with("audio/")
        || (matches!(ct_raw.as_str(), "" | "application/octet-stream")
            && matches!(path_ext.as_str(), "mp3" | "m4a" | "aac" | "ogg" | "flac" | "wav"))
    {
        Kind::Audio
    } else {
        return None;
    };

    let size = parse_total_size(content_range, content_length, query);
    if kind == Kind::Video && !is_gv && size > 0 && size < MIN_VIDEO_BYTES {
        return None;
    }
    if kind == Kind::Audio && !is_gv && size > 0 && size < 32_768 {
        return None;
    }

    let (clean_url, canonical) = strip_range_params(url);
    let ext = ext_for_mime(&effective_mime, &path_ext, kind);
    let quality = if is_gv {
        query_param(query, "itag").map(|it| parse_itag_quality(&it).to_string()).unwrap_or_default()
    } else {
        String::new()
    };
    let disp_name = disposition_filename(content_disp).map(|f| {
        f.rsplit_once('.').map_or(f.clone(), |(s, _)| s.to_string())
    });
    let title = disp_name.unwrap_or_else(|| {
        if is_gv {
            if kind == Kind::Audio { "Audio".into() } else { "Video".into() }
        } else {
            url_title(&clean_url)
        }
    });

    Some(MediaItem {
        url: clean_url,
        canonical,
        kind,
        ext,
        title,
        quality,
        size,
        duration: 0.0,
        referer: referer.into(),
        origin: origin.into(),
        ua: ua.into(),
    })
}

fn quality_rank(q: &str) -> u32 {
    q.trim_end_matches('p').parse::<u32>().unwrap_or(0)
}

fn sort_items(list: &mut Vec<MediaItem>) {
    list.sort_by(|a, b| {
        let ka = match a.kind { Kind::Video => 0, Kind::Hls => 1, Kind::Audio => 2 };
        let kb = match b.kind { Kind::Video => 0, Kind::Hls => 1, Kind::Audio => 2 };
        ka.cmp(&kb)
            .then_with(|| quality_rank(&b.quality).cmp(&quality_rank(&a.quality)))
            .then_with(|| b.size.cmp(&a.size))
    });
    if list.len() > MAX_ITEMS {
        list.truncate(MAX_ITEMS);
    }
}

pub fn merge_item(list: &mut Vec<MediaItem>, item: MediaItem) {
    if let Some(existing) = list.iter_mut().find(|m| m.canonical == item.canonical) {
        if item.size > existing.size {
            existing.size = item.size;
        }
        if existing.quality.is_empty() && !item.quality.is_empty() {
            existing.quality = item.quality;
        }
        if item.duration > existing.duration {
            existing.duration = item.duration;
        }
        if (existing.title.is_empty() || existing.title == "Video" || existing.title == "Audio") && !item.title.is_empty() {
            existing.title = item.title;
        }
        if existing.referer.is_empty() && !item.referer.is_empty() {
            existing.referer = item.referer;
        }
        if existing.origin.is_empty() && !item.origin.is_empty() {
            existing.origin = item.origin;
        }
        if existing.ua.is_empty() && !item.ua.is_empty() {
            existing.ua = item.ua;
        }
        sort_items(list);
        return;
    }
    list.push(item);
    sort_items(list);
}

pub fn parse_dom_message(raw: &str) -> Option<(String, Vec<DomMedia>)> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    if v.get("__madify_media").and_then(|b| b.as_bool()) != Some(true) {
        return None;
    }
    let title = v.get("title").and_then(|t| t.as_str()).unwrap_or("").trim().to_string();
    let arr = v.get("items").and_then(|a| a.as_array())?;
    let mut items = Vec::new();
    for entry in arr.iter().take(24) {
        let src = entry.get("src").and_then(|s| s.as_str()).unwrap_or("").trim().to_string();
        let kind = match entry.get("kind").and_then(|k| k.as_str()) {
            Some("audio") => Kind::Audio,
            _ => Kind::Video,
        };
        let height = entry.get("h").and_then(|n| n.as_u64()).unwrap_or(0) as u32;
        let duration = entry.get("d").and_then(|n| n.as_f64()).filter(|d| d.is_finite() && *d > 0.0).unwrap_or(0.0);
        items.push(DomMedia { src, kind, height, duration });
    }
    Some((title, items))
}

pub fn enrich_from_dom(list: &mut Vec<MediaItem>, page_title: &str, dom_items: &[DomMedia], referer: &str) {
    let clean_title = page_title.trim();
    if !clean_title.is_empty() {
        for m in list.iter_mut() {
            if m.title.is_empty() || m.title == "Video" || m.title == "Audio" || m.title == crate::store::host_of(&m.url) {
                m.title = clean_title.chars().take(72).collect();
            }
        }
    }
    for d in dom_items {
        let q = if d.height > 0 { format!("{}p", d.height) } else { String::new() };
        if d.src.starts_with("http://") || d.src.starts_with("https://") {
            let (clean_url, canonical) = strip_range_params(&d.src);
            if let Some(m) = list.iter_mut().find(|m| m.canonical == canonical) {
                if !q.is_empty() && m.quality.is_empty() {
                    m.quality = q;
                }
                if d.duration > m.duration {
                    m.duration = d.duration;
                }
                continue;
            }
            let ext = url_ext(&clean_url);
            let kind = if ext == "m3u8" { Kind::Hls } else { d.kind };
            let ext = ext_for_mime("", &ext, kind);
            let title = if !clean_title.is_empty() {
                clean_title.chars().take(72).collect()
            } else {
                url_title(&clean_url)
            };
            merge_item(
                list,
                MediaItem {
                    url: clean_url,
                    canonical,
                    kind,
                    ext,
                    title,
                    quality: q,
                    size: 0,
                    duration: d.duration,
                    referer: referer.into(),
                    origin: origin_of(referer),
                    ua: String::new(),
                },
            );
        } else if !q.is_empty() || d.duration > 0.0 {
            for m in list.iter_mut().filter(|m| m.kind == d.kind || m.kind == Kind::Hls) {
                if m.duration == 0.0 && d.duration > 0.0 {
                    m.duration = d.duration;
                }
                if m.quality.is_empty() && !q.is_empty() && d.kind == Kind::Video && m.kind == Kind::Video {
                    m.quality = q.clone();
                }
            }
        }
    }
    sort_items(list);
}

fn origin_of(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return String::new() };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() { String::new() } else { format!("{scheme}://{host}") }
}

pub fn resolve_url(base: &str, rel: &str) -> String {
    let rel = rel.trim();
    if rel.starts_with("http://") || rel.starts_with("https://") {
        return rel.to_string();
    }
    let Some((scheme, rest)) = base.split_once("://") else { return rel.to_string() };
    if rel.starts_with("//") {
        return format!("{scheme}:{rel}");
    }
    let (auth, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].split(['?', '#']).next().unwrap_or("/")),
        None => (rest.split(['?', '#']).next().unwrap_or(rest), "/"),
    };
    let joined = if rel.starts_with('/') {
        rel.to_string()
    } else {
        let dir = match path.rfind('/') {
            Some(idx) => &path[..=idx],
            None => "/",
        };
        format!("{dir}{rel}")
    };
    let (jpath, jquery) = split_url_parts(&joined);
    let mut stack = Vec::new();
    for seg in jpath.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s),
        }
    }
    let norm = format!("/{}", stack.join("/"));
    if jquery.is_empty() {
        format!("{scheme}://{auth}{norm}")
    } else {
        format!("{scheme}://{auth}{norm}?{jquery}")
    }
}

fn attr_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=");
    let pos = line.find(&needle)?;
    let rest = &line[pos + needle.len()..];
    if let Some(quoted) = rest.strip_prefix('"') {
        quoted.split('"').next()
    } else {
        rest.split(',').next()
    }
}

pub fn parse_hls_master(base_url: &str, text: &str) -> Vec<(String, String, u64)> {
    let mut out = Vec::new();
    let mut pending: Option<(String, u64)> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(info) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let bw = attr_value(info, "BANDWIDTH").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            let q = attr_value(info, "RESOLUTION")
                .and_then(|res| res.split_once('x').map(|(_, h)| format!("{h}p")))
                .unwrap_or_default();
            pending = Some((q, bw));
        } else if !line.starts_with('#') {
            if let Some((q, bw)) = pending.take() {
                out.push((resolve_url(base_url, line), q, bw));
            }
        }
    }
    out.sort_by(|a, b| quality_rank(&b.1).cmp(&quality_rank(&a.1)).then_with(|| b.2.cmp(&a.2)));
    out
}

pub fn parse_hls_media(base_url: &str, text: &str) -> HlsMedia {
    let mut segments = Vec::new();
    let mut init_map = None;
    let mut duration = 0.0;
    let mut encrypted = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            let num = info.split(',').next().unwrap_or("0").trim();
            if let Ok(d) = num.parse::<f64>() {
                if d.is_finite() && d > 0.0 {
                    duration += d;
                }
            }
        } else if let Some(map) = line.strip_prefix("#EXT-X-MAP:") {
            if let Some(uri) = attr_value(map, "URI") {
                init_map = Some(resolve_url(base_url, uri));
            }
        } else if let Some(key) = line.strip_prefix("#EXT-X-KEY:") {
            if let Some(method) = attr_value(key, "METHOD") {
                if !method.eq_ignore_ascii_case("NONE") {
                    encrypted = true;
                }
            }
        } else if !line.starts_with('#') {
            segments.push(resolve_url(base_url, line));
        }
    }
    HlsMedia { segments, init_map, duration, encrypted }
}

fn sanitize_hdr(v: &str) -> String {
    v.chars().filter(|c| *c != '\r' && *c != '\n').collect()
}

fn build_headers(item: &MediaItem, range_from: Option<i64>) -> String {
    let mut h = String::new();
    let rf = sanitize_hdr(&item.referer);
    if !rf.is_empty() {
        h.push_str(&format!("Referer: {rf}\r\n"));
    }
    let og = sanitize_hdr(&item.origin);
    if !og.is_empty() {
        h.push_str(&format!("Origin: {og}\r\n"));
    }
    if let Some(start) = range_from {
        h.push_str(&format!("Range: bytes={start}-\r\n"));
    }
    h
}

pub fn probe_hls(item: &MediaItem) -> Vec<MediaItem> {
    if item.kind != Kind::Hls {
        return Vec::new();
    }
    let hdrs = build_headers(item, None);
    let Ok(bytes) = crate::google::http_max("GET", &item.url, &hdrs, &[], MAX_PLAYLIST_BYTES) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    if text.contains("#EXT-X-STREAM-INF:") {
        let variants = parse_hls_master(&item.url, &text);
        let mut out = Vec::new();
        for (url, q, _) in variants.into_iter().take(6) {
            let (clean_url, canonical) = strip_range_params(&url);
            let mut v = item.clone();
            v.url = clean_url;
            v.canonical = canonical;
            v.quality = q;
            out.push(v);
        }
        return out;
    }
    let media = parse_hls_media(&item.url, &text);
    if media.duration > 0.0 && !media.segments.is_empty() {
        let mut updated = item.clone();
        updated.duration = media.duration;
        return vec![updated];
    }
    Vec::new()
}

pub fn downloads_dir() -> PathBuf {
    let known = unsafe { SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) }
        .ok()
        .map(|p| unsafe {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as _));
            PathBuf::from(s)
        })
        .filter(|p| !p.as_os_str().is_empty());
    known.unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_else(|| ".".into())).join("Downloads")
    })
}

pub fn sanitize_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
            out.push('_');
        } else {
            out.push(c);
        }
    }
    let trimmed = out.trim_matches([' ', '.']);
    let capped: String = trimmed.chars().take(80).collect();
    if capped.is_empty() { "media".into() } else { capped }
}

fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    for n in 1..1000 {
        let p = dir.join(format!("{stem} ({n}).{ext}"));
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem}_{}.{ext}", crate::store::now()))
}

struct WinH(*mut c_void);
impl Drop for WinH {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn parse_url_host_path(url: &str) -> Result<(bool, String, u16, String), &'static str> {
    let (scheme, rest) = url.split_once("://").ok_or("Koneksi terputus")?;
    let tls = scheme.eq_ignore_ascii_case("https");
    if !tls && !scheme.eq_ignore_ascii_case("http") {
        return Err("Server menolak unduhan ini");
    }
    let (host_port, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| "Koneksi terputus")?),
        None => (host_port, if tls { 443 } else { 80 }),
    };
    Ok((tls, host.to_string(), port, if path.is_empty() { "/".into() } else { path.to_string() }))
}

fn query_content_length(req: *mut c_void) -> i64 {
    let mut buf = [0u16; 32];
    let mut size = (buf.len() * 2) as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(buf.as_mut_ptr() as *mut _),
            &mut size,
            std::ptr::null_mut(),
        )
    };
    if ok.is_err() {
        return 0;
    }
    let len = (size as usize / 2).min(buf.len());
    String::from_utf16_lossy(&buf[..len])
        .trim_end_matches('\0')
        .trim()
        .parse::<i64>()
        .unwrap_or(0)
}

fn wait_while_paused(job: &Job) -> bool {
    if !job.paused.load(Ordering::Relaxed) {
        return !job.canceled.load(Ordering::Relaxed);
    }
    job.state.store(STATE_PAUSED, Ordering::Relaxed);
    while job.paused.load(Ordering::Relaxed) {
        if job.canceled.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    if job.canceled.load(Ordering::Relaxed) {
        return false;
    }
    job.state.store(STATE_RUN, Ordering::Relaxed);
    true
}

fn stream_into_writer(
    url: &str,
    ua: &str,
    headers: &str,
    writer: &mut BufWriter<File>,
    job: &Job,
    known_total: Option<i64>,
) -> Result<i64, &'static str> {
    let (tls, host, port, path) = parse_url_host_path(url)?;
    let agent = if ua.trim().is_empty() { "Madify".to_string() } else { sanitize_hdr(ua) };
    unsafe {
        let s = WinH(WinHttpOpen(&HSTRING::from(agent), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if s.0.is_null() {
            return Err("Koneksi terputus");
        }
        let _ = WinHttpSetTimeouts(s.0, 10_000, 10_000, 30_000, 30_000);
        let c = WinH(WinHttpConnect(s.0, &HSTRING::from(host), port, 0));
        if c.0.is_null() {
            return Err("Koneksi terputus");
        }
        let flags = if tls { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let r = WinH(WinHttpOpenRequest(c.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags));
        if r.0.is_null() {
            return Err("Koneksi terputus");
        }
        let h: Vec<u16> = headers.encode_utf16().collect();
        WinHttpSendRequest(r.0, (!h.is_empty()).then_some(&h[..]), None, 0, 0, 0).map_err(|_| "Koneksi terputus")?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).map_err(|_| "Koneksi terputus")?;
        let (mut code, mut n) = (0u32, 4u32);
        WinHttpQueryHeaders(
            r.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut code as *mut _ as *mut _),
            &mut n,
            std::ptr::null_mut(),
        )
        .map_err(|_| "Koneksi terputus")?;
        if code != 200 && code != 206 {
            return Err("Server menolak unduhan ini");
        }
        if let Some(t) = known_total {
            if t > 0 {
                job.total.store(t, Ordering::Relaxed);
            }
        } else {
            let cl = query_content_length(r.0);
            if cl > 0 {
                job.total.store(cl, Ordering::Relaxed);
            }
        }
        let mut buf = [0u8; 65_536];
        let mut read_total = 0i64;
        loop {
            if !wait_while_paused(job) {
                return Err("Dibatalkan");
            }
            let mut got = 0u32;
            WinHttpReadData(r.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut got).map_err(|_| "Koneksi terputus")?;
            if got == 0 {
                break;
            }
            writer.write_all(&buf[..got as usize]).map_err(|_| "Berkas gagal ditulis")?;
            read_total += got as i64;
            job.got.fetch_add(got as i64, Ordering::Relaxed);
        }
        Ok(read_total)
    }
}

fn download_direct(item: &MediaItem, part: &Path, job: &Job) -> Result<(), &'static str> {
    let file = OpenOptions::new().create(true).write(true).truncate(true).open(part).map_err(|_| "Berkas gagal ditulis")?;
    let mut writer = BufWriter::with_capacity(65_536, file.try_clone().map_err(|_| "Berkas gagal ditulis")?);
    let mut offset = 0i64;
    let total = (item.size > 0).then_some(item.size);
    loop {
        if !wait_while_paused(job) {
            return Err("Dibatalkan");
        }
        let range = (offset > 0).then_some(offset);
        let hdrs = build_headers(item, range);
        match stream_into_writer(&item.url, &item.ua, &hdrs, &mut writer, job, total) {
            Ok(_bytes) => {
                writer.flush().map_err(|_| "Berkas gagal ditulis")?;
                let _ = file.sync_data();
                return Ok(());
            }
            Err("Dibatalkan") => return Err("Dibatalkan"),
            Err(e) if job.paused.load(Ordering::Relaxed) => {
                offset = job.got.load(Ordering::Relaxed);
                let _ = e;
                continue;
            }
            Err(e) => return Err(e),
        }
    }
}

fn download_hls(item: &MediaItem, part: &Path, job: &Job) -> Result<(), &'static str> {
    let hdrs = build_headers(item, None);
    let raw = crate::google::http_max("GET", &item.url, &hdrs, &[], MAX_PLAYLIST_BYTES).map_err(|_| "Koneksi terputus")?;
    let text = String::from_utf8_lossy(&raw);
    let (playlist_url, playlist_text) = if text.contains("#EXT-X-STREAM-INF:") {
        let variants = parse_hls_master(&item.url, &text);
        let (best_url, _, _) = variants.into_iter().next().ok_or("Unduhan media gagal.")?;
        let raw_sub = crate::google::http_max("GET", &best_url, &hdrs, &[], MAX_PLAYLIST_BYTES).map_err(|_| "Koneksi terputus")?;
        (best_url, String::from_utf8_lossy(&raw_sub).into_owned())
    } else {
        (item.url.clone(), text.into_owned())
    };
    let media = parse_hls_media(&playlist_url, &playlist_text);
    if media.encrypted {
        return Err("Aliran media ini dilindungi DRM.");
    }
    if media.segments.is_empty() {
        return Err("Unduhan media gagal.");
    }
    let file = OpenOptions::new().create(true).write(true).truncate(true).open(part).map_err(|_| "Berkas gagal ditulis")?;
    let mut writer = BufWriter::with_capacity(65_536, file);
    if let Some(init_url) = &media.init_map {
        if !wait_while_paused(job) {
            return Err("Dibatalkan");
        }
        stream_into_writer(init_url, &item.ua, &hdrs, &mut writer, job, Some(0))?;
    }
    let seg_count = media.segments.len() as i64;
    for (idx, seg_url) in media.segments.iter().enumerate() {
        if !wait_while_paused(job) {
            return Err("Dibatalkan");
        }
        stream_into_writer(seg_url, &item.ua, &hdrs, &mut writer, job, Some(0))?;
        let done = (idx + 1) as i64;
        let got = job.got.load(Ordering::Relaxed);
        if got > 0 && done > 0 {
            job.total.store(got * seg_count / done, Ordering::Relaxed);
        }
    }
    writer.flush().map_err(|_| "Berkas gagal ditulis")?;
    Ok(())
}

pub fn start_download(item: MediaItem) -> Arc<Job> {
    let dir = downloads_dir();
    let _ = std::fs::create_dir_all(&dir);
    let base_name = if item.title.is_empty() { url_title(&item.url) } else { item.title.clone() };
    let stem = if !item.quality.is_empty() {
        sanitize_filename(&format!("{base_name}_{}", item.quality))
    } else {
        sanitize_filename(&base_name)
    };
    let final_path = unique_path(&dir, &stem, &item.ext);
    let part_path = PathBuf::from(format!("{}.part", final_path.display()));
    let host = crate::store::host_of(&item.url).to_string();
    let job = Arc::new(Job {
        got: AtomicI64::new(0),
        total: AtomicI64::new(item.size.max(0)),
        state: AtomicU8::new(STATE_RUN),
        paused: AtomicBool::new(false),
        canceled: AtomicBool::new(false),
        path: final_path.clone(),
        host,
        why: Mutex::new(""),
    });
    let worker = job.clone();
    std::thread::spawn(move || {
        let res = match item.kind {
            Kind::Hls => download_hls(&item, &part_path, &worker),
            Kind::Video | Kind::Audio => download_direct(&item, &part_path, &worker),
        };
        match res {
            Ok(()) => {
                if std::fs::rename(&part_path, &final_path).is_ok() {
                    let got = worker.got.load(Ordering::Relaxed);
                    worker.total.store(got, Ordering::Relaxed);
                    worker.state.store(STATE_DONE, Ordering::Relaxed);
                } else {
                    let _ = std::fs::remove_file(&part_path);
                    worker.set_why("Berkas gagal ditulis");
                    worker.state.store(STATE_STOPPED, Ordering::Relaxed);
                }
            }
            Err(why) => {
                let _ = std::fs::remove_file(&part_path);
                worker.set_why(why);
                worker.state.store(STATE_STOPPED, Ordering::Relaxed);
            }
        }
    });
    job
}

pub const MEDIA_JS: &str = r#"(()=>{try{
if(window.__madify_media_hook)return;
window.__madify_media_hook=true;
let last='';let timer=null;
const report=()=>{try{
  const items=[];
  for(const el of document.querySelectorAll('video,audio')){
    const kind=el.tagName==='AUDIO'?'audio':'video';
    const src=(el.currentSrc||el.src||'').trim();
    const w=el.videoWidth||0,h=el.videoHeight||0;
    const d=Number.isFinite(el.duration)?el.duration:0;
    if(src||h>0||d>0)items.push({src,kind,w,h,d});
    if(items.length>=20)break;
  }
  const sig=JSON.stringify({t:document.title||'',i:items});
  if(items.length&&sig!==last){
    last=sig;
    window.chrome&&window.chrome.webview&&window.chrome.webview.postMessage({__madify_media:true,title:document.title||'',items});
  }
}catch(e){}};
const kick=()=>{if(timer)clearTimeout(timer);timer=setTimeout(report,400);};
document.addEventListener('loadedmetadata',kick,true);
document.addEventListener('play',kick,true);
document.addEventListener('DOMContentLoaded',kick);
new MutationObserver(kick).observe(document.documentElement,{childList:true,subtree:true});
}catch(e){}})()"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_direct_and_hls_responses() {
        let mp4 = classify_response(
            "https://cdn.example.com/clip/movie.mp4",
            200,
            "video/mp4",
            "5242880",
            "",
            "",
            "https://example.com/watch",
            "https://example.com",
            "UA",
        )
        .unwrap();
        assert_eq!(mp4.kind, Kind::Video);
        assert_eq!(mp4.ext, "mp4");
        assert_eq!(mp4.size, 5_242_880);

        let webm = classify_response(
            "https://cdn.example.com/v/stream",
            206,
            "video/webm; codecs=\"vp9\"",
            "1024",
            "bytes 0-1023/9999999",
            "attachment; filename=\"demo_video.webm\"",
            "",
            "",
            "",
        )
        .unwrap();
        assert_eq!(webm.kind, Kind::Video);
        assert_eq!(webm.ext, "webm");
        assert_eq!(webm.size, 9_999_999);
        assert_eq!(webm.title, "demo_video");

        let hls = classify_response(
            "https://cdn.example.com/live/master.m3u8?token=1",
            200,
            "application/vnd.apple.mpegurl",
            "",
            "",
            "",
            "",
            "",
            "",
        )
        .unwrap();
        assert_eq!(hls.kind, Kind::Hls);

        assert!(classify_response("https://cdn.example.com/seg1.ts", 200, "video/mp2t", "900000", "", "", "", "", "").is_none());
        assert!(classify_response("https://cdn.example.com/tiny.mp4", 200, "video/mp4", "40000", "", "", "", "", "").is_none());
        assert!(classify_response("https://cdn.example.com/index.html", 200, "text/html", "50000", "", "", "", "", "").is_none());
    }

    #[test]
    fn dedupes_googlevideo_range_requests() {
        let a = classify_response(
            "https://rr1.googlevideo.com/videoplayback?id=abc&itag=22&mime=video%2Fmp4&clen=4200000&range=0-999&rn=1",
            206,
            "video/mp4",
            "1000",
            "",
            "",
            "https://www.youtube.com/",
            "https://www.youtube.com",
            "UA",
        )
        .unwrap();
        let b = classify_response(
            "https://rr1.googlevideo.com/videoplayback?id=abc&itag=22&mime=video%2Fmp4&clen=4200000&range=1000-1999&rn=2&rbuf=5",
            206,
            "video/mp4",
            "1000",
            "",
            "",
            "https://www.youtube.com/",
            "https://www.youtube.com",
            "UA",
        )
        .unwrap();
        assert_eq!(a.canonical, b.canonical);
        assert_eq!(a.quality, "720p");
        assert!(!a.url.contains("range="));
        assert!(!b.url.contains("rn="));
        let mut list = Vec::new();
        merge_item(&mut list, a);
        merge_item(&mut list, b);
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn resolves_relative_hls_urls() {
        assert_eq!(
            resolve_url("https://cdn.example.com/a/b/master.m3u8?x=1", "../720/index.m3u8"),
            "https://cdn.example.com/a/720/index.m3u8"
        );
        assert_eq!(
            resolve_url("https://cdn.example.com/a/b/master.m3u8", "/root/seg.ts"),
            "https://cdn.example.com/root/seg.ts"
        );
        assert_eq!(
            resolve_url("https://cdn.example.com/a/b/master.m3u8", "https://other.test/v.ts"),
            "https://other.test/v.ts"
        );
    }

    #[test]
    fn parses_hls_master_and_media_playlists() {
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\n360/list.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1280x720\n720/list.m3u8\n";
        let vars = parse_hls_master("https://cdn.example.com/v/master.m3u8", master);
        assert_eq!(vars.len(), 2);
        assert_eq!(vars[0].1, "720p");
        assert_eq!(vars[0].0, "https://cdn.example.com/v/720/list.m3u8");

        let media = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:4.5,\nseg1.m4s\n#EXTINF:5.5,\nseg2.m4s\n";
        let parsed = parse_hls_media("https://cdn.example.com/v/720/list.m3u8", media);
        assert!(!parsed.encrypted);
        assert_eq!(parsed.init_map.as_deref(), Some("https://cdn.example.com/v/720/init.mp4"));
        assert_eq!(parsed.segments.len(), 2);
        assert!((parsed.duration - 10.0).abs() < 0.01);

        let drm = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:4.0,\nseg1.ts\n";
        assert!(parse_hls_media("https://cdn.example.com/list.m3u8", drm).encrypted);
    }

    #[test]
    fn sanitizes_media_filenames() {
        assert_eq!(sanitize_filename("My:Video/Name*Test?.mp4"), "My_Video_Name_Test_.mp4");
        assert_eq!(sanitize_filename("   ...  "), "media");
    }
}
