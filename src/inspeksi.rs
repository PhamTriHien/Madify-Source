//! Jendela DevTools (F12, "Inspect") dibuka mesin web sendiri. Di sini jendela dan setelan awalnya
//! disamakan dengan Madify: warna bilah judul, ikon, tema, dan tanpa halaman promosi Edge.
//! Bahasanya tidak bisa diatur: WebView2 hanya menyertakan teks DevTools berbahasa Inggris.

use crate::gfx::cr;
use std::cell::Cell;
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
