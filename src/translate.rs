//! Penerjemah halaman dan teks pilihan, memakai layanan Google Translate. Ditulis oleh PhamTriHien
//! (Madify-Source PR #2). Teks dikirim ke Google hanya saat pengguna meminta terjemahan, dan skripnya
//! baru dipasang ke halaman saat itu juga, kecuali terjemahan cepat dinyalakan.
use crate::google::http;
use crate::lang::code;
use std::sync::atomic::{AtomicUsize, Ordering};
use serde::Serialize;
use serde_json::{json, Value};

pub const TARGETS: [(&str, &str); 10] = [
    ("vi", "Tiếng Việt"),
    ("en", "English"),
    ("id", "Indonesia"),
    ("es", "Español"),
    ("zh-CN", "中文"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("ar", "العربية"),
];

const BATCH_MAX_ITEMS: usize = 32;
const BATCH_MAX_BYTES: usize = 6_000;
/// Permintaan yang dilayani bersamaan; halaman tidak boleh memicu thread tanpa batas.
const JOBS: usize = 4;
const QUICK_MAX_CHARS: usize = 1_200;

fn find(want: &str) -> Option<&'static str> {
    TARGETS.iter().find(|(c, _)| c.eq_ignore_ascii_case(want)).map(|(c, _)| *c)
}

/// Bahasa tujuan. Kosong atau tidak dikenal: ikut bahasa antarmuka Madify.
pub fn valid_target(want: &str) -> &'static str {
    find(want).or_else(|| find(code())).or_else(|| find(code().split('-').next()?)).unwrap_or("en")
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DictEntry {
    pub pos: String,
    pub terms: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QuickRes {
    pub text: String,
    pub src: String,
    pub tl: String,
    pub phonetic: String,
    pub dict: Vec<DictEntry>,
}

fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn chunk_indices(texts: &[String], max_items: usize, max_bytes: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < texts.len() {
        let mut end = start;
        let mut bytes = 0usize;
        while end < texts.len() && end - start < max_items {
            let add = texts[end].len() + 3;
            if end > start && bytes + add > max_bytes {
                break;
            }
            bytes += add;
            end += 1;
        }
        ranges.push((start, end));
        start = end;
    }
    ranges
}

fn parse_batch(raw: &[u8], expected: usize) -> Result<(Vec<String>, String), String> {
    let v: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    let arr = v.as_array().ok_or("invalid batch response")?;
    if arr.len() != expected {
        return Err(format!("batch count mismatch: expected {expected}, got {}", arr.len()));
    }
    let mut out = Vec::with_capacity(expected);
    let mut src = String::new();
    for item in arr {
        match item {
            Value::Array(pair) => {
                let tr = pair.first().and_then(Value::as_str).unwrap_or("").to_string();
                if src.is_empty() {
                    if let Some(s) = pair.get(1).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        src = s.to_string();
                    }
                }
                out.push(tr);
            }
            Value::String(s) => out.push(s.clone()),
            _ => return Err("unexpected batch item".into()),
        }
    }
    Ok((out, src))
}

fn split_ws(s: &str) -> (&str, &str, &str) {
    let trimmed_start = s.trim_start();
    let lead = &s[..s.len() - trimmed_start.len()];
    let core = trimmed_start.trim_end();
    let trail = &trimmed_start[core.len()..];
    (lead, core, trail)
}

pub fn translate_batch(texts: &[String], target: &str) -> Result<(Vec<String>, String), String> {
    let tl = valid_target(target);
    let mut out = texts.to_vec();
    let mut send_idx = Vec::new();
    let mut encoded = Vec::new();
    let mut affixes = Vec::new();
    for (i, t) in texts.iter().enumerate() {
        let (lead, core, trail) = split_ws(t);
        if core.is_empty() {
            continue;
        }
        send_idx.push(i);
        encoded.push(form_encode(core));
        affixes.push((lead, trail));
    }
    if send_idx.is_empty() {
        return Ok((out, String::new()));
    }
    let url = format!("https://translate.googleapis.com/translate_a/t?client=gtx&sl=auto&tl={tl}");
    let mut detected = String::new();
    for (start, end) in chunk_indices(&encoded, BATCH_MAX_ITEMS, BATCH_MAX_BYTES) {
        let body = encoded[start..end].iter().map(|q| format!("q={q}")).collect::<Vec<_>>().join("&");
        let raw = http("POST", &url, "Content-Type: application/x-www-form-urlencoded; charset=utf-8", body.as_bytes())?;
        let (items, src) = parse_batch(&raw, end - start)?;
        if detected.is_empty() && !src.is_empty() {
            detected = src;
        }
        for ((pos, tr), (lead, trail)) in send_idx[start..end].iter().zip(items).zip(&affixes[start..end]) {
            out[*pos] = format!("{lead}{tr}{trail}");
        }
    }
    Ok((out, detected))
}

fn parse_quick(raw: &[u8], tl: &str) -> Result<QuickRes, String> {
    let v: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    let mut text = String::new();
    let mut phonetic = String::new();
    if let Some(segs) = v.get(0).and_then(Value::as_array) {
        for seg in segs {
            if let Some(t) = seg.get(0).and_then(Value::as_str) {
                text.push_str(t);
            }
            if phonetic.is_empty() {
                let p = seg
                    .get(3)
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| seg.get(2).and_then(Value::as_str).filter(|s| !s.trim().is_empty()));
                if let Some(p) = p {
                    phonetic = p.trim().to_string();
                }
            }
        }
    }
    let src = v.get(2).and_then(Value::as_str).unwrap_or("").to_string();
    let mut dict = Vec::new();
    if let Some(entries) = v.get(1).and_then(Value::as_array) {
        for entry in entries.iter().take(3) {
            let pos = entry.get(0).and_then(Value::as_str).unwrap_or("").trim().to_string();
            let terms: Vec<String> = entry
                .get(1)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .take(5)
                .collect();
            if !pos.is_empty() && !terms.is_empty() {
                dict.push(DictEntry { pos, terms });
            }
        }
    }
    Ok(QuickRes { text, src, tl: tl.to_string(), phonetic, dict })
}

fn same_lang(a: &str, b: &str) -> bool {
    let base = |s: &str| s.split('-').next().unwrap_or(s).to_ascii_lowercase();
    !a.is_empty() && base(a) == base(b)
}

fn fetch_quick(text: &str, tl: &str) -> Result<QuickRes, String> {
    let url = format!("https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl={tl}&dt=t&dt=bd&dt=rm");
    let body = format!("q={}", form_encode(text));
    let raw = http("POST", &url, "Content-Type: application/x-www-form-urlencoded; charset=utf-8", body.as_bytes())?;
    parse_quick(&raw, tl)
}

pub fn translate_quick(text: &str, target: &str, auto_flip: bool) -> Result<QuickRes, String> {
    let clipped: String = text.trim().chars().take(QUICK_MAX_CHARS).collect();
    if clipped.is_empty() {
        return Err("empty text".into());
    }
    let tl = valid_target(target);
    let res = fetch_quick(&clipped, tl)?;
    if auto_flip && same_lang(&res.src, tl) {
        let alt = if same_lang(tl, "en") { valid_target("") } else { "en" };
        if alt != tl {
            if let Ok(flipped) = fetch_quick(&clipped, alt) {
                return Ok(flipped);
            }
        }
    }
    Ok(res)
}

pub fn handle_req(raw: &str) -> Option<String> {
    let v: Value = serde_json::from_str(raw).ok()?;
    if v.get("__madify_tr").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let kind = v.get("kind").and_then(Value::as_str)?;
    let rid = v.get("rid").and_then(Value::as_u64).unwrap_or(0);
    let gen = v.get("gen").and_then(Value::as_u64).unwrap_or(0);
    let tl = v.get("tl").and_then(Value::as_str).unwrap_or("");
    // Pengaman: dilepas otomatis saat fungsi ini selesai.
    struct Job;
    impl Drop for Job {
        fn drop(&mut self) {
            RUNNING.fetch_sub(1, Ordering::Relaxed);
        }
    }
    static RUNNING: AtomicUsize = AtomicUsize::new(0);
    let full = RUNNING.fetch_add(1, Ordering::Relaxed) >= JOBS;
    let _job = Job;
    if full {
        return Some(json!({ "__madify_tr": true, "kind": kind, "rid": rid, "gen": gen, "err": "busy" }).to_string());
    }
    let reply = match kind {
        "batch" => {
            let texts: Vec<String> = v
                .get("texts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(BATCH_MAX_ITEMS + 1)
                .map(String::from)
                .collect();
            match translate_batch(&texts, tl) {
                Ok((items, src)) => json!({ "__madify_tr": true, "kind": "batch", "rid": rid, "gen": gen, "items": items, "src": src }),
                Err(e) => json!({ "__madify_tr": true, "kind": "batch", "rid": rid, "gen": gen, "err": e }),
            }
        }
        "quick" => {
            let text = v.get("text").and_then(Value::as_str).unwrap_or("");
            let auto_flip = v.get("auto").and_then(Value::as_bool).unwrap_or(true);
            match translate_quick(text, tl, auto_flip) {
                Ok(res) => json!({ "__madify_tr": true, "kind": "quick", "rid": rid, "gen": gen, "res": res }),
                Err(e) => json!({ "__madify_tr": true, "kind": "quick", "rid": rid, "gen": gen, "err": e }),
            }
        }
        _ => return None,
    };
    Some(reply.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_and_encoding() {
        assert_eq!(valid_target("vi"), "vi");
        assert_eq!(valid_target("ZH-cn"), "zh-CN");
        assert_eq!(valid_target("ar"), "ar");
        assert_eq!(valid_target("unknown"), valid_target(""));
        assert_eq!(form_encode("a b&é"), "a%20b%26%C3%A9");
    }

    #[test]
    fn chunks_respect_limits() {
        let items: Vec<String> = (0..10).map(|i| format!("item{i}")).collect();
        assert_eq!(chunk_indices(&items, 4, 1000), vec![(0, 4), (4, 8), (8, 10)]);
        let long = vec!["a".repeat(50), "b".repeat(50), "c".repeat(10)];
        assert_eq!(chunk_indices(&long, 32, 60), vec![(0, 1), (1, 2), (2, 3)]);
    }

    #[test]
    fn parses_batch_variants() {
        let nested = br#"[["Xin ch\u00e0o","en"],["Tr\u00ecnh duy\u1ec7t","en"]]"#;
        assert_eq!(parse_batch(nested, 2).unwrap(), (vec!["Xin chào".into(), "Trình duyệt".into()], "en".into()));
        let flat = br#"["Hello","World"]"#;
        assert_eq!(parse_batch(flat, 2).unwrap(), (vec!["Hello".into(), "World".into()], String::new()));
        assert!(parse_batch(flat, 3).is_err());
    }

    #[test]
    fn parses_quick_dictionary_payload() {
        let sample = r#"[[["nhẹ","lightweight",null,null,3],[null,null,null,"ˈlītˌwāt"]],[["adjective",["nhẹ cân","gọn"],[],"light-weight",3]],"en"]"#;
        let res = parse_quick(sample.as_bytes(), "vi").unwrap();
        assert_eq!(res.text, "nhẹ");
        assert_eq!(res.src, "en");
        assert_eq!(res.tl, "vi");
        assert_eq!(res.phonetic, "ˈlītˌwāt");
        assert_eq!(res.dict, vec![DictEntry { pos: "adjective".into(), terms: vec!["nhẹ cân".into(), "gọn".into()] }]);
    }

    #[test]
    fn ignores_unrelated_messages() {
        assert!(handle_req(r#"{"foo":"bar"}"#).is_none());
        assert!(handle_req("not json").is_none());
    }

    #[test]
    fn handle_req_batch_verifies_items_key() {
        let req = r#"{"__madify_tr":true,"kind":"batch","rid":1,"tl":"vi","texts":[]}"#;
        let out = handle_req(req).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["__madify_tr"], true);
        assert_eq!(v["kind"], "batch");
        assert!(v.get("items").is_some());
    }
}
