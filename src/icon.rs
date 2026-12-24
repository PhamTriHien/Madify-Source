//! Logo situs untuk bookmark yang belum pernah dibuka di Madify.
//! Diambil langsung dari situsnya sendiri, tanpa layanan perantara yang bisa melihat isi bookmark.

use crate::google::http_max;
use crate::store::{host_of, icon_file};
use std::path::Path;
use std::time::Duration;
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, IStream, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, STREAM_SEEK_SET};
use windows::Win32::UI::Shell::SHCreateMemStream;

const SIDE: u32 = 64;
const DAY: u64 = 24 * 3600;

/// Belum ada, atau sudah cukup lama untuk dicek lagi. Berkas kosong menandai situs yang tidak memberi logo.
pub fn stale(dir: &Path, host: &str) -> bool {
    let Ok(m) = std::fs::metadata(icon_file(dir, host)) else { return true };
    let days = if m.len() == 0 { 3 } else { 30 };
    m.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|t| t > Duration::from_secs(days * DAY))
}

/// Ambil logo situs `url` dan simpan. `true` bila ada logo baru.
pub fn fetch(dir: &Path, url: &str) -> bool {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let file = icon_file(dir, host_of(url));
    match find(url) {
        Some(png) => {
            let tmp = file.with_extension("baru");
            std::fs::write(&tmp, png).is_ok() && std::fs::rename(&tmp, &file).is_ok()
        }
        None => {
            // Logo lama lebih baik daripada tidak ada; yang belum punya ditandai supaya tidak ditanya terus.
            if std::fs::metadata(&file).map_or(true, |m| m.len() == 0) {
                let _ = std::fs::write(&file, []);
            }
            false
        }
    }
}

fn find(url: &str) -> Option<Vec<u8>> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let root = format!("{scheme}://{}", rest.split(['/', '?', '#']).next().filter(|h| !h.is_empty() && !h.contains('@'))?);
    let get = |u: &str, max| http_max("GET", u, "", &[], max).ok();
    let quick = get(&format!("{root}/favicon.ico"), 1_000_000).and_then(|b| png(&b));
    if quick.as_ref().is_some_and(|(w, _)| *w >= 32) {
        return quick.map(|(_, p)| p);
    }
    let page = get(&format!("{root}/"), 4_000_000).unwrap_or_default();
    let more = links(&String::from_utf8_lossy(&page), &root).into_iter().take(3).find_map(|u| png(&get(&u, 1_000_000)?));
    match (quick, more) {
        (Some(q), Some(m)) => Some(if m.0 > q.0 { m.1 } else { q.1 }),
        (q, m) => q.or(m).map(|(_, p)| p),
    }
}

/// Alamat logo yang disebut halaman, yang paling pas ukurannya di depan.
fn links(html: &str, root: &str) -> Vec<String> {
    let mut out: Vec<(u32, String)> = Vec::new();
    for tag in html.split('<').filter(|t| t.get(..5).is_some_and(|n| n.eq_ignore_ascii_case("link ") || n.eq_ignore_ascii_case("link\n"))) {
        let tag = tag.split('>').next().unwrap_or("");
        let (rel, href) = (attr(tag, "rel").to_ascii_lowercase(), attr(tag, "href").replace("&amp;", "&"));
        let touch = rel.starts_with("apple-touch-icon");
        let path = href.split(['?', '#']).next().unwrap_or("");
        if !(touch || rel.split_whitespace().any(|r| r == "icon")) || href.is_empty() || path.ends_with(".svg") || attr(tag, "type").contains("svg") {
            continue;
        }
        let full = match href.as_str() {
            h if h.starts_with("https://") || h.starts_with("http://") => href,
            h if h.starts_with("//") => format!("{}:{h}", root.split(':').next().unwrap_or("https")),
            h if h.starts_with('/') => format!("{root}{h}"),
            h if h.contains(':') => continue, // data: dan sejenisnya
            h => format!("{root}/{h}"),
        };
        let size = attr(tag, "sizes").split(['x', 'X']).next().and_then(|n| n.trim().parse().ok()).unwrap_or(if touch { 180 } else { 16 });
        // Ikon biasa didahulukan: ikon sentuh sering berlatar penuh.
        let rank = if size >= 32 { size + if touch { 10_000 } else { 0 } } else { 20_000 - size.min(31) };
        out.push((rank, full));
    }
    out.sort_by_key(|(r, _)| *r);
    out.into_iter().map(|(_, u)| u).collect()
}

fn attr(tag: &str, name: &str) -> String {
    let low = tag.to_ascii_lowercase();
    for (i, _) in low.match_indices(name) {
        let word = low[..i].ends_with(|c: char| c.is_whitespace() || c == '"' || c == '\'');
        let Some(v) = tag[i + name.len()..].trim_start().strip_prefix('=').filter(|_| word) else { continue };
        let v = v.trim_start();
        return match v.chars().next() {
            Some(q @ ('"' | '\'')) => v[1..].split(q).next().unwrap_or("").trim().into(),
            _ => v.split_whitespace().next().unwrap_or("").into(),
        };
    }
    String::new()
}

fn stream_bytes(s: &IStream) -> Vec<u8> {
    let mut out = Vec::new();
    unsafe {
        let _ = s.Seek(0, STREAM_SEEK_SET, None);
        let mut buf = [0u8; 8192];
        loop {
            let mut got = 0u32;
            let _ = s.Read(buf.as_mut_ptr() as *mut _, buf.len() as u32, Some(&mut got));
            if got == 0 || out.len() > 2_000_000 {
                break;
            }
            out.extend_from_slice(&buf[..got as usize]);
        }
    }
    out
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

pub fn to_png(raw: &[u8]) -> Option<Vec<u8>> {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let _com = if hr == S_OK || hr == S_FALSE {
        ComGuard(true)
    } else if hr == RPC_E_CHANGED_MODE {
        ComGuard(false)
    } else {
        return None;
    };
    png(raw).map(|(_, bytes)| bytes)
}

/// Baca gambar format apa pun yang dikenal Windows, pilih ukuran terbaik, lalu jadikan PNG kecil.
fn png(raw: &[u8]) -> Option<(u32, Vec<u8>)> {
    if raw.len() < 16 {
        return None;
    }
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let from = SHCreateMemStream(Some(raw))?;
        let dec = wic.CreateDecoderFromStream(&from, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let mut best: Option<(u32, u32, IWICBitmapFrameDecode)> = None;
        for i in 0..dec.GetFrameCount().ok()?.min(24) {
            let Ok(f) = dec.GetFrame(i) else { continue };
            let (mut w, mut h) = (0, 0);
            if f.GetSize(&mut w, &mut h).is_err() || w == 0 || h == 0 || w.max(h) > 4096 {
                continue;
            }
            let good = |w: u32| if w >= SIDE { (1, u32::MAX - w) } else { (0, w) };
            if best.as_ref().is_none_or(|(b, ..)| good(w) > good(*b)) {
                best = Some((w, h, f));
            }
        }
        let (w, h, frame) = best?;
        let mut src: IWICBitmapSource = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame).ok()?;
        let big = w.max(h);
        let (mut nw, mut nh) = (w, h);
        if big > SIDE {
            (nw, nh) = ((w * SIDE / big).max(1), (h * SIDE / big).max(1));
            let s = wic.CreateBitmapScaler().ok()?;
            s.Initialize(&src, nw, nh, WICBitmapInterpolationModeFant).ok()?;
            src = s.into();
        }
        let to = CreateStreamOnHGlobal(Default::default(), true).ok()?;
        let enc = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()).ok()?;
        enc.Initialize(&to, WICBitmapEncoderNoCache).ok()?;
        let mut out = None;
        enc.CreateNewFrame(&mut out, std::ptr::null_mut()).ok()?;
        let out = out?;
        out.Initialize(None).ok()?;
        out.SetSize(nw, nh).ok()?;
        out.SetPixelFormat(&mut { GUID_WICPixelFormat32bppBGRA }).ok()?;
        out.WriteSource(&src, std::ptr::null()).ok()?;
        out.Commit().ok()?;
        enc.Commit().ok()?;
        Some((nw.max(nh), stream_bytes(&to)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tautan_logo() {
        let html = r#"<head><LINK rel="shortcut icon" href="/a.ico"><link rel="icon" type="image/svg+xml" href="/b.svg">
            <link href='//cdn.x/c.png?a=1&amp;b=2' sizes="96x96" rel='icon'><link rel="icon" sizes="32x32" href=d.png>
            <link rel="apple-touch-icon" href="https://x.y/t.png"><link rel="stylesheet" href="/icon.css"><link rel="icon" href="data:image/png,1">"#;
        assert_eq!(links(html, "https://x.y"), ["https://x.y/d.png", "https://cdn.x/c.png?a=1&b=2", "https://x.y/t.png", "https://x.y/a.ico"]);
        assert!(links("<link", "https://x.y").is_empty() && links("<línk é", "https://x.y").is_empty());
    }

    #[test]
    fn jadi_png() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let (w, p) = png(include_bytes!("../assets/madify.ico")).unwrap();
        assert!(w == 64 && p.starts_with(b"\x89PNG"));
        assert!(png(b"<!doctype html><title>404</title>").is_none());
    }
}
