//! Jendela DevTools (F12, "Inspect") dibuka mesin web sendiri. Di sini jendela dan setelan awalnya
//! disamakan dengan Madify: warna bilah judul, ikon, tema, dan tanpa halaman promosi Edge.
//! Bahasanya tidak bisa diatur: WebView2 hanya menyertakan teks DevTools berbahasa Inggris.

use crate::gfx::cr;
use std::cell::Cell;
use std::path::Path;
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::*;

thread_local! {
    /// Gelap, warna bilah judul, dan warna teksnya.
    static COLORS: Cell<(bool, u32, u32)> = const { Cell::new((true, 0, 0xffffff)) };
    static HOOK: Cell<(u32, [HWINEVENTHOOK; 2])> = const { Cell::new((0, [HWINEVENTHOOK(std::ptr::null_mut()); 2])) };
}

pub fn colors(dark: bool, bar: u32, text: u32) {
    COLORS.set((dark, bar, text));
}

/// Dandani jendela DevTools yang dibuka oleh proses mesin web `pid`.
pub fn watch(pid: u32) {
    let (old, hooks) = HOOK.get();
    if old == pid || pid == 0 {
        return;
    }
    unsafe {
        for h in hooks.into_iter().filter(|h| !h.is_invalid()) {
            let _ = UnhookWinEvent(h);
        }
        // Judulnya kadang baru terisi setelah jendelanya tampil.
        let on = |e| SetWinEventHook(e, e, None, Some(event), pid, 0, WINEVENT_OUTOFCONTEXT);
        HOOK.set((pid, [on(EVENT_OBJECT_SHOW), on(EVENT_OBJECT_NAMECHANGE)]));
    }
}

unsafe extern "system" fn event(_: HWINEVENTHOOK, _: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW.0 || child != 0 {
        return;
    }
    let mut b = [0u16; 32];
    let n = GetWindowTextW(hwnd, &mut b) as usize;
    if !String::from_utf16_lossy(&b[..n]).starts_with("DevTools - ") || GetAncestor(hwnd, GA_ROOT) != hwnd {
        return;
    }
    let (dark, bar, text) = COLORS.get();
    let set = |what, v: u32| {
        let _ = DwmSetWindowAttribute(hwnd, what, &v as *const _ as *const _, 4);
    };
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, dark as u32);
    set(DWMWA_CAPTION_COLOR, cr(bar).0);
    set(DWMWA_TEXT_COLOR, cr(text).0);
    set(DWMWA_BORDER_COLOR, 0xffff_fffe);
    set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32);
    if let Some(icon) = GetModuleHandleW(None).ok().and_then(|m| LoadIconW(Some(m.into()), PCWSTR(1 as _)).ok()) {
        for size in [ICON_SMALL, ICON_BIG] {
            let _ = PostMessageW(Some(hwnd), WM_SETICON, WPARAM(size as usize), LPARAM(icon.0 as isize));
        }
    }
}

/// Setelan awal DevTools. Tema panelnya hanya ditulis saat tema Madify berganti, jadi pilihan pengguna
/// di dalam DevTools tidak ditimpa. Dipanggil sebelum mesin web menyala.
pub fn prepare(root: &Path) {
    let file = root.join("Default").join("Preferences");
    if root.join("lockfile").exists() {
        return; // mesinnya masih menyala dan akan menulis berkas yang sama
    }
    let (dark, bar, _) = COLORS.get();
    let theme = if dark { "dark" } else { "default" };
    let mut v = match std::fs::read(&file) {
        Ok(b) => match serde_json::from_slice::<serde_json::Value>(&b) {
            Ok(v) if v.is_object() => v,
            _ => return, // jangan sentuh berkas yang tidak dikenali
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(_) => return,
    };
    let mark = format!("{theme} {bar:06x}");
    let old = v["devtools"]["preferences"]["madify"].as_str().map(String::from);
    if old.as_deref() == Some(&mark) {
        return;
    }
    // Bilah judulnya digambar mesin web dengan warna tema profilnya, yang bawaannya biru aksen Windows.
    if !v["browser"].is_object() {
        v["browser"] = serde_json::json!({});
    }
    if !v["browser"]["theme"].is_object() {
        v["browser"]["theme"] = serde_json::json!({});
    }
    let (seed, scheme) = ((0xff00_0000 | bar) as i32, if dark { 2 } else { 1 });
    let t = &mut v["browser"]["theme"];
    for k in ["user_color", "user_color2"] {
        t[k] = seed.into();
    }
    for k in ["color_scheme", "color_scheme2"] {
        t[k] = scheme.into();
    }
    t["color_variant2"] = 1.into();
    t["follows_system_colors"] = false.into();
    if !v["devtools"].is_object() {
        v["devtools"] = serde_json::json!({});
    }
    if !v["devtools"]["preferences"].is_object() {
        v["devtools"]["preferences"] = serde_json::json!({});
    }
    let p = &mut v["devtools"]["preferences"];
    p["madify"] = mark.into();
    // Nilainya sendiri berupa teks JSON.
    if old.as_deref().and_then(|o| o.split(' ').next()) != Some(theme) {
        p["uiTheme"] = format!("\"{theme}\"").into();
    }
    if old.is_none() {
        p["closeable-tabs"] = r#"{"welcome":false,"security":true,"heap-profiler":true,"resources":true,"lighthouse":true,"timeline":true,"network":true}"#.into();
        p["panel-selectedTab"] = "\"elements\"".into();
    }
    let tmp = file.with_extension("madify");
    let _ = std::fs::create_dir_all(root.join("Default"));
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &file);
    }
}
