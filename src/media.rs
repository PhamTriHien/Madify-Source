use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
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

pub const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const MIN_VIDEO_BYTES: i64 = 262_144;
const MAX_PLAYLIST_BYTES: usize = 512 * 1024;
const MAX_PLAYER_BYTES: usize = 2 * 1024 * 1024;
const MAX_ITEMS: usize = 24;
const GV_CHUNK: i64 = 4 * 1024 * 1024;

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
    pub cookie: String,
    pub playing: bool,
    pub audio_url: Option<String>,
    pub audio_size: i64,
}

impl MediaItem {
    pub fn display_label(&self) -> String {
        let mut meta = Vec::new();
        if !self.quality.is_empty() {
            meta.push(self.quality.clone());
        }
        let total = self.size.max(0) + self.audio_size.max(0);
        if total > 0 {
            meta.push(crate::app::dl::size(total as f64));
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
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub playing: bool,
    pub title: String,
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
    let no_frag = url.split('#').next().unwrap_or(url);
    let (base, query) = split_url_parts(no_frag);
    if query.is_empty() {
        return (base.to_string(), base.to_string());
    }
    let host = crate::store::host_of(no_frag).to_ascii_lowercase();
    if host.contains("googlevideo.com") && base.contains("/videoplayback") {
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
        let id = query_param(query, "id").unwrap_or_default();
        let itag = query_param(query, "itag").unwrap_or_default();
        let mime = query_param(query, "mime").unwrap_or_default();
        return (clean_url, format!("gv:{id}:{itag}:{mime}"));
    }
    (no_frag.to_string(), no_frag.to_string())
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

#[allow(dead_code)]
pub fn infer_mime_from_url(url: &str, is_video: bool) -> &'static str {
    let ext = if let Some((_, after_scheme)) = url.split_once("://") {
        match after_scheme.find('/') {
            Some(i) => url_ext(&after_scheme[i..]),
            None => String::new(),
        }
    } else {
        url_ext(url)
    };
    match ext.as_str() {
        "webm" => if is_video { "video/webm" } else { "audio/webm" },
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "ogv" => "video/ogg",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "m3u8" => "application/vnd.apple.mpegurl",
        "mpd" => "application/dash+xml",
        _ => if is_video { "video/mp4" } else { "audio/mpeg" },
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
    cookie: &str,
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
        cookie: cookie.into(),
        playing: false,
        audio_url: None,
        audio_size: 0,
    })
}

fn resolution_label(w: u32, h: u32) -> String {
    let dim = if w > 0 && h > 0 { w.min(h) } else { h };
    if dim > 0 { format!("{dim}p") } else { String::new() }
}

fn clean_page_title(t: &str) -> String {
    let mut s = t.trim();
    for suffix in [" - YouTube", " | TikTok", " - TikTok", " — TikTok"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            if !stripped.trim().is_empty() {
                s = stripped.trim();
                break;
            }
        }
    }
    s.chars().take(72).collect()
}

fn is_generic_title(title: &str, url: &str) -> bool {
    let t = title.trim();
    t.is_empty() || t == "Video" || t == "Audio" || t == crate::store::host_of(url)
}

fn quality_rank(q: &str) -> (u32, u32) {
    if let Some((res, fps)) = q.split_once('p') {
        let h = res.parse::<u32>().unwrap_or(0);
        let f = if fps.is_empty() { 30 } else { fps.parse::<u32>().unwrap_or(30) };
        (h, f)
    } else if let Some(k) = q.strip_suffix('k').or_else(|| q.strip_suffix('K')) {
        (k.parse::<u32>().unwrap_or(0), 0)
    } else {
        (0, 0)
    }
}

fn sort_items(list: &mut Vec<MediaItem>) {
    list.sort_by(|a, b| {
        b.playing
            .cmp(&a.playing)
            .then_with(|| {
                let ka = match a.kind { Kind::Video => 0, Kind::Hls => 1, Kind::Audio => 2 };
                let kb = match b.kind { Kind::Video => 0, Kind::Hls => 1, Kind::Audio => 2 };
                ka.cmp(&kb)
            })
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
        if is_generic_title(&existing.title, &existing.url) && !is_generic_title(&item.title, &item.url) {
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
        if !item.cookie.is_empty() {
            existing.cookie = item.cookie;
        }
        existing.playing |= item.playing;
        if existing.audio_url.is_none() && item.audio_url.is_some() {
            existing.audio_url = item.audio_url;
            existing.audio_size = item.audio_size;
        }
        sort_items(list);
        return;
    }
    list.push(item);
    sort_items(list);
}

pub fn parse_dom_message(raw: &str) -> Option<(String, String, Vec<DomMedia>)> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    if v.get("__madify_media").and_then(|b| b.as_bool()) != Some(true) {
        return None;
    }
    let title = v.get("title").and_then(|t| t.as_str()).unwrap_or("").trim().to_string();
    let ua = v.get("ua").and_then(|t| t.as_str()).unwrap_or("").trim().to_string();
    let arr = v.get("items").and_then(|a| a.as_array())?;
    let mut items = Vec::new();
    for entry in arr.iter().take(24) {
        let src = entry.get("src").and_then(|s| s.as_str()).unwrap_or("").trim().to_string();
        let kind = match entry.get("kind").and_then(|k| k.as_str()) {
            Some("audio") => Kind::Audio,
            Some("hls") => Kind::Hls,
            _ => Kind::Video,
        };
        let width = entry.get("w").and_then(|n| n.as_u64()).unwrap_or(0) as u32;
        let height = entry.get("h").and_then(|n| n.as_u64()).unwrap_or(0) as u32;
        let duration = entry.get("d").and_then(|n| n.as_f64()).filter(|d| d.is_finite() && *d > 0.0).unwrap_or(0.0);
        let playing = entry.get("p").and_then(|n| n.as_u64()).unwrap_or(0) != 0
            || entry.get("p").and_then(|b| b.as_bool()).unwrap_or(false);
        let item_title = entry.get("t").and_then(|s| s.as_str()).unwrap_or("").trim().chars().take(72).collect();
        items.push(DomMedia { src, kind, width, height, duration, playing, title: item_title });
    }
    Some((title, ua, items))
}

pub fn enrich_from_dom(list: &mut Vec<MediaItem>, page_title: &str, ua: &str, dom_items: &[DomMedia], referer: &str) {
    let clean_title = clean_page_title(page_title);
    for d in dom_items {
        let q = resolution_label(d.width, d.height);
        let best_title = if !d.title.is_empty() {
            d.title.clone()
        } else {
            clean_title.clone()
        };
        if d.src.starts_with("http://") || d.src.starts_with("https://") {
            let (clean_url, canonical) = strip_range_params(&d.src);
            let (dpath, _) = split_url_parts(&clean_url);
            let idx = list.iter().position(|m| m.canonical == canonical).or_else(|| {
                (dpath.len() >= 16)
                    .then(|| list.iter().position(|m| split_url_parts(&m.url).0 == dpath))
                    .flatten()
            });
            if let Some(m) = idx.map(|i| &mut list[i]) {
                if !q.is_empty() && m.quality.is_empty() {
                    m.quality = q;
                }
                if d.duration > m.duration {
                    m.duration = d.duration;
                }
                if d.playing {
                    m.playing = true;
                }
                if !d.title.is_empty() && is_generic_title(&m.title, &m.url) {
                    m.title = d.title.clone();
                } else if !clean_title.is_empty() && is_generic_title(&m.title, &m.url) {
                    m.title = clean_title.clone();
                }
                if m.ua.is_empty() && !ua.is_empty() {
                    m.ua = ua.to_string();
                }
                continue;
            }
            let ext = url_ext(&clean_url);
            let kind = if ext == "m3u8" { Kind::Hls } else { d.kind };
            let ext = ext_for_mime("", &ext, kind);
            let title = if !best_title.is_empty() {
                best_title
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
                    origin: String::new(),
                    ua: ua.into(),
                    cookie: String::new(),
                    playing: d.playing,
                    audio_url: None,
                    audio_size: 0,
                },
            );
        } else if (!q.is_empty() || d.duration > 0.0 || d.playing) && list.len() <= 8 {
            for m in list.iter_mut().filter(|m| m.kind == d.kind || m.kind == Kind::Hls) {
                if m.duration == 0.0 && d.duration > 0.0 {
                    m.duration = d.duration;
                }
                if m.quality.is_empty() && !q.is_empty() && d.kind == Kind::Video && m.kind == Kind::Video {
                    m.quality = q.clone();
                }
                if !clean_title.is_empty() && is_generic_title(&m.title, &m.url) {
                    m.title = clean_title.clone();
                }
                if m.ua.is_empty() && !ua.is_empty() {
                    m.ua = ua.to_string();
                }
            }
        }
    }
    if !clean_title.is_empty() && list.len() <= 4 {
        for m in list.iter_mut() {
            if is_generic_title(&m.title, &m.url) {
                m.title = clean_title.clone();
            }
        }
    }
    sort_items(list);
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

fn effective_ua(ua: &str) -> String {
    let cleaned = sanitize_hdr(ua.trim());
    if cleaned.is_empty() {
        DEFAULT_UA.to_string()
    } else {
        cleaned
    }
}

fn valid_yt_id(s: &str) -> bool {
    s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn extract_youtube_id(url: &str) -> Option<String> {
    let low = url.to_ascii_lowercase();
    if !(low.starts_with("http://") || low.starts_with("https://")) {
        return None;
    }
    let host = crate::store::host_of(url).to_ascii_lowercase();
    let (_, rest) = url.split_once("://")?;
    let path_query = rest.find('/').map_or("", |idx| &rest[idx..]);
    let (path, query) = split_url_parts(path_query);
    if host == "youtu.be" {
        let seg = path.trim_start_matches('/').split('/').next().unwrap_or("");
        return valid_yt_id(seg).then(|| seg.to_string());
    }
    if !matches!(
        host.as_str(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com"
    ) {
        return None;
    }
    if path == "/watch" {
        if let Some(v) = query_param(query, "v") {
            if valid_yt_id(&v) {
                return Some(v);
            }
        }
        return None;
    }
    for prefix in ["/shorts/", "/live/", "/embed/"] {
        if let Some(tail) = path.strip_prefix(prefix) {
            let seg = tail.split('/').next().unwrap_or("");
            if valid_yt_id(seg) {
                return Some(seg.to_string());
            }
        }
    }
    None
}

fn json_i64(v: &serde_json::Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        .unwrap_or(0)
}

fn json_f64(v: &serde_json::Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
        .filter(|d| d.is_finite() && *d > 0.0)
        .unwrap_or(0.0)
}

fn http_post_json(
    url: &str,
    ua: &str,
    extra_headers: &str,
    body: &[u8],
    max_bytes: usize,
) -> Result<Vec<u8>, &'static str> {
    let (tls, host, port, path) = parse_url_host_path(url)?;
    let agent = if ua.trim().is_empty() { "Madify".to_string() } else { sanitize_hdr(ua) };
    let headers = format!("Content-Type: application/json\r\n{extra_headers}");
    unsafe {
        let s = WinH(WinHttpOpen(
            &HSTRING::from(agent),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if s.0.is_null() {
            return Err("Koneksi terputus");
        }
        let _ = WinHttpSetTimeouts(s.0, 10_000, 10_000, 15_000, 15_000);
        let c = WinH(WinHttpConnect(s.0, &HSTRING::from(host), port, 0));
        if c.0.is_null() {
            return Err("Koneksi terputus");
        }
        let flags = if tls { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let r = WinH(WinHttpOpenRequest(
            c.0,
            w!("POST"),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ));
        if r.0.is_null() {
            return Err("Koneksi terputus");
        }
        let h: Vec<u16> = headers.encode_utf16().collect();
        let data = (!body.is_empty()).then_some(body.as_ptr() as *const c_void);
        WinHttpSendRequest(
            r.0,
            (!h.is_empty()).then_some(&h[..]),
            data,
            body.len() as u32,
            body.len() as u32,
            0,
        )
        .map_err(|_| "Koneksi terputus")?;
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
        if code != 200 {
            return Err("Server menolak unduhan ini");
        }
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut got = 0u32;
            WinHttpReadData(r.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut got)
                .map_err(|_| "Koneksi terputus")?;
            if got == 0 {
                break;
            }
            out.extend_from_slice(&buf[..got as usize]);
            if out.len() > max_bytes {
                return Err("Unduhan media gagal.");
            }
        }
        Ok(out)
    }
}

pub fn parse_youtube_player(video_id: &str, ua: &str, json_bytes: &[u8]) -> Vec<MediaItem> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(json_bytes) else {
        return Vec::new();
    };
    if v["playabilityStatus"]["status"].as_str() != Some("OK") {
        return Vec::new();
    }
    let title: String = v["videoDetails"]["title"]
        .as_str()
        .unwrap_or("Video")
        .trim()
        .chars()
        .take(72)
        .collect();
    let duration = json_f64(&v["videoDetails"]["lengthSeconds"]);
    let sd = &v["streamingData"];
    let empty = Vec::new();
    let adaptive = sd["adaptiveFormats"].as_array().unwrap_or(&empty);
    let progressive = sd["formats"].as_array().unwrap_or(&empty);

    let mut best_aac: Option<(i64, i64, i64, String)> = None;
    for a in adaptive {
        let mime = a["mimeType"].as_str().unwrap_or("").to_ascii_lowercase();
        let url = a["url"].as_str().unwrap_or("").trim();
        if !mime.starts_with("audio/mp4") || url.is_empty() {
            continue;
        }
        let itag = json_i64(&a["itag"]);
        let bitrate = json_i64(&a["bitrate"]);
        let size = json_i64(&a["contentLength"]);
        let rank = (itag == 140, bitrate, size);
        let replace = match &best_aac {
            None => true,
            Some((bi, bb, bs, _)) => rank > (*bi == 140, *bb, *bs),
        };
        if replace {
            best_aac = Some((itag, bitrate, size, url.to_string()));
        }
    }

    let mut by_quality: Vec<(String, bool, MediaItem)> = Vec::new();
    for f in adaptive {
        let mime = f["mimeType"].as_str().unwrap_or("").to_ascii_lowercase();
        let url = f["url"].as_str().unwrap_or("").trim();
        if !mime.starts_with("video/mp4") || url.is_empty() {
            continue;
        }
        let itag = json_i64(&f["itag"]);
        let itag_s = itag.to_string();
        let q = f["qualityLabel"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| parse_itag_quality(&itag_s).to_string());
        if q.is_empty() {
            continue;
        }
        let is_avc = mime.contains("avc1");
        let size = json_i64(&f["contentLength"]);
        let (audio_url, audio_size) = match &best_aac {
            Some((_, _, asz, aurl)) => (Some(aurl.clone()), *asz),
            None => (None, 0),
        };
        let item = MediaItem {
            url: url.to_string(),
            canonical: format!("yt:{video_id}:v:{itag}"),
            kind: Kind::Video,
            ext: "mp4".into(),
            title: title.clone(),
            quality: q.clone(),
            size,
            duration,
            referer: "https://www.youtube.com/".into(),
            origin: "https://www.youtube.com".into(),
            ua: ua.into(),
            cookie: String::new(),
            playing: false,
            audio_url,
            audio_size,
        };
        if let Some((_, prev_avc, prev_item)) = by_quality.iter_mut().find(|(pq, _, _)| *pq == q) {
            if is_avc && !*prev_avc {
                *prev_avc = true;
                *prev_item = item;
            }
        } else {
            by_quality.push((q, is_avc, item));
        }
    }

    let mut out: Vec<MediaItem> = by_quality.into_iter().map(|(_, _, it)| it).collect();
    if out.is_empty() {
        for f in progressive {
            let mime = f["mimeType"].as_str().unwrap_or("").to_ascii_lowercase();
            let url = f["url"].as_str().unwrap_or("").trim();
            if !mime.starts_with("video/mp4") || url.is_empty() {
                continue;
            }
            let itag = json_i64(&f["itag"]);
            let itag_s = itag.to_string();
            let q = f["qualityLabel"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| parse_itag_quality(&itag_s).to_string());
            out.push(MediaItem {
                url: url.to_string(),
                canonical: format!("yt:{video_id}:p:{itag}"),
                kind: Kind::Video,
                ext: "mp4".into(),
                title: title.clone(),
                quality: q,
                size: json_i64(&f["contentLength"]),
                duration,
                referer: "https://www.youtube.com/".into(),
                origin: "https://www.youtube.com".into(),
                ua: ua.into(),
                cookie: String::new(),
                playing: false,
                audio_url: None,
                audio_size: 0,
            });
        }
    }

    if let Some((aitag, bitrate, asize, aurl)) = best_aac {
        let kbps = (bitrate / 1000).max(48);
        out.push(MediaItem {
            url: aurl,
            canonical: format!("yt:{video_id}:a:{aitag}"),
            kind: Kind::Audio,
            ext: "m4a".into(),
            title,
            quality: format!("{kbps}k"),
            size: asize,
            duration,
            referer: "https://www.youtube.com/".into(),
            origin: "https://www.youtube.com".into(),
            ua: ua.into(),
            cookie: String::new(),
            playing: false,
            audio_url: None,
            audio_size: 0,
        });
    }

    sort_items(&mut out);
    out
}

pub fn probe_youtube(video_id: &str) -> Vec<MediaItem> {
    if !valid_yt_id(video_id) {
        return Vec::new();
    }
    let endpoint = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
    let clients: [(&str, &str, serde_json::Value); 3] = [
        (
            "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
            "X-YouTube-Client-Name: 92\r\nX-YouTube-Client-Version: 0.147.945\r\n",
            serde_json::json!({
                "videoId": video_id,
                "contentCheckOk": true,
                "racyCheckOk": true,
                "context": {
                    "client": {
                        "clientName": "IOS_PRODUCER",
                        "clientVersion": "0.147.945",
                        "deviceMake": "Apple",
                        "deviceModel": "iPhone16,2",
                        "osName": "iPhone",
                        "osVersion": "18.3.2.22D82",
                        "hl": "en",
                        "gl": "US"
                    }
                }
            }),
        ),
        (
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
            "X-YouTube-Client-Name: 101\r\nX-YouTube-Client-Version: 1.02\r\n",
            serde_json::json!({
                "videoId": video_id,
                "contentCheckOk": true,
                "racyCheckOk": true,
                "context": {
                    "client": {
                        "clientName": "VISIONOS",
                        "clientVersion": "1.02",
                        "deviceMake": "Apple",
                        "deviceModel": "RealityDevice17,1",
                        "osName": "visionOS",
                        "osVersion": "26.5.23O471",
                        "hl": "en",
                        "gl": "US"
                    }
                }
            }),
        ),
        (
            "com.google.android.youtube/21.26.364 (Linux; U; Android 11) gzip",
            "X-YouTube-Client-Name: 3\r\nX-YouTube-Client-Version: 21.26.364\r\n",
            serde_json::json!({
                "videoId": video_id,
                "contentCheckOk": true,
                "racyCheckOk": true,
                "context": {
                    "client": {
                        "clientName": "ANDROID",
                        "clientVersion": "21.26.364",
                        "androidSdkVersion": 30,
                        "osName": "Android",
                        "osVersion": "11",
                        "hl": "en",
                        "gl": "US"
                    }
                }
            }),
        ),
    ];

    for (ua, hdrs, body_val) in clients {
        let Ok(body) = serde_json::to_vec(&body_val) else { continue };
        let Ok(raw) = http_post_json(endpoint, ua, hdrs, &body, MAX_PLAYER_BYTES) else { continue };
        let items = parse_youtube_player(video_id, ua, &raw);
        if !items.is_empty() {
            return items;
        }
    }
    Vec::new()
}

fn append_range_query(url: &str, start: i64, end: i64) -> String {
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}range={start}-{end}")
}

fn build_stream_headers(
    referer: &str,
    origin: &str,
    cookie: &str,
    kind: Kind,
    range_from: Option<i64>,
    include_origin: bool,
) -> String {
    let mut h = String::new();
    h.push_str("Accept: */*\r\n");
    h.push_str("Accept-Language: en-US,en;q=0.9\r\n");
    let dest = match kind {
        Kind::Video => "video",
        Kind::Audio => "audio",
        Kind::Hls => "empty",
    };
    let mode = if kind == Kind::Hls && include_origin { "cors" } else { "no-cors" };
    h.push_str(&format!("Sec-Fetch-Dest: {dest}\r\n"));
    h.push_str(&format!("Sec-Fetch-Mode: {mode}\r\n"));
    let rf = sanitize_hdr(referer);
    if !rf.is_empty() {
        h.push_str(&format!("Referer: {rf}\r\n"));
    }
    if include_origin {
        let og = sanitize_hdr(origin);
        if !og.is_empty() {
            h.push_str(&format!("Origin: {og}\r\n"));
        }
    }
    let ck = sanitize_hdr(cookie.trim());
    if !ck.is_empty() {
        h.push_str(&format!("Cookie: {ck}\r\n"));
    }
    if let Some(start) = range_from {
        h.push_str(&format!("Range: bytes={start}-\r\n"));
    }
    h
}

struct StreamRes {
    status: u32,
    read: i64,
    total: i64,
}

#[allow(clippy::too_many_arguments)]
fn download_stream_to_file(
    url: &str,
    size: i64,
    ua: &str,
    referer: &str,
    origin: &str,
    cookie: &str,
    kind: Kind,
    part: &Path,
    job: &Job,
    set_job_total: bool,
) -> Result<(), &'static str> {
    let is_gv = url.to_ascii_lowercase().contains("googlevideo.com");
    if is_gv && size > 0 {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(part)
            .map_err(|_| "Berkas gagal ditulis")?;
        let mut writer = BufWriter::with_capacity(65_536, file);
        let hdrs = build_stream_headers(referer, origin, cookie, kind, None, true);
        let mut offset = 0i64;
        while offset < size {
            if !wait_while_paused(job) {
                return Err("Dibatalkan");
            }
            let end = (offset + GV_CHUNK - 1).min(size - 1);
            let chunk_url = append_range_query(url, offset, end);
            let got_before = job.got.load(Ordering::Relaxed);
            let mut attempt = 0u8;
            let res = loop {
                if !wait_while_paused(job) {
                    return Err("Dibatalkan");
                }
                match stream_into_writer(&chunk_url, ua, &hdrs, &mut writer, job, Some(0)) {
                    Ok(r) => break r,
                    Err((_, "Dibatalkan")) => return Err("Dibatalkan"),
                    Err((_, e)) => {
                        let _ = writer.flush();
                        let _ = writer.get_mut().set_len(offset as u64);
                        let _ = writer.seek(SeekFrom::Start(offset as u64));
                        job.got.store(got_before, Ordering::Relaxed);
                        if job.paused.load(Ordering::Relaxed) {
                            continue;
                        }
                        attempt += 1;
                        if attempt > 2 {
                            return Err(e);
                        }
                        std::thread::sleep(Duration::from_millis(300));
                    }
                }
            };
            if res.read == 0 {
                break;
            }
            offset += res.read;
        }
        writer.flush().map_err(|_| "Berkas gagal ditulis")?;
        let _ = writer.get_ref().sync_data();
        return Ok(());
    }

    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(part)
        .map_err(|_| "Berkas gagal ditulis")?;
    let mut writer = BufWriter::with_capacity(
        65_536,
        file.try_clone().map_err(|_| "Berkas gagal ditulis")?,
    );
    let mut offset = 0i64;
    let mut use_range = false;
    let mut use_origin = false;
    let mut retried_403 = false;
    let mut known_end = size;
    let total = if set_job_total {
        (size > 0).then_some(size)
    } else {
        Some(0)
    };
    loop {
        if !wait_while_paused(job) {
            return Err("Dibatalkan");
        }
        let range = if offset > 0 || use_range { Some(offset) } else { None };
        let hdrs = build_stream_headers(referer, origin, cookie, kind, range, use_origin);
        let pass_total = if known_end > 0 && set_job_total { Some(known_end) } else { total };
        match stream_into_writer(url, ua, &hdrs, &mut writer, job, pass_total) {
            Ok(res) => {
                offset += res.read;
                if res.total > known_end {
                    known_end = res.total;
                    if set_job_total {
                        job.total.store(known_end, Ordering::Relaxed);
                    }
                }
                if res.status == 206 && known_end > 0 && offset < known_end && res.read > 0 {
                    use_range = true;
                    continue;
                }
                writer.flush().map_err(|_| "Berkas gagal ditulis")?;
                let _ = file.sync_data();
                return Ok(());
            }
            Err((_, "Dibatalkan")) => return Err("Dibatalkan"),
            Err((code, _)) if offset == 0 && !retried_403 && matches!(code, 403 | 400 | 416) => {
                retried_403 = true;
                use_range = true;
                use_origin = false;
                let _ = writer.flush();
                let _ = writer.get_mut().set_len(0);
                let _ = writer.seek(SeekFrom::Start(0));
                job.got.store(0, Ordering::Relaxed);
                continue;
            }
            Err((_, e)) if job.paused.load(Ordering::Relaxed) => {
                offset = job.got.load(Ordering::Relaxed);
                let _ = e;
                continue;
            }
            Err((_, e)) => return Err(e),
        }
    }
}

fn read_be_u32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn read_be_u64(b: &[u8], off: usize) -> u64 {
    u64::from_be_bytes([
        b[off], b[off + 1], b[off + 2], b[off + 3], b[off + 4], b[off + 5], b[off + 6], b[off + 7],
    ])
}

fn write_be_u32(b: &mut [u8], off: usize, v: u32) {
    if off + 4 <= b.len() {
        b[off..off + 4].copy_from_slice(&v.to_be_bytes());
    }
}

fn read_box_header(f: &mut File, file_len: u64) -> Result<Option<(u64, [u8; 4], u64, u64)>, &'static str> {
    let start = f.stream_position().map_err(|_| "Berkas gagal ditulis")?;
    if start >= file_len {
        return Ok(None);
    }
    if file_len - start < 8 {
        return Ok(None);
    }
    let mut hdr = [0u8; 8];
    f.read_exact(&mut hdr).map_err(|_| "Berkas gagal ditulis")?;
    let sz32 = read_be_u32(&hdr, 0) as u64;
    let typ = [hdr[4], hdr[5], hdr[6], hdr[7]];
    let (hdr_len, box_size) = if sz32 == 1 {
        if file_len - start < 16 {
            return Err("Unduhan media gagal.");
        }
        let mut ext = [0u8; 8];
        f.read_exact(&mut ext).map_err(|_| "Berkas gagal ditulis")?;
        (16u64, read_be_u64(&ext, 0))
    } else if sz32 == 0 {
        (8u64, file_len - start)
    } else {
        (8u64, sz32)
    };
    if box_size < hdr_len || start.saturating_add(box_size) > file_len {
        return Err("Unduhan media gagal.");
    }
    Ok(Some((start, typ, hdr_len, box_size)))
}

fn find_child_boxes(data: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let sz32 = read_be_u32(data, pos) as u64;
        let typ = [data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]];
        let (hdr_len, box_size) = if sz32 == 1 {
            if pos + 16 > data.len() {
                break;
            }
            (16usize, read_be_u64(data, pos + 8) as usize)
        } else if sz32 == 0 {
            (8usize, data.len() - pos)
        } else {
            (8usize, sz32 as usize)
        };
        if box_size < hdr_len || pos + box_size > data.len() {
            break;
        }
        out.push((typ, pos, pos + box_size));
        pos += box_size;
    }
    out
}

fn make_box(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(payload);
    out
}

fn patch_mvhd_next_track_id(mvhd: &mut [u8], next_id: u32) {
    if mvhd.len() < 108 {
        return;
    }
    let off = if mvhd[8] == 1 { 116 } else { 104 };
    write_be_u32(mvhd, off, next_id);
}

fn patch_trex_track_id(trex: &mut [u8], track_id: u32) {
    write_be_u32(trex, 12, track_id);
}

fn patch_tkhd_track_id(tkhd: &mut [u8], track_id: u32) {
    if tkhd.len() < 24 {
        return;
    }
    let off = if tkhd[8] == 1 { 28 } else { 20 };
    write_be_u32(tkhd, off, track_id);
}

fn read_mdhd_timescale(trak: &[u8]) -> u32 {
    if trak.len() < 8 {
        return 1;
    }
    for (typ, s, e) in find_child_boxes(&trak[8..]) {
        if &typ == b"mdia" && e > s + 8 {
            for (mtyp, ms, me) in find_child_boxes(&trak[8 + s + 8..8 + e]) {
                if &mtyp == b"mdhd" {
                    let mdhd = &trak[8 + s + 8 + ms..8 + s + 8 + me];
                    if mdhd.len() >= 24 {
                        let off = if mdhd[8] == 1 { 28 } else { 20 };
                        if off + 4 <= mdhd.len() {
                            let ts = read_be_u32(mdhd, off);
                            if ts > 0 {
                                return ts;
                            }
                        }
                    }
                }
            }
        }
    }
    1
}

fn patch_moof(moof: &mut [u8], seq: u32, new_track_id: Option<u32>) -> u64 {
    if moof.len() < 8 {
        return 0;
    }
    let mut decode_time = 0u64;
    let children = find_child_boxes(&moof[8..]);
    for (typ, s, e) in children {
        let bs = 8 + s;
        let be = 8 + e;
        if &typ == b"mfhd" {
            write_be_u32(&mut moof[bs..be], 12, seq);
        } else if &typ == b"traf" && be > bs + 8 {
            let tchildren = find_child_boxes(&moof[bs + 8..be]);
            for (ttyp, ts, te) in tchildren {
                let tbs = bs + 8 + ts;
                let tbe = bs + 8 + te;
                if &ttyp == b"tfhd" {
                    if let Some(tid) = new_track_id {
                        write_be_u32(&mut moof[tbs..tbe], 12, tid);
                    }
                } else if &ttyp == b"tfdt" {
                    let tfdt = &moof[tbs..tbe];
                    if tfdt.len() >= 16 {
                        if tfdt[8] == 1 && tfdt.len() >= 20 {
                            decode_time = read_be_u64(tfdt, 12);
                        } else {
                            decode_time = read_be_u32(tfdt, 12) as u64;
                        }
                    }
                }
            }
        }
    }
    decode_time
}

struct Frag {
    moof: Vec<u8>,
    mdat_pos: u64,
    mdat_len: u64,
    after_pos: u64,
    decode_secs: f64,
}

fn read_init_boxes(f: &mut File, file_len: u64) -> Result<(Vec<u8>, Vec<u8>), &'static str> {
    let mut ftyp = Vec::new();
    let mut moov = Vec::new();
    f.seek(SeekFrom::Start(0)).map_err(|_| "Berkas gagal ditulis")?;
    while let Some((start, typ, hdr_len, box_size)) = read_box_header(f, file_len)? {
        if &typ == b"ftyp" || &typ == b"moov" {
            if box_size > 16 * 1024 * 1024 {
                return Err("Unduhan media gagal.");
            }
            f.seek(SeekFrom::Start(start)).map_err(|_| "Berkas gagal ditulis")?;
            let mut buf = vec![0u8; box_size as usize];
            f.read_exact(&mut buf).map_err(|_| "Berkas gagal ditulis")?;
            if &typ == b"ftyp" {
                ftyp = buf;
            } else {
                moov = buf;
                break;
            }
        } else {
            f.seek(SeekFrom::Start(start + box_size)).map_err(|_| "Berkas gagal ditulis")?;
        }
        let _ = hdr_len;
    }
    if moov.is_empty() {
        return Err("Unduhan media gagal.");
    }
    Ok((ftyp, moov))
}

fn next_frag(f: &mut File, file_len: u64, pos: u64, timescale: u32) -> Result<Option<Frag>, &'static str> {
    f.seek(SeekFrom::Start(pos)).map_err(|_| "Berkas gagal ditulis")?;
    while let Some((start, typ, _hdr_len, box_size)) = read_box_header(f, file_len)? {
        if &typ == b"moof" {
            if box_size > 16 * 1024 * 1024 {
                return Err("Unduhan media gagal.");
            }
            f.seek(SeekFrom::Start(start)).map_err(|_| "Berkas gagal ditulis")?;
            let mut moof = vec![0u8; box_size as usize];
            f.read_exact(&mut moof).map_err(|_| "Berkas gagal ditulis")?;
            let mut probe = moof.clone();
            let dts = patch_moof(&mut probe, 1, None);
            let decode_secs = dts as f64 / timescale.max(1) as f64;
            let mut mpos = start + box_size;
            while mpos < file_len {
                f.seek(SeekFrom::Start(mpos)).map_err(|_| "Berkas gagal ditulis")?;
                let Some((mstart, mtyp, _, msize)) = read_box_header(f, file_len)? else { break };
                if &mtyp == b"mdat" {
                    return Ok(Some(Frag {
                        moof,
                        mdat_pos: mstart,
                        mdat_len: msize,
                        after_pos: mstart + msize,
                        decode_secs,
                    }));
                }
                if &mtyp == b"moof" {
                    return Err("Unduhan media gagal.");
                }
                mpos = mstart + msize;
            }
            return Err("Unduhan media gagal.");
        }
        f.seek(SeekFrom::Start(start + box_size)).map_err(|_| "Berkas gagal ditulis")?;
    }
    Ok(None)
}

fn copy_exact(src: &mut File, start: u64, mut len: u64, dst: &mut BufWriter<File>) -> Result<(), &'static str> {
    src.seek(SeekFrom::Start(start)).map_err(|_| "Berkas gagal ditulis")?;
    let mut buf = [0u8; 65_536];
    while len > 0 {
        let want = (buf.len() as u64).min(len) as usize;
        src.read_exact(&mut buf[..want]).map_err(|_| "Berkas gagal ditulis")?;
        dst.write_all(&buf[..want]).map_err(|_| "Berkas gagal ditulis")?;
        len -= want as u64;
    }
    Ok(())
}

pub fn mux_fmp4(video_path: &Path, audio_path: &Path, out_path: &Path, job: Option<&Job>) -> Result<(), &'static str> {
    let mut vf = File::open(video_path).map_err(|_| "Berkas gagal ditulis")?;
    let mut af = File::open(audio_path).map_err(|_| "Berkas gagal ditulis")?;
    let vlen = vf.metadata().map_err(|_| "Berkas gagal ditulis")?.len();
    let alen = af.metadata().map_err(|_| "Berkas gagal ditulis")?.len();

    let (v_ftyp, v_moov) = read_init_boxes(&mut vf, vlen)?;
    let mut v_pos = vf.stream_position().map_err(|_| "Berkas gagal ditulis")?;
    let (_a_ftyp, a_moov) = read_init_boxes(&mut af, alen)?;
    let mut a_pos = af.stream_position().map_err(|_| "Berkas gagal ditulis")?;

    let mut mvhd = Vec::new();
    let mut v_mvex_children = Vec::new();
    let mut v_trak = Vec::new();
    for (typ, s, e) in find_child_boxes(&v_moov[8..]) {
        let slice = &v_moov[8 + s..8 + e];
        if &typ == b"mvhd" {
            mvhd = slice.to_vec();
        } else if &typ == b"mvex" && slice.len() >= 8 {
            v_mvex_children = slice[8..].to_vec();
        } else if &typ == b"trak" {
            v_trak = slice.to_vec();
        }
    }

    let mut a_trex_boxes = Vec::new();
    let mut a_trak = Vec::new();
    for (typ, s, e) in find_child_boxes(&a_moov[8..]) {
        let slice = &a_moov[8 + s..8 + e];
        if &typ == b"mvex" && slice.len() >= 8 {
            for (mtyp, ms, me) in find_child_boxes(&slice[8..]) {
                if &mtyp == b"trex" {
                    let mut trex = slice[8 + ms..8 + me].to_vec();
                    patch_trex_track_id(&mut trex, 2);
                    a_trex_boxes.extend_from_slice(&trex);
                }
            }
        } else if &typ == b"trak" {
            a_trak = slice.to_vec();
        }
    }

    if mvhd.is_empty() || v_trak.is_empty() || a_trak.is_empty() || v_mvex_children.is_empty() || a_trex_boxes.is_empty() {
        return Err("Unduhan media gagal.");
    }

    patch_mvhd_next_track_id(&mut mvhd, 3);
    let v_timescale = read_mdhd_timescale(&v_trak);
    let a_timescale = read_mdhd_timescale(&a_trak);
    for (typ, s, e) in find_child_boxes(&a_trak[8..]) {
        if &typ == b"tkhd" {
            patch_tkhd_track_id(&mut a_trak[8 + s..8 + e], 2);
        }
    }

    let mut mvex_payload = v_mvex_children;
    mvex_payload.extend_from_slice(&a_trex_boxes);
    let merged_mvex = make_box(b"mvex", &mvex_payload);

    let mut moov_payload = Vec::with_capacity(mvhd.len() + merged_mvex.len() + v_trak.len() + a_trak.len());
    moov_payload.extend_from_slice(&mvhd);
    moov_payload.extend_from_slice(&merged_mvex);
    moov_payload.extend_from_slice(&v_trak);
    moov_payload.extend_from_slice(&a_trak);
    let merged_moov = make_box(b"moov", &moov_payload);

    let out_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(out_path)
        .map_err(|_| "Berkas gagal ditulis")?;
    let mut writer = BufWriter::with_capacity(65_536, out_file);
    writer.write_all(&v_ftyp).map_err(|_| "Berkas gagal ditulis")?;
    writer.write_all(&merged_moov).map_err(|_| "Berkas gagal ditulis")?;

    let mut v_frag = next_frag(&mut vf, vlen, v_pos, v_timescale)?;
    let mut a_frag = next_frag(&mut af, alen, a_pos, a_timescale)?;
    let mut seq = 1u32;

    loop {
        if let Some(j) = job {
            if !wait_while_paused(j) {
                return Err("Dibatalkan");
            }
        }
        let take_video = match (&v_frag, &a_frag) {
            (Some(v), Some(a)) => v.decode_secs <= a.decode_secs,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        if take_video {
            let mut f = v_frag.take().unwrap();
            v_pos = f.after_pos;
            patch_moof(&mut f.moof, seq, None);
            writer.write_all(&f.moof).map_err(|_| "Berkas gagal ditulis")?;
            copy_exact(&mut vf, f.mdat_pos, f.mdat_len, &mut writer)?;
            v_frag = next_frag(&mut vf, vlen, v_pos, v_timescale)?;
        } else {
            let mut f = a_frag.take().unwrap();
            a_pos = f.after_pos;
            patch_moof(&mut f.moof, seq, Some(2));
            writer.write_all(&f.moof).map_err(|_| "Berkas gagal ditulis")?;
            copy_exact(&mut af, f.mdat_pos, f.mdat_len, &mut writer)?;
            a_frag = next_frag(&mut af, alen, a_pos, a_timescale)?;
        }
        seq += 1;
    }

    writer.flush().map_err(|_| "Berkas gagal ditulis")?;
    let _ = writer.get_ref().sync_data();
    Ok(())
}

pub fn probe_hls(item: &MediaItem) -> Vec<MediaItem> {
    if item.kind != Kind::Hls {
        return Vec::new();
    }
    let hdrs = build_stream_headers(&item.referer, &item.origin, &item.cookie, Kind::Hls, None, !item.origin.is_empty());
    let Ok(bytes) = http_get_bytes(&item.url, &item.ua, &hdrs, MAX_PLAYLIST_BYTES) else {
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

fn query_header_str(req: *mut c_void, flag: u32) -> String {
    let mut buf = [0u16; 128];
    let mut size = (buf.len() * 2) as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            req,
            flag,
            PCWSTR::null(),
            Some(buf.as_mut_ptr() as *mut _),
            &mut size,
            std::ptr::null_mut(),
        )
    };
    if ok.is_err() {
        return String::new();
    }
    let len = (size as usize / 2).min(buf.len());
    String::from_utf16_lossy(&buf[..len])
        .trim_end_matches('\0')
        .trim()
        .to_string()
}

fn query_content_length(req: *mut c_void) -> i64 {
    query_header_str(req, WINHTTP_QUERY_CONTENT_LENGTH)
        .parse::<i64>()
        .unwrap_or(0)
}

fn query_content_range_total(req: *mut c_void) -> i64 {
    let cr = query_header_str(req, WINHTTP_QUERY_CONTENT_RANGE);
    parse_total_size(&cr, "", "")
}

fn has_manual_cookie(headers: &str) -> bool {
    headers.starts_with("Cookie: ") || headers.contains("\r\nCookie: ")
}

fn http_get_bytes(url: &str, ua: &str, headers: &str, max_bytes: usize) -> Result<Vec<u8>, &'static str> {
    let (tls, host, port, path) = parse_url_host_path(url)?;
    let agent = effective_ua(ua);
    unsafe {
        let s = WinH(WinHttpOpen(&HSTRING::from(agent), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if s.0.is_null() {
            return Err("Koneksi terputus");
        }
        let _ = WinHttpSetTimeouts(s.0, 10_000, 10_000, 15_000, 15_000);
        let c = WinH(WinHttpConnect(s.0, &HSTRING::from(host), port, 0));
        if c.0.is_null() {
            return Err("Koneksi terputus");
        }
        let flags = if tls { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let r = WinH(WinHttpOpenRequest(c.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags));
        if r.0.is_null() {
            return Err("Koneksi terputus");
        }
        if has_manual_cookie(headers) {
            let opt = WINHTTP_DISABLE_COOKIES.to_ne_bytes();
            let _ = WinHttpSetOption(Some(r.0 as *const c_void), WINHTTP_OPTION_DISABLE_FEATURE, Some(&opt));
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
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut got = 0u32;
            WinHttpReadData(r.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut got).map_err(|_| "Koneksi terputus")?;
            if got == 0 {
                break;
            }
            out.extend_from_slice(&buf[..got as usize]);
            if out.len() > max_bytes {
                return Err("Unduhan media gagal.");
            }
        }
        Ok(out)
    }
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
) -> Result<StreamRes, (u32, &'static str)> {
    let (tls, host, port, path) = parse_url_host_path(url).map_err(|e| (0, e))?;
    let agent = effective_ua(ua);
    unsafe {
        let s = WinH(WinHttpOpen(&HSTRING::from(agent), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if s.0.is_null() {
            return Err((0, "Koneksi terputus"));
        }
        let _ = WinHttpSetTimeouts(s.0, 10_000, 10_000, 30_000, 30_000);
        let c = WinH(WinHttpConnect(s.0, &HSTRING::from(host), port, 0));
        if c.0.is_null() {
            return Err((0, "Koneksi terputus"));
        }
        let flags = if tls { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let r = WinH(WinHttpOpenRequest(c.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags));
        if r.0.is_null() {
            return Err((0, "Koneksi terputus"));
        }
        if has_manual_cookie(headers) {
            let opt = WINHTTP_DISABLE_COOKIES.to_ne_bytes();
            let _ = WinHttpSetOption(Some(r.0 as *const c_void), WINHTTP_OPTION_DISABLE_FEATURE, Some(&opt));
        }
        let h: Vec<u16> = headers.encode_utf16().collect();
        WinHttpSendRequest(r.0, (!h.is_empty()).then_some(&h[..]), None, 0, 0, 0).map_err(|_| (0, "Koneksi terputus"))?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).map_err(|_| (0, "Koneksi terputus"))?;
        let (mut code, mut n) = (0u32, 4u32);
        WinHttpQueryHeaders(
            r.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut code as *mut _ as *mut _),
            &mut n,
            std::ptr::null_mut(),
        )
        .map_err(|_| (0, "Koneksi terputus"))?;
        if code != 200 && code != 206 {
            return Err((code, "Server menolak unduhan ini"));
        }
        let cr_total = query_content_range_total(r.0);
        let cl = query_content_length(r.0);
        let resp_total = if cr_total > 0 { cr_total } else if code == 200 { cl } else { 0 };
        match known_total {
            Some(t) if t > 0 => job.total.store(t, Ordering::Relaxed),
            None if resp_total > 0 => job.total.store(resp_total, Ordering::Relaxed),
            _ => {}
        }
        let mut buf = [0u8; 65_536];
        let mut read_total = 0i64;
        loop {
            if !wait_while_paused(job) {
                return Err((0, "Dibatalkan"));
            }
            let mut got = 0u32;
            WinHttpReadData(r.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut got).map_err(|_| (0, "Koneksi terputus"))?;
            if got == 0 {
                break;
            }
            writer.write_all(&buf[..got as usize]).map_err(|_| (0, "Berkas gagal ditulis"))?;
            read_total += got as i64;
            job.got.fetch_add(got as i64, Ordering::Relaxed);
        }
        Ok(StreamRes { status: code, read: read_total, total: resp_total })
    }
}

fn download_direct(item: &MediaItem, part: &Path, job: &Job) -> Result<(), &'static str> {
    download_stream_to_file(
        &item.url,
        item.size,
        &item.ua,
        &item.referer,
        &item.origin,
        &item.cookie,
        item.kind,
        part,
        job,
        true,
    )
}

fn download_hls(item: &MediaItem, part: &Path, job: &Job) -> Result<(), &'static str> {
    let hdrs = build_stream_headers(&item.referer, &item.origin, &item.cookie, Kind::Hls, None, !item.origin.is_empty());
    let raw = http_get_bytes(&item.url, &item.ua, &hdrs, MAX_PLAYLIST_BYTES)?;
    let text = String::from_utf8_lossy(&raw);
    let (playlist_url, playlist_text) = if text.contains("#EXT-X-STREAM-INF:") {
        let variants = parse_hls_master(&item.url, &text);
        let (best_url, _, _) = variants.into_iter().next().ok_or("Unduhan media gagal.")?;
        let raw_sub = http_get_bytes(&best_url, &item.ua, &hdrs, MAX_PLAYLIST_BYTES)?;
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
        stream_into_writer(init_url, &item.ua, &hdrs, &mut writer, job, Some(0)).map_err(|(_, e)| e)?;
    }
    let seg_count = media.segments.len() as i64;
    for (idx, seg_url) in media.segments.iter().enumerate() {
        if !wait_while_paused(job) {
            return Err("Dibatalkan");
        }
        stream_into_writer(seg_url, &item.ua, &hdrs, &mut writer, job, Some(0)).map_err(|(_, e)| e)?;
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
    let initial_total = item.size.max(0) + item.audio_size.max(0);
    let job = Arc::new(Job {
        got: AtomicI64::new(0),
        total: AtomicI64::new(initial_total),
        state: AtomicU8::new(STATE_RUN),
        paused: AtomicBool::new(false),
        canceled: AtomicBool::new(false),
        path: final_path.clone(),
        host,
        why: Mutex::new(""),
    });
    let worker = job.clone();
    std::thread::spawn(move || {
        if item.kind == Kind::Video {
            if let Some(audio_url) = item.audio_url.clone() {
                let v_part = PathBuf::from(format!("{}.v.part", final_path.display()));
                let a_part = PathBuf::from(format!("{}.a.part", final_path.display()));
                let mux_part = PathBuf::from(format!("{}.mux.part", final_path.display()));
                let res = download_stream_to_file(&item.url, item.size, &item.ua, &item.referer, &item.origin, &item.cookie, Kind::Video, &v_part, &worker, false)
                    .and_then(|()| {
                        download_stream_to_file(&audio_url, item.audio_size, &item.ua, &item.referer, &item.origin, &item.cookie, Kind::Audio, &a_part, &worker, false)
                    })
                    .and_then(|()| mux_fmp4(&v_part, &a_part, &mux_part, Some(&worker)));
                let _ = std::fs::remove_file(&v_part);
                let _ = std::fs::remove_file(&a_part);
                match res {
                    Ok(()) => {
                        if std::fs::rename(&mux_part, &final_path).is_ok() {
                            let final_sz = std::fs::metadata(&final_path).map(|m| m.len() as i64).unwrap_or_else(|_| worker.got.load(Ordering::Relaxed));
                            worker.got.store(final_sz, Ordering::Relaxed);
                            worker.total.store(final_sz, Ordering::Relaxed);
                            worker.state.store(STATE_DONE, Ordering::Relaxed);
                        } else {
                            let _ = std::fs::remove_file(&mux_part);
                            worker.set_why("Berkas gagal ditulis");
                            worker.state.store(STATE_STOPPED, Ordering::Relaxed);
                        }
                    }
                    Err(why) => {
                        let _ = std::fs::remove_file(&mux_part);
                        worker.set_why(why);
                        worker.state.store(STATE_STOPPED, Ordering::Relaxed);
                    }
                }
                return;
            }
        }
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
            "",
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
            "",
        )
        .unwrap();
        assert_eq!(hls.kind, Kind::Hls);

        assert!(classify_response("https://cdn.example.com/seg1.ts", 200, "video/mp2t", "900000", "", "", "", "", "", "").is_none());
        assert!(classify_response("https://cdn.example.com/tiny.mp4", 200, "video/mp4", "40000", "", "", "", "", "", "").is_none());
        assert!(classify_response("https://cdn.example.com/index.html", 200, "text/html", "50000", "", "", "", "", "", "").is_none());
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
            "",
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
            "",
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

    #[test]
    fn extracts_youtube_video_ids() {
        assert_eq!(extract_youtube_id("https://www.youtube.com/watch?v=FnLF_cjO1KI&list=RDFnLF_cjO1KI"), Some("FnLF_cjO1KI".into()));
        assert_eq!(extract_youtube_id("https://m.youtube.com/watch?app=desktop&v=dQw4w9WgXcQ"), Some("dQw4w9WgXcQ".into()));
        assert_eq!(extract_youtube_id("https://music.youtube.com/watch?v=dQw4w9WgXcQ"), Some("dQw4w9WgXcQ".into()));
        assert_eq!(extract_youtube_id("https://www.youtube.com/shorts/FnLF_cjO1KI"), Some("FnLF_cjO1KI".into()));
        assert_eq!(extract_youtube_id("https://www.youtube.com/live/FnLF_cjO1KI?feature=share"), Some("FnLF_cjO1KI".into()));
        assert_eq!(extract_youtube_id("https://www.youtube.com/embed/FnLF_cjO1KI"), Some("FnLF_cjO1KI".into()));
        assert_eq!(extract_youtube_id("https://youtu.be/dQw4w9WgXcQ?t=12"), Some("dQw4w9WgXcQ".into()));
        assert_eq!(extract_youtube_id("https://www.youtube.com/"), None);
        assert_eq!(extract_youtube_id("https://example.com/watch?v=dQw4w9WgXcQ"), None);
    }

    #[test]
    fn parses_youtube_player_response_formats() {
        let json = serde_json::json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "title": "Sample Track", "lengthSeconds": "213" },
            "streamingData": {
                "adaptiveFormats": [
                    { "itag": 134, "mimeType": "video/mp4; codecs=\"avc1.4D401E\"", "qualityLabel": "360p", "contentLength": "8000000", "url": "https://rr1.googlevideo.com/v360" },
                    { "itag": 400, "mimeType": "video/mp4; codecs=\"av01.0.12M.08\"", "qualityLabel": "1080p60", "contentLength": "50000000", "url": "https://rr1.googlevideo.com/av1" },
                    { "itag": 299, "mimeType": "video/mp4; codecs=\"avc1.64002A\"", "qualityLabel": "1080p60", "contentLength": "60000000", "url": "https://rr1.googlevideo.com/h264" },
                    { "itag": 298, "mimeType": "video/mp4; codecs=\"avc1.4D4020\"", "qualityLabel": "720p60", "contentLength": "30000000", "url": "https://rr1.googlevideo.com/v720" },
                    { "itag": 135, "mimeType": "video/mp4; codecs=\"avc1.4D401F\"", "qualityLabel": "480p", "contentLength": "14000000", "url": "https://rr1.googlevideo.com/v480" },
                    { "itag": 139, "mimeType": "audio/mp4; codecs=\"mp4a.40.5\"", "bitrate": 49000, "contentLength": "1300000", "url": "https://rr1.googlevideo.com/a139" },
                    { "itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "bitrate": 129000, "contentLength": "3400000", "url": "https://rr1.googlevideo.com/a140" }
                ]
            }
        });
        let items = parse_youtube_player("FnLF_cjO1KI", "TestUA", json.to_string().as_bytes());
        assert_eq!(items.len(), 5);
        assert_eq!(items[0].quality, "1080p60");
        assert_eq!(items[0].url, "https://rr1.googlevideo.com/h264");
        assert_eq!(items[0].audio_url.as_deref(), Some("https://rr1.googlevideo.com/a140"));
        assert_eq!(items[0].audio_size, 3_400_000);
        assert_eq!(items[1].quality, "720p60");
        assert_eq!(items[2].quality, "480p");
        assert_eq!(items[3].quality, "360p");
        assert_eq!(items[4].kind, Kind::Audio);
        assert_eq!(items[4].ext, "m4a");
        assert_eq!(items[4].quality, "129k");
        assert!(items[0].display_label().contains("60.5 MB") || items[0].display_label().contains("60 MB"));
    }

    fn make_synth_fmp4(timescale: u32, frags: &[(u32, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&make_box(b"ftyp", b"isom\x00\x00\x02\x00isom"));
        let mut mvhd = vec![0u8; 100];
        write_be_u32(&mut mvhd, 96, 2);
        let mvhd_box = make_box(b"mvhd", &mvhd);
        let mut trex = vec![0u8; 24];
        write_be_u32(&mut trex, 4, 1);
        let mvex_box = make_box(b"mvex", &make_box(b"trex", &trex));
        let mut tkhd = vec![0u8; 84];
        write_be_u32(&mut tkhd, 12, 1);
        let tkhd_box = make_box(b"tkhd", &tkhd);
        let mut mdhd = vec![0u8; 24];
        write_be_u32(&mut mdhd, 12, timescale);
        let mdia_box = make_box(b"mdia", &make_box(b"mdhd", &mdhd));
        let mut trak_payload = tkhd_box;
        trak_payload.extend_from_slice(&mdia_box);
        let trak_box = make_box(b"trak", &trak_payload);
        let mut moov_payload = mvhd_box;
        moov_payload.extend_from_slice(&mvex_box);
        moov_payload.extend_from_slice(&trak_box);
        out.extend_from_slice(&make_box(b"moov", &moov_payload));
        out.extend_from_slice(&make_box(b"sidx", &[0u8; 16]));
        for (idx, (dts, payload)) in frags.iter().enumerate() {
            let mut mfhd = vec![0u8; 8];
            write_be_u32(&mut mfhd, 4, (idx + 1) as u32);
            let mut tfhd = vec![0u8; 8];
            write_be_u32(&mut tfhd, 4, 1);
            let mut tfdt = vec![0u8; 8];
            write_be_u32(&mut tfdt, 4, *dts);
            let mut traf_payload = make_box(b"tfhd", &tfhd);
            traf_payload.extend_from_slice(&make_box(b"tfdt", &tfdt));
            let mut moof_payload = make_box(b"mfhd", &mfhd);
            moof_payload.extend_from_slice(&make_box(b"traf", &traf_payload));
            out.extend_from_slice(&make_box(b"moof", &moof_payload));
            out.extend_from_slice(&make_box(b"mdat", payload));
        }
        out
    }

    #[test]
    fn muxes_two_fmp4_streams_into_dual_track_mp4() {
        let base = std::env::temp_dir().join(format!("madify-mux-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let vp = base.join("v.mp4");
        let ap = base.join("a.mp4");
        let op = base.join("out.mp4");
        std::fs::write(&vp, make_synth_fmp4(1000, &[(0, b"V0"), (2000, b"V2")])).unwrap();
        std::fs::write(&ap, make_synth_fmp4(1000, &[(500, b"A1"), (3000, b"A3")])).unwrap();

        mux_fmp4(&vp, &ap, &op, None).unwrap();
        let merged = std::fs::read(&op).unwrap();
        let _ = std::fs::remove_dir_all(&base);

        let top = find_child_boxes(&merged);
        assert_eq!(&top[0].0, b"ftyp");
        assert_eq!(&top[1].0, b"moov");
        let moov = &merged[top[1].1..top[1].2];
        let mc = find_child_boxes(&moov[8..]);
        let mvhd = &moov[8 + mc[0].1..8 + mc[0].2];
        assert_eq!(read_be_u32(mvhd, 104), 3);
        let mvex = &moov[8 + mc[1].1..8 + mc[1].2];
        let trexs = find_child_boxes(&mvex[8..]);
        assert_eq!(trexs.len(), 2);
        assert_eq!(read_be_u32(&mvex[8 + trexs[0].1..8 + trexs[0].2], 12), 1);
        assert_eq!(read_be_u32(&mvex[8 + trexs[1].1..8 + trexs[1].2], 12), 2);
        let t1 = &moov[8 + mc[2].1..8 + mc[2].2];
        let t2 = &moov[8 + mc[3].1..8 + mc[3].2];
        assert_eq!(read_be_u32(&t1[8..], 20), 1);
        assert_eq!(read_be_u32(&t2[8..], 20), 2);

        let frags: Vec<_> = top[2..].chunks(2).collect();
        assert_eq!(frags.len(), 4);
        let expected: [(u32, u32, &[u8]); 4] = [
            (1, 1, b"V0"),
            (2, 2, b"A1"),
            (3, 1, b"V2"),
            (4, 2, b"A3"),
        ];
        for (pair, (eseq, etid, epay)) in frags.iter().zip(expected.iter()) {
            assert_eq!(&pair[0].0, b"moof");
            assert_eq!(&pair[1].0, b"mdat");
            let mut moof = merged[pair[0].1..pair[0].2].to_vec();
            let moof_c = find_child_boxes(&moof[8..]);
            assert_eq!(read_be_u32(&moof[8 + moof_c[0].1..8 + moof_c[0].2], 12), *eseq);
            let traf = &mut moof[8 + moof_c[1].1..8 + moof_c[1].2];
            let traf_c = find_child_boxes(&traf[8..]);
            assert_eq!(read_be_u32(&traf[8 + traf_c[0].1..8 + traf_c[0].2], 12), *etid);
            let mdat_payload = &merged[pair[1].1 + 8..pair[1].2];
            assert_eq!(mdat_payload, *epay);
        }
    }

    #[test]
    fn computes_portrait_and_landscape_resolutions() {
        assert_eq!(resolution_label(1080, 1920), "1080p");
        assert_eq!(resolution_label(1920, 1080), "1080p");
        assert_eq!(resolution_label(720, 1280), "720p");
        assert_eq!(resolution_label(576, 1024), "576p");
        assert_eq!(resolution_label(0, 720), "720p");
        assert_eq!(resolution_label(0, 0), "");
    }

    #[test]
    fn preserves_signed_non_youtube_urls_and_prioritizes_playing() {
        let tt_url = "https://v16-webapp-prime.tiktok.com/video/tos/clip123456/?expire=1&signature=abc&rn=99&range=0-500";
        let (clean, canon) = strip_range_params(tt_url);
        assert_eq!(clean, tt_url);
        assert_eq!(canon, tt_url);

        let mut list = vec![
            classify_response(
                "https://v16-webapp-prime.tiktok.com/video/tos/other999999/?sig=x",
                200,
                "video/mp4",
                "9000000",
                "",
                "",
                "https://www.tiktok.com/",
                "",
                "",
                "",
            )
            .unwrap(),
            classify_response(
                tt_url,
                206,
                "video/mp4",
                "1024",
                "bytes 0-1023/3000000",
                "",
                "https://www.tiktok.com/",
                "",
                "",
                "tt_chain_token=xyz",
            )
            .unwrap(),
        ];
        list[1].title = "Video".into();
        let dom = vec![DomMedia {
            src: tt_url.into(),
            kind: Kind::Video,
            width: 1080,
            height: 1920,
            duration: 15.0,
            playing: true,
            title: "Cute Cat Clip".into(),
        }];
        enrich_from_dom(&mut list, "Explore | TikTok", "ChromeUA", &dom, "https://www.tiktok.com/explore");
        assert_eq!(list[0].url, tt_url);
        assert!(list[0].playing);
        assert_eq!(list[0].quality, "1080p");
        assert_eq!(list[0].title, "Cute Cat Clip");
        assert_eq!(list[0].ua, "ChromeUA");
        assert_eq!(list[0].cookie, "tt_chain_token=xyz");
        assert_eq!(list[1].quality, "");
        assert!(!list[1].playing);
    }

    #[test]
    fn builds_browser_headers_with_cookie_and_range() {
        assert_eq!(effective_ua(""), DEFAULT_UA);
        assert!(!effective_ua("").contains("Madify"));
        let h = build_stream_headers(
            "https://www.tiktok.com/explore",
            "https://www.tiktok.com",
            "ttwid=1; tt_chain_token=abc",
            Kind::Video,
            Some(0),
            false,
        );
        assert!(h.contains("Accept: */*\r\n"));
        assert!(h.contains("Sec-Fetch-Dest: video\r\n"));
        assert!(h.contains("Referer: https://www.tiktok.com/explore\r\n"));
        assert!(h.contains("Cookie: ttwid=1; tt_chain_token=abc\r\n"));
        assert!(h.contains("Range: bytes=0-\r\n"));
        assert!(!h.contains("Origin:"));
        assert!(has_manual_cookie(&h));
    }

    #[test]
    fn parses_hls_dom_message_and_infers_mime_from_url() {
        let raw = r#"{"__madify_media":true,"title":"Live","ua":"UA","items":[{"src":"https://cdn.example/live/master.m3u8","kind":"hls","w":1920,"h":1080,"d":0,"p":1,"t":"Stream"},{"src":"https://cdn.example/a.ogg","kind":"audio","w":0,"h":0,"d":12.5,"p":false,"t":"Track"}]}"#;
        let (title, ua, items) = parse_dom_message(raw).expect("dom media");
        assert_eq!(title, "Live");
        assert_eq!(ua, "UA");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].kind, Kind::Hls);
        assert!(items[0].playing);
        assert_eq!(items[1].kind, Kind::Audio);

        assert_eq!(infer_mime_from_url("https://cdn.example/v.webm?tok=1", true), "video/webm");
        assert_eq!(infer_mime_from_url("https://cdn.example/a.webm", false), "audio/webm");
        assert_eq!(infer_mime_from_url("https://cdn.example/v.MKV#t=5", true), "video/x-matroska");
        assert_eq!(infer_mime_from_url("https://cdn.example/v.mov", true), "video/quicktime");
        assert_eq!(infer_mime_from_url("https://cdn.example/v.ogv", true), "video/ogg");
        assert_eq!(infer_mime_from_url("https://cdn.example/a.ogg", false), "audio/ogg");
        assert_eq!(infer_mime_from_url("https://cdn.example/a.flac", false), "audio/flac");
        assert_eq!(infer_mime_from_url("https://cdn.example/a.wav", false), "audio/wav");
        assert_eq!(infer_mime_from_url("https://cdn.example/a.m4a", false), "audio/mp4");
        assert_eq!(infer_mime_from_url("https://cdn.example/a.aac", false), "audio/aac");
        assert_eq!(infer_mime_from_url("https://cdn.example/live/index.m3u8?x=1", true), "application/vnd.apple.mpegurl");
        assert_eq!(infer_mime_from_url("https://cdn.example/dash/manifest.mpd", true), "application/dash+xml");
        assert_eq!(infer_mime_from_url("https://cdn.example/stream", true), "video/mp4");
        assert_eq!(infer_mime_from_url("https://cdn.example/stream", false), "audio/mpeg");
    }
}
