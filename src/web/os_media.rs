use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{fence, AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::{s, w};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW,
    MoveWindow, RegisterClassW, SetParent, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    GWLP_USERDATA, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW,
    WINDOW_EX_STYLE, WM_CLOSE, WM_NCDESTROY, WM_SIZE, WNDCLASSW, WS_CAPTION, WS_CHILD,
    WS_CLIPSIBLINGS, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_core::GUID;

const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const IID_IMFPMEDIAPLAYER_CALLBACK: GUID = GUID::from_u128(0x766c8ffb_5fdb_4fea_a28d_b912996f51bd);
const MFP_POSITIONTYPE_100NS: GUID = GUID::from_u128(0);

const S_OK: i32 = 0;
const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
const VT_I8: u16 = 20;
const VT_UI8: u16 = 21;

const MFP_MEDIAPLAYER_STATE_PLAYING: u32 = 2;
const MFP_MEDIAPLAYER_STATE_PAUSED: u32 = 3;

const MFP_EVENT_TYPE_PLAY: u32 = 0;
const MFP_EVENT_TYPE_POSITION_SET: u32 = 3;
const MFP_EVENT_TYPE_MEDIAITEM_SET: u32 = 6;
const MFP_EVENT_TYPE_ERROR: u32 = 10;
const MFP_EVENT_TYPE_PLAYBACK_ENDED: u32 = 11;

const SLOT_RELEASE: usize = 2;
const SLOT_PLAY: usize = 3;
const SLOT_PAUSE: usize = 4;
const SLOT_SET_POSITION: usize = 7;
const SLOT_GET_POSITION: usize = 8;
const SLOT_GET_DURATION: usize = 9;
const SLOT_SET_RATE: usize = 10;
const SLOT_GET_STATE: usize = 13;
const SLOT_SET_VOLUME: usize = 20;
const SLOT_SET_MUTE: usize = 24;
const SLOT_GET_NATIVE_VIDEO_SIZE: usize = 25;
const SLOT_UPDATE_VIDEO: usize = 32;
const SLOT_SHUTDOWN: usize = 38;

#[repr(C)]
struct MfpEventHeader {
    e_event_type: u32,
    hr_event: i32,
    p_media_player: *mut c_void,
    e_state: u32,
    _pad: u32,
    p_property_store: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PropVariantI8 {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    h_val: i64,
    pad: u64,
}

type MfpCreateMediaPlayerFn = unsafe extern "system" fn(
    url: *const u16,
    start_playback: i32,
    creation_options: u32,
    callback: *mut c_void,
    hwnd: HWND,
    out: *mut *mut c_void,
) -> i32;
type ReleaseFn = unsafe extern "system" fn(this: *mut c_void) -> u32;
type SimpleHrFn = unsafe extern "system" fn(this: *mut c_void) -> i32;
type SetPositionFn =
    unsafe extern "system" fn(this: *mut c_void, pos_type: *const GUID, val: *const PropVariantI8) -> i32;
type GetPositionFn =
    unsafe extern "system" fn(this: *mut c_void, pos_type: *const GUID, out: *mut PropVariantI8) -> i32;
type SetFloatFn = unsafe extern "system" fn(this: *mut c_void, val: f32) -> i32;
type SetBoolFn = unsafe extern "system" fn(this: *mut c_void, val: i32) -> i32;
type GetStateFn = unsafe extern "system" fn(this: *mut c_void, out: *mut u32) -> i32;
type GetNativeVideoSizeFn =
    unsafe extern "system" fn(this: *mut c_void, video: *mut SIZE, ar_video: *mut SIZE) -> i32;

struct MfpLoader(MfpCreateMediaPlayerFn);
unsafe impl Send for MfpLoader {}
unsafe impl Sync for MfpLoader {}

fn load_mfp_create() -> Result<MfpCreateMediaPlayerFn, String> {
    static LOADER: OnceLock<Result<MfpLoader, String>> = OnceLock::new();
    match LOADER.get_or_init(|| unsafe {
        let module = LoadLibraryW(w!("mfplay.dll"))
            .map_err(|e| format!("failed to load mfplay.dll: {e}"))?;
        let proc = GetProcAddress(module, s!("MFPCreateMediaPlayer"))
            .ok_or_else(|| "MFPCreateMediaPlayer export not found".to_string())?;
        Ok(MfpLoader(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            MfpCreateMediaPlayerFn,
        >(proc)))
    }) {
        Ok(l) => Ok(l.0),
        Err(e) => Err(e.clone()),
    }
}

unsafe fn com_vtable(ptr: *mut c_void) -> *const *const c_void {
    *(ptr as *const *const *const c_void)
}

struct ComPtr(*mut c_void);

impl ComPtr {
    unsafe fn from_raw(ptr: *mut c_void) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let vtbl = com_vtable(self.0);
                let release: ReleaseFn = std::mem::transmute(*vtbl.add(SLOT_RELEASE));
                let _ = release(self.0);
            }
        }
    }
}

struct MediaSharedState {
    state: AtomicU32,
    ended: AtomicBool,
    last_error: AtomicI32,
    pip_closed_by_user: AtomicBool,
    mediaitem_set: AtomicBool,
}

impl MediaSharedState {
    fn new() -> Self {
        Self {
            state: AtomicU32::new(0),
            ended: AtomicBool::new(false),
            last_error: AtomicI32::new(0),
            pip_closed_by_user: AtomicBool::new(false),
            mediaitem_set: AtomicBool::new(false),
        }
    }
}

struct PipHostData {
    video_hwnd: HWND,
    shared: Arc<MediaSharedState>,
    player_ptr: AtomicUsize,
}

#[repr(C)]
struct CallbackVtbl {
    query_interface:
        unsafe extern "system" fn(this: *mut c_void, riid: *const GUID, ppv: *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(this: *mut c_void) -> u32,
    release: unsafe extern "system" fn(this: *mut c_void) -> u32,
    on_media_player_event: unsafe extern "system" fn(this: *mut c_void, header: *mut MfpEventHeader),
}

#[repr(C)]
struct MediaCallback {
    vtbl: *const CallbackVtbl,
    refs: AtomicU32,
    state: Arc<MediaSharedState>,
}

static CALLBACK_VTBL: CallbackVtbl = CallbackVtbl {
    query_interface: cb_query_interface,
    add_ref: cb_add_ref,
    release: cb_release,
    on_media_player_event: cb_on_event,
};

unsafe extern "system" fn cb_query_interface(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> i32 {
    if ppv.is_null() {
        return E_NOINTERFACE;
    }
    *ppv = ptr::null_mut();
    if this.is_null() || riid.is_null() {
        return E_NOINTERFACE;
    }
    let iid = *riid;
    if iid == IID_IUNKNOWN || iid == IID_IMFPMEDIAPLAYER_CALLBACK {
        cb_add_ref(this);
        *ppv = this;
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn cb_add_ref(this: *mut c_void) -> u32 {
    let cb = &*(this as *const MediaCallback);
    cb.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn cb_release(this: *mut c_void) -> u32 {
    let cb = &*(this as *const MediaCallback);
    let prev = cb.refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        fence(Ordering::Acquire);
        drop(Box::from_raw(this as *mut MediaCallback));
    }
    prev - 1
}

unsafe extern "system" fn cb_on_event(this: *mut c_void, header: *mut MfpEventHeader) {
    if this.is_null() || header.is_null() {
        return;
    }
    let cb = &*(this as *const MediaCallback);
    let h = &*header;
    cb.state.state.store(h.e_state, Ordering::Release);
    if h.hr_event < 0 {
        cb.state.last_error.store(h.hr_event, Ordering::Release);
    }
    match h.e_event_type {
        MFP_EVENT_TYPE_PLAYBACK_ENDED => cb.state.ended.store(true, Ordering::Release),
        MFP_EVENT_TYPE_MEDIAITEM_SET => {
            cb.state.ended.store(false, Ordering::Release);
            cb.state.mediaitem_set.store(true, Ordering::Release);
        }
        MFP_EVENT_TYPE_PLAY | MFP_EVENT_TYPE_POSITION_SET => {
            cb.state.ended.store(false, Ordering::Release);
        }
        MFP_EVENT_TYPE_ERROR => cb.state.last_error.store(h.hr_event, Ordering::Release),
        _ => {}
    }
}

unsafe extern "system" fn pip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PipHostData;
            if !ptr.is_null() {
                let data = &*ptr;
                if !data.video_hwnd.is_invalid() {
                    let w = (lparam.0 & 0xffff) as i32;
                    let h = ((lparam.0 >> 16) & 0xffff) as i32;
                    let _ = MoveWindow(data.video_hwnd, 0, 0, w.max(1), h.max(1), true);
                }
                let player = data.player_ptr.load(Ordering::Acquire) as *mut c_void;
                if !player.is_null() {
                    let vtbl = com_vtable(player);
                    let update: SimpleHrFn = std::mem::transmute(*vtbl.add(SLOT_UPDATE_VIDEO));
                    let _ = update(player);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PipHostData;
            if !ptr.is_null() {
                let data = &*ptr;
                data.shared
                    .pip_closed_by_user
                    .store(true, Ordering::Release);
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut PipHostData;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn ensure_pip_class() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(pip_wnd_proc),
            lpszClassName: w!("MadifyPipHost"),
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
}

fn sanitize_ext(ext_hint: &str) -> String {
    let clean: String = ext_hint
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_ascii_lowercase();
    if clean.is_empty() {
        "mp4".to_string()
    } else {
        clean
    }
}

fn write_temp_media(bytes: &[u8], ext_hint: &str) -> Option<PathBuf> {
    if bytes.is_empty() {
        return None;
    }
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let ext = sanitize_ext(ext_hint);
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tick = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "madify_media_{}_{}_{}.{}",
        std::process::id(),
        counter,
        tick,
        ext
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .ok()?;
    if file.write_all(bytes).is_err() {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(path)
}

pub struct MediaPlayer {
    player: Option<ComPtr>,
    callback: Option<ComPtr>,
    shared: Arc<MediaSharedState>,
    parent: HWND,
    video_hwnd: Option<HWND>,
    pip_hwnd: Option<HWND>,
    temp_file: Option<PathBuf>,
    #[cfg(test)]
    error_reported: bool,
}

impl MediaPlayer {
    pub fn open(parent: HWND, url: &str, has_video: bool, autoplay: bool) -> Result<Self, String> {
        let create_fn = load_mfp_create()?;
        let shared = Arc::new(MediaSharedState::new());
        let cb_raw = Box::into_raw(Box::new(MediaCallback {
            vtbl: &CALLBACK_VTBL,
            refs: AtomicU32::new(1),
            state: Arc::clone(&shared),
        })) as *mut c_void;
        let callback = unsafe { ComPtr::from_raw(cb_raw) }.unwrap();

        let video_hwnd = if has_video {
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!(""),
                    WS_CHILD | WS_CLIPSIBLINGS,
                    0,
                    0,
                    1,
                    1,
                    Some(parent),
                    None,
                    None,
                    None,
                )
            }
            .map_err(|e| format!("failed to create video child window: {e}"))?;
            Some(hwnd)
        } else {
            None
        };

        let url_w: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        let mut player_ptr: *mut c_void = ptr::null_mut();
        let hr = unsafe {
            create_fn(
                url_w.as_ptr(),
                autoplay as i32,
                0,
                callback.as_ptr(),
                video_hwnd.unwrap_or_default(),
                &mut player_ptr,
            )
        };
        if hr < 0 || player_ptr.is_null() {
            if let Some(vh) = video_hwnd {
                unsafe {
                    let _ = DestroyWindow(vh);
                }
            }
            return Err(format!("MFPCreateMediaPlayer failed: 0x{:08x}", hr as u32));
        }

        Ok(Self {
            player: unsafe { ComPtr::from_raw(player_ptr) },
            callback: Some(callback),
            shared,
            parent,
            video_hwnd,
            pip_hwnd: None,
            temp_file: None,
            #[cfg(test)]
            error_reported: false,
        })
    }

    pub fn open_bytes(
        parent: HWND,
        bytes: &[u8],
        ext_hint: &str,
        is_video: bool,
        autoplay: bool,
    ) -> Option<Self> {
        let path = write_temp_media(bytes, ext_hint)?;
        let url = path.to_string_lossy();
        match Self::open(parent, &url, is_video, autoplay) {
            Ok(mut player) => {
                player.temp_file = Some(path);
                Some(player)
            }
            Err(_) => {
                let _ = std::fs::remove_file(&path);
                None
            }
        }
    }

    pub fn play(&self) {
        self.shared.ended.store(false, Ordering::Release);
        self.call_simple(SLOT_PLAY);
    }

    pub fn pause(&self) {
        self.call_simple(SLOT_PAUSE);
    }

    pub fn seek(&self, secs: f64) {
        let Some(player) = self.player.as_ref() else {
            return;
        };
        let ticks = (secs.max(0.0) * 10_000_000.0).round() as i64;
        let pv = PropVariantI8 {
            vt: VT_I8,
            h_val: ticks,
            ..Default::default()
        };
        unsafe {
            let vtbl = com_vtable(player.as_ptr());
            let set_pos: SetPositionFn = std::mem::transmute(*vtbl.add(SLOT_SET_POSITION));
            let _ = set_pos(player.as_ptr(), &MFP_POSITIONTYPE_100NS, &pv);
        }
    }

    pub fn set_volume(&self, vol: f32) {
        self.call_float(SLOT_SET_VOLUME, vol.clamp(0.0, 1.0));
    }

    pub fn set_mute(&self, mute: bool) {
        let Some(player) = self.player.as_ref() else {
            return;
        };
        unsafe {
            let vtbl = com_vtable(player.as_ptr());
            let set_mute: SetBoolFn = std::mem::transmute(*vtbl.add(SLOT_SET_MUTE));
            let _ = set_mute(player.as_ptr(), mute as i32);
        }
    }

    pub fn set_rate(&self, rate: f32) {
        if rate.is_finite() && rate > 0.0 {
            self.call_float(SLOT_SET_RATE, rate);
        }
    }

    pub fn position_secs(&self) -> f64 {
        self.get_time_prop(SLOT_GET_POSITION)
    }

    pub fn duration_secs(&self) -> f64 {
        self.get_time_prop(SLOT_GET_DURATION)
    }

    pub fn native_size(&self) -> (u32, u32) {
        let Some(player) = self.player.as_ref() else {
            return (0, 0);
        };
        let mut video = SIZE::default();
        let mut ar = SIZE::default();
        let hr = unsafe {
            let vtbl = com_vtable(player.as_ptr());
            let get_size: GetNativeVideoSizeFn =
                std::mem::transmute(*vtbl.add(SLOT_GET_NATIVE_VIDEO_SIZE));
            get_size(player.as_ptr(), &mut video, &mut ar)
        };
        if hr < 0 {
            (0, 0)
        } else {
            (video.cx.max(0) as u32, video.cy.max(0) as u32)
        }
    }

    pub fn is_playing(&self) -> bool {
        self.current_state() == MFP_MEDIAPLAYER_STATE_PLAYING
    }

    pub fn is_paused(&self) -> bool {
        self.current_state() == MFP_MEDIAPLAYER_STATE_PAUSED
    }

    pub fn is_ended(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire)
    }

    pub fn take_mediaitem_set(&self) -> bool {
        self.shared.mediaitem_set.swap(false, Ordering::AcqRel)
    }

    #[cfg(test)]
    pub fn is_mediaitem_ready(&self) -> bool {
        self.shared.mediaitem_set.load(Ordering::Acquire)
    }

    pub fn has_error(&self) -> bool {
        self.shared.last_error.load(Ordering::Acquire) != 0
    }

    #[cfg(test)]
    pub fn poll_error_event(&mut self) -> bool {
        if !self.error_reported && self.has_error() {
            self.error_reported = true;
            true
        } else {
            false
        }
    }

    pub fn poll_pip_closed(&mut self) -> bool {
        if self.shared.pip_closed_by_user.swap(false, Ordering::AcqRel) {
            self.exit_pip();
            true
        } else {
            false
        }
    }

    pub fn sync_bounds(&self, x: i32, y: i32, w: i32, h: i32, visible: bool) {
        if self.is_pip() {
            return;
        }
        let Some(vh) = self.video_hwnd else {
            return;
        };
        unsafe {
            if visible && w > 0 && h > 0 {
                let _ = MoveWindow(vh, x, y, w, h, true);
                let _ = ShowWindow(vh, SW_SHOW);
                self.update_video();
            } else {
                let _ = ShowWindow(vh, SW_HIDE);
            }
        }
    }

    pub fn enter_pip(&mut self) -> bool {
        if self.pip_hwnd.is_some() {
            return true;
        }
        let Some(vh) = self.video_hwnd else {
            return false;
        };
        ensure_pip_class();
        let (nw, nh) = self.native_size();
        let (cw, ch) = if nw > 0 && nh > 0 {
            let w = 420i32;
            let h = ((nh as f64 / nw as f64) * w as f64).round().clamp(180.0, 480.0) as i32;
            (w, h)
        } else {
            (420, 236)
        };
        let style = WS_POPUP | WS_CAPTION | WS_THICKFRAME | WS_SYSMENU;
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: cw,
            bottom: ch,
        };
        let pip = unsafe {
            let _ = AdjustWindowRectEx(&mut rc, style, false, WINDOW_EX_STYLE(0));
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("MadifyPipHost"),
                w!("Picture in Picture"),
                style,
                120,
                120,
                rc.right - rc.left,
                rc.bottom - rc.top,
                None,
                None,
                None,
                None,
            )
        };
        let Ok(pip) = pip else {
            return false;
        };
        self.shared
            .pip_closed_by_user
            .store(false, Ordering::Release);
        let player_ptr = self
            .player
            .as_ref()
            .map(|p| p.as_ptr() as usize)
            .unwrap_or(0);
        let host_data = Box::into_raw(Box::new(PipHostData {
            video_hwnd: vh,
            shared: Arc::clone(&self.shared),
            player_ptr: AtomicUsize::new(player_ptr),
        }));
        unsafe {
            SetWindowLongPtrW(pip, GWLP_USERDATA, host_data as isize);
            let _ = SetParent(vh, Some(pip));
            let _ = MoveWindow(vh, 0, 0, cw, ch, true);
            let _ = ShowWindow(vh, SW_SHOW);
            let _ = SetWindowPos(
                pip,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
        }
        self.pip_hwnd = Some(pip);
        self.update_video();
        true
    }

    pub fn exit_pip(&mut self) {
        let Some(pip) = self.pip_hwnd.take() else {
            return;
        };
        unsafe {
            let ptr = SetWindowLongPtrW(pip, GWLP_USERDATA, 0) as *mut PipHostData;
            if !ptr.is_null() {
                let data = Box::from_raw(ptr);
                data.player_ptr.store(0, Ordering::Release);
                drop(data);
            }
            if let Some(vh) = self.video_hwnd {
                let _ = SetParent(vh, Some(self.parent));
                let _ = ShowWindow(vh, SW_HIDE);
            }
            let _ = DestroyWindow(pip);
        }
        self.update_video();
    }

    pub fn is_pip(&self) -> bool {
        self.pip_hwnd.is_some()
    }

    pub fn shutdown(&mut self) {
        self.exit_pip();
        if let Some(player) = self.player.take() {
            unsafe {
                let vtbl = com_vtable(player.as_ptr());
                let shut: SimpleHrFn = std::mem::transmute(*vtbl.add(SLOT_SHUTDOWN));
                let _ = shut(player.as_ptr());
            }
        }
        drop(self.callback.take());
        if let Some(vh) = self.video_hwnd.take() {
            unsafe {
                let _ = DestroyWindow(vh);
            }
        }
        if let Some(path) = self.temp_file.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    fn current_state(&self) -> u32 {
        let Some(player) = self.player.as_ref() else {
            return self.shared.state.load(Ordering::Acquire);
        };
        let mut st = 0u32;
        let hr = unsafe {
            let vtbl = com_vtable(player.as_ptr());
            let get_state: GetStateFn = std::mem::transmute(*vtbl.add(SLOT_GET_STATE));
            get_state(player.as_ptr(), &mut st)
        };
        if hr >= 0 {
            st
        } else {
            self.shared.state.load(Ordering::Acquire)
        }
    }

    fn get_time_prop(&self, slot: usize) -> f64 {
        let Some(player) = self.player.as_ref() else {
            return 0.0;
        };
        let mut pv = PropVariantI8::default();
        let hr = unsafe {
            let vtbl = com_vtable(player.as_ptr());
            let getter: GetPositionFn = std::mem::transmute(*vtbl.add(slot));
            getter(player.as_ptr(), &MFP_POSITIONTYPE_100NS, &mut pv)
        };
        if hr < 0 {
            return 0.0;
        }
        match pv.vt {
            VT_I8 => (pv.h_val as f64 / 10_000_000.0).max(0.0),
            VT_UI8 => (pv.h_val as u64) as f64 / 10_000_000.0,
            _ => 0.0,
        }
    }

    pub fn update_video(&self) {
        self.call_simple(SLOT_UPDATE_VIDEO);
    }

    fn call_simple(&self, slot: usize) {
        let Some(player) = self.player.as_ref() else {
            return;
        };
        unsafe {
            let vtbl = com_vtable(player.as_ptr());
            let f: SimpleHrFn = std::mem::transmute(*vtbl.add(slot));
            let _ = f(player.as_ptr());
        }
    }

    fn call_float(&self, slot: usize, val: f32) {
        let Some(player) = self.player.as_ref() else {
            return;
        };
        unsafe {
            let vtbl = com_vtable(player.as_ptr());
            let f: SetFloatFn = std::mem::transmute(*vtbl.add(slot));
            let _ = f(player.as_ptr(), val);
        }
    }
}

impl Drop for MediaPlayer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mfplay_dll_loads() {
        assert!(load_mfp_create().is_ok());
    }

    #[test]
    fn mfp_struct_layouts() {
        assert_eq!(std::mem::size_of::<MfpEventHeader>(), 32);
        assert_eq!(std::mem::size_of::<PropVariantI8>(), 24);
    }

    #[test]
    fn pip_closed_and_error_flags() {
        let shared = Arc::new(MediaSharedState::new());
        let mut player = MediaPlayer {
            player: None,
            callback: None,
            shared: Arc::clone(&shared),
            parent: HWND::default(),
            video_hwnd: None,
            pip_hwnd: None,
            temp_file: None,
            error_reported: false,
        };
        assert!(!player.poll_pip_closed());
        shared.pip_closed_by_user.store(true, Ordering::Release);
        assert!(player.poll_pip_closed());
        assert!(!player.poll_pip_closed());

        assert!(!player.has_error());
        assert!(!player.poll_error_event());
        shared
            .last_error
            .store(0x8000_4005u32 as i32, Ordering::Release);
        assert!(player.has_error());
        assert!(player.poll_error_event());
        assert!(!player.poll_error_event());
        shared.last_error.store(0, Ordering::Release);
        assert!(!player.has_error());
        assert!(!player.poll_error_event());
    }

    #[test]
    fn sanitize_ext_filters_and_defaults() {
        assert_eq!(sanitize_ext(""), "mp4");
        assert_eq!(sanitize_ext("../!@#"), "mp4");
        assert_eq!(sanitize_ext(".webm"), "webm");
        assert_eq!(sanitize_ext("../MOV?a=1"), "mova1");
        assert_eq!(sanitize_ext("abcdefghijkl"), "abcdefgh");
    }

    #[test]
    fn open_bytes_and_drop_cleanup_temp_files() {
        let pid_prefix = format!("madify_media_{}_", std::process::id());
        let sentinel_ext = "zz99test";
        let suffix = format!(".{sentinel_ext}");
        assert!(MediaPlayer::open_bytes(HWND::default(), b"", sentinel_ext, false, false).is_none());
        drop(MediaPlayer::open_bytes(
            HWND::default(),
            b"not-media",
            "../zz99test!",
            false,
            false,
        ));
        let leftover = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with(&pid_prefix) && name.ends_with(&suffix)
            });
        assert!(!leftover, "temp file was not cleaned up on failed open_bytes");

        let temp_path = write_temp_media(b"payload", "mp3").expect("temp write failed");
        assert!(temp_path.exists());
        {
            let _player = MediaPlayer {
                player: None,
                callback: None,
                shared: Arc::new(MediaSharedState::new()),
                parent: HWND::default(),
                video_hwnd: None,
                pip_hwnd: None,
                temp_file: Some(temp_path.clone()),
                error_reported: false,
            };
        }
        assert!(!temp_path.exists(), "temp file was not removed on Drop");
    }

    #[test]
    fn mediaitem_set_flag_transitions() {
        let shared = Arc::new(MediaSharedState::new());
        let player = MediaPlayer {
            player: None,
            callback: None,
            shared: Arc::clone(&shared),
            parent: HWND::default(),
            video_hwnd: None,
            pip_hwnd: None,
            temp_file: None,
            error_reported: false,
        };
        assert!(!player.is_mediaitem_ready());
        assert!(!player.take_mediaitem_set());

        shared.ended.store(true, Ordering::Release);
        let cb = MediaCallback {
            vtbl: &CALLBACK_VTBL,
            refs: AtomicU32::new(1),
            state: Arc::clone(&shared),
        };
        let mut header = MfpEventHeader {
            e_event_type: MFP_EVENT_TYPE_MEDIAITEM_SET,
            hr_event: S_OK,
            p_media_player: ptr::null_mut(),
            e_state: MFP_MEDIAPLAYER_STATE_PAUSED,
            _pad: 0,
            p_property_store: ptr::null_mut(),
        };
        unsafe {
            cb_on_event(&cb as *const MediaCallback as *mut c_void, &mut header);
        }

        assert!(!player.is_ended());
        assert!(player.is_mediaitem_ready());
        assert!(player.is_mediaitem_ready());
        assert!(player.take_mediaitem_set());
        assert!(!player.is_mediaitem_ready());
        assert!(!player.take_mediaitem_set());
    }
}
