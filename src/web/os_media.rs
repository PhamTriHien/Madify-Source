use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{fence, AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::{s, w};
use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Media::MediaFoundation::{
    msoBegin, msoCurrent, CLSID_MFMediaEngineClassFactory, IMFAsyncCallback, IMFAsyncResult,
    IMFAttributes, IMFByteStream, IMFByteStream_Impl, IMFMediaEngine, IMFMediaEngineClassFactory,
    IMFMediaEngineClassFactoryEx, IMFMediaEngineEx, IMFMediaEngineExtension,
    IMFMediaEngineExtension_Impl, IMFMediaEngineNotify, IMFMediaEngineNotify_Impl,
    IMFMediaSourceExtension, IMFMediaSourceExtensionNotify, IMFMediaSourceExtensionNotify_Impl,
    IMFMediaTimeRange, IMFSourceBuffer, IMFSourceBufferAppendMode, IMFSourceBufferNotify,
    IMFSourceBufferNotify_Impl, MFCreateAsyncResult, MFCreateAttributes, MFInvokeCallback,
    MFStartup, MFBYTESTREAM_DOES_NOT_USE_NETWORK, MFBYTESTREAM_IS_READABLE,
    MFBYTESTREAM_IS_SEEKABLE, MFBYTESTREAM_SEEK_ORIGIN, MFSTARTUP_LITE, MF_E_SHUTDOWN,
    MF_E_UNSUPPORTED_BYTESTREAM_TYPE, MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_CANPLAY,
    MF_MEDIA_ENGINE_CANPLAY_NOT_SUPPORTED, MF_MEDIA_ENGINE_CANPLAY_PROBABLY,
    MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT, MF_MEDIA_ENGINE_EVENT_CANPLAY,
    MF_MEDIA_ENGINE_EVENT_ENDED, MF_MEDIA_ENGINE_EVENT_ERROR,
    MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
    MF_MEDIA_ENGINE_EVENT_PAUSE, MF_MEDIA_ENGINE_EVENT_PLAY, MF_MEDIA_ENGINE_EVENT_PLAYING,
    MF_MEDIA_ENGINE_EVENT_SEEKED, MF_MEDIA_ENGINE_EVENT_TIMEUPDATE, MF_MEDIA_ENGINE_EXTENSION,
    MF_MEDIA_ENGINE_PLAYBACK_HWND, MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
    MF_MSE_APPEND_MODE_SEGMENTS, MF_MSE_APPEND_MODE_SEQUENCE, MF_MSE_CALLBACK,
    MF_MSE_ERROR_DECODE, MF_MSE_ERROR_NETWORK, MF_MSE_ERROR_NOERROR, MF_MSE_OPUS_SUPPORT,
    MF_MSE_OPUS_SUPPORT_ON, MF_MSE_READY_CLOSED, MF_MSE_READY_ENDED, MF_MSE_READY_OPEN,
    MF_MSE_VP9_SUPPORT, MF_MSE_VP9_SUPPORT_ON, MF_OBJECT_MEDIASOURCE, MF_OBJECT_TYPE, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW,
    MoveWindow, RegisterClassW, SetParent, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    GWLP_USERDATA, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW,
    WINDOW_EX_STYLE, WM_CLOSE, WM_NCDESTROY, WM_SIZE, WNDCLASSW, WS_CAPTION, WS_CHILD,
    WS_CLIPSIBLINGS, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};
use windows_core::{Error, IUnknown, Interface, OutRef, Ref, BOOL, BSTR, GUID, HRESULT};

const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const IID_IMFPMEDIAPLAYER_CALLBACK: GUID = GUID::from_u128(0x766c8ffb_5fdb_4fea_a28d_b912996f51bd);
const MFP_POSITIONTYPE_100NS: GUID = GUID::from_u128(0);
const ATTR_MEM_BYTES_READ: GUID = GUID::from_u128(0x9a4d2c71_84b5_4f6e_b1d2_3c4e5f6a7b8c);
const MSE_SOURCE_URL: &str = "http://madify.invalid/mse";

const S_OK: i32 = 0;
const S_OK_HR: HRESULT = HRESULT(0);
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

thread_local! {
    static COM_INIT: Cell<bool> = const { Cell::new(false) };
}

fn ensure_com_initialized() {
    COM_INIT.with(|flag| {
        if !flag.get() {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            flag.set(true);
        }
    });
}

fn ensure_mf_startup() -> Result<(), String> {
    ensure_com_initialized();
    static MF_ONCE: Once = Once::new();
    static MF_STATUS: AtomicI32 = AtomicI32::new(0);
    MF_ONCE.call_once(|| {
        if let Err(err) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) } {
            MF_STATUS.store(err.code().0, Ordering::Release);
        }
    });
    let code = MF_STATUS.load(Ordering::Acquire);
    if code == 0 {
        Ok(())
    } else {
        Err(format!("MFStartup failed: 0x{:08x}", code as u32))
    }
}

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
type SetPositionFn = unsafe extern "system" fn(
    this: *mut c_void,
    pos_type: *const GUID,
    val: *const PropVariantI8,
) -> i32;
type GetPositionFn = unsafe extern "system" fn(
    this: *mut c_void,
    pos_type: *const GUID,
    out: *mut PropVariantI8,
) -> i32;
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
    first_frame_ready: AtomicBool,
    time_update_seq: AtomicU64,
    last_time_update_seq: AtomicU64,
    wake_ui: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl MediaSharedState {
    fn new() -> Self {
        Self::with_wake(None)
    }

    fn with_wake(wake_ui: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            state: AtomicU32::new(0),
            ended: AtomicBool::new(false),
            last_error: AtomicI32::new(0),
            pip_closed_by_user: AtomicBool::new(false),
            mediaitem_set: AtomicBool::new(false),
            first_frame_ready: AtomicBool::new(false),
            time_update_seq: AtomicU64::new(0),
            last_time_update_seq: AtomicU64::new(0),
            wake_ui: Mutex::new(wake_ui),
        }
    }

    fn invoke_wake_ui(&self) {
        let cb = self
            .wake_ui
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(wake) = cb {
            wake();
        }
    }
}

#[derive(Clone, Debug)]
pub enum MseEvent {
    SourceOpen,
    SourceEnded,
    SourceClose,
    UpdateStart { sb_id: u64 },
    Update { sb_id: u64, buffered: Vec<(f64, f64)>, duration: f64 },
    UpdateEnd { sb_id: u64, buffered: Vec<(f64, f64)>, duration: f64 },
    Abort { sb_id: u64 },
    Error { sb_id: u64, hr: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MseAppendMode {
    Segments,
    Sequence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MseEndError {
    None,
    Network,
    Decode,
}

pub struct MseBufferState {
    ready_state: AtomicU32,
    active_updates: AtomicU32,
    ended: AtomicBool,
    last_error: AtomicI32,
    update_count: AtomicU64,
    events: Arc<Mutex<VecDeque<MseEvent>>>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl MseBufferState {
    pub fn new() -> Self {
        Self::with_wake(None)
    }

    fn with_wake(wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            ready_state: AtomicU32::new(MF_MSE_READY_CLOSED.0 as u32),
            active_updates: AtomicU32::new(0),
            ended: AtomicBool::new(false),
            last_error: AtomicI32::new(0),
            update_count: AtomicU64::new(0),
            events: Arc::new(Mutex::new(VecDeque::new())),
            wake,
        }
    }

    #[allow(dead_code)]
    pub fn is_open(&self) -> bool {
        self.ready_state.load(Ordering::Acquire) == MF_MSE_READY_OPEN.0 as u32
    }

    #[allow(dead_code)]
    pub fn is_ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
            || self.ready_state.load(Ordering::Acquire) == MF_MSE_READY_ENDED.0 as u32
    }

    #[allow(dead_code)]
    pub fn is_open_or_ended(&self) -> bool {
        let st = self.ready_state.load(Ordering::Acquire);
        st == MF_MSE_READY_OPEN.0 as u32 || st == MF_MSE_READY_ENDED.0 as u32
    }

    #[allow(dead_code)]
    pub fn is_updating(&self) -> bool {
        self.active_updates.load(Ordering::Acquire) > 0
    }

    #[allow(dead_code)]
    pub fn last_error(&self) -> i32 {
        self.last_error.load(Ordering::Acquire)
    }

    #[allow(dead_code)]
    pub fn update_count(&self) -> u64 {
        self.update_count.load(Ordering::Acquire)
    }

    fn push_event(&self, event: MseEvent) {
        {
            let mut q = self.events.lock().unwrap_or_else(|e| e.into_inner());
            q.push_back(event);
        }
        if let Some(wake) = self.wake.as_ref() {
            wake();
        }
    }

    fn take_events(&self) -> Vec<MseEvent> {
        let mut q = self.events.lock().unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    }

    fn backfill_removed_buffer(&self, target_sb_id: u64, buffered: &[(f64, f64)], duration: f64) {
        let mut q = self.events.lock().unwrap_or_else(|e| e.into_inner());
        for ev in q.iter_mut() {
            match ev {
                MseEvent::Update {
                    sb_id,
                    buffered: ev_buf,
                    duration: ev_dur,
                }
                | MseEvent::UpdateEnd {
                    sb_id,
                    buffered: ev_buf,
                    duration: ev_dur,
                } if *sb_id == target_sb_id => {
                    if ev_buf.is_empty() && !buffered.is_empty() {
                        *ev_buf = buffered.to_vec();
                    }
                    if ev_dur.is_nan() {
                        *ev_dur = duration;
                    }
                }
                _ => {}
            }
        }
    }

    fn notify_open(&self) {
        self.ready_state
            .store(MF_MSE_READY_OPEN.0 as u32, Ordering::Release);
        self.ended.store(false, Ordering::Release);
        self.push_event(MseEvent::SourceOpen);
    }

    fn notify_ended(&self) {
        self.ready_state
            .store(MF_MSE_READY_ENDED.0 as u32, Ordering::Release);
        if !self.ended.swap(true, Ordering::AcqRel) {
            self.push_event(MseEvent::SourceEnded);
        }
    }

    fn notify_close(&self) {
        self.ready_state
            .store(MF_MSE_READY_CLOSED.0 as u32, Ordering::Release);
        self.ended.store(false, Ordering::Release);
        self.active_updates.store(0, Ordering::Release);
        self.push_event(MseEvent::SourceClose);
    }

    fn notify_update_start(&self, sb_id: u64, sb_updating: &AtomicBool) {
        if !sb_updating.swap(true, Ordering::AcqRel) {
            self.active_updates.fetch_add(1, Ordering::AcqRel);
        }
        self.push_event(MseEvent::UpdateStart { sb_id });
    }

    fn notify_update(&self, sb_id: u64) {
        self.update_count.fetch_add(1, Ordering::Relaxed);
        self.push_event(MseEvent::Update {
            sb_id,
            buffered: Vec::new(),
            duration: f64::NAN,
        });
    }

    fn notify_update_end(&self, sb_id: u64, sb_updating: &AtomicBool) {
        if sb_updating.swap(false, Ordering::AcqRel) {
            self.active_updates.fetch_sub(1, Ordering::AcqRel);
        }
        self.push_event(MseEvent::UpdateEnd {
            sb_id,
            buffered: Vec::new(),
            duration: f64::NAN,
        });
    }

    fn notify_abort(&self, sb_id: u64, sb_updating: &AtomicBool) {
        if sb_updating.swap(false, Ordering::AcqRel) {
            self.active_updates.fetch_sub(1, Ordering::AcqRel);
        }
        self.push_event(MseEvent::Abort { sb_id });
    }

    fn notify_error(&self, sb_id: u64, hr: i32, sb_updating: &AtomicBool) {
        if sb_updating.swap(false, Ordering::AcqRel) {
            self.active_updates.fetch_sub(1, Ordering::AcqRel);
        }
        let code = if hr != 0 { hr } else { E_FAIL.0 };
        self.last_error.store(code, Ordering::Release);
        self.push_event(MseEvent::Error { sb_id, hr: code });
    }
}

struct SendUnknown(IUnknown);

// IMFMediaSourceExtension is created on an MTA/agile Media Foundation factory and
// its IUnknown AddRef/Release are thread-safe across MF worker callbacks.
unsafe impl Send for SendUnknown {}
unsafe impl Sync for SendUnknown {}

mod com_impl {
    use super::*;

    #[windows_core::implement(IMFMediaEngineNotify)]
    pub(super) struct MediaEngineNotify {
        pub(super) state: Arc<MediaSharedState>,
    }

    impl IMFMediaEngineNotify_Impl for MediaEngineNotify_Impl {
        fn EventNotify(&self, event: u32, param1: usize, param2: u32) -> windows_core::Result<()> {
            let mut should_wake = false;
            match MF_MEDIA_ENGINE_EVENT(event as i32) {
                MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA | MF_MEDIA_ENGINE_EVENT_CANPLAY => {
                    self.state.ended.store(false, Ordering::Release);
                    self.state.mediaitem_set.store(true, Ordering::Release);
                    should_wake = true;
                }
                MF_MEDIA_ENGINE_EVENT_PLAY | MF_MEDIA_ENGINE_EVENT_SEEKED => {
                    self.state.ended.store(false, Ordering::Release);
                }
                MF_MEDIA_ENGINE_EVENT_PLAYING => {
                    self.state.ended.store(false, Ordering::Release);
                    self.state
                        .state
                        .store(MFP_MEDIAPLAYER_STATE_PLAYING, Ordering::Release);
                    should_wake = true;
                }
                MF_MEDIA_ENGINE_EVENT_PAUSE => {
                    self.state
                        .state
                        .store(MFP_MEDIAPLAYER_STATE_PAUSED, Ordering::Release);
                    should_wake = true;
                }
                MF_MEDIA_ENGINE_EVENT_ENDED => {
                    self.state.ended.store(true, Ordering::Release);
                    self.state
                        .state
                        .store(MFP_MEDIAPLAYER_STATE_PAUSED, Ordering::Release);
                    should_wake = true;
                }
                MF_MEDIA_ENGINE_EVENT_ERROR => {
                    let code = if param2 != 0 {
                        param2 as i32
                    } else if param1 != 0 {
                        -(param1 as i32)
                    } else {
                        E_FAIL.0
                    };
                    self.state.last_error.store(code, Ordering::Release);
                    should_wake = true;
                }
                MF_MEDIA_ENGINE_EVENT_TIMEUPDATE => {
                    self.state.time_update_seq.fetch_add(1, Ordering::Release);
                    should_wake = true;
                }
                MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY => {
                    self.state.first_frame_ready.store(true, Ordering::Release);
                    should_wake = true;
                }
                _ => {}
            }
            if should_wake {
                self.state.invoke_wake_ui();
            }
            Ok(())
        }
    }

    #[windows_core::implement(IMFByteStream)]
    pub struct MemByteStream {
        data: Arc<[u8]>,
        cursor: Mutex<u64>,
        content_type: Option<String>,
    }

    impl MemByteStream {
        pub fn new(bytes: impl Into<Arc<[u8]>>, content_type: Option<String>) -> Self {
            Self {
                data: bytes.into(),
                cursor: Mutex::new(0),
                content_type,
            }
        }

        pub fn from_slice(bytes: &[u8], content_type: Option<&str>) -> Self {
            Self::new(
                Arc::<[u8]>::from(bytes),
                content_type.map(ToOwned::to_owned),
            )
        }

        #[cfg(test)]
        pub fn len(&self) -> usize {
            self.data.len()
        }

        #[cfg(test)]
        pub fn is_empty(&self) -> bool {
            self.data.is_empty()
        }

        #[cfg(test)]
        pub fn content_type(&self) -> Option<&str> {
            self.content_type.as_deref()
        }

        pub fn url_hint(&self, ext_hint: &str) -> String {
            let ext = if !ext_hint.is_empty() {
                sanitize_ext(ext_hint)
            } else if let Some(ct) = self.content_type.as_deref() {
                mime_to_ext(ct).to_string()
            } else {
                "mp4".to_string()
            };
            format!("memory://media.{ext}")
        }

        fn read_into_raw(&self, pb: *mut u8, cb: u32) -> u32 {
            let mut guard = self.cursor.lock().unwrap_or_else(|e| e.into_inner());
            let pos = (*guard as usize).min(self.data.len());
            let avail = self.data.len().saturating_sub(pos);
            let to_read = (cb as usize).min(avail);
            if to_read > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(self.data.as_ptr().add(pos), pb, to_read);
                }
                *guard = (pos + to_read) as u64;
            }
            to_read as u32
        }
    }

    impl IMFByteStream_Impl for MemByteStream_Impl {
        fn GetCapabilities(&self) -> windows_core::Result<u32> {
            Ok(MFBYTESTREAM_IS_READABLE
                | MFBYTESTREAM_IS_SEEKABLE
                | MFBYTESTREAM_DOES_NOT_USE_NETWORK)
        }

        fn GetLength(&self) -> windows_core::Result<u64> {
            Ok(self.data.len() as u64)
        }

        fn SetLength(&self, _qwlength: u64) -> windows_core::Result<()> {
            Err(Error::from_hresult(E_NOTIMPL))
        }

        fn GetCurrentPosition(&self) -> windows_core::Result<u64> {
            Ok(*self.cursor.lock().unwrap_or_else(|e| e.into_inner()))
        }

        fn SetCurrentPosition(&self, qwposition: u64) -> windows_core::Result<()> {
            if qwposition > self.data.len() as u64 {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            *self.cursor.lock().unwrap_or_else(|e| e.into_inner()) = qwposition;
            Ok(())
        }

        fn IsEndOfStream(&self) -> windows_core::Result<BOOL> {
            let pos = *self.cursor.lock().unwrap_or_else(|e| e.into_inner());
            Ok(BOOL::from(pos >= self.data.len() as u64))
        }

        fn Read(&self, pb: *mut u8, cb: u32, pcbread: *mut u32) -> windows_core::Result<()> {
            if pcbread.is_null() || (cb > 0 && pb.is_null()) {
                return Err(Error::from_hresult(E_POINTER));
            }
            let n = self.read_into_raw(pb, cb);
            unsafe {
                *pcbread = n;
            }
            Ok(())
        }

        fn BeginRead(
            &self,
            pb: *mut u8,
            cb: u32,
            pcallback: Ref<'_, IMFAsyncCallback>,
            punkstate: Ref<'_, IUnknown>,
        ) -> windows_core::Result<()> {
            if cb > 0 && pb.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            let callback = pcallback.ok()?;
            let n = self.read_into_raw(pb, cb);
            let mut attr: Option<IMFAttributes> = None;
            unsafe { MFCreateAttributes(&mut attr, 1)? };
            let attr = attr.ok_or_else(|| Error::from_hresult(E_FAIL))?;
            unsafe { attr.SetUINT32(&ATTR_MEM_BYTES_READ, n)? };
            let obj: IUnknown = attr.cast()?;
            let async_result = unsafe { MFCreateAsyncResult(&obj, callback, punkstate.as_ref())? };
            unsafe {
                async_result.SetStatus(S_OK_HR)?;
                MFInvokeCallback(&async_result)?;
            }
            Ok(())
        }

        fn EndRead(&self, presult: Ref<'_, IMFAsyncResult>) -> windows_core::Result<u32> {
            let result = presult.ok()?;
            unsafe { result.GetStatus()? };
            let obj = unsafe { result.GetObject()? };
            let attr: IMFAttributes = obj.cast()?;
            unsafe { attr.GetUINT32(&ATTR_MEM_BYTES_READ) }
        }

        fn Write(&self, _pb: *const u8, _cb: u32) -> windows_core::Result<u32> {
            Err(Error::from_hresult(E_NOTIMPL))
        }

        fn BeginWrite(
            &self,
            _pb: *const u8,
            _cb: u32,
            _pcallback: Ref<'_, IMFAsyncCallback>,
            _punkstate: Ref<'_, IUnknown>,
        ) -> windows_core::Result<()> {
            Err(Error::from_hresult(E_NOTIMPL))
        }

        fn EndWrite(&self, _presult: Ref<'_, IMFAsyncResult>) -> windows_core::Result<u32> {
            Err(Error::from_hresult(E_NOTIMPL))
        }

        fn Seek(
            &self,
            seekorigin: MFBYTESTREAM_SEEK_ORIGIN,
            llseekoffset: i64,
            _dwseekflags: u32,
        ) -> windows_core::Result<u64> {
            let mut guard = self.cursor.lock().unwrap_or_else(|e| e.into_inner());
            let base: i128 = if seekorigin == msoBegin {
                0
            } else if seekorigin == msoCurrent {
                *guard as i128
            } else {
                return Err(Error::from_hresult(E_INVALIDARG));
            };
            let target = base + llseekoffset as i128;
            if target < 0 || target > self.data.len() as i128 {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            *guard = target as u64;
            Ok(*guard)
        }

        fn Flush(&self) -> windows_core::Result<()> {
            Ok(())
        }

        fn Close(&self) -> windows_core::Result<()> {
            Ok(())
        }
    }

    #[windows_core::implement(IMFMediaSourceExtensionNotify)]
    pub(super) struct MseNotify {
        pub(super) state: Arc<MseBufferState>,
    }

    impl IMFMediaSourceExtensionNotify_Impl for MseNotify_Impl {
        fn OnSourceOpen(&self) {
            self.state.notify_open();
        }

        fn OnSourceEnded(&self) {
            self.state.notify_ended();
        }

        fn OnSourceClose(&self) {
            self.state.notify_close();
        }
    }

    #[windows_core::implement(IMFSourceBufferNotify)]
    pub(super) struct SourceBufferNotify {
        pub(super) sb_id: u64,
        pub(super) state: Arc<MseBufferState>,
        pub(super) sb_updating: Arc<AtomicBool>,
    }

    impl IMFSourceBufferNotify_Impl for SourceBufferNotify_Impl {
        fn OnUpdateStart(&self) {
            self.state.notify_update_start(self.sb_id, &self.sb_updating);
        }

        fn OnAbort(&self) {
            self.state.notify_abort(self.sb_id, &self.sb_updating);
        }

        fn OnError(&self, hr: HRESULT) {
            self.state.notify_error(self.sb_id, hr.0, &self.sb_updating);
        }

        fn OnUpdate(&self) {
            self.state.notify_update(self.sb_id);
        }

        fn OnUpdateEnd(&self) {
            self.state.notify_update_end(self.sb_id, &self.sb_updating);
        }
    }

    #[windows_core::implement(IMFMediaEngineExtension)]
    pub(super) struct MseMediaEngineExtension {
        pub(super) mse_slot: Arc<Mutex<Option<SendUnknown>>>,
    }

    impl IMFMediaEngineExtension_Impl for MseMediaEngineExtension_Impl {
        fn CanPlayType(
            &self,
            _audioonly: BOOL,
            mimetype: &BSTR,
        ) -> windows_core::Result<MF_MEDIA_ENGINE_CANPLAY> {
            let mime = mimetype.to_string();
            if !mime.is_empty() && is_type_supported_mse(&mime) {
                Ok(MF_MEDIA_ENGINE_CANPLAY_PROBABLY)
            } else {
                Ok(MF_MEDIA_ENGINE_CANPLAY_NOT_SUPPORTED)
            }
        }

        fn BeginCreateObject(
            &self,
            bstrurl: &BSTR,
            _pbytestream: Ref<'_, IMFByteStream>,
            r#type: MF_OBJECT_TYPE,
            ppiunknowncancelcookie: OutRef<'_, IUnknown>,
            pcallback: Ref<'_, IMFAsyncCallback>,
            punkstate: Ref<'_, IUnknown>,
        ) -> windows_core::Result<()> {
            if !ppiunknowncancelcookie.is_null() {
                let _ = ppiunknowncancelcookie.write(None);
            }
            if r#type != MF_OBJECT_MEDIASOURCE || bstrurl.to_string() != MSE_SOURCE_URL {
                return Err(Error::from_hresult(MF_E_UNSUPPORTED_BYTESTREAM_TYPE));
            }
            let callback = pcallback.ok()?;
            let mse_unk = {
                let guard = self.mse_slot.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .as_ref()
                    .map(|u| u.0.clone())
                    .ok_or_else(|| Error::from_hresult(MF_E_SHUTDOWN))?
            };
            let async_result =
                unsafe { MFCreateAsyncResult(&mse_unk, callback, punkstate.as_ref())? };
            unsafe {
                async_result.SetStatus(S_OK_HR)?;
                MFInvokeCallback(&async_result)?;
            }
            Ok(())
        }

        fn CancelObjectCreation(
            &self,
            _piunknowncancelcookie: Ref<'_, IUnknown>,
        ) -> windows_core::Result<()> {
            Ok(())
        }

        fn EndCreateObject(
            &self,
            presult: Ref<'_, IMFAsyncResult>,
        ) -> windows_core::Result<IUnknown> {
            let result = presult.ok()?;
            unsafe { result.GetStatus()? };
            unsafe { result.GetObject() }
        }
    }
}

pub use com_impl::MemByteStream;

struct MfEngineBackend {
    engine: IMFMediaEngineEx,
    _notify: IMFMediaEngineNotify,
    has_video: bool,
    windowless_swapchain: bool,
    dcomp: Option<IDCompositionDevice>,
    video_visual: Option<IDCompositionVisual>,
    video_surface: RefCell<Option<IUnknown>>,
    bound_swapchain_handle: Cell<isize>,
    bounds_rect: Cell<(i32, i32, i32, i32, bool)>,
    pip_dcomp_target: Option<IDCompositionTarget>,
    pip_root_visual: Option<IDCompositionVisual>,
}

impl MfEngineBackend {
    fn create(
        parent: HWND,
        shared: Arc<MediaSharedState>,
        has_video: bool,
        autoplay: bool,
        extension: Option<&IMFMediaEngineExtension>,
    ) -> Result<(Self, Option<HWND>), String> {
        ensure_mf_startup()?;
        let factory: IMFMediaEngineClassFactory = unsafe {
            CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("CoCreateInstance(CLSID_MFMediaEngineClassFactory) failed: {e}"))?
        };
        let mut attrs: Option<IMFAttributes> = None;
        unsafe { MFCreateAttributes(&mut attrs, 5) }
            .map_err(|e| format!("MFCreateAttributes failed: {e}"))?;
        let attrs = attrs.ok_or_else(|| "MFCreateAttributes returned null".to_string())?;

        let notify: IMFMediaEngineNotify = com_impl::MediaEngineNotify {
            state: Arc::clone(&shared),
        }
        .into();
        unsafe { attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify) }
            .map_err(|e| format!("SetUnknown(MF_MEDIA_ENGINE_CALLBACK) failed: {e}"))?;
        unsafe {
            attrs.SetUINT32(
                &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
                DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
            )
        }
        .map_err(|e| format!("SetUINT32(MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT) failed: {e}"))?;

        if let Some(ext) = extension {
            unsafe { attrs.SetUnknown(&MF_MEDIA_ENGINE_EXTENSION, ext) }
                .map_err(|e| format!("SetUnknown(MF_MEDIA_ENGINE_EXTENSION) failed: {e}"))?;
        }

        let mut dcomp_device: Option<IDCompositionDevice> = None;
        if let Some((dcomp, dxgi_mgr)) = crate::web::gpu::shared_dcomp_and_dxgi_manager() {
            if unsafe { attrs.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &dxgi_mgr) }.is_ok() {
                dcomp_device = Some(dcomp);
            }
        }

        let fallback_hwnd = if has_video && dcomp_device.is_none() && !parent.is_invalid() {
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
            .ok();
            if let Some(vh) = hwnd {
                let _ = unsafe {
                    attrs.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, vh.0 as usize as u64)
                };
            }
            hwnd
        } else {
            None
        };

        let engine: IMFMediaEngine = match unsafe { factory.CreateInstance(0, &attrs) } {
            Ok(e) => e,
            Err(e) => {
                if let Some(vh) = fallback_hwnd {
                    unsafe {
                        let _ = DestroyWindow(vh);
                    }
                }
                return Err(format!("IMFMediaEngineClassFactory::CreateInstance failed: {e}"));
            }
        };
        let engine_ex: IMFMediaEngineEx = match engine.cast() {
            Ok(ex) => ex,
            Err(e) => {
                let _ = unsafe { engine.Shutdown() };
                if let Some(vh) = fallback_hwnd {
                    unsafe {
                        let _ = DestroyWindow(vh);
                    }
                }
                return Err(format!("cast to IMFMediaEngineEx failed: {e}"));
            }
        };

        let _ = unsafe { engine_ex.SetAutoPlay(autoplay) };

        let mut windowless_swapchain = false;
        let mut video_visual: Option<IDCompositionVisual> = None;
        if has_video {
            if let Some(dcomp) = dcomp_device.as_ref() {
                if unsafe { engine_ex.EnableWindowlessSwapchainMode(true) }.is_ok() {
                    if let Ok(visual) = unsafe { dcomp.CreateVisual() } {
                        windowless_swapchain = true;
                        video_visual = Some(visual);
                        let init_dst = RECT {
                            left: 0,
                            top: 0,
                            right: 1,
                            bottom: 1,
                        };
                        let _ = unsafe {
                            engine_ex.UpdateVideoStream(None, Some(&init_dst as *const RECT), None)
                        };
                    }
                }
            }
        }

        let backend = Self {
            engine: engine_ex,
            _notify: notify,
            has_video,
            windowless_swapchain,
            dcomp: dcomp_device,
            video_visual,
            video_surface: RefCell::new(None),
            bound_swapchain_handle: Cell::new(0),
            bounds_rect: Cell::new((0, 0, 0, 0, false)),
            pip_dcomp_target: None,
            pip_root_visual: None,
        };
        if backend.windowless_swapchain {
            backend.try_bind_swapchain_surface();
        }
        Ok((backend, fallback_hwnd))
    }

    fn try_bind_swapchain_surface(&self) -> bool {
        if !self.windowless_swapchain {
            return false;
        }
        let (Some(dcomp), Some(visual)) = (self.dcomp.as_ref(), self.video_visual.as_ref()) else {
            return false;
        };
        let Ok(handle) = (unsafe { self.engine.GetVideoSwapchainHandle() }) else {
            return false;
        };
        if handle.is_invalid() {
            return false;
        }
        let raw = handle.0 as isize;
        if raw == self.bound_swapchain_handle.get() && self.video_surface.borrow().is_some() {
            return true;
        }
        // Swapchain handle lifetime is owned by IMFMediaEngineEx; do not close it.
        let Ok(surface) = (unsafe { dcomp.CreateSurfaceFromHandle(handle) }) else {
            return false;
        };
        if unsafe { visual.SetContent(&surface) }.is_err() {
            return false;
        }
        *self.video_surface.borrow_mut() = Some(surface);
        self.bound_swapchain_handle.set(raw);
        let _ = unsafe { dcomp.Commit() };
        true
    }

    fn sync_bounds(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        visible: bool,
        clip: Option<(f32, f32, f32, f32)>,
        video_hwnd: Option<HWND>,
    ) {
        self.bounds_rect.set((x, y, w, h, visible));
        if self.windowless_swapchain {
            if let (Some(dcomp), Some(visual)) = (self.dcomp.as_ref(), self.video_visual.as_ref())
            {
                if visible && w > 0 && h > 0 {
                    let dst = RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    };
                    let _ = unsafe {
                        self.engine
                            .UpdateVideoStream(None, Some(&dst as *const RECT), None)
                    };
                    self.try_bind_swapchain_surface();
                    let _ = unsafe { visual.SetOffsetX2(x as f32) };
                    let _ = unsafe { visual.SetOffsetY2(y as f32) };
                    let clip_rect = compute_video_clip_rect(x, y, w, h, clip);
                    let _ = unsafe { visual.SetClip2(&clip_rect) };
                } else {
                    let empty = D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: 0.0,
                        bottom: 0.0,
                    };
                    let _ = unsafe { visual.SetClip2(&empty) };
                }
                let _ = unsafe { dcomp.Commit() };
            }
            return;
        }
        if let Some(vh) = video_hwnd {
            unsafe {
                if visible && w > 0 && h > 0 {
                    let _ = MoveWindow(vh, x, y, w, h, true);
                    let _ = ShowWindow(vh, SW_SHOW);
                    let dst = RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    };
                    let _ = self
                        .engine
                        .UpdateVideoStream(None, Some(&dst as *const RECT), None);
                } else {
                    let _ = ShowWindow(vh, SW_HIDE);
                }
            }
        }
    }

    fn update_video(&self) {
        let (_, _, w, h, visible) = self.bounds_rect.get();
        if visible && w > 0 && h > 0 {
            let dst = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            let _ = unsafe {
                self.engine
                    .UpdateVideoStream(None, Some(&dst as *const RECT), None)
            };
        }
        if self.windowless_swapchain {
            self.try_bind_swapchain_surface();
            if let Some(dcomp) = self.dcomp.as_ref() {
                let _ = unsafe { dcomp.Commit() };
            }
        }
    }

    fn clear_pip_visuals(&mut self) {
        if let Some(vis) = self.pip_root_visual.take() {
            let _ = unsafe { vis.SetContent(None::<&IUnknown>) };
        }
        if let Some(target) = self.pip_dcomp_target.take() {
            let _ = unsafe { target.SetRoot(None::<&IDCompositionVisual>) };
        }
        if let Some(dcomp) = self.dcomp.as_ref() {
            let _ = unsafe { dcomp.Commit() };
        }
    }

    fn shutdown(&mut self) {
        self.clear_pip_visuals();
        if let Some(vis) = self.video_visual.as_ref() {
            let _ = unsafe { vis.SetContent(None::<&IUnknown>) };
        }
        *self.video_surface.borrow_mut() = None;
        self.bound_swapchain_handle.set(0);
        if let Some(dcomp) = self.dcomp.as_ref() {
            let _ = unsafe { dcomp.Commit() };
        }
        let _ = unsafe { self.engine.Shutdown() };
    }
}

struct MseSourceBufferSlot {
    mime_type: String,
    sb: Option<IMFSourceBuffer>,
    notify: IMFSourceBufferNotify,
    updating: Arc<AtomicBool>,
    removing: bool,
}

enum PendingMseOp {
    AddSourceBuffer { sb_id: u64 },
    RemoveSourceBuffer { sb_id: u64 },
    AppendBuffer { sb_id: u64, bytes: Vec<u8> },
    RemoveRange { sb_id: u64, start: f64, end: f64 },
    Abort { sb_id: u64 },
    SetMode { sb_id: u64, mode: MseAppendMode },
    SetTimestampOffset { sb_id: u64, offset: f64 },
    SetAppendWindow { sb_id: u64, start: f64, end: f64 },
    SetDuration { duration: f64 },
    EndOfStream { err: MseEndError },
}

impl PendingMseOp {
    fn sb_id(&self) -> Option<u64> {
        match *self {
            Self::AddSourceBuffer { sb_id }
            | Self::RemoveSourceBuffer { sb_id }
            | Self::AppendBuffer { sb_id, .. }
            | Self::RemoveRange { sb_id, .. }
            | Self::Abort { sb_id }
            | Self::SetMode { sb_id, .. }
            | Self::SetTimestampOffset { sb_id, .. }
            | Self::SetAppendWindow { sb_id, .. } => Some(sb_id),
            Self::SetDuration { .. } | Self::EndOfStream { .. } => None,
        }
    }
}

struct MseSession {
    mse: IMFMediaSourceExtension,
    buffers: RefCell<HashMap<u64, MseSourceBufferSlot>>,
    pending_ops: RefCell<VecDeque<PendingMseOp>>,
    _mse_notify: IMFMediaSourceExtensionNotify,
    ext_slot: Arc<Mutex<Option<SendUnknown>>>,
    state: Arc<MseBufferState>,
}

fn compute_video_clip_rect(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    clip: Option<(f32, f32, f32, f32)>,
) -> D2D_RECT_F {
    let w_f = w.max(0) as f32;
    let h_f = h.max(0) as f32;
    match clip {
        Some((cl, ct, cr, cb)) => {
            let left = (cl - x as f32).clamp(0.0, w_f);
            let top = (ct - y as f32).clamp(0.0, h_f);
            let right = (cr - x as f32).clamp(left, w_f);
            let bottom = (cb - y as f32).clamp(top, h_f);
            D2D_RECT_F {
                left,
                top,
                right,
                bottom,
            }
        }
        None => D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: w_f,
            bottom: h_f,
        },
    }
}

fn mse_op_allows_ended(op: &PendingMseOp) -> bool {
    matches!(
        op,
        PendingMseOp::AppendBuffer { .. }
            | PendingMseOp::RemoveRange { .. }
            | PendingMseOp::SetTimestampOffset { .. }
            | PendingMseOp::SetMode { .. }
            | PendingMseOp::SetAppendWindow { .. }
            | PendingMseOp::SetDuration { .. }
    )
}

impl MseSession {
    fn is_open(&self) -> bool {
        unsafe { self.mse.GetReadyState() == MF_MSE_READY_OPEN }
    }

    fn is_open_or_ended(&self) -> bool {
        let st = unsafe { self.mse.GetReadyState() };
        st == MF_MSE_READY_OPEN || st == MF_MSE_READY_ENDED
    }

    fn current_duration(&self) -> f64 {
        let d = unsafe { self.mse.GetDuration() };
        if d.is_nan() {
            f64::NAN
        } else if d.is_infinite() {
            if d.is_sign_positive() {
                f64::INFINITY
            } else {
                f64::NAN
            }
        } else if d < 0.0 {
            0.0
        } else {
            d
        }
    }

    fn has_pending_for(&self, sb_id: u64) -> bool {
        self.pending_ops
            .borrow()
            .iter()
            .any(|op| op.sb_id().is_none() || op.sb_id() == Some(sb_id))
    }

    fn has_any_pending(&self) -> bool {
        !self.pending_ops.borrow().is_empty()
    }

    fn sb_is_updating(&self, sb_id: u64) -> bool {
        let (sb, updating_flag) = {
            let buffers = self.buffers.borrow();
            match buffers.get(&sb_id) {
                Some(slot) => (slot.sb.clone(), Arc::clone(&slot.updating)),
                None => return false,
            }
        };
        updating_flag.load(Ordering::Acquire)
            || sb.is_some_and(|b| unsafe { b.GetUpdating() }.as_bool())
    }

    fn any_buffer_updating(&self) -> bool {
        let snapshot: Vec<(Option<IMFSourceBuffer>, Arc<AtomicBool>)> = self
            .buffers
            .borrow()
            .values()
            .map(|slot| (slot.sb.clone(), Arc::clone(&slot.updating)))
            .collect();
        snapshot.into_iter().any(|(sb, flag)| {
            flag.load(Ordering::Acquire) || sb.is_some_and(|b| unsafe { b.GetUpdating() }.as_bool())
        })
    }

    fn ensure_active_buffer(&self, sb_id: u64) -> Result<bool, String> {
        let buffers = self.buffers.borrow();
        let Some(slot) = buffers.get(&sb_id) else {
            return Err(format!("unknown MSE SourceBuffer id: {sb_id}"));
        };
        if slot.removing {
            return Err(format!("MSE SourceBuffer {sb_id} is being removed"));
        }
        Ok(slot.sb.is_some())
    }

    fn can_exec_sb_op(&self, op: &PendingMseOp) -> Result<bool, ()> {
        let Some(sb_id) = op.sb_id() else {
            return Ok(false);
        };
        let (exists, has_sb) = {
            let buffers = self.buffers.borrow();
            match buffers.get(&sb_id) {
                Some(slot) => (true, slot.sb.is_some()),
                None => (false, false),
            }
        };
        if !exists {
            return Err(());
        }
        if !self.is_open() && !(self.is_open_or_ended() && mse_op_allows_ended(op)) {
            return Ok(false);
        }
        match op {
            PendingMseOp::AddSourceBuffer { .. } => Ok(true),
            PendingMseOp::RemoveSourceBuffer { .. } => Ok(true),
            PendingMseOp::Abort { .. } => Ok(has_sb),
            PendingMseOp::AppendBuffer { .. }
            | PendingMseOp::RemoveRange { .. }
            | PendingMseOp::SetMode { .. }
            | PendingMseOp::SetTimestampOffset { .. }
            | PendingMseOp::SetAppendWindow { .. } => Ok(has_sb && !self.sb_is_updating(sb_id)),
            PendingMseOp::SetDuration { .. } | PendingMseOp::EndOfStream { .. } => Ok(false),
        }
    }

    fn exec_op(&self, op: PendingMseOp) -> Result<bool, (Option<u64>, i32, String)> {
        match op {
            PendingMseOp::AddSourceBuffer { sb_id } => {
                let info = {
                    let buffers = self.buffers.borrow();
                    buffers.get(&sb_id).and_then(|slot| {
                        if slot.sb.is_some() {
                            None
                        } else {
                            Some((slot.mime_type.clone(), slot.notify.clone()))
                        }
                    })
                };
                let Some((mime_type, notify)) = info else {
                    return Ok(false);
                };
                let mime_bstr = BSTR::from(mime_type.as_str());
                let sb = unsafe { self.mse.AddSourceBuffer(&mime_bstr, &notify) }.map_err(|e| {
                    self.buffers.borrow_mut().remove(&sb_id);
                    (
                        Some(sb_id),
                        e.code().0,
                        format!("IMFMediaSourceExtension::AddSourceBuffer failed: {e}"),
                    )
                })?;
                if let Some(slot) = self.buffers.borrow_mut().get_mut(&sb_id) {
                    slot.sb = Some(sb);
                }
                Ok(false)
            }
            PendingMseOp::RemoveSourceBuffer { sb_id } => {
                let sb = self
                    .buffers
                    .borrow()
                    .get(&sb_id)
                    .and_then(|slot| slot.sb.clone());
                if let Some(sb) = sb {
                    let buffered = unsafe { sb.GetBuffered() }
                        .ok()
                        .map(|r| extract_time_ranges(&r))
                        .unwrap_or_default();
                    self.state
                        .backfill_removed_buffer(sb_id, &buffered, self.current_duration());
                    if unsafe { sb.GetUpdating() }.as_bool() {
                        let _ = unsafe { sb.Abort() };
                    }
                    let res = unsafe { self.mse.RemoveSourceBuffer(&sb) };
                    self.buffers.borrow_mut().remove(&sb_id);
                    res.map_err(|e| {
                        (
                            Some(sb_id),
                            e.code().0,
                            format!("IMFMediaSourceExtension::RemoveSourceBuffer failed: {e}"),
                        )
                    })?;
                } else {
                    self.buffers.borrow_mut().remove(&sb_id);
                }
                Ok(false)
            }
            PendingMseOp::AppendBuffer { sb_id, bytes } => {
                let sb = self
                    .buffers
                    .borrow()
                    .get(&sb_id)
                    .and_then(|slot| slot.sb.clone())
                    .ok_or_else(|| {
                        (
                            Some(sb_id),
                            E_FAIL.0,
                            format!("MSE SourceBuffer {sb_id} unavailable"),
                        )
                    })?;
                if bytes.is_empty() {
                    let buffered = unsafe { sb.GetBuffered() }
                        .ok()
                        .map(|r| extract_time_ranges(&r))
                        .unwrap_or_default();
                    let duration = self.current_duration();
                    self.state.push_event(MseEvent::UpdateStart { sb_id });
                    self.state.push_event(MseEvent::Update {
                        sb_id,
                        buffered: buffered.clone(),
                        duration,
                    });
                    self.state.push_event(MseEvent::UpdateEnd {
                        sb_id,
                        buffered,
                        duration,
                    });
                    return Ok(false);
                }
                unsafe { sb.Append(&bytes) }.map_err(|e| {
                    (
                        Some(sb_id),
                        e.code().0,
                        format!("IMFSourceBuffer::Append failed: {e}"),
                    )
                })?;
                Ok(true)
            }
            PendingMseOp::RemoveRange { sb_id, start, end } => {
                let sb = self
                    .buffers
                    .borrow()
                    .get(&sb_id)
                    .and_then(|slot| slot.sb.clone())
                    .ok_or_else(|| {
                        (
                            Some(sb_id),
                            E_FAIL.0,
                            format!("MSE SourceBuffer {sb_id} unavailable"),
                        )
                    })?;
                unsafe { sb.Remove(start, end) }.map_err(|e| {
                    (
                        Some(sb_id),
                        e.code().0,
                        format!("IMFSourceBuffer::Remove failed: {e}"),
                    )
                })?;
                Ok(true)
            }
            PendingMseOp::Abort { sb_id } => {
                let sb = self
                    .buffers
                    .borrow()
                    .get(&sb_id)
                    .and_then(|slot| slot.sb.clone())
                    .ok_or_else(|| {
                        (
                            Some(sb_id),
                            E_FAIL.0,
                            format!("MSE SourceBuffer {sb_id} unavailable"),
                        )
                    })?;
                unsafe { sb.Abort() }.map_err(|e| {
                    (
                        Some(sb_id),
                        e.code().0,
                        format!("IMFSourceBuffer::Abort failed: {e}"),
                    )
                })?;
                Ok(false)
            }
            PendingMseOp::SetMode { sb_id, mode } => {
                let sb = self
                    .buffers
                    .borrow()
                    .get(&sb_id)
                    .and_then(|slot| slot.sb.clone())
                    .ok_or_else(|| {
                        (
                            Some(sb_id),
                            E_FAIL.0,
                            format!("MSE SourceBuffer {sb_id} unavailable"),
                        )
                    })?;
                let mode_if: IMFSourceBufferAppendMode = sb.cast().map_err(|e| {
                    (
                        Some(sb_id),
                        e.code().0,
                        format!("cast IMFSourceBuffer to IMFSourceBufferAppendMode failed: {e}"),
                    )
                })?;
                let mf_mode = match mode {
                    MseAppendMode::Segments => MF_MSE_APPEND_MODE_SEGMENTS,
                    MseAppendMode::Sequence => MF_MSE_APPEND_MODE_SEQUENCE,
                };
                unsafe { mode_if.SetAppendMode(mf_mode) }.map_err(|e| {
                    (
                        Some(sb_id),
                        e.code().0,
                        format!("IMFSourceBufferAppendMode::SetAppendMode failed: {e}"),
                    )
                })?;
                Ok(false)
            }
            PendingMseOp::SetTimestampOffset { sb_id, offset } => {
                let sb = self
                    .buffers
                    .borrow()
                    .get(&sb_id)
                    .and_then(|slot| slot.sb.clone())
                    .ok_or_else(|| {
                        (
                            Some(sb_id),
                            E_FAIL.0,
                            format!("MSE SourceBuffer {sb_id} unavailable"),
                        )
                    })?;
                unsafe { sb.SetTimeStampOffset(offset) }.map_err(|e| {
                    (
                        Some(sb_id),
                        e.code().0,
                        format!("IMFSourceBuffer::SetTimeStampOffset failed: {e}"),
                    )
                })?;
                Ok(false)
            }
            PendingMseOp::SetAppendWindow { sb_id, start, end } => {
                let sb = self
                    .buffers
                    .borrow()
                    .get(&sb_id)
                    .and_then(|slot| slot.sb.clone())
                    .ok_or_else(|| {
                        (
                            Some(sb_id),
                            E_FAIL.0,
                            format!("MSE SourceBuffer {sb_id} unavailable"),
                        )
                    })?;
                let cur_end = unsafe { sb.GetAppendWindowEnd() };
                if start >= cur_end {
                    unsafe { sb.SetAppendWindowEnd(end) }.map_err(|e| {
                        (
                            Some(sb_id),
                            e.code().0,
                            format!("IMFSourceBuffer::SetAppendWindowEnd failed: {e}"),
                        )
                    })?;
                    unsafe { sb.SetAppendWindowStart(start) }.map_err(|e| {
                        (
                            Some(sb_id),
                            e.code().0,
                            format!("IMFSourceBuffer::SetAppendWindowStart failed: {e}"),
                        )
                    })?;
                } else {
                    unsafe { sb.SetAppendWindowStart(start) }.map_err(|e| {
                        (
                            Some(sb_id),
                            e.code().0,
                            format!("IMFSourceBuffer::SetAppendWindowStart failed: {e}"),
                        )
                    })?;
                    unsafe { sb.SetAppendWindowEnd(end) }.map_err(|e| {
                        (
                            Some(sb_id),
                            e.code().0,
                            format!("IMFSourceBuffer::SetAppendWindowEnd failed: {e}"),
                        )
                    })?;
                }
                Ok(false)
            }
            PendingMseOp::SetDuration { duration } => {
                unsafe { self.mse.SetDuration(duration) }.map_err(|e| {
                    (
                        None,
                        e.code().0,
                        format!("IMFMediaSourceExtension::SetDuration failed: {e}"),
                    )
                })?;
                Ok(false)
            }
            PendingMseOp::EndOfStream { err } => {
                let mf_err = match err {
                    MseEndError::None => MF_MSE_ERROR_NOERROR,
                    MseEndError::Network => MF_MSE_ERROR_NETWORK,
                    MseEndError::Decode => MF_MSE_ERROR_DECODE,
                };
                unsafe { self.mse.SetEndOfStream(mf_err) }.map_err(|e| {
                    (
                        None,
                        e.code().0,
                        format!("IMFMediaSourceExtension::SetEndOfStream failed: {e}"),
                    )
                })?;
                if unsafe { self.mse.GetReadyState() } == MF_MSE_READY_ENDED {
                    self.state.notify_ended();
                }
                Ok(false)
            }
        }
    }

    fn drain_pending_ops(&self) {
        if !self.is_open_or_ended() {
            return;
        }
        let mut queue = std::mem::take(&mut *self.pending_ops.borrow_mut());
        if queue.is_empty() {
            return;
        }
        let mut remaining = VecDeque::with_capacity(queue.len());
        let mut blocked_sbs: HashSet<u64> = HashSet::new();
        let mut session_barrier = false;

        while let Some(op) = queue.pop_front() {
            match op.sb_id() {
                None => {
                    let state_ready = self.is_open()
                        || (self.is_open_or_ended() && mse_op_allows_ended(&op));
                    if session_barrier
                        || !remaining.is_empty()
                        || !blocked_sbs.is_empty()
                        || self.any_buffer_updating()
                        || !state_ready
                    {
                        session_barrier = true;
                        remaining.push_back(op);
                        continue;
                    }
                    if let Err((sb_id_opt, hr, _)) = self.exec_op(op) {
                        let code = if hr != 0 { hr } else { E_FAIL.0 };
                        self.state.last_error.store(code, Ordering::Release);
                        self.state.push_event(MseEvent::Error {
                            sb_id: sb_id_opt.unwrap_or(0),
                            hr: code,
                        });
                    }
                }
                Some(sb_id) => {
                    if session_barrier || blocked_sbs.contains(&sb_id) {
                        blocked_sbs.insert(sb_id);
                        remaining.push_back(op);
                        continue;
                    }
                    match self.can_exec_sb_op(&op) {
                        Err(()) => continue,
                        Ok(false) => {
                            blocked_sbs.insert(sb_id);
                            remaining.push_back(op);
                            continue;
                        }
                        Ok(true) => {}
                    }
                    match self.exec_op(op) {
                        Ok(started_async) => {
                            if started_async {
                                blocked_sbs.insert(sb_id);
                            }
                        }
                        Err((sb_id_opt, hr, _)) => {
                            let code = if hr != 0 { hr } else { E_FAIL.0 };
                            self.state.last_error.store(code, Ordering::Release);
                            self.state.push_event(MseEvent::Error {
                                sb_id: sb_id_opt.unwrap_or(sb_id),
                                hr: code,
                            });
                        }
                    }
                }
            }
        }

        let mut pending = self.pending_ops.borrow_mut();
        if pending.is_empty() {
            *pending = remaining;
        } else {
            for op in pending.drain(..) {
                remaining.push_back(op);
            }
            *pending = remaining;
        }
    }

    fn add_source_buffer(&self, sb_id: u64, mime_type: &str) -> Result<(), String> {
        let trimmed = mime_type.trim();
        if trimmed.is_empty() {
            return Err("empty MSE MIME type".to_string());
        }
        let mime_bstr = BSTR::from(trimmed);
        if !unsafe { self.mse.IsTypeSupported(&mime_bstr) }.as_bool() {
            return Err(format!("unsupported MSE MIME type: {trimmed}"));
        }
        if self.buffers.borrow().contains_key(&sb_id) {
            return Err(format!("duplicate MSE SourceBuffer id: {sb_id}"));
        }
        let sb_updating = Arc::new(AtomicBool::new(false));
        let notify: IMFSourceBufferNotify = com_impl::SourceBufferNotify {
            sb_id,
            state: Arc::clone(&self.state),
            sb_updating: Arc::clone(&sb_updating),
        }
        .into();
        self.buffers.borrow_mut().insert(
            sb_id,
            MseSourceBufferSlot {
                mime_type: trimmed.to_string(),
                sb: None,
                notify,
                updating: sb_updating,
                removing: false,
            },
        );
        self.drain_pending_ops();
        if self.is_open() && !self.has_pending_for(sb_id) {
            self.exec_op(PendingMseOp::AddSourceBuffer { sb_id })
                .map(|_| ())
                .map_err(|(_, _, msg)| msg)
        } else {
            self.pending_ops
                .borrow_mut()
                .push_back(PendingMseOp::AddSourceBuffer { sb_id });
            Ok(())
        }
    }

    fn remove_source_buffer(&self, sb_id: u64) -> Result<(), String> {
        self.drain_pending_ops();
        let has_sb = {
            let mut buffers = self.buffers.borrow_mut();
            let Some(slot) = buffers.get_mut(&sb_id) else {
                return Err(format!("unknown MSE SourceBuffer id: {sb_id}"));
            };
            if slot.removing {
                return Err(format!("MSE SourceBuffer {sb_id} is already being removed"));
            }
            slot.removing = true;
            slot.sb.is_some()
        };
        if !has_sb {
            self.buffers.borrow_mut().remove(&sb_id);
            self.pending_ops
                .borrow_mut()
                .retain(|op| op.sb_id() != Some(sb_id));
            return Ok(());
        }
        if self.is_open() && !self.has_pending_for(sb_id) {
            self.exec_op(PendingMseOp::RemoveSourceBuffer { sb_id })
                .map(|_| ())
                .map_err(|(_, _, msg)| msg)
        } else {
            self.pending_ops
                .borrow_mut()
                .push_back(PendingMseOp::RemoveSourceBuffer { sb_id });
            Ok(())
        }
    }

    fn append_buffer(&self, sb_id: u64, bytes: Vec<u8>) -> Result<(), String> {
        self.drain_pending_ops();
        let has_sb = self.ensure_active_buffer(sb_id)?;
        let op = PendingMseOp::AppendBuffer { sb_id, bytes };
        if self.is_open_or_ended()
            && has_sb
            && !self.has_pending_for(sb_id)
            && !self.sb_is_updating(sb_id)
        {
            self.exec_op(op).map(|_| ()).map_err(|(_, _, msg)| msg)
        } else {
            self.pending_ops.borrow_mut().push_back(op);
            Ok(())
        }
    }

    fn remove_range(&self, sb_id: u64, start: f64, end: f64) -> Result<(), String> {
        if !start.is_finite() || start < 0.0 || end.is_nan() || end <= start {
            return Err(format!("invalid MSE remove range: [{start}, {end})"));
        }
        self.drain_pending_ops();
        let has_sb = self.ensure_active_buffer(sb_id)?;
        let op = PendingMseOp::RemoveRange { sb_id, start, end };
        if self.is_open_or_ended()
            && has_sb
            && !self.has_pending_for(sb_id)
            && !self.sb_is_updating(sb_id)
        {
            self.exec_op(op).map(|_| ()).map_err(|(_, _, msg)| msg)
        } else {
            self.pending_ops.borrow_mut().push_back(op);
            Ok(())
        }
    }

    fn abort(&self, sb_id: u64) -> Result<(), String> {
        self.drain_pending_ops();
        let has_sb = self.ensure_active_buffer(sb_id)?;
        let op = PendingMseOp::Abort { sb_id };
        if self.is_open() && has_sb && !self.has_pending_for(sb_id) {
            self.exec_op(op).map(|_| ()).map_err(|(_, _, msg)| msg)
        } else {
            self.pending_ops.borrow_mut().push_back(op);
            Ok(())
        }
    }

    fn set_mode(&self, sb_id: u64, mode: MseAppendMode) -> Result<(), String> {
        self.drain_pending_ops();
        let has_sb = self.ensure_active_buffer(sb_id)?;
        let op = PendingMseOp::SetMode { sb_id, mode };
        if self.is_open_or_ended()
            && has_sb
            && !self.has_pending_for(sb_id)
            && !self.sb_is_updating(sb_id)
        {
            self.exec_op(op).map(|_| ()).map_err(|(_, _, msg)| msg)
        } else {
            self.pending_ops.borrow_mut().push_back(op);
            Ok(())
        }
    }

    fn set_timestamp_offset(&self, sb_id: u64, offset: f64) -> Result<(), String> {
        if !offset.is_finite() {
            return Err(format!("invalid MSE timestampOffset: {offset}"));
        }
        self.drain_pending_ops();
        let has_sb = self.ensure_active_buffer(sb_id)?;
        let op = PendingMseOp::SetTimestampOffset { sb_id, offset };
        if self.is_open_or_ended()
            && has_sb
            && !self.has_pending_for(sb_id)
            && !self.sb_is_updating(sb_id)
        {
            self.exec_op(op).map(|_| ()).map_err(|(_, _, msg)| msg)
        } else {
            self.pending_ops.borrow_mut().push_back(op);
            Ok(())
        }
    }

    fn set_append_window(&self, sb_id: u64, start: f64, end: f64) -> Result<(), String> {
        if !start.is_finite() || start < 0.0 || end.is_nan() || end <= start {
            return Err(format!("invalid MSE append window: [{start}, {end})"));
        }
        self.drain_pending_ops();
        let has_sb = self.ensure_active_buffer(sb_id)?;
        let op = PendingMseOp::SetAppendWindow { sb_id, start, end };
        if self.is_open_or_ended()
            && has_sb
            && !self.has_pending_for(sb_id)
            && !self.sb_is_updating(sb_id)
        {
            self.exec_op(op).map(|_| ()).map_err(|(_, _, msg)| msg)
        } else {
            self.pending_ops.borrow_mut().push_back(op);
            Ok(())
        }
    }

    fn set_duration(&self, duration: f64) -> Result<(), String> {
        if duration.is_nan() || duration < 0.0 {
            return Err(format!("invalid MSE duration: {duration}"));
        }
        self.drain_pending_ops();
        let op = PendingMseOp::SetDuration { duration };
        if self.is_open_or_ended() && !self.has_any_pending() && !self.any_buffer_updating() {
            self.exec_op(op).map(|_| ()).map_err(|(_, _, msg)| msg)
        } else {
            self.pending_ops.borrow_mut().push_back(op);
            Ok(())
        }
    }

    fn end_of_stream(&self, err: MseEndError) -> Result<(), String> {
        self.drain_pending_ops();
        let op = PendingMseOp::EndOfStream { err };
        if self.is_open() && !self.has_any_pending() && !self.any_buffer_updating() {
            self.exec_op(op).map(|_| ()).map_err(|(_, _, msg)| msg)
        } else {
            self.pending_ops.borrow_mut().push_back(op);
            Ok(())
        }
    }

    fn pump_and_take_events(&self) -> Vec<MseEvent> {
        self.drain_pending_ops();
        let mut events = self.state.take_events();
        let duration = self.current_duration();
        let sb_map: HashMap<u64, IMFSourceBuffer> = self
            .buffers
            .borrow()
            .iter()
            .filter_map(|(&id, slot)| slot.sb.clone().map(|sb| (id, sb)))
            .collect();
        for ev in &mut events {
            match ev {
                MseEvent::Update {
                    sb_id,
                    buffered,
                    duration: ev_dur,
                }
                | MseEvent::UpdateEnd {
                    sb_id,
                    buffered,
                    duration: ev_dur,
                } => {
                    if let Some(sb) = sb_map.get(sb_id) {
                        if let Ok(range) = unsafe { sb.GetBuffered() } {
                            *buffered = extract_time_ranges(&range);
                        }
                    }
                    if ev_dur.is_nan() {
                        *ev_dur = duration;
                    }
                }
                _ => {}
            }
        }
        events
    }

    #[allow(dead_code)]
    fn buffered_end(&self) -> f64 {
        let sbs: Vec<IMFSourceBuffer> = self
            .buffers
            .borrow()
            .values()
            .filter_map(|slot| slot.sb.clone())
            .collect();
        let mut max_end = 0.0f64;
        for sb in sbs {
            if let Ok(range) = unsafe { sb.GetBuffered() } {
                let end = time_range_end(&range);
                if end > max_end {
                    max_end = end;
                }
            }
        }
        max_end
    }

    fn clear_extension_ref(&self) {
        *self.ext_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn abort_and_release_buffers(&self) {
        self.pending_ops.borrow_mut().clear();
        let drained: Vec<MseSourceBufferSlot> =
            self.buffers.borrow_mut().drain().map(|(_, s)| s).collect();
        for slot in drained {
            if let Some(sb) = slot.sb {
                if unsafe { sb.GetUpdating() }.as_bool() {
                    let _ = unsafe { sb.Abort() };
                }
            }
        }
    }
}

fn extract_time_ranges(range: &IMFMediaTimeRange) -> Vec<(f64, f64)> {
    let count = unsafe { range.GetLength() };
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        if let (Ok(start), Ok(end)) = (unsafe { range.GetStart(i) }, unsafe { range.GetEnd(i) }) {
            if start.is_finite() && end.is_finite() && start >= 0.0 && end >= start {
                out.push((start, end));
            }
        }
    }
    out
}

#[allow(dead_code)]
fn time_range_end(range: &IMFMediaTimeRange) -> f64 {
    extract_time_ranges(range)
        .last()
        .map(|&(_, end)| end)
        .unwrap_or(0.0)
}

fn create_mse_object(
    state: Arc<MseBufferState>,
) -> Result<(IMFMediaSourceExtension, IMFMediaSourceExtensionNotify), String> {
    ensure_mf_startup()?;
    let factory: IMFMediaEngineClassFactory = unsafe {
        CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("CoCreateInstance(CLSID_MFMediaEngineClassFactory) failed: {e}"))?
    };
    let factory_ex: IMFMediaEngineClassFactoryEx = factory
        .cast()
        .map_err(|e| format!("cast to IMFMediaEngineClassFactoryEx failed: {e}"))?;

    let mut mse_attrs: Option<IMFAttributes> = None;
    unsafe { MFCreateAttributes(&mut mse_attrs, 3) }
        .map_err(|e| format!("MFCreateAttributes(MSE) failed: {e}"))?;
    let mse_attrs = mse_attrs.ok_or_else(|| "MFCreateAttributes(MSE) returned null".to_string())?;

    let mse_notify: IMFMediaSourceExtensionNotify = com_impl::MseNotify { state }.into();
    unsafe { mse_attrs.SetUnknown(&MF_MSE_CALLBACK, &mse_notify) }
        .map_err(|e| format!("SetUnknown(MF_MSE_CALLBACK) failed: {e}"))?;
    let _ = unsafe { mse_attrs.SetUINT32(&MF_MSE_VP9_SUPPORT, MF_MSE_VP9_SUPPORT_ON.0 as u32) };
    let _ = unsafe { mse_attrs.SetUINT32(&MF_MSE_OPUS_SUPPORT, MF_MSE_OPUS_SUPPORT_ON.0 as u32) };

    let mse = unsafe { factory_ex.CreateMediaSourceExtension(0, &mse_attrs) }
        .map_err(|e| format!("CreateMediaSourceExtension failed: {e}"))?;
    Ok((mse, mse_notify))
}

pub fn is_type_supported_mse(mime_type: &str) -> bool {
    let trimmed = mime_type.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok((mse, _notify)) = create_mse_object(Arc::new(MseBufferState::new())) else {
        return false;
    };
    let bstr = BSTR::from(trimmed);
    unsafe { mse.IsTypeSupported(&bstr) }.as_bool()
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

fn ext_to_mime(ext_hint: &str) -> Option<&'static str> {
    match sanitize_ext(ext_hint).as_str() {
        "mp4" | "m4v" => Some("video/mp4"),
        "m4a" | "aac" => Some("audio/mp4"),
        "webm" => Some("video/webm"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "ogg" | "opus" => Some("audio/ogg"),
        "flac" => Some("audio/flac"),
        _ => None,
    }
}

fn mime_to_ext(mime: &str) -> &'static str {
    let base = mime.split(';').next().unwrap_or("").trim();
    if base.eq_ignore_ascii_case("video/webm") || base.eq_ignore_ascii_case("audio/webm") {
        "webm"
    } else if base.eq_ignore_ascii_case("audio/mpeg") {
        "mp3"
    } else if base.eq_ignore_ascii_case("audio/wav") || base.eq_ignore_ascii_case("audio/x-wav") {
        "wav"
    } else if base.eq_ignore_ascii_case("audio/ogg") {
        "ogg"
    } else if base.eq_ignore_ascii_case("audio/mp4") || base.eq_ignore_ascii_case("audio/aac") {
        "m4a"
    } else {
        "mp4"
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
    mf_engine: Option<MfEngineBackend>,
    mse: Option<MseSession>,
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
        if let Ok(player) = Self::open_mf_engine_url(parent, url, has_video, autoplay) {
            return Ok(player);
        }
        Self::open_mfplay(parent, url, has_video, autoplay)
    }

    fn open_mf_engine_url(
        parent: HWND,
        url: &str,
        has_video: bool,
        autoplay: bool,
    ) -> Result<Self, String> {
        let shared = Arc::new(MediaSharedState::new());
        let (mut mf, video_hwnd) =
            MfEngineBackend::create(parent, Arc::clone(&shared), has_video, autoplay, None)?;
        let bstr = BSTR::from(url);
        if let Err(e) = unsafe { mf.engine.SetSource(&bstr) } {
            mf.shutdown();
            if let Some(vh) = video_hwnd {
                unsafe {
                    let _ = DestroyWindow(vh);
                }
            }
            return Err(format!("IMFMediaEngine::SetSource failed: {e}"));
        }
        let _ = unsafe { mf.engine.Load() };
        Ok(Self {
            player: None,
            callback: None,
            mf_engine: Some(mf),
            mse: None,
            shared,
            parent,
            video_hwnd,
            pip_hwnd: None,
            temp_file: None,
            #[cfg(test)]
            error_reported: false,
        })
    }

    fn open_mfplay(
        parent: HWND,
        url: &str,
        has_video: bool,
        autoplay: bool,
    ) -> Result<Self, String> {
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
            mf_engine: None,
            mse: None,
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
        if bytes.is_empty() {
            return None;
        }
        if let Ok(player) = Self::open_mf_engine_bytes(parent, bytes, ext_hint, is_video, autoplay)
        {
            return Some(player);
        }
        let path = write_temp_media(bytes, ext_hint)?;
        let url = path.to_string_lossy();
        match Self::open_mfplay(parent, &url, is_video, autoplay) {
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

    fn open_mf_engine_bytes(
        parent: HWND,
        bytes: &[u8],
        ext_hint: &str,
        is_video: bool,
        autoplay: bool,
    ) -> Result<Self, String> {
        let shared = Arc::new(MediaSharedState::new());
        let (mut mf, video_hwnd) =
            MfEngineBackend::create(parent, Arc::clone(&shared), is_video, autoplay, None)?;
        let mem = MemByteStream::from_slice(bytes, ext_to_mime(ext_hint));
        let url_hint = mem.url_hint(ext_hint);
        let stream: IMFByteStream = mem.into();
        let bstr = BSTR::from(&url_hint);
        if let Err(e) = unsafe { mf.engine.SetSourceFromByteStream(&stream, &bstr) } {
            mf.shutdown();
            if let Some(vh) = video_hwnd {
                unsafe {
                    let _ = DestroyWindow(vh);
                }
            }
            return Err(format!("IMFMediaEngineEx::SetSourceFromByteStream failed: {e}"));
        }
        let _ = unsafe { mf.engine.Load() };
        Ok(Self {
            player: None,
            callback: None,
            mf_engine: Some(mf),
            mse: None,
            shared,
            parent,
            video_hwnd,
            pip_hwnd: None,
            temp_file: None,
            #[cfg(test)]
            error_reported: false,
        })
    }

    pub fn open_mse_multi(
        parent: HWND,
        has_video: bool,
        autoplay: bool,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, String> {
        let mse_state = Arc::new(MseBufferState::with_wake(wake.clone()));
        let (mse, mse_notify) = create_mse_object(Arc::clone(&mse_state))?;

        let mse_unk: IUnknown = mse
            .cast()
            .map_err(|e| format!("cast IMFMediaSourceExtension to IUnknown failed: {e}"))?;
        let ext_slot = Arc::new(Mutex::new(Some(SendUnknown(mse_unk))));
        let extension: IMFMediaEngineExtension = com_impl::MseMediaEngineExtension {
            mse_slot: Arc::clone(&ext_slot),
        }
        .into();

        let shared = Arc::new(MediaSharedState::with_wake(wake));
        let (mut mf, video_hwnd) = match MfEngineBackend::create(
            parent,
            Arc::clone(&shared),
            has_video,
            autoplay,
            Some(&extension),
        ) {
            Ok(pair) => pair,
            Err(e) => {
                *ext_slot.lock().unwrap_or_else(|p| p.into_inner()) = None;
                return Err(e);
            }
        };

        let url_bstr = BSTR::from(MSE_SOURCE_URL);
        if let Err(e) = unsafe { mf.engine.SetSource(&url_bstr) } {
            *ext_slot.lock().unwrap_or_else(|p| p.into_inner()) = None;
            mf.shutdown();
            if let Some(vh) = video_hwnd {
                unsafe {
                    let _ = DestroyWindow(vh);
                }
            }
            return Err(format!("IMFMediaEngine::SetSource(MSE) failed: {e}"));
        }
        let _ = unsafe { mf.engine.Load() };

        let session = MseSession {
            mse,
            buffers: RefCell::new(HashMap::new()),
            pending_ops: RefCell::new(VecDeque::new()),
            _mse_notify: mse_notify,
            ext_slot,
            state: mse_state,
        };

        Ok(Self {
            player: None,
            callback: None,
            mf_engine: Some(mf),
            mse: Some(session),
            shared,
            parent,
            video_hwnd,
            pip_hwnd: None,
            temp_file: None,
            #[cfg(test)]
            error_reported: false,
        })
    }

    #[allow(dead_code)]
    pub fn open_mse(
        parent: HWND,
        mime_type: &str,
        has_video: bool,
        autoplay: bool,
    ) -> Result<Self, String> {
        let trimmed = mime_type.trim();
        if trimmed.is_empty() {
            return Err("empty MSE MIME type".to_string());
        }
        if !is_type_supported_mse(trimmed) {
            return Err(format!("unsupported MSE MIME type: {trimmed}"));
        }
        let player = Self::open_mse_multi(parent, has_video, autoplay, None)?;
        player.mse_add_source_buffer(1, trimmed)?;
        Ok(player)
    }

    pub fn attach_dcomp_surface(&mut self, surface: &crate::web::gpu::GpuSurface) -> bool {
        let Some(mf) = self.mf_engine.as_ref() else {
            return false;
        };
        let Some(visual) = mf.video_visual.as_ref() else {
            return false;
        };
        mf.try_bind_swapchain_surface();
        surface.attach_child_visual(visual)
    }

    pub fn mse_add_source_buffer(&self, sb_id: u64, mime_type: &str) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.add_source_buffer(sb_id, mime_type)
    }

    pub fn mse_remove_source_buffer(&self, sb_id: u64) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.remove_source_buffer(sb_id)
    }

    pub fn mse_append_buffer(&self, sb_id: u64, bytes: Vec<u8>) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.append_buffer(sb_id, bytes)
    }

    pub fn mse_remove_range(&self, sb_id: u64, start: f64, end: f64) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.remove_range(sb_id, start, end)
    }

    pub fn mse_abort(&self, sb_id: u64) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.abort(sb_id)
    }

    pub fn mse_set_mode(&self, sb_id: u64, mode: MseAppendMode) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.set_mode(sb_id, mode)
    }

    pub fn mse_set_timestamp_offset(&self, sb_id: u64, offset: f64) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.set_timestamp_offset(sb_id, offset)
    }

    pub fn mse_set_append_window(&self, sb_id: u64, start: f64, end: f64) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.set_append_window(sb_id, start, end)
    }

    pub fn mse_set_duration(&self, duration: f64) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.set_duration(duration)
    }

    pub fn mse_end_of_stream(&self, err: MseEndError) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.end_of_stream(err)
    }

    pub fn mse_pump_and_take_events(&self) -> Vec<MseEvent> {
        match self.mse.as_ref() {
            Some(mse) => mse.pump_and_take_events(),
            None => Vec::new(),
        }
    }

    pub fn ready_state(&self) -> u16 {
        if let Some(mf) = self.mf_engine.as_ref() {
            return unsafe { mf.engine.GetReadyState() };
        }
        if self.has_error() {
            0
        } else if self.shared.mediaitem_set.load(Ordering::Acquire) || self.is_playing() {
            4
        } else {
            0
        }
    }

    pub fn network_state(&self) -> u16 {
        if let Some(mf) = self.mf_engine.as_ref() {
            return unsafe { mf.engine.GetNetworkState() };
        }
        if self.player.is_some() { 1 } else { 0 }
    }

    pub fn buffered_ranges(&self) -> Vec<(f64, f64)> {
        if let Some(mf) = self.mf_engine.as_ref() {
            return unsafe { mf.engine.GetBuffered() }
                .ok()
                .map(|r| extract_time_ranges(&r))
                .unwrap_or_default();
        }
        let d = self.duration_secs();
        if d > 0.0 { vec![(0.0, d)] } else { Vec::new() }
    }

    pub fn seekable_ranges(&self) -> Vec<(f64, f64)> {
        if let Some(mf) = self.mf_engine.as_ref() {
            return unsafe { mf.engine.GetSeekable() }
                .ok()
                .map(|r| extract_time_ranges(&r))
                .unwrap_or_default();
        }
        let d = self.duration_secs();
        if d > 0.0 { vec![(0.0, d)] } else { Vec::new() }
    }

    pub fn take_first_frame_ready(&self) -> bool {
        self.shared.first_frame_ready.swap(false, Ordering::AcqRel)
    }

    pub fn take_time_update(&self) -> bool {
        let cur = self.shared.time_update_seq.load(Ordering::Acquire);
        let prev = self.shared.last_time_update_seq.swap(cur, Ordering::AcqRel);
        cur != prev
    }

    #[allow(dead_code)]
    pub fn mse_buffered_end(&self) -> f64 {
        if let Some(mse) = self.mse.as_ref() {
            let end = mse.buffered_end();
            if end > 0.0 {
                return end;
            }
        }
        if let Some(mf) = self.mf_engine.as_ref() {
            if let Ok(range) = unsafe { mf.engine.GetBuffered() } {
                return time_range_end(&range);
            }
        }
        0.0
    }

    #[allow(dead_code)]
    pub fn mse_state(&self) -> Option<&Arc<MseBufferState>> {
        self.mse.as_ref().map(|m| &m.state)
    }

    pub fn play(&self) {
        self.shared.ended.store(false, Ordering::Release);
        if let Some(mf) = self.mf_engine.as_ref() {
            let _ = unsafe { mf.engine.Play() };
            return;
        }
        self.call_simple(SLOT_PLAY);
    }

    pub fn pause(&self) {
        if let Some(mf) = self.mf_engine.as_ref() {
            let _ = unsafe { mf.engine.Pause() };
            return;
        }
        self.call_simple(SLOT_PAUSE);
    }

    pub fn seek(&self, secs: f64) {
        let target = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        if let Some(mf) = self.mf_engine.as_ref() {
            let _ = unsafe { mf.engine.SetCurrentTime(target) };
            return;
        }
        let Some(player) = self.player.as_ref() else {
            return;
        };
        let ticks = (target * 10_000_000.0).round() as i64;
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
        let clamped = vol.clamp(0.0, 1.0);
        if let Some(mf) = self.mf_engine.as_ref() {
            let _ = unsafe { mf.engine.SetVolume(clamped as f64) };
            return;
        }
        self.call_float(SLOT_SET_VOLUME, clamped);
    }

    pub fn set_mute(&self, mute: bool) {
        if let Some(mf) = self.mf_engine.as_ref() {
            let _ = unsafe { mf.engine.SetMuted(mute) };
            return;
        }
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
            if let Some(mf) = self.mf_engine.as_ref() {
                let _ = unsafe { mf.engine.SetDefaultPlaybackRate(rate as f64) };
                let _ = unsafe { mf.engine.SetPlaybackRate(rate as f64) };
                return;
            }
            self.call_float(SLOT_SET_RATE, rate);
        }
    }

    pub fn position_secs(&self) -> f64 {
        if let Some(mf) = self.mf_engine.as_ref() {
            let t = unsafe { mf.engine.GetCurrentTime() };
            return if t.is_finite() && t >= 0.0 { t } else { 0.0 };
        }
        self.get_time_prop(SLOT_GET_POSITION)
    }

    pub fn duration_secs(&self) -> f64 {
        if let Some(mf) = self.mf_engine.as_ref() {
            let d = unsafe { mf.engine.GetDuration() };
            return if d.is_finite() && d >= 0.0 { d } else { 0.0 };
        }
        self.get_time_prop(SLOT_GET_DURATION)
    }

    pub fn native_size(&self) -> (u32, u32) {
        if let Some(mf) = self.mf_engine.as_ref() {
            let mut cx = 0u32;
            let mut cy = 0u32;
            return if unsafe {
                mf.engine
                    .GetNativeVideoSize(Some(&mut cx as *mut u32), Some(&mut cy as *mut u32))
            }
            .is_ok()
            {
                (cx, cy)
            } else {
                (0, 0)
            };
        }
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
        if let Some(mf) = self.mf_engine.as_ref() {
            return !unsafe { mf.engine.IsPaused() }.as_bool()
                && !self.is_ended()
                && !self.has_error();
        }
        self.current_state() == MFP_MEDIAPLAYER_STATE_PLAYING
    }

    pub fn is_paused(&self) -> bool {
        if let Some(mf) = self.mf_engine.as_ref() {
            return unsafe { mf.engine.IsPaused() }.as_bool();
        }
        self.current_state() == MFP_MEDIAPLAYER_STATE_PAUSED
    }

    pub fn is_ended(&self) -> bool {
        if let Some(mf) = self.mf_engine.as_ref() {
            return self.shared.ended.load(Ordering::Acquire)
                || unsafe { mf.engine.IsEnded() }.as_bool();
        }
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

    pub fn video_visual(&self) -> Option<&IDCompositionVisual> {
        self.mf_engine
            .as_ref()
            .and_then(|mf| mf.video_visual.as_ref())
    }

    pub fn set_wake_ui(&self, wake: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.shared.wake_ui.lock().unwrap_or_else(|e| e.into_inner()) = wake;
    }

    pub fn sync_bounds_clipped(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        visible: bool,
        clip: Option<(f32, f32, f32, f32)>,
    ) {
        if self.is_pip() {
            return;
        }
        if let Some(mf) = self.mf_engine.as_ref() {
            mf.sync_bounds(x, y, w, h, visible, clip, self.video_hwnd);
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
        let use_dcomp_pip = self.video_hwnd.is_none()
            && self
                .mf_engine
                .as_ref()
                .is_some_and(|mf| mf.has_video && mf.windowless_swapchain && mf.dcomp.is_some());
        if self.video_hwnd.is_none() && !use_dcomp_pip {
            return false;
        }
        ensure_pip_class();
        let (nw, nh) = self.native_size();
        let (cw, ch) = if nw > 0 && nh > 0 {
            let w = 420i32;
            let h = ((nh as f64 / nw as f64) * w as f64)
                .round()
                .clamp(180.0, 480.0) as i32;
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

        if let Some(vh) = self.video_hwnd {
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
            if let Some(mf) = self.mf_engine.as_ref() {
                let dst = RECT {
                    left: 0,
                    top: 0,
                    right: cw,
                    bottom: ch,
                };
                let _ = unsafe {
                    mf.engine
                        .UpdateVideoStream(None, Some(&dst as *const RECT), None)
                };
            }
            self.pip_hwnd = Some(pip);
            self.update_video();
            return true;
        }

        if let Some(mf) = self.mf_engine.as_mut() {
            if let Some(dcomp) = mf.dcomp.clone() {
                let target = unsafe { dcomp.CreateTargetForHwnd(pip, true) };
                let visual = unsafe { dcomp.CreateVisual() };
                if let (Ok(target), Ok(visual)) = (target, visual) {
                    let dst = RECT {
                        left: 0,
                        top: 0,
                        right: cw,
                        bottom: ch,
                    };
                    let _ = unsafe {
                        mf.engine
                            .UpdateVideoStream(None, Some(&dst as *const RECT), None)
                    };
                    mf.try_bind_swapchain_surface();
                    let surf = mf.video_surface.borrow().clone();
                    if let Some(surf) = surf {
                        let _ = unsafe { visual.SetContent(&surf) };
                    }
                    if let Some(main_vis) = mf.video_visual.as_ref() {
                        let empty = D2D_RECT_F {
                            left: 0.0,
                            top: 0.0,
                            right: 0.0,
                            bottom: 0.0,
                        };
                        let _ = unsafe { main_vis.SetClip2(&empty) };
                    }
                    let _ = unsafe { target.SetRoot(&visual) };
                    let _ = unsafe { dcomp.Commit() };
                    mf.pip_dcomp_target = Some(target);
                    mf.pip_root_visual = Some(visual);

                    let host_data = Box::into_raw(Box::new(PipHostData {
                        video_hwnd: HWND::default(),
                        shared: Arc::clone(&self.shared),
                        player_ptr: AtomicUsize::new(0),
                    }));
                    unsafe {
                        SetWindowLongPtrW(pip, GWLP_USERDATA, host_data as isize);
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
                    return true;
                }
            }
        }

        unsafe {
            let _ = DestroyWindow(pip);
        }
        false
    }

    pub fn exit_pip(&mut self) {
        let Some(pip) = self.pip_hwnd.take() else {
            return;
        };
        if let Some(mf) = self.mf_engine.as_mut() {
            mf.clear_pip_visuals();
        }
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
        if let Some(mf) = self.mf_engine.as_ref() {
            if mf.windowless_swapchain {
                let (x, y, w, h, vis) = mf.bounds_rect.get();
                mf.sync_bounds(x, y, w, h, vis, None, self.video_hwnd);
                return;
            }
        }
        self.update_video();
    }

    pub fn is_pip(&self) -> bool {
        self.pip_hwnd.is_some()
    }

    pub fn shutdown(&mut self) {
        self.exit_pip();
        let mse_session = self.mse.take();
        if let Some(mse) = mse_session.as_ref() {
            mse.clear_extension_ref();
            mse.abort_and_release_buffers();
        }
        if let Some(mut mf) = self.mf_engine.take() {
            mf.shutdown();
        }
        drop(mse_session);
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
        if let Some(mf) = self.mf_engine.as_ref() {
            mf.update_video();
            return;
        }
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
            mf_engine: None,
            mse: None,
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
        assert!(
            MediaPlayer::open_bytes(HWND::default(), b"", sentinel_ext, false, false).is_none()
        );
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
                mf_engine: None,
                mse: None,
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
            mf_engine: None,
            mse: None,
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

    #[test]
    fn phase4b_mf_media_engine_factory_and_mem_bytestream() {
        ensure_mf_startup().expect("MFStartup failed");

        let factory: IMFMediaEngineClassFactory = unsafe {
            CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)
                .expect("CLSID_MFMediaEngineClassFactory instantiation failed")
        };

        let payload: &[u8] = b"0123456789abcdefMADIFY_PHASE4B";
        let mem = MemByteStream::from_slice(payload, Some("video/mp4"));
        assert_eq!(mem.len(), payload.len());
        assert!(!mem.is_empty());
        assert_eq!(mem.content_type(), Some("video/mp4"));
        assert_eq!(mem.url_hint("p4btest"), "memory://media.p4btest");

        let stream: IMFByteStream = mem.into();
        let caps = unsafe { stream.GetCapabilities().expect("GetCapabilities failed") };
        assert_ne!(caps & MFBYTESTREAM_IS_READABLE, 0);
        assert_ne!(caps & MFBYTESTREAM_IS_SEEKABLE, 0);
        assert_eq!(
            unsafe { stream.GetLength().expect("GetLength failed") },
            payload.len() as u64
        );
        assert_eq!(
            unsafe { stream.GetCurrentPosition().expect("GetCurrentPosition failed") },
            0
        );
        assert!(!unsafe { stream.IsEndOfStream().expect("IsEndOfStream failed") }.as_bool());

        let mut buf = [0u8; 10];
        let mut read = 0u32;
        unsafe { stream.Read(&mut buf, &mut read).expect("Read failed") };
        assert_eq!(read, 10);
        assert_eq!(&buf, b"0123456789");
        assert_eq!(
            unsafe { stream.GetCurrentPosition().expect("pos after read") },
            10
        );

        unsafe { stream.SetCurrentPosition(16).expect("SetCurrentPosition failed") };
        assert_eq!(
            unsafe { stream.GetCurrentPosition().expect("pos after set") },
            16
        );
        let mut head = [0u8; 6];
        let mut head_read = 0u32;
        unsafe { stream.Read(&mut head, &mut head_read).expect("second Read failed") };
        assert_eq!(head_read, 6);
        assert_eq!(&head, b"MADIFY");

        let seek_abs = unsafe { stream.Seek(msoBegin, 6, 0).expect("Seek(msoBegin) failed") };
        assert_eq!(seek_abs, 6);
        let seek_rel = unsafe { stream.Seek(msoCurrent, 4, 0).expect("Seek(msoCurrent) failed") };
        assert_eq!(seek_rel, 10);

        unsafe {
            stream
                .SetCurrentPosition(payload.len() as u64)
                .expect("SetCurrentPosition(EOF) failed");
        }
        assert!(unsafe { stream.IsEndOfStream().expect("IsEndOfStream at EOF") }.as_bool());
        assert!(unsafe { stream.SetCurrentPosition(payload.len() as u64 + 1) }.is_err());
        unsafe { stream.SetCurrentPosition(0).expect("rewind failed") };

        let shared = Arc::new(MediaSharedState::new());
        let notify: IMFMediaEngineNotify = com_impl::MediaEngineNotify { state: shared }.into();
        let mut attrs: Option<IMFAttributes> = None;
        unsafe { MFCreateAttributes(&mut attrs, 3).expect("MFCreateAttributes failed") };
        let attrs = attrs.expect("attrs null");
        unsafe {
            attrs
                .SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)
                .expect("SetUnknown callback");
            attrs
                .SetUINT32(
                    &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
                    DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
                )
                .expect("SetUINT32 format");
        }

        let engine = unsafe { factory.CreateInstance(0, &attrs).expect("CreateInstance failed") };
        let engine_ex: IMFMediaEngineEx = engine.cast().expect("cast to IMFMediaEngineEx failed");
        let url_hint = BSTR::from("memory://media.p4btest");
        unsafe {
            engine_ex
                .SetSourceFromByteStream(&stream, &url_hint)
                .expect("SetSourceFromByteStream failed");
            engine_ex.Shutdown().expect("Shutdown failed");
        }

        let pid_prefix = format!("madify_media_{}_", std::process::id());
        let created_temp = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with(&pid_prefix) && name.ends_with(".p4btest")
            });
        assert!(
            !created_temp,
            "MemByteStream path must not create any %TEMP% files"
        );
    }

    #[test]
    fn phase4b_mse_type_support_and_session_lifecycle() {
        assert!(is_type_supported_mse("video/mp4; codecs=\"avc1.42E01E\""));
        assert!(!is_type_supported_mse(""));
        assert!(!is_type_supported_mse(
            "application/x-invalid-media; codecs=\"bogus\""
        ));

        assert!(MediaPlayer::open_mse(
            HWND::default(),
            "application/x-invalid-media; codecs=\"bogus\"",
            false,
            false
        )
        .is_err());

        let mut player = MediaPlayer::open_mse(
            HWND::default(),
            "video/mp4; codecs=\"avc1.42E01E\"",
            true,
            false,
        )
        .expect("MediaPlayer::open_mse failed");
        assert!(player.mse_state().is_some());
        assert_eq!(player.mse_buffered_end(), 0.0);
        player.shutdown();
        drop(player);
    }

    #[test]
    fn phase9_mse_multi_buffer_nonblocking_and_time_ranges() {
        use std::time::{Duration, Instant};

        assert!(is_type_supported_mse("video/mp4; codecs=\"avc1.42E01E\""));
        assert!(is_type_supported_mse("audio/mp4; codecs=\"mp4a.40.2\""));

        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let t0 = Instant::now();
        let mut player = MediaPlayer::open_mse_multi(
            HWND::default(),
            true,
            false,
            Some(Arc::new(move || {
                wakes_cb.fetch_add(1, Ordering::Release);
            })),
        )
        .expect("MediaPlayer::open_mse_multi failed");
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "open_mse_multi must return immediately without blocking"
        );

        assert!(player
            .mse_add_source_buffer(1, "video/mp4; codecs=\"avc1.42E01E\"")
            .is_ok());
        assert!(player
            .mse_add_source_buffer(2, "audio/mp4; codecs=\"mp4a.40.2\"")
            .is_ok());
        assert!(player
            .mse_add_source_buffer(1, "video/mp4; codecs=\"avc1.42E01E\"")
            .is_err());
        assert!(player
            .mse_add_source_buffer(3, "application/x-invalid-media")
            .is_err());

        assert!(player.mse_set_mode(1, MseAppendMode::Segments).is_ok());
        assert!(player.mse_set_mode(2, MseAppendMode::Sequence).is_ok());
        assert!(player.mse_set_timestamp_offset(1, 0.5).is_ok());
        assert!(player.mse_set_timestamp_offset(2, 1.0).is_ok());
        assert!(player.mse_set_timestamp_offset(1, f64::NAN).is_err());
        assert!(player.mse_set_append_window(1, 0.0, 60.0).is_ok());
        assert!(player.mse_set_append_window(1, 10.0, 120.0).is_ok());
        assert!(player.mse_set_append_window(1, 0.0, 5.0).is_ok());
        assert!(player.mse_set_append_window(1, 10.0, 5.0).is_err());
        assert!(player.mse_set_duration(120.0).is_ok());
        assert!(player.mse_set_duration(-1.0).is_err());

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_open = false;
        while Instant::now() < deadline {
            for ev in player.mse_pump_and_take_events() {
                if matches!(ev, MseEvent::SourceOpen) {
                    saw_open = true;
                }
            }
            if saw_open {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_open, "expected MseEvent::SourceOpen");
        assert!(
            wakes.load(Ordering::Acquire) > 0,
            "expected MSE wake callback to fire"
        );

        assert!(player.mse_abort(1).is_ok());
        assert!(player.mse_remove_range(1, 0.0, 1.0).is_ok());
        assert!(player.mse_remove_range(1, 5.0, 2.0).is_err());
        assert!(player.mse_remove_source_buffer(2).is_ok());
        assert!(player.mse_append_buffer(2, vec![1, 2, 3]).is_err());
        assert!(player.mse_end_of_stream(MseEndError::None).is_ok());

        let eos_deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_ended = false;
        while Instant::now() < eos_deadline {
            for ev in player.mse_pump_and_take_events() {
                if matches!(ev, MseEvent::SourceEnded) {
                    saw_ended = true;
                }
            }
            if saw_ended {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_ended, "expected MseEvent::SourceEnded after end_of_stream");

        assert!(player.ready_state() <= 4);
        assert!(player.network_state() <= 3);
        assert!(player.buffered_ranges().is_empty());
        let seekable = player.seekable_ranges();
        assert!(
            seekable.is_empty()
                || seekable
                    .iter()
                    .all(|&(s, e)| s >= 0.0 && e <= 120.1 && s <= e),
            "unexpected seekable ranges after finite duration=120s: {seekable:?}"
        );

        assert!(!player.take_first_frame_ready());
        player
            .shared
            .first_frame_ready
            .store(true, Ordering::Release);
        assert!(player.take_first_frame_ready());
        assert!(!player.take_first_frame_ready());

        assert!(!player.take_time_update());
        player.shared.time_update_seq.fetch_add(1, Ordering::Release);
        assert!(player.take_time_update());
        assert!(!player.take_time_update());

        player.shutdown();
    }

    #[test]
    fn mse_reopen_in_ended_and_clip_rect_and_wake_ui() {
        let state = MseBufferState::new();
        assert!(!state.is_open());
        assert!(!state.is_ended());
        assert!(!state.is_open_or_ended());

        state.notify_open();
        assert!(state.is_open());
        assert!(state.is_open_or_ended());

        state.notify_ended();
        assert!(!state.is_open());
        assert!(state.is_ended());
        assert!(state.is_open_or_ended());

        state.notify_close();
        assert!(!state.is_open_or_ended());

        assert!(mse_op_allows_ended(&PendingMseOp::AppendBuffer { sb_id: 1, bytes: vec![] }));
        assert!(mse_op_allows_ended(&PendingMseOp::RemoveRange { sb_id: 1, start: 0.0, end: 1.0 }));
        assert!(mse_op_allows_ended(&PendingMseOp::SetTimestampOffset { sb_id: 1, offset: 0.5 }));
        assert!(mse_op_allows_ended(&PendingMseOp::SetMode { sb_id: 1, mode: MseAppendMode::Sequence }));
        assert!(mse_op_allows_ended(&PendingMseOp::SetAppendWindow { sb_id: 1, start: 0.0, end: 2.0 }));
        assert!(mse_op_allows_ended(&PendingMseOp::SetDuration { duration: 10.0 }));
        assert!(!mse_op_allows_ended(&PendingMseOp::AddSourceBuffer { sb_id: 1 }));
        assert!(!mse_op_allows_ended(&PendingMseOp::RemoveSourceBuffer { sb_id: 1 }));
        assert!(!mse_op_allows_ended(&PendingMseOp::Abort { sb_id: 1 }));
        assert!(!mse_op_allows_ended(&PendingMseOp::EndOfStream { err: MseEndError::None }));

        let full = compute_video_clip_rect(100, 50, 320, 180, None);
        assert_eq!((full.left, full.top, full.right, full.bottom), (0.0, 0.0, 320.0, 180.0));
        let partial = compute_video_clip_rect(100, 50, 320, 180, Some((120.0, 70.0, 300.0, 200.0)));
        assert_eq!((partial.left, partial.top, partial.right, partial.bottom), (20.0, 20.0, 200.0, 150.0));
        let clamped = compute_video_clip_rect(100, 50, 320, 180, Some((0.0, 0.0, 900.0, 900.0)));
        assert_eq!((clamped.left, clamped.top, clamped.right, clamped.bottom), (0.0, 0.0, 320.0, 180.0));

        let shared = MediaSharedState::new();
        let hits = Arc::new(AtomicU64::new(0));
        let hits_cb = Arc::clone(&hits);
        *shared.wake_ui.lock().unwrap() = Some(Arc::new(move || {
            hits_cb.fetch_add(1, Ordering::Release);
        }));
        shared.invoke_wake_ui();
        assert_eq!(hits.load(Ordering::Acquire), 1);
    }
}
