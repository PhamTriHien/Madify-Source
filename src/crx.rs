//! Ekstensi dari Chrome Web Store: unduh paketnya, cocokkan pemiliknya, bongkar, dan baca manifestnya.
use crate::google::{http_max, sha256};
use crate::lang::{tr, trf};
use serde_json::Value;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

pub const STORE: &str = "https://chromewebstore.google.com/category/extensions";
const MAX: usize = 120_000_000;

#[derive(Clone, Default)]
pub struct Info {
    pub name: String,
    pub version: String,
    pub about: String,
    /// Halaman tombol dan halaman pilihan, relatif terhadap folder ekstensi.
    pub popup: String,
    pub options: String,
    pub icon: Option<PathBuf>,
    /// Punya tombol tanpa halaman: kliknya diteruskan ke ekstensi.
    pub click: bool,
    /// Yang bisa dilakukan ekstensi ini, dalam bahasa pengguna.
    pub access: Vec<String>,
    /// Untuk pengelola skrip pengguna: nama-nama yang mungkin dipakai dunia terpisahnya.
    pub worlds: Vec<String>,
    /// Izin mentah, untuk mengetahui apakah pembaruan meminta lebih.
    wants: Vec<String>,
}

impl Info {
    /// Mengambil suara atau gambar tab, misalnya pengeras volume.
    pub fn captures(&self) -> bool {
        self.wants.iter().any(|w| w == "tabCapture")
    }
}

pub enum Msg {
    /// Mesin web yang lama sudah berhenti; yang baru boleh dinyalakan.
    EngineOff,
    /// Bookmark (None: tidak terbaca) dan riwayat dari browser lain.
    Imported(Option<Vec<crate::store::Bookmark>>, Vec<crate::store::Visit>),
    /// Logo sebuah situs (nama host) baru saja disimpan.
    Icon(String),
    Ready(String, Info),
    /// Salinan baru dari folder pengembang sudah disiapkan di `<id>.baru`.
    Fresh(String),
    Failed(String),
}

fn valid(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// Id ekstensi bila alamat ini halaman ekstensi di Chrome Web Store.
pub fn store_id(url: &str) -> Option<&str> {
    let path = url
        .strip_prefix("https://chromewebstore.google.com/")
        .or_else(|| url.strip_prefix("https://chrome.google.com/webstore/"))?;
    let path = path.split(['?', '#']).next()?;
    path.split('/').any(|p| p == "detail").then(|| path.split('/').find(|p| valid(p)))?
}

pub fn folder(dir: &Path, id: &str) -> PathBuf {
    dir.join("ekstensi").join(id)
}

/// Id ekstensi bila sebuah unduhan sebenarnya paket CRX dari Chrome Web Store.
/// Dikenali dari nama berkas `<id>_<versi>.crx` atau dari alamat layanan CRX,
/// supaya paket ekstensi langsung dipasang, bukan diunduh sebagai berkas (lalu gagal).
pub fn download_id(uri: &str, file: &str) -> Option<String> {
    let name = file.rsplit(['\\', '/']).next().unwrap_or(file).to_ascii_lowercase();
    let crx = name.ends_with(".crx") || uri.contains("/service/update2/crx") || uri.contains("/crx/blobs/");
    if !crx {
        return None;
    }
    let from_name = name.split(['_', '.']).next().unwrap_or("").to_string();
    let from_uri = uri
        .rsplit_once("id%3D")
        .or_else(|| uri.rsplit_once("id="))
        .map(|(_, r)| r.chars().take(32).collect::<String>().to_ascii_lowercase())
        .unwrap_or_default();
    [from_name, from_uri].into_iter().find(|c| valid(c))
}

fn varint(b: &mut &[u8]) -> Option<u64> {
    let mut v = 0;
    for i in 0..10 {
        let (x, rest) = b.split_first()?;
        *b = rest;
        v |= ((x & 0x7f) as u64) << (7 * i);
        if x & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// Isian bertipe byte dari satu pesan protobuf: (nomor, isi).
fn fields(mut b: &[u8]) -> Option<Vec<(u64, &[u8])>> {
    let mut out = vec![];
    while !b.is_empty() {
        let tag = varint(&mut b)?;
        if tag & 7 != 2 {
            return None;
        }
        let n = varint(&mut b)? as usize;
        out.push((tag >> 3, b.get(..n)?));
        b = &b[n..];
    }
    Some(out)
}

/// Id ekstensi dari kunci publiknya, dihitung seperti di Chrome.
fn id_of(key: &[u8]) -> String {
    sha256(key)[..16].iter().flat_map(|b| [b >> 4, b & 15]).map(|n| (b'a' + n) as char).collect()
}

/// Pisahkan paket CRX3 menjadi kunci publik pemiliknya dan arsip ZIP-nya.
/// Paket yang kuncinya bukan milik `id` ditolak.
fn split<'a>(raw: &'a [u8], id: &str) -> Option<(&'a [u8], &'a [u8])> {
    let num = |at: usize| Some(u32::from_le_bytes(raw.get(at..at + 4)?.try_into().ok()?) as usize);
    if !raw.starts_with(b"Cr24") || num(4)? != 3 {
        return None;
    }
    let end = num(8)?.checked_add(12)?;
    let (head, zip) = (raw.get(12..end)?, raw.get(end..)?);
    let key = fields(head)?.into_iter().filter(|f| f.0 == 2 || f.0 == 3).find_map(|(_, proof)| {
        let key = fields(proof)?.into_iter().find(|f| f.0 == 1)?.1;
        (id_of(key) == id).then_some(key)
    })?;
    zip.starts_with(b"PK").then_some((key, zip))
}

fn b64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

fn unb64(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut acc, mut bits) = (vec![], 0u32, 0);
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn json(file: &Path) -> Option<Value> {
    let raw = std::fs::read(file).ok()?;
    serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw)).ok()
}

fn lookup_msg(dir: &Path, m: &Value, key: &str) -> Option<String> {
    let code = crate::lang::code().replace('-', "_");
    let own = m["default_locale"].as_str().unwrap_or("en");
    for l in [code.as_str(), code.split('_').next().unwrap_or("en"), own, "en"] {
        let Some(v) = json(&dir.join("_locales").join(l).join("messages.json")) else { continue };
        let hit = v.as_object().and_then(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)));
        if let Some(t) = hit.and_then(|(_, v)| v["message"].as_str()) {
            return Some(t.into());
        }
    }
    None
}

/// Teks manifest; `__MSG_nama__` diambil dari folder bahasa ekstensi.
fn text(dir: &Path, m: &Value, s: &str) -> String {
    if !s.contains("__MSG_") {
        return s.into();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("__MSG_") {
        out.push_str(&rest[..start]);
        let after_prefix = &rest[start + 6..];
        if let Some(end) = after_prefix.find("__") {
            let key = &after_prefix[..end];
            if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'@') {
                if let Some(val) = lookup_msg(dir, m, key) {
                    out.push_str(&val);
                } else {
                    out.push_str(key);
                }
                rest = &after_prefix[end + 2..];
                continue;
            }
        }
        out.push_str("__MSG_");
        rest = after_prefix;
    }
    out.push_str(rest);
    out
}

/// Semua nama ekstensi dalam bahasa apa pun yang disediakannya. Mesin web memakai salah satunya.
fn names(dir: &Path, m: &Value) -> Vec<String> {
    let raw = m["name"].as_str().unwrap_or_default();
    let mut out = vec![text(dir, m, raw)];
    if let Some(key) = raw.strip_prefix("__MSG_").and_then(|s| s.strip_suffix("__")) {
        for l in std::fs::read_dir(dir.join("_locales")).into_iter().flatten().flatten() {
            let Some(v) = json(&l.path().join("messages.json")) else { continue };
            let hit = v.as_object().and_then(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)));
            out.extend(hit.and_then(|(_, v)| v["message"].as_str()).map(String::from));
        }
    }
    out.retain(|n| !n.is_empty());
    out.sort();
    out.dedup();
    out
}

/// Berkas di dalam folder ekstensi; alamat yang keluar dari folder itu tidak dipakai.
fn page(v: &Value) -> String {
    let p = v.as_str().unwrap_or("").trim_start_matches('/');
    if p.contains("..") || p.contains(':') || p.contains('\\') { String::new() } else { p.into() }
}

fn access(wants: &[String]) -> Vec<String> {
    let host = |w: &&String| w.contains("://") || *w == "<all_urls>";
    let every = |w: &String| w == "<all_urls>" || w.split_once("://").is_some_and(|(_, r)| r.starts_with("*/"));
    let mut out = vec![];
    if wants.iter().any(every) {
        out.push(tr("Membaca dan mengubah isi semua situs yang kamu buka").to_string());
    } else {
        let mut sites: Vec<&str> = wants.iter().filter(host).filter_map(|w| w.split("://").nth(1)?.split('/').next()).map(|h| h.trim_start_matches("*.")).collect();
        sites.sort();
        sites.dedup();
        if !sites.is_empty() {
            let more = if sites.len() > 3 { ", …" } else { "" };
            out.push(trf("Membaca dan mengubah isi {}", &[&format!("{}{more}", sites[..sites.len().min(3)].join(", "))]));
        }
    }
    let has = |n: &[&str]| wants.iter().any(|w| n.contains(&w.as_str()));
    for (names, line) in [
        (&["tabs", "webNavigation", "history"][..], "Melihat alamat yang kamu kunjungi"),
        (&["downloads"][..], "Mengatur unduhan"),
        (&["clipboardRead"][..], "Membaca papan klip"),
        (&["proxy", "debugger"][..], "Mengendalikan koneksi atau halaman"),
        (&["nativeMessaging"][..], "Berbicara dengan aplikasi lain di komputer ini"),
        (&["management"][..], "Mengatur ekstensi lain"),
        (&["userScripts"][..], "Menjalankan skrip tambahan yang kamu pasang di dalamnya"),
    ] {
        if has(names) {
            out.push(tr(line).into());
        }
    }
    out
}

/// Baca manifest ekstensi yang sudah dibongkar.
pub fn read(dir: &Path) -> Result<Info, String> {
    let m = json(&dir.join("manifest.json")).ok_or_else(|| tr("Paket ekstensinya rusak.").to_string())?;
    if m.get("theme").is_some() || m.get("app").is_some() {
        return Err(tr("Ini tema atau aplikasi Chrome, bukan ekstensi.").into());
    }
    if !matches!(m["manifest_version"].as_u64(), Some(2 | 3)) {
        return Err(tr("Ekstensi ini memakai format lama (Manifest V2) yang sudah tidak didukung mesin Chromium.").into());
    }
    let list = |v: &Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(String::from).collect() };
    let mut wants = list(&m["permissions"]);
    wants.extend(list(&m["host_permissions"]));
    wants.extend(m["content_scripts"].as_array().into_iter().flatten().flat_map(|c| list(&c["matches"])));
    wants.sort();
    wants.dedup();
    let action = if m["action"].is_object() {
        &m["action"]
    } else if m["browser_action"].is_object() {
        &m["browser_action"]
    } else {
        &m["page_action"]
    };
    let pick_icon = |v: &Value| -> Option<PathBuf> {
        if let Some(o) = v.as_object() {
            let mut all: Vec<(i32, &Value)> = o.iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect();
            all.sort_by_key(|(n, _)| if *n >= 48 { *n } else { 10_000 - n });
            let p = page(all.first()?.1);
            (!p.is_empty()).then(|| dir.join(p))
        } else {
            let p = page(v);
            (!p.is_empty()).then(|| dir.join(p))
        }
    };
    let icon = pick_icon(&m["icons"]).or_else(|| pick_icon(&action["default_icon"]));
    let options = page(&m["options_ui"]["page"]);
    let popup = page(&action["default_popup"]);
    let bg = &m["background"];
    let has_bg = bg["service_worker"].is_string()
        || bg["scripts"].as_array().is_some_and(|a| !a.is_empty())
        || bg["page"].is_string();
    let raw_name = m["name"].as_str().filter(|s| !s.is_empty()).or_else(|| action["default_title"].as_str()).unwrap_or("?");
    Ok(Info {
        name: text(dir, &m, raw_name),
        version: m["version"].as_str().unwrap_or("0").into(),
        about: text(dir, &m, m["description"].as_str().unwrap_or("")),
        click: popup.is_empty() && action.is_object() && has_bg,
        popup,
        options: if options.is_empty() { page(&m["options_page"]) } else { options },
        icon,
        access: access(&wants),
        worlds: if wants.iter().any(|w| w == "userScripts") { names(dir, &m) } else { Vec::new() },
        wants,
    })
}

fn address(id: &str, version: &str, response: &str) -> String {
    let raw = crate::engine::version().split(' ').next().unwrap_or("");
    let engine = if raw.bytes().next().is_some_and(|b| b.is_ascii_digit()) { raw } else { "120.0.0.0" };
    format!(
        "https://clients2.google.com/service/update2/crx?response={response}&os=win&arch=x64&os_arch=x86_64&prod=chromiumcrx\
         &prodchannel=&prodversion={engine}&lang={}&acceptformat=crx3&x=id%3D{id}{version}%26uc",
        crate::lang::code()
    )
}

/// Id ekstensi dari header CRX3 (signed_header_data → crx_id), untuk berkas `.crx` mana pun.
fn header_id(raw: &[u8]) -> Option<String> {
    let num = |at: usize| Some(u32::from_le_bytes(raw.get(at..at + 4)?.try_into().ok()?) as usize);
    if !raw.starts_with(b"Cr24") || num(4)? != 3 {
        return None;
    }
    let head = raw.get(12..num(8)?.checked_add(12)?)?;
    let signed = fields(head)?.into_iter().find(|f| f.0 == 10000)?.1;
    let cid = fields(signed)?.into_iter().find(|f| f.0 == 1)?.1;
    (cid.len() == 16).then(|| cid.iter().flat_map(|b| [b >> 4, b & 15]).map(|n| (b'a' + n) as char).collect())
}

/// Siapkan ekstensi dari berkas `.crx` yang dipilih pengguna (bukan dari toko).
/// Id diambil dari header paket, lalu kuncinya dicocokkan dan paketnya dibongkar.
pub fn open_file(dir: &Path, file: &Path) -> Result<(String, Info), String> {
    let bad = || tr("Paket ekstensinya rusak.").to_string();
    // Ukuran dicek dulu supaya berkas raksasa tidak dimuat ke memori.
    if std::fs::metadata(file).map_err(|e| e.to_string())?.len() > MAX as u64 {
        return Err(bad());
    }
    let raw = std::fs::read(file).map_err(|e| e.to_string())?;
    let id = header_id(&raw).ok_or_else(bad)?;
    let (key, zip) = split(&raw, &id).ok_or_else(bad)?;
    let info = unpack(dir, &id, key, zip, true)?;
    Ok((id, info))
}

/// Catatan folder asal ekstensi pengembang. Letaknya di luar folder ekstensi, supaya isi paket tidak bisa memalsukannya.
fn origin(dir: &Path, id: &str) -> PathBuf {
    dir.join("ekstensi").join(format!("{id}.asal"))
}

/// Folder asal, bila ekstensi ini dimuat dari folder.
pub fn source(dir: &Path, id: &str) -> Option<PathBuf> {
    std::fs::read_to_string(origin(dir, id)).ok().filter(|s| !s.is_empty()).map(PathBuf::from)
}

pub fn forget(dir: &Path, id: &str) {
    let _ = std::fs::remove_file(origin(dir, id));
}

/// Salin folder ekstensi. Tautan dilewati, dan ukurannya dibatasi seperti paket biasa.
fn copy(from: &Path, to: &Path, depth: u32, left: &mut u64) -> Result<(), String> {
    let e = |e: std::io::Error| e.to_string();
    let big = || tr("Folder ekstensinya terlalu besar.").to_string();
    if depth > 24 {
        return Err(big());
    }
    std::fs::create_dir_all(to).map_err(e)?;
    for f in std::fs::read_dir(from).map_err(e)? {
        let f = f.map_err(e)?;
        let (kind, name) = (f.file_type().map_err(e)?, f.file_name());
        if kind.is_symlink() || name == ".git" || depth == 0 && name == "_metadata" {
            continue;
        }
        if kind.is_dir() {
            copy(&f.path(), &to.join(name), depth + 1, left)?;
        } else {
            *left = left.checked_sub(f.metadata().map_err(e)?.len() + 1).ok_or_else(big)?;
            std::fs::write(to.join(name), std::fs::read(f.path()).map_err(e)?).map_err(e)?;
        }
    }
    Ok(())
}

/// Muat ekstensi yang sedang dikembangkan dari sebuah folder. Madify bekerja dengan salinannya,
/// jadi berkas pengembangnya tidak pernah diubah. `have`: id yang sudah terpasang.
pub fn open_folder(dir: &Path, from: &Path, have: &[String]) -> Result<(String, Info), String> {
    let m = json(&from.join("manifest.json")).ok_or_else(|| tr("Folder ini tidak berisi manifest.json yang bisa dibaca.").to_string())?;
    // Tanpa kunci sendiri, id-nya dibuat dari letak folder supaya selalu sama.
    let key = m["key"].as_str().and_then(unb64).unwrap_or_else(|| sha256(from.to_string_lossy().to_lowercase().as_bytes()).to_vec());
    let id = id_of(&key);
    if have.contains(&id) {
        return Err(tr("Ekstensi ini sudah terpasang.").into());
    }
    let info = take(dir, &id, from, &key)?;
    std::fs::write(origin(dir, &id), from.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    Ok((id, info))
}

/// Ambil ulang isi folder pengembang ke `<id>.baru`.
pub fn reload(dir: &Path, id: &str) -> Result<(), String> {
    let from = source(dir, id).ok_or_else(|| tr("Paket ekstensinya rusak.").to_string())?;
    let key = json(&folder(dir, id).join("manifest.json")).and_then(|m| unb64(m["key"].as_str()?)).ok_or_else(|| tr("Paket ekstensinya rusak.").to_string())?;
    take(dir, id, &from, &key).map(|_| ())
}

fn take(dir: &Path, id: &str, from: &Path, key: &[u8]) -> Result<Info, String> {
    // Folder data tidak boleh ikut tersalin ke dalam dirinya sendiri.
    let full = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
    if full(dir).starts_with(full(from)) {
        return Err(tr("Folder ekstensinya terlalu besar.").into());
    }
    let new = fresh(dir, id)?;
    let out = copy(from, &new, 0, &mut (MAX as u64)).and_then(|_| settle(&new, key, true));
    if out.is_err() {
        let _ = std::fs::remove_dir_all(&new);
    }
    out
}

/// Penyesuai API tab untuk ekstensi. WebView2 tidak menyuntikkan skrip ke halaman ekstensi,
/// jadi `adapt` menaruhnya di berkas ekstensi itu sendiri.
const SHIM: &str = include_str!("../assets/ekstensi.js");
const WORKER: &str = "madify-latar.js";
const TAG: &str = "<script src=\"/madify-ekstensi.js\"></script>";

/// Tulis hanya bila isinya berubah; true bila berubah.
fn put(file: &Path, text: &[u8]) -> std::io::Result<bool> {
    if std::fs::read(file).is_ok_and(|b| b == text) {
        return Ok(false);
    }
    std::fs::write(file, text)?;
    Ok(true)
}

/// Halaman dengan penyesuai sebagai skrip pertamanya. None bila tidak perlu diubah.
fn tagged(html: &[u8]) -> Option<Vec<u8>> {
    let low = html.to_ascii_lowercase();
    let find = |w: &str, from: usize| low[from..].windows(w.len()).position(|x| x == w.as_bytes()).map(|n| n + from);
    let script = find("<script", 0)?;
    if find("/madify-ekstensi.js", 0).is_some() {
        return None;
    }
    let mut from = 0;
    let head = loop {
        let Some(at) = find("<head", from) else { break None };
        if low.get(at + 5).is_some_and(|c| *c == b'>' || c.is_ascii_whitespace()) {
            break find(">", at).map(|n| n + 1);
        }
        from = at + 5; // <header>
    };
    let at = head.filter(|h| *h <= script).unwrap_or(script);
    Some([&html[..at], TAG.as_bytes(), &html[at..]].concat())
}

fn pages(dir: &Path, depth: u8, changed: &mut bool) -> std::io::Result<()> {
    for f in std::fs::read_dir(dir)?.flatten() {
        let (p, kind) = (f.path(), f.file_type()?);
        if kind.is_dir() && depth < 12 {
            pages(&p, depth + 1, changed)?;
        } else if kind.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm")) {
            if let Some(new) = tagged(&std::fs::read(&p)?) {
                *changed |= put(&p, &new)?;
            }
        }
    }
    Ok(())
}

/// Versi sedikit lebih tinggi: mesin web hanya membaca ulang service worker bila versinya berubah.
fn bump(v: &str) -> String {
    let mut n: Vec<u32> = v.split('.').map(|x| x.parse().unwrap_or(0)).collect();
    let full = n.len() >= 4;
    match n.last_mut() {
        Some(l) if full => *l = if *l < 65535 { *l + 1 } else { 0 },
        _ => n.push(1),
    }
    n.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(".")
}

/// Naikkan sedikit versinya, supaya mesin web yang belum menyala nanti tidak memakai service worker lama.
pub fn nudge(dir: &Path) {
    let file = dir.join("manifest.json");
    if let Some(mut m) = json(&file) {
        m["version"] = bump(m["version"].as_str().unwrap_or("0")).into();
        let _ = std::fs::write(file, m.to_string());
    }
}

/// Pasang penyesuai Madify di folder ekstensi. Aman dijalankan berulang kali.
/// `known`: ekstensinya sudah pernah dimuat mesin web.
pub fn adapt(dir: &Path, known: bool) -> std::io::Result<()> {
    let file = dir.join("manifest.json");
    let Some(mut m) = json(&file) else { return Ok(()) };
    let mut changed = put(&dir.join("madify-ekstensi.js"), SHIM.as_bytes())?;
    changed |= put(&dir.join("madify-klik.html"), format!("<!doctype html><title>Madify</title>{TAG}").as_bytes())?;
    if m["permissions"].as_array().is_some_and(|l| l.iter().any(|x| x == "userScripts")) {
        changed |= put(&dir.join("madify-skrip.js"), include_bytes!("../assets/skrip.js"))?;
        changed |= put(&dir.join("madify-kode.js"), include_bytes!("../assets/kode.js"))?;
    }
    pages(dir, 0, &mut changed)?;
    let own = page(&m["background"]["service_worker"]);
    let (base, name) = own.rsplit_once('/').map_or(("", own.as_str()), |(b, n)| (b, n));
    if !own.is_empty() && name != WORKER {
        // Pembungkusnya di folder yang sama, supaya alamat relatif di dalam kode ekstensi tidak berubah.
        let url = Value::from(format!("./{}", name.replace('%', "%25").replace('#', "%23").replace('?', "%3F")));
        let code = if m["background"]["type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("module")) {
            format!("import \"/madify-ekstensi.js\";\nimport {url};\n")
        } else {
            format!("importScripts(\"/madify-ekstensi.js\", {url});\n")
        };
        put(&dir.join(base).join(WORKER), code.as_bytes())?;
        m["background"]["service_worker"] = if base.is_empty() { WORKER.into() } else { format!("{base}/{WORKER}").into() };
        changed = true;
    }
    if changed {
        if known {
            m["version"] = bump(m["version"].as_str().unwrap_or("0")).into();
        }
        put(&file, m.to_string().as_bytes())?;
    }
    Ok(())
}

/// Izin `activeTab` baru berlaku setelah klik di tombol asli peramban, yang tidak ada di WebView2.
/// Gantinya akses situs biasa, yang ikut ditampilkan di pertanyaan sebelum memasang.
/// Akses situs yang baru diminta saat berjalan (`optional_host_permissions`) juga dipindah ke sini,
/// karena WebView2 tidak punya dialog untuk memberikannya belakangan.
fn widen(m: &mut Value) {
    let later: Vec<Value> = m["optional_host_permissions"].as_array().cloned().unwrap_or_default();
    if !later.is_empty() {
        if !m["host_permissions"].is_array() {
            m["host_permissions"] = serde_json::json!([]);
        }
        if let Some(l) = m["host_permissions"].as_array_mut() {
            for h in later {
                if !l.contains(&h) {
                    l.push(h);
                }
            }
        }
    }
    let has = |m: &Value, k: &str, w: &str| m[k].as_array().is_some_and(|l| l.iter().any(|x| x == w));
    if has(m, "permissions", "activeTab") && has(m, "permissions", "scripting") && !has(m, "host_permissions", "<all_urls>") {
        match m["host_permissions"].as_array_mut() {
            Some(l) => l.push("<all_urls>".into()),
            None => m["host_permissions"] = serde_json::json!(["<all_urls>"]),
        }
    }
}

/// Akses situs tambahannya sudah disetujui saat ekstensi ini dipasang.
fn agreed(m: &Value) -> bool {
    let list = |k: &str| m[k].as_array().cloned().unwrap_or_default();
    let (later, now) = (list("optional_host_permissions"), list("host_permissions"));
    !later.is_empty() && later.iter().all(|h| now.contains(h))
}

/// Izin `w` sudah tercakup oleh izin yang dimiliki sekarang.
fn covered(have: &[String], w: &String) -> bool {
    have.contains(w) || w.contains("://") && have.iter().any(|h| h == "<all_urls>")
}

/// Unduh ekstensi dan siapkan di `<id>.baru`. Belum dipasang ke mesin.
/// Unduhannya lewat HTTPS dari Google, dan kunci di paketnya harus cocok dengan `id`.
pub fn fetch(dir: &Path, id: &str, wide: bool) -> Result<Info, String> {
    let bad = || tr("Paket ekstensinya rusak.").to_string();
    if !valid(id) {
        return Err(bad());
    }
    let raw = http_max("GET", &address(id, "%26installsource%3Dondemand", "redirect"), "", &[], MAX).map_err(|e| match e.as_str() {
        "HTTP 204" | "HTTP 404" => tr("Chrome Web Store tidak menyediakan ekstensi ini untuk Madify.").into(),
        _ => e,
    })?;
    let (key, zip) = split(&raw, id).ok_or_else(bad)?;
    unpack(dir, id, key, zip, wide)
}

/// Folder `<id>.baru` yang kosong.
fn fresh(dir: &Path, id: &str) -> Result<PathBuf, String> {
    let e = |e: std::io::Error| e.to_string();
    let new = dir.join("ekstensi").join(format!("{id}.baru"));
    if new.exists() {
        std::fs::remove_dir_all(&new).map_err(e)?;
    }
    std::fs::create_dir_all(&new).map_err(e)?;
    Ok(new)
}

/// Sesuaikan isi folder yang baru ditulis, lalu baca manifestnya.
fn settle(new: &Path, key: &[u8], wide: bool) -> Result<Info, String> {
    let e = |e: std::io::Error| e.to_string();
    read(new)?;
    // Dengan kunci aslinya, id ekstensi sama seperti di Chrome.
    let file = new.join("manifest.json");
    let mut m = json(&file).unwrap_or_default();
    m["key"] = b64(key).into();
    if let Some(o) = m.as_object_mut() {
        o.remove("update_url");
    }
    if wide {
        widen(&mut m);
    }
    std::fs::write(&file, m.to_string()).map_err(e)?;
    adapt(new, false).map_err(e)?;
    read(new)
}

fn unpack(dir: &Path, id: &str, key: &[u8], zip: &[u8], wide: bool) -> Result<Info, String> {
    let e = |e: std::io::Error| e.to_string();
    let new = fresh(dir, id)?;
    let out = (|| {
        let file = new.join("paket.zip");
        std::fs::write(&file, zip).map_err(e)?;
        // tar bawaan Windows membaca ZIP dan menolak nama berkas yang keluar dari folder tujuan.
        let tar = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32\\tar.exe");
        let run = std::process::Command::new(tar).arg("-xf").arg(&file).arg("-C").arg(&new).creation_flags(0x0800_0000).output().map_err(e)?;
        std::fs::remove_file(&file).map_err(e)?;
        if !run.status.success() {
            return Err(tr("Paket ekstensinya rusak.").to_string());
        }
        // Folder tanda tangan toko tidak diterima mesin untuk ekstensi yang dimuat dari folder.
        let _ = std::fs::remove_dir_all(new.join("_metadata"));
        settle(&new, key, wide)
    })();
    if out.is_err() {
        let _ = std::fs::remove_dir_all(&new);
    } else {
        forget(dir, id); // dari paket, bukan lagi dari folder pengembang
    }
    out
}

/// Pasang folder yang sudah disiapkan. Folder lama baru dihapus setelah penggantinya di tempat.
pub fn swap(dir: &Path, id: &str) -> std::io::Result<()> {
    let base = dir.join("ekstensi");
    let (now, new, old) = (base.join(id), base.join(format!("{id}.baru")), base.join(format!("{id}.lama")));
    if new.join("manifest.json").is_file() {
        if now.exists() {
            if old.exists() {
                std::fs::remove_dir_all(&old)?;
            }
            std::fs::rename(&now, &old)?;
        }
        if let Err(e) = std::fs::rename(&new, &now) {
            let _ = std::fs::rename(&old, &now);
            return Err(e);
        }
    }
    let _ = std::fs::remove_dir_all(old);
    Ok(())
}

pub fn discard(dir: &Path, id: &str) {
    let _ = std::fs::remove_dir_all(dir.join("ekstensi").join(format!("{id}.baru")));
}

fn offered(xml: &str) -> Option<&str> {
    let t = &xml[xml.find("<updatecheck")?..];
    let t = &t[..t.find('>')?];
    let v = t.split(" version=\"").nth(1)?.split('"').next()?;
    (t.contains("status=\"ok\"") && !v.is_empty()).then_some(v)
}

/// Siapkan versi baru sebuah ekstensi; dipakai saat Madify dibuka berikutnya.
/// Versi yang meminta izin tambahan tidak dipasang diam-diam.
pub fn refresh(dir: &Path, id: &str, now: &Info) {
    let ask = address(id, &format!("%26v%3D{}", now.version), "updatecheck");
    let Ok(raw) = http_max("GET", &ask, "", &[], 1_000_000) else { return };
    let xml = String::from_utf8_lossy(&raw);
    if offered(&xml).is_none_or(|v| v == now.version) {
        return;
    }
    // Ekstensi dari versi Madify lama belum disetujui untuk akses pengganti `activeTab`.
    let wide = now.wants.iter().any(|w| w == "<all_urls>") || json(&folder(dir, id).join("manifest.json")).is_some_and(|m| agreed(&m));
    if fetch(dir, id, wide).is_ok_and(|i| i.wants.iter().any(|w| !covered(&now.wants, w))) {
        discard(dir, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alamat_toko() {
        let id = "ddkjiahejlhfcafbddmgiahcphecmpfh";
        assert_eq!(store_id(&format!("https://chromewebstore.google.com/detail/ublock-origin-lite/{id}?hl=en")), Some(id));
        assert_eq!(store_id(&format!("https://chromewebstore.google.com/detail/{id}")), Some(id));
        assert_eq!(store_id(&format!("https://chromewebstore.google.com/u/0/detail/ublock-origin-lite/{id}")), Some(id));
        assert_eq!(store_id(&format!("https://chrome.google.com/webstore/detail/ublock-origin-lite/{id}")), Some(id));
        assert_eq!(store_id("https://chromewebstore.google.com/category/extensions"), None);
        assert_eq!(store_id(&format!("https://palsu.com/detail/x/{id}")), None);
    }

    #[test]
    fn paket_crx() {
        let key = b"kunci-publik";
        let id: String = sha256(key)[..16].iter().flat_map(|b| [b >> 4, b & 15]).map(|n| (b'a' + n) as char).collect();
        let mut proof = vec![0x0a, key.len() as u8];
        proof.extend(key);
        let mut head = vec![0x12, proof.len() as u8];
        head.extend(&proof);
        let mut raw = b"Cr24\x03\0\0\0".to_vec();
        raw.extend((head.len() as u32).to_le_bytes());
        raw.extend(&head);
        raw.extend(b"PK isi");
        assert_eq!(split(&raw, &id), Some((&key[..], &b"PK isi"[..])));
        assert_eq!(split(&raw, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"), None);
        for n in 0..raw.len() - 6 {
            assert_eq!(split(&raw[..n], &id), None);
        }
        assert_eq!((b64(b"abcd"), b64(b"abc")), ("YWJjZA==".into(), "YWJj".into()));
    }

    #[test]
    fn dari_folder() {
        for t in [&b"a"[..], b"ab", b"abc", b"\xff\x00\xfe\x3f"] {
            assert_eq!(unb64(&b64(t)).as_deref(), Some(t));
        }
        assert_eq!((unb64("a*b"), unb64("")), (None, None));
        let base = std::env::temp_dir().join(format!("madify-folder-{}", std::process::id()));
        let (from, dir) = (base.join("kode"), base.join("data"));
        std::fs::create_dir_all(from.join(".git")).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        assert!(open_folder(&dir, &from, &[]).is_err());
        let raw = r#"{"manifest_version":3,"name":"Uji","version":"1.0","update_url":"https://a"}"#;
        std::fs::write(from.join("manifest.json"), raw).unwrap();
        let (id, info) = open_folder(&dir, &from, &[]).unwrap();
        assert!(valid(&id) && info.name == "Uji");
        assert_eq!(source(&dir, &id), Some(from.clone()));
        assert_eq!(std::fs::read_to_string(from.join("manifest.json")).unwrap(), raw); // asalnya tidak disentuh
        assert!(!dir.join("ekstensi").join(format!("{id}.baru/.git")).exists());
        assert!(open_folder(&dir, &from, std::slice::from_ref(&id)).is_err());
        swap(&dir, &id).unwrap();
        std::fs::write(from.join("manifest.json"), raw.replace("Uji", "Baru")).unwrap();
        reload(&dir, &id).unwrap();
        swap(&dir, &id).unwrap();
        assert_eq!(read(&folder(&dir, &id)).unwrap().name, "Baru");
        assert!(open_folder(&dir, &base, &[]).is_err() && reload(&dir, "tidakada").is_err());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn izin_dan_versi() {
        let w = |v: &[&str]| access(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>()).len();
        assert_eq!((w(&["storage"]), w(&["<all_urls>", "*://*/*", "tabs"]), w(&["https://a.com/*"])), (0, 2, 1));
        assert_eq!(offered("<app><updatecheck codebase=\"x\" version=\"1.2\" status=\"ok\"/></app>"), Some("1.2"));
        assert_eq!(offered("<app><updatecheck status=\"noupdate\"/></app>"), None);
        assert_eq!(page(&"../x.html".into()), "");
    }

    #[test]
    fn penyesuai() {
        let dir = std::env::temp_dir().join(format!("madify-adapt-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("js")).unwrap();
        let manifest = |s: &str| std::fs::write(dir.join("manifest.json"), s).unwrap();
        manifest(r#"{"manifest_version":3,"version":"1.2","action":{},"background":{"service_worker":"js/a.js"},"permissions":["tabCapture"]}"#);
        std::fs::write(dir.join("js/p.html"), "<!DOCTYPE html><html><HEAD lang=x><script src=a></script>").unwrap();
        adapt(&dir, false).unwrap();
        adapt(&dir, true).unwrap(); // kedua kali tidak ada yang berubah, versinya pun tidak
        assert_eq!(json(&dir.join("manifest.json")).unwrap()["version"], "1.2");
        assert_eq!(std::fs::read_to_string(dir.join("js/p.html")).unwrap(), format!("<!DOCTYPE html><html><HEAD lang=x>{TAG}<script src=a></script>"));
        assert_eq!(json(&dir.join("manifest.json")).unwrap()["background"]["service_worker"], "js/madify-latar.js");
        assert_eq!(std::fs::read_to_string(dir.join("js/madify-latar.js")).unwrap(), "importScripts(\"/madify-ekstensi.js\", \"./a.js\");\n");
        let i = read(&dir).unwrap();
        assert!(i.click && i.captures());
        manifest(r#"{"manifest_version":3,"background":{"service_worker":"b.js","type":"module"}}"#);
        adapt(&dir, true).unwrap();
        assert_eq!(json(&dir.join("manifest.json")).unwrap()["version"], "0.1");
        assert_eq!(std::fs::read_to_string(dir.join("madify-latar.js")).unwrap(), "import \"/madify-ekstensi.js\";\nimport \"./b.js\";\n");
        manifest(r#"{"manifest_version":3,"background":{"service_worker":"c.js","type":"MODULE"}}"#);
        adapt(&dir, false).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("madify-latar.js")).unwrap(), "import \"/madify-ekstensi.js\";\nimport \"./c.js\";\n");
        assert!(!read(&dir).unwrap().click);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((bump("1.2").as_str(), bump("1.2.3.4").as_str()), ("1.2.1", "1.2.3.5"));
        assert_eq!(tagged(b"<header></header><script>1</script>").unwrap(), format!("<header></header>{TAG}<script>1</script>").into_bytes());
        assert!(tagged(b"<p>tanpa skrip").is_none());

        let mut m = serde_json::json!({"permissions": ["activeTab", "scripting"]});
        widen(&mut m);
        widen(&mut m);
        assert_eq!(m["host_permissions"], serde_json::json!(["<all_urls>"]));
        let mut m = serde_json::json!({"permissions": ["activeTab"]});
        widen(&mut m);
        assert!(m.get("host_permissions").is_none_or(|v| v.is_null()));
        let mut m = serde_json::json!({"host_permissions": ["https://a.com/*"], "optional_host_permissions": ["https://a.com/*", "<all_urls>"]});
        assert!(!agreed(&m));
        widen(&mut m);
        widen(&mut m);
        assert_eq!(m["host_permissions"], serde_json::json!(["https://a.com/*", "<all_urls>"]));
        assert!(agreed(&m) && !agreed(&serde_json::json!({})));
        let have = ["<all_urls>".to_string()];
        assert!(covered(&have, &"file:///*".into()) && !covered(&have, &"cookies".into()) && !covered(&[], &"https://a.com/*".into()));
    }

    #[test]
    fn unduhan_crx() {
        let id = "ddkjiahejlhfcafbddmgiahcphecmpfh";
        // Nama berkas <id>_<versi>.crx dari panel unduhan (alamat sudah dibuang).
        assert_eq!(
            download_id("permanently-removed.invalid", &format!("C:\\Users\\a\\Downloads\\{id}_62114.crx")),
            Some(id.to_string())
        );
        // Nama berkas huruf besar dari blob redirect.
        assert_eq!(download_id("", &format!("{}_2026.crx", id.to_uppercase())), Some(id.to_string()));
        // Dari alamat layanan CRX langsung.
        assert_eq!(
            download_id(&format!("https://clients2.google.com/service/update2/crx?x=id%3D{id}%26uc"), "berkas"),
            Some(id.to_string())
        );
        // Unduhan biasa tidak disentuh.
        assert_eq!(download_id("https://contoh.com/a.zip", "a.zip"), None);
        assert_eq!(download_id("https://contoh.com/report.pdf", "report.pdf"), None);
    }

    #[test]
    fn id_dari_berkas() {
        let cid: Vec<u8> = (0u8..16).collect();
        let mut signed = vec![0x0a, 16u8]; // SignedData: field 1 (crx_id), panjang 16
        signed.extend(&cid);
        let mut head = vec![0x82u8, 0xf1, 0x04]; // tag field 10000, wire type 2
        head.push(signed.len() as u8);
        head.extend(&signed);
        let mut raw = b"Cr24\x03\0\0\0".to_vec();
        raw.extend((head.len() as u32).to_le_bytes());
        raw.extend(&head);
        raw.extend(b"PK isi");
        let want: String = cid.iter().flat_map(|b| [b >> 4, b & 15]).map(|n| (b'a' + n) as char).collect();
        assert_eq!(header_id(&raw), Some(want));
        assert_eq!(header_id(b"bukan crx sama sekali"), None);
    }

    #[test]
    fn mv2_manifest_and_embedded_msg() {
        let dir = std::env::temp_dir().join(format!("madify-mv2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("_locales/en")).unwrap();
        std::fs::write(
            dir.join("_locales/en/messages.json"),
            r#"{"app":{"message":"Demo"},"desc":{"message":"Fast"}}"#,
        ).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            r#"{"manifest_version":2,"default_locale":"en","name":"__MSG_app__ Helper","description":"Very __MSG_desc__ Tool","version":"2.0","browser_action":{"default_popup":"pop.html","default_icon":"btn.png"},"background":{"scripts":["bg.js"]}}"#,
        ).unwrap();
        let info = read(&dir).unwrap();
        assert_eq!(info.name, "Demo Helper");
        assert_eq!(info.about, "Very Fast Tool");
        assert_eq!(info.popup, "pop.html");
        assert_eq!(info.icon, Some(dir.join("btn.png")));
        assert!(!info.click);

        std::fs::write(
            dir.join("manifest.json"),
            r#"{"manifest_version":2,"default_locale":"en","version":"2.1","page_action":{"default_title":"__MSG_app__","default_icon":{"16":"i16.png","48":"i48.png"}},"background":{"page":"bg.html"}}"#,
        ).unwrap();
        let info2 = read(&dir).unwrap();
        assert_eq!(info2.name, "Demo");
        assert_eq!(info2.icon, Some(dir.join("i48.png")));
        assert!(info2.click);

        let v = json(&dir.join("manifest.json")).unwrap();
        assert_eq!(text(&dir, &v, "A __MSG_app__ __MSG_missing__ __MSG_open"), "A Demo missing __MSG_open");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
