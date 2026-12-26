use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{fence, AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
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
    IMFMediaTimeRange, IMFSourceBuffer, IMFSourceBufferNotify, IMFSourceBufferNotify_Impl,
    MFCreateAsyncResult, MFCreateAttributes, MFInvokeCallback, MFStartup,
    MFBYTESTREAM_DOES_NOT_USE_NETWORK, MFBYTESTREAM_IS_READABLE, MFBYTESTREAM_IS_SEEKABLE,
    MFBYTESTREAM_SEEK_ORIGIN, MFSTARTUP_LITE, MF_E_SHUTDOWN, MF_E_UNSUPPORTED_BYTESTREAM_TYPE,
    MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_CANPLAY, MF_MEDIA_ENGINE_CANPLAY_NOT_SUPPORTED,
    MF_MEDIA_ENGINE_CANPLAY_PROBABLY, MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT,
    MF_MEDIA_ENGINE_EVENT_CANPLAY, MF_MEDIA_ENGINE_EVENT_ENDED, MF_MEDIA_ENGINE_EVENT_ERROR,
    MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
    MF_MEDIA_ENGINE_EVENT_PAUSE, MF_MEDIA_ENGINE_EVENT_PLAY, MF_MEDIA_ENGINE_EVENT_PLAYING,
    MF_MEDIA_ENGINE_EVENT_SEEKED, MF_MEDIA_ENGINE_EVENT_TIMEUPDATE, MF_MEDIA_ENGINE_EXTENSION,
    MF_MEDIA_ENGINE_PLAYBACK_HWND, MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_MSE_CALLBACK,
    MF_MSE_ERROR_NOERROR, MF_MSE_OPUS_SUPPORT, MF_MSE_OPUS_SUPPORT_ON, MF_MSE_READY_CLOSED,
    MF_MSE_READY_ENDED, MF_MSE_READY_OPEN, MF_MSE_VP9_SUPPORT, MF_MSE_VP9_SUPPORT_ON,
    MF_OBJECT_MEDIASOURCE, MF_OBJECT_TYPE, MF_VERSION,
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
#[allow(dead_code)]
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
}

impl MediaSharedState {
    fn new() -> Self {
        Self {
            state: AtomicU32::new(0),
            ended: AtomicBool::new(false),
            last_error: AtomicI32::new(0),
            pip_closed_by_user: AtomicBool::new(false),
            mediaitem_set: AtomicBool::new(false),
            first_frame_ready: AtomicBool::new(false),
            time_update_seq: AtomicU64::new(0),
        }
    }
}

#[allow(dead_code)]
pub struct MseBufferState {
    ready_state: AtomicU32,
    updating: AtomicBool,
    ended: AtomicBool,
    aborted: AtomicBool,
    last_error: AtomicI32,
    update_count: AtomicU64,
    signal_lock: Mutex<()>,
    signal_cv: Condvar,
}

#[allow(dead_code)]
impl MseBufferState {
    pub fn new() -> Self {
        Self {
            ready_state: AtomicU32::new(MF_MSE_READY_CLOSED.0 as u32),
            updating: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            aborted: AtomicBool::new(false),
            last_error: AtomicI32::new(0),
            update_count: AtomicU64::new(0),
            signal_lock: Mutex::new(()),
            signal_cv: Condvar::new(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.ready_state.load(Ordering::Acquire) == MF_MSE_READY_OPEN.0 as u32
    }

    pub fn is_ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
            || self.ready_state.load(Ordering::Acquire) == MF_MSE_READY_ENDED.0 as u32
    }

    pub fn is_updating(&self) -> bool {
        self.updating.load(Ordering::Acquire)
    }

    pub fn last_error(&self) -> i32 {
        self.last_error.load(Ordering::Acquire)
    }

    pub fn update_count(&self) -> u64 {
        self.update_count.load(Ordering::Acquire)
    }

    fn signal_all(&self) {
        let _guard = self.signal_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.signal_cv.notify_all();
    }

    fn notify_open(&self) {
        self.ready_state
            .store(MF_MSE_READY_OPEN.0 as u32, Ordering::Release);
        self.ended.store(false, Ordering::Release);
        self.signal_all();
    }

    fn notify_ended(&self) {
        self.ready_state
            .store(MF_MSE_READY_ENDED.0 as u32, Ordering::Release);
        self.ended.store(true, Ordering::Release);
        self.signal_all();
    }

    fn notify_close(&self) {
        self.ready_state
            .store(MF_MSE_READY_CLOSED.0 as u32, Ordering::Release);
        self.updating.store(false, Ordering::Release);
        self.signal_all();
    }

    fn notify_update_start(&self) {
        self.updating.store(true, Ordering::Release);
        self.aborted.store(false, Ordering::Release);
    }

    fn notify_update(&self) {
        self.update_count.fetch_add(1, Ordering::Relaxed);
    }

    fn notify_update_end(&self) {
        self.updating.store(false, Ordering::Release);
        self.signal_all();
    }

    fn notify_abort(&self) {
        self.aborted.store(true, Ordering::Release);
        self.updating.store(false, Ordering::Release);
        self.signal_all();
    }

    fn notify_error(&self, hr: i32) {
        let code = if hr != 0 { hr } else { E_FAIL.0 };
        self.last_error.store(code, Ordering::Release);
        self.updating.store(false, Ordering::Release);
        self.signal_all();
    }

    fn wait_for_open(&self, timeout: Duration) -> bool {
        if self.is_open() {
            return true;
        }
        let deadline = Instant::now() + timeout;
        let mut guard = self.signal_lock.lock().unwrap_or_else(|e| e.into_inner());
        while !self.is_open() {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next_guard, res) = self
                .signal_cv
                .wait_timeout(guard, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if res.timed_out() {
                return self.is_open();
            }
        }
        true
    }

    fn wait_not_updating(&self, timeout: Duration) -> bool {
        if !self.is_updating() {
            return true;
        }
        let deadline = Instant::now() + timeout;
        let mut guard = self.signal_lock.lock().unwrap_or_else(|e| e.into_inner());
        while self.is_updating() {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next_guard, res) = self
                .signal_cv
                .wait_timeout(guard, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if res.timed_out() {
                return !self.is_updating();
            }
        }
        true
    }
}

#[allow(dead_code)]
struct SendUnknown(IUnknown);

// IMFMediaSourceExtension is created on an MTA/agile Media Foundation factory and
// its IUnknown AddRef/Release are thread-safe across MF worker callbacks.
unsafe impl Send for SendUnknown {}
unsafe impl Sync for SendUnknown {}

#[allow(dead_code)]
mod com_impl {
    use super::*;

    #[windows_core::implement(IMFMediaEngineNotify)]
    pub(super) struct MediaEngineNotify {
        pub(super) state: Arc<MediaSharedState>,
    }

    impl IMFMediaEngineNotify_Impl for MediaEngineNotify_Impl {
        fn EventNotify(&self, event: u32, param1: usize, param2: u32) -> windows_core::Result<()> {
            match MF_MEDIA_ENGINE_EVENT(event as i32) {
                MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA | MF_MEDIA_ENGINE_EVENT_CANPLAY => {
                    self.state.ended.store(false, Ordering::Release);
                    self.state.mediaitem_set.store(true, Ordering::Release);
                }
                MF_MEDIA_ENGINE_EVENT_PLAY | MF_MEDIA_ENGINE_EVENT_SEEKED => {
                    self.state.ended.store(false, Ordering::Release);
                }
                MF_MEDIA_ENGINE_EVENT_PLAYING => {
                    self.state.ended.store(false, Ordering::Release);
                    self.state
                        .state
                        .store(MFP_MEDIAPLAYER_STATE_PLAYING, Ordering::Release);
                }
                MF_MEDIA_ENGINE_EVENT_PAUSE => {
                    self.state
                        .state
                        .store(MFP_MEDIAPLAYER_STATE_PAUSED, Ordering::Release);
                }
                MF_MEDIA_ENGINE_EVENT_ENDED => {
                    self.state.ended.store(true, Ordering::Release);
                    self.state
                        .state
                        .store(MFP_MEDIAPLAYER_STATE_PAUSED, Ordering::Release);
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
                }
                MF_MEDIA_ENGINE_EVENT_TIMEUPDATE => {
                    self.state.time_update_seq.fetch_add(1, Ordering::Relaxed);
                }
                MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY => {
                    self.state.first_frame_ready.store(true, Ordering::Release);
                }
                _ => {}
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

        pub fn len(&self) -> usize {
            self.data.len()
        }

        pub fn is_empty(&self) -> bool {
            self.data.is_empty()
        }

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
        pub(super) state: Arc<MseBufferState>,
    }

    impl IMFSourceBufferNotify_Impl for SourceBufferNotify_Impl {
        fn OnUpdateStart(&self) {
            self.state.notify_update_start();
        }

        fn OnAbort(&self) {
            self.state.notify_abort();
        }

        fn OnError(&self, hr: HRESULT) {
            self.state.notify_error(hr.0);
        }

        fn OnUpdate(&self) {
            self.state.notify_update();
        }

        fn OnUpdateEnd(&self) {
            self.state.notify_update_end();
        }
    }

    #[windows_core::implement(IMFMediaEngineExtension)]
    pub(super) struct MseMediaEngineExtension {
        pub(super) mse_slot: Arc<Mutex<Option<SendUnknown>>>,
        pub(super) supported_mime: String,
    }

    impl IMFMediaEngineExtension_Impl for MseMediaEngineExtension_Impl {
        fn CanPlayType(
            &self,
            _audioonly: BOOL,
            mimetype: &BSTR,
        ) -> windows_core::Result<MF_MEDIA_ENGINE_CANPLAY> {
            let mime = mimetype.to_string();
            if !mime.is_empty() && mime.eq_ignore_ascii_case(&self.supported_mime) {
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

    fn sync_bounds(&self, x: i32, y: i32, w: i32, h: i32, visible: bool, video_hwnd: Option<HWND>) {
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
                    let clip = D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: w as f32,
                        bottom: h as f32,
                    };
                    let _ = unsafe { visual.SetClip2(&clip) };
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

#[allow(dead_code)]
struct MseSession {
    mse: IMFMediaSourceExtension,
    source_buffer: RefCell<Option<IMFSourceBuffer>>,
    sb_notify: IMFSourceBufferNotify,
    _mse_notify: IMFMediaSourceExtensionNotify,
    ext_slot: Arc<Mutex<Option<SendUnknown>>>,
    mime_type: String,
    state: Arc<MseBufferState>,
}

#[allow(dead_code)]
impl MseSession {
    fn ensure_source_buffer(&self) -> Result<(), String> {
        if self.source_buffer.borrow().is_some() {
            return Ok(());
        }
        let open = self.state.wait_for_open(Duration::from_millis(1000))
            || unsafe { self.mse.GetReadyState() } == MF_MSE_READY_OPEN;
        if !open {
            return Err("MSE source did not reach OPEN ready state".to_string());
        }
        let mime = BSTR::from(self.mime_type.as_str());
        let sb = unsafe { self.mse.AddSourceBuffer(&mime, &self.sb_notify) }
            .map_err(|e| format!("IMFMediaSourceExtension::AddSourceBuffer failed: {e}"))?;
        *self.source_buffer.borrow_mut() = Some(sb);
        Ok(())
    }

    fn append_buffer(&self, bytes: &[u8]) -> Result<(), String> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.ensure_source_buffer()?;
        let sb = self
            .source_buffer
            .borrow()
            .clone()
            .ok_or_else(|| "MSE SourceBuffer unavailable".to_string())?;
        if unsafe { sb.GetUpdating() }.as_bool() {
            let _ = self.state.wait_not_updating(Duration::from_secs(2));
        }
        if unsafe { sb.GetUpdating() }.as_bool() {
            return Err("MSE SourceBuffer is still updating".to_string());
        }
        unsafe { sb.Append(bytes) }
            .map_err(|e| format!("IMFSourceBuffer::Append failed: {e}"))?;
        Ok(())
    }

    fn end_of_stream(&self) -> Result<(), String> {
        let sb = self.source_buffer.borrow().clone();
        if let Some(sb) = sb {
            if unsafe { sb.GetUpdating() }.as_bool() {
                let _ = self.state.wait_not_updating(Duration::from_secs(2));
            }
        }
        if !self.state.is_open() && unsafe { self.mse.GetReadyState() } != MF_MSE_READY_OPEN {
            let _ = self.state.wait_for_open(Duration::from_millis(500));
        }
        unsafe { self.mse.SetEndOfStream(MF_MSE_ERROR_NOERROR) }
            .map_err(|e| format!("IMFMediaSourceExtension::SetEndOfStream failed: {e}"))?;
        self.state.notify_ended();
        Ok(())
    }

    fn buffered_end(&self) -> f64 {
        if let Some(sb) = self.source_buffer.borrow().as_ref() {
            if let Ok(range) = unsafe { sb.GetBuffered() } {
                let end = time_range_end(&range);
                if end > 0.0 {
                    return end;
                }
            }
        }
        0.0
    }

    fn clear_extension_ref(&self) {
        *self.ext_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn abort_and_release_buffer(&self) {
        if let Some(sb) = self.source_buffer.borrow_mut().take() {
            if unsafe { sb.GetUpdating() }.as_bool() {
                let _ = unsafe { sb.Abort() };
            }
        }
    }
}

#[allow(dead_code)]
fn time_range_end(range: &IMFMediaTimeRange) -> f64 {
    let count = unsafe { range.GetLength() };
    if count == 0 {
        return 0.0;
    }
    match unsafe { range.GetEnd(count - 1) } {
        Ok(end) if end.is_finite() && end >= 0.0 => end,
        _ => 0.0,
    }
}

#[allow(dead_code)]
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

#[allow(dead_code)]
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
        let mse_state = Arc::new(MseBufferState::new());
        let (mse, mse_notify) = create_mse_object(Arc::clone(&mse_state))?;
        let mime_bstr = BSTR::from(trimmed);
        if !unsafe { mse.IsTypeSupported(&mime_bstr) }.as_bool() {
            return Err(format!("unsupported MSE MIME type: {trimmed}"));
        }

        let mse_unk: IUnknown = mse
            .cast()
            .map_err(|e| format!("cast IMFMediaSourceExtension to IUnknown failed: {e}"))?;
        let ext_slot = Arc::new(Mutex::new(Some(SendUnknown(mse_unk))));
        let extension: IMFMediaEngineExtension = com_impl::MseMediaEngineExtension {
            mse_slot: Arc::clone(&ext_slot),
            supported_mime: trimmed.to_string(),
        }
        .into();

        let shared = Arc::new(MediaSharedState::new());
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

        let sb_notify: IMFSourceBufferNotify = com_impl::SourceBufferNotify {
            state: Arc::clone(&mse_state),
        }
        .into();

        let initial_sb = if mse_state.wait_for_open(Duration::from_millis(250))
            || unsafe { mse.GetReadyState() } == MF_MSE_READY_OPEN
        {
            unsafe { mse.AddSourceBuffer(&mime_bstr, &sb_notify) }.ok()
        } else {
            None
        };

        let session = MseSession {
            mse,
            source_buffer: RefCell::new(initial_sb),
            sb_notify,
            _mse_notify: mse_notify,
            ext_slot,
            mime_type: trimmed.to_string(),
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

    #[allow(dead_code)]
    pub fn mse_append_buffer(&self, bytes: &[u8]) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.append_buffer(bytes)
    }

    #[allow(dead_code)]
    pub fn mse_end_of_stream(&self) -> Result<(), String> {
        let Some(mse) = self.mse.as_ref() else {
            return Err("MediaPlayer was not opened in MSE mode".to_string());
        };
        mse.end_of_stream()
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

    pub fn sync_bounds(&self, x: i32, y: i32, w: i32, h: i32, visible: bool) {
        if self.is_pip() {
            return;
        }
        if let Some(mf) = self.mf_engine.as_ref() {
            mf.sync_bounds(x, y, w, h, visible, self.video_hwnd);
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
                mf.sync_bounds(x, y, w, h, vis, self.video_hwnd);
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
            mse.abort_and_release_buffer();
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
}
