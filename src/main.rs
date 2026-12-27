#![cfg_attr(not(test), windows_subsystem = "windows")]
//! Madify: browser ringan untuk Windows. Jendela, tab, dan semua halaman bawaan
//! digambar langsung oleh Rust; WebView2 hanya dinyalakan saat ada situs yang dibuka.
mod app;
mod crx;
mod engine;
mod engine_bridge;
mod gfx;
mod google;
mod icon;
mod lang;
mod media;
mod scene;
mod shell;
mod store;
mod translate;
mod update;
mod web;

use app::{dispatch, drain, key_to_cmd, App, Ev, APP, MAIN, SETTING_TEXT, WM_DRAIN};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use windows::core::{w, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, COPYDATASTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("MadifyJendela");
const POPUP: PCWSTR = w!("MadifySaran");
const MENU: PCWSTR = w!("MadifyMenu");
pub const EXTWIN: PCWSTR = w!("MadifyEkstensi");
pub const ENGINEWIN: PCWSTR = w!("MadifyEngine");
const COPY_ID: usize = 0x4d414459;

fn main() {
    let mut private = false;
    let mut no_restore = false;
    let mut url = None;
    let mut profile: Option<String> = None;
    for a in std::env::args().skip(1) {
        if a == "--private" {
            private = true;
        } else if a == "--no-restore" {
            no_restore = true;
        } else if let Some(p) = a.strip_prefix("--profile=") {
            if !p.is_empty() {
                profile = Some(p.to_string());
            }
        } else if !a.starts_with("--") {
            url = Some(a);
        }
    }
    let dir = store::data_dir_for(profile.as_deref());
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            fatal(&format!("Folder data tidak bisa dibuat:\n{}\n\n{e}", dir.display()));
            return;
        }
        // Satu jendela biasa per folder data, supaya riwayat tidak saling menimpa.
        let mut h = DefaultHasher::new();
        dir.hash(&mut h);
        let tag = HSTRING::from(format!("Madify-{:016x}", h.finish()));
        if !private {
            let _mutex = CreateMutexW(None, false, &tag); // sengaja dibiarkan hidup sampai proses selesai
            if GetLastError() == ERROR_ALREADY_EXISTS {
                hand_over(&tag, url);
                return;
            }
        }
        if let Err(e) = run(dir, private, no_restore, url, &tag) {
            fatal(&format!("Madify gagal dibuka.\n\n{e}"));
        }
    }
}

fn fatal(t: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(t), w!("Madify"), MB_OK | MB_ICONERROR) };
}

/// Serahkan alamat ke jendela yang sudah terbuka.
unsafe fn hand_over(tag: &HSTRING, url: Option<String>) {
    // Tunggu sebentar bila instans pertama baru membuat mutex tetapi jendela belum siap.
    const MAX_ATTEMPTS: usize = 50;
    for attempt in 0..MAX_ATTEMPTS {
        let mut after = None;
        while let Ok(hwnd) = FindWindowExW(None, after, CLASS, PCWSTR::null()) {
            after = Some(hwnd);
            if GetPropW(hwnd, tag).is_invalid() {
                continue;
            }
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
            if let Some(u) = &url {
                let c = COPYDATASTRUCT { dwData: COPY_ID, cbData: u.len() as u32, lpData: u.as_ptr() as *mut _ };
                SendMessageW(hwnd, WM_COPYDATA, None, Some(LPARAM(&c as *const _ as isize)));
            }
            return;
        }
        if attempt + 1 < MAX_ATTEMPTS {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// Benar bila Windows memakai mode gelap untuk aplikasi.
pub fn system_dark() -> bool {
    let (mut v, mut n) = (1u32, 4u32);
    let _ = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut _ as *mut _),
            Some(&mut n),
        )
    };
    v == 0
}

/// Samakan bingkai jendela dengan tema aplikasi (warna judul: Windows 11 saja).
pub unsafe fn frame_mode(hwnd: HWND, dark: bool, bar: u32) {
    let (on, cap) = (BOOL::from(dark), gfx::cr(bar));
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as *const _, 4);
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &cap as *const _ as *const _, 4);
    // Tampilan bezelless: hilangkan garis border jendela (DWMWA_COLOR_NONE).
    // Bingkai resize tetap ada tapi tak terlihat, jadi window bisa tetap diubah ukurannya.
    let none: u32 = 0xFFFF_FFFE;
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as *const _, 4);
}

/// Menu bawaan Windows (klik kanan di kotak isian) ikut gelap atau terang seperti Madify.
/// Fungsinya hanya bernomor di uxtheme; kalau tidak ada, menunya tetap seperti biasa.
pub fn menu_mode(dark: bool) {
    use windows::core::PCSTR;
    use windows::Win32::System::LibraryLoader::GetProcAddress;
    unsafe {
        let Ok(lib) = GetModuleHandleW(w!("uxtheme.dll")) else { return };
        let (Some(set), Some(flush)) = (GetProcAddress(lib, PCSTR(135 as *const u8)), GetProcAddress(lib, PCSTR(136 as *const u8))) else { return };
        let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
        let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
        set(if dark { 2 } else { 3 }); // ForceDark, ForceLight
        flush();
    }
}

unsafe fn run(dir: PathBuf, private: bool, no_restore: bool, url: Option<String>, tag: &HSTRING) -> windows::core::Result<()> {
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    gfx::startup();
    let inst: HINSTANCE = GetModuleHandleW(None)?.into();
    let base = WNDCLASSW {
        hInstance: inst,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        hIcon: LoadIconW(Some(inst), PCWSTR(1 as _)).unwrap_or_default(),
        lpszClassName: CLASS,
        lpfnWndProc: Some(main_proc),
        style: CS_DBLCLKS,
        ..Default::default()
    };
    RegisterClassW(&base);
    RegisterClassW(&WNDCLASSW { lpszClassName: POPUP, lpfnWndProc: Some(popup_proc), style: CS_DROPSHADOW, ..base });
    RegisterClassW(&WNDCLASSW { lpszClassName: MENU, lpfnWndProc: Some(menu_proc), style: CS_DROPSHADOW, ..base });
    RegisterClassW(&WNDCLASSW { lpszClassName: EXTWIN, lpfnWndProc: Some(ext_proc), style: CS_DROPSHADOW, ..base });
    RegisterClassW(&WNDCLASSW { lpszClassName: ENGINEWIN, lpfnWndProc: Some(engine::engine_wnd_proc), style: CS_DBLCLKS, ..base });

    let dpi = GetDpiForSystem() as i32;
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0), CLASS, w!("Madify"), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
        CW_USEDEFAULT, CW_USEDEFAULT, 1200 * dpi / 96, 780 * dpi / 96, None, None, Some(inst), None,
    )?;
    MAIN.set(hwnd);
    app::set_main_hwnd(hwnd);
    let edit = CreateWindowExW(
        WINDOW_EX_STYLE(0), w!("EDIT"), None, WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        0, 0, 10, 10, Some(hwnd), Some(HMENU(1 as _)), Some(inst), None,
    )?;
    let popup = CreateWindowExW(
        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, POPUP, None, WS_POPUP, 0, 0, 10, 10, Some(hwnd), None, Some(inst), None,
    )?;
    let menu = CreateWindowExW(
        WS_EX_TOOLWINDOW, MENU, None, WS_POPUP, 0, 0, 10, 10, Some(hwnd), None, Some(inst), None,
    )?;
    let round = DWMWCP_ROUND;
    for w in [popup, menu] {
        let _ = DwmSetWindowAttribute(w, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4);
    }
    let app = App::new(hwnd, edit, popup, menu, dir, private, GetDpiForWindow(hwnd));
    APP.set(Some(app));
    // Tab harus ada lebih dulu: ShowWindow langsung memicu WM_SIZE.
    APP.with_borrow_mut(|a| a.as_mut().unwrap().start(url, no_restore));
    let big = APP.with_borrow_mut(|a| a.as_mut().unwrap().saved_place()).is_some_and(|p| {
        let r = RECT { left: p.0, top: p.1, right: p.2, bottom: p.3 };
        // Monitornya bisa saja sudah dicabut: bilah atas harus tetap terjangkau.
        let bar = RECT { bottom: r.top + 40, ..r };
        if r.right - r.left < 200 || r.bottom - r.top < 200 || MonitorFromRect(&bar, MONITOR_DEFAULTTONULL).is_invalid() {
            return false;
        }
        let wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, showCmd: SW_HIDE.0 as u32, rcNormalPosition: r, ..Default::default() };
        let _ = SetWindowPlacement(hwnd, &wp);
        p.4
    });
    // Terapkan WM_NCCALCSIZE: bar judul bawaan hilang, bar tab naik ke atas.
    let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    let _ = ShowWindow(hwnd, if big { SW_SHOWMAXIMIZED } else { SW_SHOWDEFAULT });
    if !private {
        let _ = SetPropW(hwnd, tag, Some(HANDLE(1 as _)));
    }
    drain();
    SetTimer(Some(hwnd), 1, 5000, None);

    let mut m = MSG::default();
    while GetMessageW(&mut m, None, 0, 0).0 > 0 {
        if !pre_translate(&m, hwnd, edit) {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    app::release_downloads();
    Ok(())
}

unsafe fn is_engine_hwnd(h: HWND) -> bool {
    let mut cls = [0u16; 32];
    let n = GetClassNameW(h, &mut cls);
    n > 0 && &cls[..n as usize] == ENGINEWIN.as_wide()
}

/// Pintasan keyboard dan tombol khusus kotak alamat. Benar bila pesan sudah ditangani.
unsafe fn pre_translate(m: &MSG, hwnd: HWND, edit: HWND) -> bool {
    if m.hwnd != hwnd && m.hwnd != edit {
        return false;
    }
    if m.message == WM_LBUTTONDOWN && m.hwnd == edit && GetFocus() != edit {
        dispatch(Ev::Cmd(app::Cmd::FocusUrl));
        return true;
    }
    // Menu klik kanan kotak alamat digambar Madify sendiri.
    if m.hwnd == edit && (m.message == WM_RBUTTONDOWN || m.message == WM_RBUTTONUP) {
        if m.message == WM_RBUTTONUP {
            dispatch(Ev::EditMenu);
        }
        return true;
    }
    if m.message != WM_KEYDOWN && m.message != WM_SYSKEYDOWN {
        return false;
    }
    let vk = m.wParam.0 as u16;
    if let Some(c) = key_to_cmd(vk) {
        dispatch(Ev::Cmd(c));
        return true;
    }
    if m.hwnd == edit {
        // Ctrl+A: pilih semua teks di kotak alamat. EDIT bawaan Win32 tidak
        // melakukannya sendiri, jadi kita kirim EM_SETSEL(0, -1) manual.
        if VIRTUAL_KEY(vk) == VK_A && GetKeyState(VK_CONTROL.0 as i32) < 0 {
            SendMessageW(edit, 0x00B1 /* EM_SETSEL */, Some(WPARAM(0)), Some(LPARAM(-1)));
            return true;
        }
        if VIRTUAL_KEY(vk) == VK_V && GetKeyState(VK_CONTROL.0 as i32) < 0 && GetKeyState(VK_SHIFT.0 as i32) < 0 {
            dispatch(Ev::PasteGo);
            return true;
        }
        let ev = match VIRTUAL_KEY(vk) {
            VK_APPS => Some(Ev::EditMenu),
            VK_RETURN => Some(Ev::UrlEnter),
            VK_ESCAPE => Some(Ev::UrlEsc),
            VK_DOWN => Some(Ev::UrlArrow(1)),
            VK_UP => Some(Ev::UrlArrow(-1)),
            _ => None,
        };
        if let Some(ev) = ev {
            dispatch(ev);
            return true;
        }
    }
    let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
    let alt = GetKeyState(VK_MENU.0 as i32) < 0;
    let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
    let v = VIRTUAL_KEY(vk);
    let bare_mod = matches!(
        v,
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_MENU | VK_LMENU | VK_RMENU
    );
    let edit_shortcut = ctrl && !alt && !shift && matches!(v, VK_A | VK_C | VK_V | VK_X);
    if (ctrl || alt) && !bare_mod && !edit_shortcut && m.hwnd != edit && !is_engine_hwnd(m.hwnd) {
        let _ = app::take_ext_cmd_hit();
        dispatch(Ev::ExtCommand(ctrl, alt, shift, vk as u32));
        if app::take_ext_cmd_hit() {
            return true;
        }
    }
    false
}

fn xy(l: LPARAM) -> (i32, i32) {
    (l.0 as i16 as i32, (l.0 >> 16) as i16 as i32)
}

fn client_xy(hwnd: HWND, l: LPARAM) -> (i32, i32) {
    let (x, y) = xy(l);
    let mut p = POINT { x, y };
    let _ = unsafe { ScreenToClient(hwnd, &mut p) };
    (p.x, p.y)
}

/// Tebal bingkai yang tidak terlihat di tepi jendela.
unsafe fn frame_px(hwnd: HWND) -> i32 {
    let d = GetDpiForWindow(hwnd).max(96);
    GetSystemMetricsForDpi(SM_CYSIZEFRAME, d) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, d)
}

unsafe fn hit_test(hwnd: HWND, lp: LPARAM) -> u32 {
    let (x, y) = client_xy(hwnd, lp);
    let at = APP.with(|a| a.try_borrow().ok().and_then(|a| a.as_ref().map(|a| a.strip_at(x, y)))).unwrap_or(0);
    let mut r = RECT::default();
    let _ = GetClientRect(hwnd, &mut r);
    let edge = frame_px(hwnd);
    if at != 0 && y < edge * 2 / 3 && !IsZoomed(hwnd).as_bool() {
        return if x < edge * 2 { HTTOPLEFT } else if x > r.right - edge * 2 { HTTOPRIGHT } else { HTTOP };
    }
    match at {
        1 => HTCAPTION,
        2 => HTMAXBUTTON, // membuat Windows 11 menampilkan pilihan Snap
        _ => HTCLIENT,
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_DRAIN => drain(),
        app::WM_ENGINE => engine::tick_engine(),
        app::WM_SCENE => dispatch(Ev::SceneReady),
        app::WM_LOGIN => dispatch(Ev::LoginDone),
        app::WM_EXT => dispatch(Ev::ExtMsg),
        app::WM_TRANSLATE => dispatch(Ev::TrMsg),
        app::WM_MEDIA => dispatch(Ev::MediaMsg),
        app::WM_SYNC => dispatch(Ev::SyncDone),
        app::WM_UPDATE => dispatch(Ev::Update),
        WM_KEYDOWN => dispatch(Ev::Key(wp.0 as u16)),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            APP.with(|a| {
                if let Ok(mut a) = a.try_borrow_mut() {
                    if let Some(a) = a.as_mut() {
                        a.paint(dc);
                    }
                }
            });
            let _ = EndPaint(hwnd, &ps);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_CTLCOLOREDIT => return edit_colors(hwnd, msg, wp, lp),
        WM_COMMAND if lp.0 != 0 => match (wp.0 >> 16) as u32 {
            EN_CHANGE if !SETTING_TEXT.get() => dispatch(Ev::UrlTyped),
            EN_KILLFOCUS => dispatch(Ev::UrlBlur),
            _ => {}
        },
        WM_SIZE => dispatch(Ev::Size(wp.0 as u32 == SIZE_MINIMIZED)),
        WM_MOVE => dispatch(Ev::Moved),
        WM_SETFOCUS => dispatch(Ev::Focus),
        WM_TIMER => {
            engine::tick_engine();
            if wp.0 == engine::TIMER_LOOP_ID {
                return LRESULT(0);
            }
            dispatch(match wp.0 {
                2 => Ev::Anim,
                3 => Ev::DlTick,
                4 => Ev::Peek,
                5 => Ev::SideTick,
                _ => Ev::Tick,
            });
        }
        WM_SETTINGCHANGE => dispatch(Ev::Theme),
        WM_NCCALCSIZE if wp.0 != 0 => {
            // Bingkai kiri, kanan, dan bawah tetap milik Windows; bagian atas dipakai bar tab.
            let p = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
            let top = p.rgrc[0].top;
            let r = DefWindowProcW(hwnd, msg, wp, lp);
            let framed = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0;
            p.rgrc[0].top = top + if framed && IsZoomed(hwnd).as_bool() { frame_px(hwnd) } else { 0 };
            return r;
        }
        WM_NCHITTEST => {
            let r = DefWindowProcW(hwnd, msg, wp, lp);
            return if r.0 as u32 == HTCLIENT { LRESULT(hit_test(hwnd, lp) as isize) } else { r };
        }
        WM_NCMOUSEMOVE => {
            let mut t = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut t);
            let (x, y) = client_xy(hwnd, lp);
            dispatch(Ev::MouseMove(x, y, false));
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_NCMOUSELEAVE => {
            dispatch(Ev::MouseLeave);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wp.0 as u32 == HTMAXBUTTON => {
            let (x, y) = client_xy(hwnd, lp);
            dispatch(Ev::MouseDown(x, y, 0));
        }
        WM_NCLBUTTONUP if wp.0 as u32 == HTMAXBUTTON => {
            let (x, y) = client_xy(hwnd, lp);
            dispatch(Ev::MouseUp(x, y));
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            SetCapture(hwnd);
            let (x, y) = xy(lp);
            dispatch(Ev::MouseDown(x, y, 0));
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let (x, y) = xy(lp);
            dispatch(Ev::MouseUp(x, y));
        }
        WM_MBUTTONDOWN => {
            let (x, y) = xy(lp);
            dispatch(Ev::MouseDown(x, y, 1));
        }
        WM_RBUTTONUP => {
            let (x, y) = xy(lp);
            dispatch(Ev::MouseDown(x, y, 2));
        }
        WM_MOUSEMOVE => {
            let mut t = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut t);
            let (x, y) = xy(lp);
            dispatch(Ev::MouseMove(x, y, wp.0 & 1 != 0));
        }
        WM_MOUSELEAVE => dispatch(Ev::MouseLeave),
        WM_MOUSEWHEEL => dispatch(Ev::Wheel((wp.0 >> 16) as i16 as i32)),
        // Windows mengabari jendela induk saat tombol mouse ditekan di atas halaman web.
        WM_PARENTNOTIFY if wp.0 & 0xffff == WM_XBUTTONDOWN as usize && (wp.0 >> 16) & 1 != 0 => {
            let (x, y) = xy(lp);
            dispatch(Ev::WebBack(x, y));
        }
        WM_XBUTTONUP => {
            dispatch(Ev::Cmd(if (wp.0 >> 16) & 1 != 0 { app::Cmd::Back } else { app::Cmd::Forward }));
            return LRESULT(1);
        }
        WM_DPICHANGED => {
            let r = *(lp.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE,
            );
            dispatch(Ev::Dpi(wp.0 as u32 & 0xffff));
        }
        WM_GETMINMAXINFO => {
            let d = GetDpiForWindow(hwnd).max(96) as i32;
            (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: 480 * d / 96, y: 360 * d / 96 };
        }
        WM_COPYDATA => {
            let c = &*(lp.0 as *const COPYDATASTRUCT);
            if c.dwData == COPY_ID && !c.lpData.is_null() && c.cbData < 8192 {
                let b = std::slice::from_raw_parts(c.lpData as *const u8, c.cbData as usize);
                let ev = Ev::Go(String::from_utf8_lossy(b).into_owned());
                // Proses sinkron agar tab baru aktif dan judul jendela diperbarui sebelum SendMessageW kembali.
                let ready = APP.with(|a| a.try_borrow_mut().ok().is_some_and(|a| a.is_some()));
                if ready {
                    dispatch(ev);
                } else {
                    app::post(ev);
                }
            }
            return LRESULT(1);
        }
        WM_ENDSESSION => dispatch(Ev::Save),
        WM_CLOSE => dispatch(Ev::Cmd(app::Cmd::Quit)),
        WM_DESTROY => {
            let mut app = APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.take()));
            if let Some(a) = app.as_mut() {
                a.dl_cancel_all();
            }
            drop(app);
            engine::shutdown();
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            APP.with(|a| {
                if let Ok(a) = a.try_borrow() {
                    if let Some(a) = a.as_ref() {
                        a.paint_suggest(dc);
                    }
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            dispatch(Ev::SuggestClick(xy(lp).1));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Jendela menu dan dialog buatan sendiri.
/// Kotak isian memakai warna tema Madify, di jendela utama maupun di dialog.
unsafe fn edit_colors(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (fg, bg, brush) = app::EDIT_COLORS.get();
    if brush.is_invalid() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let dc = HDC(wp.0 as _);
    SetTextColor(dc, fg);
    SetBkColor(dc, bg);
    LRESULT(brush.0 as isize)
}

unsafe extern "system" fn menu_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            APP.with(|a| {
                if let Ok(a) = a.try_borrow() {
                    if let Some(a) = a.as_ref() {
                        a.paint_pop(dc);
                    }
                }
            });
            let _ = EndPaint(hwnd, &ps);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_CTLCOLOREDIT => return edit_colors(hwnd, msg, wp, lp),
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            dispatch(Ev::PopMove(x, y));
        }
        WM_LBUTTONUP => {
            let (x, y) = xy(lp);
            dispatch(Ev::PopClick(x, y));
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            // Dengan tangkapan tetikus, klik di luar menu menutupnya (seperti menu asli Windows).
            let (x, y) = xy(lp);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            if x < 0 || y < 0 || x >= rc.right || y >= rc.bottom {
                dispatch(Ev::PopKey(VK_ESCAPE.0));
            }
        }
        WM_CAPTURECHANGED => dispatch(Ev::PopKey(VK_ESCAPE.0)),
        WM_KEYDOWN => dispatch(Ev::PopKey(wp.0 as u16)),
        WM_ACTIVATE if wp.0 & 0xffff == 0 => dispatch(Ev::PopBlur),
        WM_CLOSE => dispatch(Ev::PopKey(VK_ESCAPE.0)),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

/// Jendela kecil ekstensi: isinya milik mesin web, dan tertutup saat ditinggalkan.
unsafe extern "system" fn ext_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_ACTIVATE && wp.0 & 0xffff == 0 || msg == WM_CLOSE {
        app::post(Ev::Ext(app::ExtEv::Blur(hwnd.0 as isize)));
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Dialog pilih gambar untuk wallpaper.
pub fn pick_image(owner: HWND) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let title = HSTRING::from(lang::tr("Pilih wallpaper"));
    let filter: Vec<u16> = "JPG, PNG, BMP\0*.jpg;*.jpeg;*.png;*.bmp\0\0".encode_utf16().collect();
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut o) }.as_bool() {
        return None;
    }
    let n = buf.iter().position(|c| *c == 0)?;
    Some(String::from_utf16_lossy(&buf[..n]).into())
}

/// Dialog berkas bookmark HTML, untuk dibuka atau disimpan.
fn marks_dialog(owner: HWND, title: &str, save: bool) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    if save {
        for (d, c) in buf.iter_mut().zip("bookmarks.html".encode_utf16()) {
            *d = c;
        }
    }
    let title = HSTRING::from(title);
    let filter: Vec<u16> = "HTML\0*.html;*.htm\0\0".encode_utf16().collect();
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrDefExt: w!("html"),
        Flags: OFN_NOCHANGEDIR | OFN_HIDEREADONLY | if save { OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST } else { OFN_FILEMUSTEXIST },
        ..Default::default()
    };
    if !unsafe { if save { GetSaveFileNameW(&mut o) } else { GetOpenFileNameW(&mut o) } }.as_bool() {
        return None;
    }
    let n = buf.iter().position(|c| *c == 0)?;
    Some(String::from_utf16_lossy(&buf[..n]).into())
}

pub fn pick_marks(owner: HWND) -> Option<PathBuf> {
    marks_dialog(owner, lang::tr("Impor bookmark"), false)
}

pub fn save_marks_as(owner: HWND) -> Option<PathBuf> {
    marks_dialog(owner, lang::tr("Ekspor bookmark"), true)
}

// Ditulis langsung supaya satu fitur pustaka lagi tidak perlu ikut dibangun.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut std::ffi::c_void;
    fn GlobalLock(h: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn GlobalUnlock(h: *mut std::ffi::c_void) -> i32;
    fn GlobalSize(h: *mut std::ffi::c_void) -> usize;
}

const CF_TEXT16: u32 = 13; // CF_UNICODETEXT

pub fn clip_has_text() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_TEXT16) }.is_ok()
}

/// Teks di papan klip; kosong bila tidak ada atau sedang dipakai aplikasi lain.
pub fn clip_text(owner: HWND) -> String {
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return String::new();
        }
        let mut out = String::new();
        if let Ok(h) = GetClipboardData(CF_TEXT16) {
            let g = h.0;
            let p = GlobalLock(g) as *const u16;
            if !p.is_null() {
                // Panjangnya dari ukuran memorinya: teks buatan aplikasi lain belum tentu berakhir nol.
                let all = std::slice::from_raw_parts(p, GlobalSize(g) / 2);
                let n = all.iter().position(|c| *c == 0).unwrap_or(all.len());
                out = String::from_utf16_lossy(&all[..n]);
                let _ = GlobalUnlock(g);
            }
        }
        let _ = CloseClipboard();
        out
    }
}

pub fn clip_set_text(owner: HWND, text: &str) {
    use windows::Win32::System::DataExchange::{EmptyClipboard, SetClipboardData};
    unsafe {
        if text.is_empty() || OpenClipboard(Some(owner)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let mem = GlobalAlloc(0x0042, wide.len() * 2);
        if !mem.is_null() {
            let ptr = GlobalLock(mem) as *mut u16;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                let _ = GlobalUnlock(mem);
                let _ = SetClipboardData(CF_TEXT16, Some(HANDLE(mem)));
            }
        }
        let _ = CloseClipboard();
    }
}

/// Dialog pilih folder ekstensi yang sedang dikembangkan. None bila dibatalkan.
pub fn pick_folder(owner: HWND) -> windows::core::Result<Option<PathBuf>> {
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        d.SetOptions(d.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        d.SetTitle(&HSTRING::from(lang::tr("Pilih folder ekstensi")))?;
        match d.Show(Some(owner)) {
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            r => r?,
        }
        let p = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        Ok(path.map(PathBuf::from))
    }
}

/// Dialog pilih berkas ekstensi `.crx` untuk dipasang manual.
pub fn pick_crx(owner: HWND) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let title = HSTRING::from(lang::tr("Pilih berkas ekstensi (.crx)"));
    let filter: Vec<u16> = "Ekstensi Chrome (.crx)\0*.crx\0\0".encode_utf16().collect();
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut o) }.as_bool() {
        return None;
    }
    let n = buf.iter().position(|c| *c == 0)?;
    Some(String::from_utf16_lossy(&buf[..n]).into())
}
