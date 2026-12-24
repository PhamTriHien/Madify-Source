use core::ffi::c_void;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::IStream;
use windows_core::{
    imp::{define_interface, interface_hierarchy},
    w, BOOL, HRESULT, IUnknown, IUnknown_Vtbl, Interface, Param, PCWSTR, PWSTR, Result,
};

pub const CORE_WEBVIEW_TARGET_PRODUCT_VERSION: PCWSTR = w!("145.0.3800.47");

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct COREWEBVIEW2_COLOR {
    pub A: u8,
    pub R: u8,
    pub G: u8,
    pub B: u8,
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_CHANNEL_SEARCH_KIND(pub i32);
pub const COREWEBVIEW2_CHANNEL_SEARCH_KIND_MOST_STABLE: COREWEBVIEW2_CHANNEL_SEARCH_KIND =
    COREWEBVIEW2_CHANNEL_SEARCH_KIND(0);
pub const COREWEBVIEW2_CHANNEL_SEARCH_KIND_LEAST_STABLE: COREWEBVIEW2_CHANNEL_SEARCH_KIND =
    COREWEBVIEW2_CHANNEL_SEARCH_KIND(1);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_RELEASE_CHANNELS(pub i32);
pub const COREWEBVIEW2_RELEASE_CHANNELS_NONE: COREWEBVIEW2_RELEASE_CHANNELS =
    COREWEBVIEW2_RELEASE_CHANNELS(0);
pub const COREWEBVIEW2_RELEASE_CHANNELS_STABLE: COREWEBVIEW2_RELEASE_CHANNELS =
    COREWEBVIEW2_RELEASE_CHANNELS(1);
pub const COREWEBVIEW2_RELEASE_CHANNELS_BETA: COREWEBVIEW2_RELEASE_CHANNELS =
    COREWEBVIEW2_RELEASE_CHANNELS(2);
pub const COREWEBVIEW2_RELEASE_CHANNELS_DEV: COREWEBVIEW2_RELEASE_CHANNELS =
    COREWEBVIEW2_RELEASE_CHANNELS(4);
pub const COREWEBVIEW2_RELEASE_CHANNELS_CANARY: COREWEBVIEW2_RELEASE_CHANNELS =
    COREWEBVIEW2_RELEASE_CHANNELS(8);

impl core::ops::BitOr for COREWEBVIEW2_RELEASE_CHANNELS {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl core::ops::BitAnd for COREWEBVIEW2_RELEASE_CHANNELS {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_SCROLLBAR_STYLE(pub i32);
pub const COREWEBVIEW2_SCROLLBAR_STYLE_DEFAULT: COREWEBVIEW2_SCROLLBAR_STYLE =
    COREWEBVIEW2_SCROLLBAR_STYLE(0);
pub const COREWEBVIEW2_SCROLLBAR_STYLE_FLUENT_OVERLAY: COREWEBVIEW2_SCROLLBAR_STYLE =
    COREWEBVIEW2_SCROLLBAR_STYLE(1);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_DOWNLOAD_STATE(pub i32);
pub const COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS: COREWEBVIEW2_DOWNLOAD_STATE =
    COREWEBVIEW2_DOWNLOAD_STATE(0);
pub const COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED: COREWEBVIEW2_DOWNLOAD_STATE =
    COREWEBVIEW2_DOWNLOAD_STATE(1);
pub const COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED: COREWEBVIEW2_DOWNLOAD_STATE =
    COREWEBVIEW2_DOWNLOAD_STATE(2);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(pub i32);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NONE: COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON =
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(0);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NO_SPACE:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(3);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_MALICIOUS:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(6);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(8);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_SECURITY_CHECK_FAILED:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(9);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_FAILED:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(12);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_TIMEOUT:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(13);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_DISCONNECTED:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(14);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_SERVER_DOWN:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(15);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FAILED:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(17);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_BAD_CONTENT:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(19);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_UNAUTHORIZED:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(20);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FORBIDDEN:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(22);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_UNEXPECTED_RESPONSE:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(23);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CONTENT_LENGTH_MISMATCH:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(24);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(26);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_SHUTDOWN:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(27);
pub const COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED:
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(28);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_FAVICON_IMAGE_FORMAT(pub i32);
pub const COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG: COREWEBVIEW2_FAVICON_IMAGE_FORMAT =
    COREWEBVIEW2_FAVICON_IMAGE_FORMAT(0);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_KEY_EVENT_KIND(pub i32);
pub const COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN: COREWEBVIEW2_KEY_EVENT_KIND =
    COREWEBVIEW2_KEY_EVENT_KIND(0);
pub const COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN: COREWEBVIEW2_KEY_EVENT_KIND =
    COREWEBVIEW2_KEY_EVENT_KIND(2);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL(pub i32);
pub const COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL: COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL =
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL(0);
pub const COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW: COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL =
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL(1);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_MOVE_FOCUS_REASON(pub i32);
pub const COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC: COREWEBVIEW2_MOVE_FOCUS_REASON =
    COREWEBVIEW2_MOVE_FOCUS_REASON(0);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_PREFERRED_COLOR_SCHEME(pub i32);
pub const COREWEBVIEW2_PREFERRED_COLOR_SCHEME_AUTO: COREWEBVIEW2_PREFERRED_COLOR_SCHEME =
    COREWEBVIEW2_PREFERRED_COLOR_SCHEME(0);
pub const COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT: COREWEBVIEW2_PREFERRED_COLOR_SCHEME =
    COREWEBVIEW2_PREFERRED_COLOR_SCHEME(1);
pub const COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK: COREWEBVIEW2_PREFERRED_COLOR_SCHEME =
    COREWEBVIEW2_PREFERRED_COLOR_SCHEME(2);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_PRINT_DIALOG_KIND(pub i32);
pub const COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER: COREWEBVIEW2_PRINT_DIALOG_KIND =
    COREWEBVIEW2_PRINT_DIALOG_KIND(0);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_PROCESS_FAILED_KIND(pub i32);
pub const COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED:
    COREWEBVIEW2_PROCESS_FAILED_KIND = COREWEBVIEW2_PROCESS_FAILED_KIND(0);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_PROCESS_KIND(pub i32);
pub const COREWEBVIEW2_PROCESS_KIND_BROWSER: COREWEBVIEW2_PROCESS_KIND =
    COREWEBVIEW2_PROCESS_KIND(0);
pub const COREWEBVIEW2_PROCESS_KIND_RENDERER: COREWEBVIEW2_PROCESS_KIND =
    COREWEBVIEW2_PROCESS_KIND(1);
pub const COREWEBVIEW2_PROCESS_KIND_UTILITY: COREWEBVIEW2_PROCESS_KIND =
    COREWEBVIEW2_PROCESS_KIND(2);
pub const COREWEBVIEW2_PROCESS_KIND_GPU: COREWEBVIEW2_PROCESS_KIND = COREWEBVIEW2_PROCESS_KIND(4);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_WEB_ERROR_STATUS(pub i32);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT:
    COREWEBVIEW2_WEB_ERROR_STATUS = COREWEBVIEW2_WEB_ERROR_STATUS(1);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED: COREWEBVIEW2_WEB_ERROR_STATUS =
    COREWEBVIEW2_WEB_ERROR_STATUS(2);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_CLIENT_CERTIFICATE_CONTAINS_ERRORS:
    COREWEBVIEW2_WEB_ERROR_STATUS = COREWEBVIEW2_WEB_ERROR_STATUS(3);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED: COREWEBVIEW2_WEB_ERROR_STATUS =
    COREWEBVIEW2_WEB_ERROR_STATUS(4);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID: COREWEBVIEW2_WEB_ERROR_STATUS =
    COREWEBVIEW2_WEB_ERROR_STATUS(5);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE: COREWEBVIEW2_WEB_ERROR_STATUS =
    COREWEBVIEW2_WEB_ERROR_STATUS(6);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT: COREWEBVIEW2_WEB_ERROR_STATUS =
    COREWEBVIEW2_WEB_ERROR_STATUS(7);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET: COREWEBVIEW2_WEB_ERROR_STATUS =
    COREWEBVIEW2_WEB_ERROR_STATUS(10);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED: COREWEBVIEW2_WEB_ERROR_STATUS =
    COREWEBVIEW2_WEB_ERROR_STATUS(11);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT: COREWEBVIEW2_WEB_ERROR_STATUS =
    COREWEBVIEW2_WEB_ERROR_STATUS(12);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED: COREWEBVIEW2_WEB_ERROR_STATUS =
    COREWEBVIEW2_WEB_ERROR_STATUS(13);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_REDIRECT_FAILED: COREWEBVIEW2_WEB_ERROR_STATUS =
    COREWEBVIEW2_WEB_ERROR_STATUS(15);
pub const COREWEBVIEW2_WEB_ERROR_STATUS_UNEXPECTED_ERROR: COREWEBVIEW2_WEB_ERROR_STATUS =
    COREWEBVIEW2_WEB_ERROR_STATUS(16);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_WEB_RESOURCE_CONTEXT(pub i32);
pub const COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL: COREWEBVIEW2_WEB_RESOURCE_CONTEXT =
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT(0);
pub const COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT: COREWEBVIEW2_WEB_RESOURCE_CONTEXT =
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT(1);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS(pub i32);
pub const COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL:
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS =
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS(-1);

macro_rules! define_marker_iface {
    ($name:ident, $vtbl:ident, $iid:literal) => {
        define_interface!($name, $vtbl, $iid);
        interface_hierarchy!($name, IUnknown);
        impl windows_core::RuntimeName for $name {}
        #[repr(C)]
        pub struct $vtbl {
            pub base__: IUnknown_Vtbl,
        }
    };
}

define_marker_iface!(
    ICoreWebView2WebResourceResponse,
    ICoreWebView2WebResourceResponse_Vtbl,
    0xaafcc94f_fa27_48fd_97df_830ef75aaec9
);
define_marker_iface!(
    ICoreWebView2NavigationStartingEventArgs,
    ICoreWebView2NavigationStartingEventArgs_Vtbl,
    0x5b495469_e119_438a_9b18_7604f25f2e49
);
define_marker_iface!(
    ICoreWebView2DOMContentLoadedEventArgs,
    ICoreWebView2DOMContentLoadedEventArgs_Vtbl,
    0x16b1e21a_c503_44f2_84c9_70aba5031283
);

define_interface!(
    ICoreWebView2Environment,
    ICoreWebView2Environment_Vtbl,
    0xb96d755e_0319_4e92_a296_23436f46a1fc
);
interface_hierarchy!(ICoreWebView2Environment, IUnknown);
#[repr(C)]
pub struct ICoreWebView2Environment_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 1],
    pub CreateWebResourceResponse: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        i32,
        PCWSTR,
        PCWSTR,
        *mut *mut c_void,
    ) -> HRESULT,
}
impl ICoreWebView2Environment {
    pub unsafe fn CreateWebResourceResponse<P0, P2, P3>(
        &self,
        content: P0,
        status_code: i32,
        reason_phrase: P2,
        headers: P3,
    ) -> Result<ICoreWebView2WebResourceResponse>
    where
        P0: Param<IStream>,
        P2: Param<PCWSTR>,
        P3: Param<PCWSTR>,
    {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).CreateWebResourceResponse)(
            Interface::as_raw(self),
            content.param().abi(),
            status_code,
            reason_phrase.param().abi(),
            headers.param().abi(),
            &mut out,
        )
        .and_then(|| windows_core::Type::from_abi(out))
    }
}

define_interface!(
    ICoreWebView2Environment8,
    ICoreWebView2Environment8_Vtbl,
    0xd6eb91dd_c3d2_45e5_bd29_6dc2bc4de9cf
);
interface_hierarchy!(ICoreWebView2Environment8, IUnknown);
#[repr(C)]
pub struct ICoreWebView2Environment8_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 15],
    pub GetProcessInfos: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}
impl ICoreWebView2Environment8 {
    pub unsafe fn GetProcessInfos(&self) -> Result<ICoreWebView2ProcessInfoCollection> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).GetProcessInfos)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
}

define_interface!(
    ICoreWebView2Environment10,
    ICoreWebView2Environment10_Vtbl,
    0xee0eb9df_6f12_46ce_b53f_3f47b9c928e0
);
interface_hierarchy!(ICoreWebView2Environment10, IUnknown);
#[repr(C)]
pub struct ICoreWebView2Environment10_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 17],
    pub CreateCoreWebView2ControllerOptions:
        unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub CreateCoreWebView2ControllerWithOptions:
        unsafe extern "system" fn(*mut c_void, HWND, *mut c_void, *mut c_void) -> HRESULT,
}
impl ICoreWebView2Environment10 {
    pub unsafe fn CreateCoreWebView2ControllerOptions(
        &self,
    ) -> Result<ICoreWebView2ControllerOptions> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).CreateCoreWebView2ControllerOptions)(
            Interface::as_raw(self),
            &mut out,
        )
        .and_then(|| windows_core::Type::from_abi(out))
    }
    pub unsafe fn CreateCoreWebView2ControllerWithOptions<P1, P2>(
        &self,
        parent_window: HWND,
        options: P1,
        handler: P2,
    ) -> Result<()>
    where
        P1: Param<ICoreWebView2ControllerOptions>,
        P2: Param<ICoreWebView2CreateCoreWebView2ControllerCompletedHandler>,
    {
        (Interface::vtable(self).CreateCoreWebView2ControllerWithOptions)(
            Interface::as_raw(self),
            parent_window,
            options.param().abi(),
            handler.param().abi(),
        )
        .ok()
    }
}

define_interface!(
    ICoreWebView2ControllerOptions,
    ICoreWebView2ControllerOptions_Vtbl,
    0x12aae616_8ccb_44ec_bcb3_eb1831881635
);
interface_hierarchy!(ICoreWebView2ControllerOptions, IUnknown);
#[repr(C)]
pub struct ICoreWebView2ControllerOptions_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 3],
    pub SetIsInPrivateModeEnabled: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
}
impl ICoreWebView2ControllerOptions {
    pub unsafe fn SetIsInPrivateModeEnabled(&self, value: bool) -> Result<()> {
        (Interface::vtable(self).SetIsInPrivateModeEnabled)(Interface::as_raw(self), value.into())
            .ok()
    }
}

define_interface!(
    ICoreWebView2Controller,
    ICoreWebView2Controller_Vtbl,
    0x4d00c0d1_9434_4eb6_8078_8697a560334f
);
interface_hierarchy!(ICoreWebView2Controller, IUnknown);
#[repr(C)]
pub struct ICoreWebView2Controller_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 1],
    pub SetIsVisible: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
    pub _pad1: [usize; 1],
    pub SetBounds: unsafe extern "system" fn(*mut c_void, RECT) -> HRESULT,
    pub ZoomFactor: unsafe extern "system" fn(*mut c_void, *mut f64) -> HRESULT,
    pub SetZoomFactor: unsafe extern "system" fn(*mut c_void, f64) -> HRESULT,
    pub _pad2: [usize; 3],
    pub MoveFocus:
        unsafe extern "system" fn(*mut c_void, COREWEBVIEW2_MOVE_FOCUS_REASON) -> HRESULT,
    pub _pad3: [usize; 6],
    pub add_AcceleratorKeyPressed:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad4: [usize; 3],
    pub NotifyParentWindowPositionChanged: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub Close: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub CoreWebView2: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}
impl ICoreWebView2Controller {
    pub unsafe fn SetIsVisible(&self, value: bool) -> Result<()> {
        (Interface::vtable(self).SetIsVisible)(Interface::as_raw(self), value.into()).ok()
    }
    pub unsafe fn SetBounds(&self, bounds: RECT) -> Result<()> {
        (Interface::vtable(self).SetBounds)(Interface::as_raw(self), bounds).ok()
    }
    pub unsafe fn ZoomFactor(&self, out: *mut f64) -> Result<()> {
        (Interface::vtable(self).ZoomFactor)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn SetZoomFactor(&self, value: f64) -> Result<()> {
        (Interface::vtable(self).SetZoomFactor)(Interface::as_raw(self), value).ok()
    }
    pub unsafe fn MoveFocus(&self, reason: COREWEBVIEW2_MOVE_FOCUS_REASON) -> Result<()> {
        (Interface::vtable(self).MoveFocus)(Interface::as_raw(self), reason).ok()
    }
    pub unsafe fn add_AcceleratorKeyPressed<P0>(
        &self,
        handler: P0,
        token: *mut i64,
    ) -> Result<()>
    where
        P0: Param<ICoreWebView2AcceleratorKeyPressedEventHandler>,
    {
        (Interface::vtable(self).add_AcceleratorKeyPressed)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn NotifyParentWindowPositionChanged(&self) -> Result<()> {
        (Interface::vtable(self).NotifyParentWindowPositionChanged)(Interface::as_raw(self)).ok()
    }
    pub unsafe fn Close(&self) -> Result<()> {
        (Interface::vtable(self).Close)(Interface::as_raw(self)).ok()
    }
    pub unsafe fn CoreWebView2(&self) -> Result<ICoreWebView2> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).CoreWebView2)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
}

define_interface!(
    ICoreWebView2Controller2,
    ICoreWebView2Controller2_Vtbl,
    0xc979903e_d4ca_4228_92eb_47ee3fa96eab
);
interface_hierarchy!(ICoreWebView2Controller2, IUnknown);
#[repr(C)]
pub struct ICoreWebView2Controller2_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 24],
    pub SetDefaultBackgroundColor:
        unsafe extern "system" fn(*mut c_void, COREWEBVIEW2_COLOR) -> HRESULT,
}
impl ICoreWebView2Controller2 {
    pub unsafe fn SetDefaultBackgroundColor(&self, value: COREWEBVIEW2_COLOR) -> Result<()> {
        (Interface::vtable(self).SetDefaultBackgroundColor)(Interface::as_raw(self), value).ok()
    }
}

define_interface!(
    ICoreWebView2,
    ICoreWebView2_Vtbl,
    0x76eceacb_0462_4d94_ac83_423a6793775e
);
interface_hierarchy!(ICoreWebView2, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Settings: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub Source: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub Navigate: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    pub _pad0: [usize; 1],
    pub add_NavigationStarting:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad1: [usize; 3],
    pub add_SourceChanged:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad2: [usize; 1],
    pub add_HistoryChanged:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad3: [usize; 1],
    pub add_NavigationCompleted:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad4: [usize; 9],
    pub add_ProcessFailed:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad5: [usize; 1],
    pub AddScriptToExecuteOnDocumentCreated:
        unsafe extern "system" fn(*mut c_void, PCWSTR, *mut c_void) -> HRESULT,
    pub RemoveScriptToExecuteOnDocumentCreated:
        unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    pub ExecuteScript: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut c_void) -> HRESULT,
    pub _pad6: [usize; 1],
    pub Reload: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub PostWebMessageAsJson: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    pub _pad7: [usize; 1],
    pub add_WebMessageReceived:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad8: [usize; 1],
    pub CallDevToolsProtocolMethod:
        unsafe extern "system" fn(*mut c_void, PCWSTR, PCWSTR, *mut c_void) -> HRESULT,
    pub BrowserProcessId: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    pub CanGoBack: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
    pub CanGoForward: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
    pub GoBack: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub GoForward: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub GetDevToolsProtocolEventReceiver:
        unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HRESULT,
    pub Stop: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub add_NewWindowRequested:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad9: [usize; 1],
    pub add_DocumentTitleChanged:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad10: [usize; 1],
    pub DocumentTitle: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub _pad11: [usize; 3],
    pub add_ContainsFullScreenElementChanged:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad12: [usize; 1],
    pub ContainsFullScreenElement: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
    pub add_WebResourceRequested:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad13: [usize; 1],
    pub AddWebResourceRequestedFilter:
        unsafe extern "system" fn(*mut c_void, PCWSTR, COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> HRESULT,
    pub _pad14: [usize; 1],
    pub add_WindowCloseRequested:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
}
impl ICoreWebView2 {
    pub unsafe fn Settings(&self) -> Result<ICoreWebView2Settings> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).Settings)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
    pub unsafe fn Source(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).Source)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn Navigate<P0>(&self, uri: P0) -> Result<()>
    where
        P0: Param<PCWSTR>,
    {
        (Interface::vtable(self).Navigate)(Interface::as_raw(self), uri.param().abi()).ok()
    }
    pub unsafe fn add_NavigationStarting<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2NavigationStartingEventHandler>,
    {
        (Interface::vtable(self).add_NavigationStarting)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn add_SourceChanged<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2SourceChangedEventHandler>,
    {
        (Interface::vtable(self).add_SourceChanged)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn add_HistoryChanged<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2HistoryChangedEventHandler>,
    {
        (Interface::vtable(self).add_HistoryChanged)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn add_NavigationCompleted<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2NavigationCompletedEventHandler>,
    {
        (Interface::vtable(self).add_NavigationCompleted)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn add_ProcessFailed<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2ProcessFailedEventHandler>,
    {
        (Interface::vtable(self).add_ProcessFailed)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn AddScriptToExecuteOnDocumentCreated<P0, P1>(
        &self,
        js: P0,
        handler: P1,
    ) -> Result<()>
    where
        P0: Param<PCWSTR>,
        P1: Param<ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler>,
    {
        (Interface::vtable(self).AddScriptToExecuteOnDocumentCreated)(
            Interface::as_raw(self),
            js.param().abi(),
            handler.param().abi(),
        )
        .ok()
    }
    pub unsafe fn RemoveScriptToExecuteOnDocumentCreated<P0>(&self, id: P0) -> Result<()>
    where
        P0: Param<PCWSTR>,
    {
        (Interface::vtable(self).RemoveScriptToExecuteOnDocumentCreated)(
            Interface::as_raw(self),
            id.param().abi(),
        )
        .ok()
    }
    pub unsafe fn ExecuteScript<P0, P1>(&self, js: P0, handler: P1) -> Result<()>
    where
        P0: Param<PCWSTR>,
        P1: Param<ICoreWebView2ExecuteScriptCompletedHandler>,
    {
        (Interface::vtable(self).ExecuteScript)(
            Interface::as_raw(self),
            js.param().abi(),
            handler.param().abi(),
        )
        .ok()
    }
    pub unsafe fn Reload(&self) -> Result<()> {
        (Interface::vtable(self).Reload)(Interface::as_raw(self)).ok()
    }
    pub unsafe fn PostWebMessageAsJson<P0>(&self, json: P0) -> Result<()>
    where
        P0: Param<PCWSTR>,
    {
        (Interface::vtable(self).PostWebMessageAsJson)(Interface::as_raw(self), json.param().abi())
            .ok()
    }
    pub unsafe fn add_WebMessageReceived<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2WebMessageReceivedEventHandler>,
    {
        (Interface::vtable(self).add_WebMessageReceived)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn CallDevToolsProtocolMethod<P0, P1, P2>(
        &self,
        method_name: P0,
        parameters_as_json: P1,
        handler: P2,
    ) -> Result<()>
    where
        P0: Param<PCWSTR>,
        P1: Param<PCWSTR>,
        P2: Param<ICoreWebView2CallDevToolsProtocolMethodCompletedHandler>,
    {
        (Interface::vtable(self).CallDevToolsProtocolMethod)(
            Interface::as_raw(self),
            method_name.param().abi(),
            parameters_as_json.param().abi(),
            handler.param().abi(),
        )
        .ok()
    }
    pub unsafe fn BrowserProcessId(&self, out: *mut u32) -> Result<()> {
        (Interface::vtable(self).BrowserProcessId)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn CanGoBack(&self, out: *mut BOOL) -> Result<()> {
        (Interface::vtable(self).CanGoBack)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn CanGoForward(&self, out: *mut BOOL) -> Result<()> {
        (Interface::vtable(self).CanGoForward)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn GoBack(&self) -> Result<()> {
        (Interface::vtable(self).GoBack)(Interface::as_raw(self)).ok()
    }
    pub unsafe fn GoForward(&self) -> Result<()> {
        (Interface::vtable(self).GoForward)(Interface::as_raw(self)).ok()
    }
    pub unsafe fn GetDevToolsProtocolEventReceiver<P0>(
        &self,
        event_name: P0,
    ) -> Result<ICoreWebView2DevToolsProtocolEventReceiver>
    where
        P0: Param<PCWSTR>,
    {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).GetDevToolsProtocolEventReceiver)(
            Interface::as_raw(self),
            event_name.param().abi(),
            &mut out,
        )
        .and_then(|| windows_core::Type::from_abi(out))
    }
    pub unsafe fn Stop(&self) -> Result<()> {
        (Interface::vtable(self).Stop)(Interface::as_raw(self)).ok()
    }
    pub unsafe fn add_NewWindowRequested<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2NewWindowRequestedEventHandler>,
    {
        (Interface::vtable(self).add_NewWindowRequested)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn add_DocumentTitleChanged<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2DocumentTitleChangedEventHandler>,
    {
        (Interface::vtable(self).add_DocumentTitleChanged)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn DocumentTitle(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).DocumentTitle)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn add_ContainsFullScreenElementChanged<P0>(
        &self,
        handler: P0,
        token: *mut i64,
    ) -> Result<()>
    where
        P0: Param<ICoreWebView2ContainsFullScreenElementChangedEventHandler>,
    {
        (Interface::vtable(self).add_ContainsFullScreenElementChanged)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn ContainsFullScreenElement(&self, out: *mut BOOL) -> Result<()> {
        (Interface::vtable(self).ContainsFullScreenElement)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn add_WebResourceRequested<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2WebResourceRequestedEventHandler>,
    {
        (Interface::vtable(self).add_WebResourceRequested)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn AddWebResourceRequestedFilter<P0>(
        &self,
        uri: P0,
        ctx: COREWEBVIEW2_WEB_RESOURCE_CONTEXT,
    ) -> Result<()>
    where
        P0: Param<PCWSTR>,
    {
        (Interface::vtable(self).AddWebResourceRequestedFilter)(
            Interface::as_raw(self),
            uri.param().abi(),
            ctx,
        )
        .ok()
    }
    pub unsafe fn add_WindowCloseRequested<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2WindowCloseRequestedEventHandler>,
    {
        (Interface::vtable(self).add_WindowCloseRequested)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
}

define_interface!(
    ICoreWebView2_2,
    ICoreWebView2_2_Vtbl,
    0x9e8f0cf8_e670_4b5e_b2bc_73e061e3184c
);
interface_hierarchy!(ICoreWebView2_2, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_2_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 58],
    pub add_WebResourceResponseReceived:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad1: [usize; 2],
    pub add_DOMContentLoaded:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad2: [usize; 1],
    pub CookieManager: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}
impl ICoreWebView2_2 {
    pub unsafe fn add_WebResourceResponseReceived<P0>(
        &self,
        handler: P0,
        token: *mut i64,
    ) -> Result<()>
    where
        P0: Param<ICoreWebView2WebResourceResponseReceivedEventHandler>,
    {
        (Interface::vtable(self).add_WebResourceResponseReceived)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn add_DOMContentLoaded<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2DOMContentLoadedEventHandler>,
    {
        (Interface::vtable(self).add_DOMContentLoaded)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn CookieManager(&self) -> Result<ICoreWebView2CookieManager> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).CookieManager)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
}

define_interface!(
    ICoreWebView2_3,
    ICoreWebView2_3_Vtbl,
    0xa0d6df20_3b92_416d_aa0c_437a9c727857
);
interface_hierarchy!(ICoreWebView2_3, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_3_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 65],
    pub TrySuspend: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub Resume: unsafe extern "system" fn(*mut c_void) -> HRESULT,
}
impl ICoreWebView2_3 {
    pub unsafe fn TrySuspend<P0>(&self, handler: P0) -> Result<()>
    where
        P0: Param<ICoreWebView2TrySuspendCompletedHandler>,
    {
        (Interface::vtable(self).TrySuspend)(Interface::as_raw(self), handler.param().abi()).ok()
    }
    pub unsafe fn Resume(&self) -> Result<()> {
        (Interface::vtable(self).Resume)(Interface::as_raw(self)).ok()
    }
}

define_interface!(
    ICoreWebView2_4,
    ICoreWebView2_4_Vtbl,
    0x20d02d59_6df2_42dc_bd06_f98a694b1302
);
interface_hierarchy!(ICoreWebView2_4, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_4_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 72],
    pub add_DownloadStarting:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
}
impl ICoreWebView2_4 {
    pub unsafe fn add_DownloadStarting<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2DownloadStartingEventHandler>,
    {
        (Interface::vtable(self).add_DownloadStarting)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
}

define_interface!(
    ICoreWebView2_8,
    ICoreWebView2_8_Vtbl,
    0xe9632730_6e1e_43ab_b7b8_7b2c9e62e094
);
interface_hierarchy!(ICoreWebView2_8, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_8_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 81],
    pub SetIsMuted: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
    pub add_IsDocumentPlayingAudioChanged:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad1: [usize; 1],
    pub IsDocumentPlayingAudio: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
}
impl ICoreWebView2_8 {
    pub unsafe fn SetIsMuted(&self, value: bool) -> Result<()> {
        (Interface::vtable(self).SetIsMuted)(Interface::as_raw(self), value.into()).ok()
    }
    pub unsafe fn add_IsDocumentPlayingAudioChanged<P0>(
        &self,
        handler: P0,
        token: *mut i64,
    ) -> Result<()>
    where
        P0: Param<ICoreWebView2IsDocumentPlayingAudioChangedEventHandler>,
    {
        (Interface::vtable(self).add_IsDocumentPlayingAudioChanged)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn IsDocumentPlayingAudio(&self, out: *mut BOOL) -> Result<()> {
        (Interface::vtable(self).IsDocumentPlayingAudio)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2_9,
    ICoreWebView2_9_Vtbl,
    0x4d7b2eab_9fdc_468d_b998_a9260b5ed651
);
interface_hierarchy!(ICoreWebView2_9, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_9_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 88],
    pub OpenDefaultDownloadDialog: unsafe extern "system" fn(*mut c_void) -> HRESULT,
}
impl ICoreWebView2_9 {
    pub unsafe fn OpenDefaultDownloadDialog(&self) -> Result<()> {
        (Interface::vtable(self).OpenDefaultDownloadDialog)(Interface::as_raw(self)).ok()
    }
}

define_interface!(
    ICoreWebView2_11,
    ICoreWebView2_11_Vtbl,
    0x0be78e56_c193_4051_b943_23b460c08bdb
);
interface_hierarchy!(ICoreWebView2_11, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_11_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 96],
    pub CallDevToolsProtocolMethodForSession:
        unsafe extern "system" fn(*mut c_void, PCWSTR, PCWSTR, PCWSTR, *mut c_void) -> HRESULT,
}
impl ICoreWebView2_11 {
    pub unsafe fn CallDevToolsProtocolMethodForSession<P0, P1, P2, P3>(
        &self,
        session_id: P0,
        method_name: P1,
        parameters_as_json: P2,
        handler: P3,
    ) -> Result<()>
    where
        P0: Param<PCWSTR>,
        P1: Param<PCWSTR>,
        P2: Param<PCWSTR>,
        P3: Param<ICoreWebView2CallDevToolsProtocolMethodCompletedHandler>,
    {
        (Interface::vtable(self).CallDevToolsProtocolMethodForSession)(
            Interface::as_raw(self),
            session_id.param().abi(),
            method_name.param().abi(),
            parameters_as_json.param().abi(),
            handler.param().abi(),
        )
        .ok()
    }
}

define_interface!(
    ICoreWebView2_13,
    ICoreWebView2_13_Vtbl,
    0xf75f09a8_667e_4983_88d6_c8773f315e84
);
interface_hierarchy!(ICoreWebView2_13, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_13_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 102],
    pub Profile: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}
impl ICoreWebView2_13 {
    pub unsafe fn Profile(&self) -> Result<ICoreWebView2Profile> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).Profile)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
}

define_interface!(
    ICoreWebView2_15,
    ICoreWebView2_15_Vtbl,
    0x517b2d1d_7dae_4a66_a4f4_10352ffb9518
);
interface_hierarchy!(ICoreWebView2_15, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_15_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 106],
    pub add_FaviconChanged:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad1: [usize; 2],
    pub GetFavicon: unsafe extern "system" fn(
        *mut c_void,
        COREWEBVIEW2_FAVICON_IMAGE_FORMAT,
        *mut c_void,
    ) -> HRESULT,
}
impl ICoreWebView2_15 {
    pub unsafe fn add_FaviconChanged<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2FaviconChangedEventHandler>,
    {
        (Interface::vtable(self).add_FaviconChanged)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn GetFavicon<P1>(
        &self,
        format: COREWEBVIEW2_FAVICON_IMAGE_FORMAT,
        handler: P1,
    ) -> Result<()>
    where
        P1: Param<ICoreWebView2GetFaviconCompletedHandler>,
    {
        (Interface::vtable(self).GetFavicon)(Interface::as_raw(self), format, handler.param().abi())
            .ok()
    }
}

define_interface!(
    ICoreWebView2_16,
    ICoreWebView2_16_Vtbl,
    0x0eb34dc9_9f91_41e1_8639_95cd5943906b
);
interface_hierarchy!(ICoreWebView2_16, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_16_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 111],
    pub ShowPrintUI:
        unsafe extern "system" fn(*mut c_void, COREWEBVIEW2_PRINT_DIALOG_KIND) -> HRESULT,
}
impl ICoreWebView2_16 {
    pub unsafe fn ShowPrintUI(&self, kind: COREWEBVIEW2_PRINT_DIALOG_KIND) -> Result<()> {
        (Interface::vtable(self).ShowPrintUI)(Interface::as_raw(self), kind).ok()
    }
}

define_interface!(
    ICoreWebView2_19,
    ICoreWebView2_19_Vtbl,
    0x6921f954_79b0_437f_a997_c85811897c68
);
interface_hierarchy!(ICoreWebView2_19, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_19_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 117],
    pub SetMemoryUsageTargetLevel:
        unsafe extern "system" fn(*mut c_void, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL) -> HRESULT,
}
impl ICoreWebView2_19 {
    pub unsafe fn SetMemoryUsageTargetLevel(
        &self,
        level: COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL,
    ) -> Result<()> {
        (Interface::vtable(self).SetMemoryUsageTargetLevel)(Interface::as_raw(self), level).ok()
    }
}

define_interface!(
    ICoreWebView2_22,
    ICoreWebView2_22_Vtbl,
    0xdb75dfc7_a857_4632_a398_6969dde26c0a
);
interface_hierarchy!(ICoreWebView2_22, IUnknown);
#[repr(C)]
pub struct ICoreWebView2_22_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 120],
    pub AddWebResourceRequestedFilterWithRequestSourceKinds: unsafe extern "system" fn(
        *mut c_void,
        PCWSTR,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT,
        COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS,
    ) -> HRESULT,
}
impl ICoreWebView2_22 {
    pub unsafe fn AddWebResourceRequestedFilterWithRequestSourceKinds<P0>(
        &self,
        uri: P0,
        ctx: COREWEBVIEW2_WEB_RESOURCE_CONTEXT,
        kinds: COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS,
    ) -> Result<()>
    where
        P0: Param<PCWSTR>,
    {
        (Interface::vtable(self).AddWebResourceRequestedFilterWithRequestSourceKinds)(
            Interface::as_raw(self),
            uri.param().abi(),
            ctx,
            kinds,
        )
        .ok()
    }
}

define_interface!(
    ICoreWebView2Settings,
    ICoreWebView2Settings_Vtbl,
    0xe562e4f0_d7fa_43ac_8d71_c05150499f00
);
interface_hierarchy!(ICoreWebView2Settings, IUnknown);
#[repr(C)]
pub struct ICoreWebView2Settings_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 17],
    pub SetIsBuiltInErrorPageEnabled: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
}
impl ICoreWebView2Settings {
    pub unsafe fn SetIsBuiltInErrorPageEnabled(&self, value: bool) -> Result<()> {
        (Interface::vtable(self).SetIsBuiltInErrorPageEnabled)(
            Interface::as_raw(self),
            value.into(),
        )
        .ok()
    }
}

define_interface!(
    ICoreWebView2Settings2,
    ICoreWebView2Settings2_Vtbl,
    0xee9a0f68_f46c_4e32_ac23_ef8cac224d2a
);
interface_hierarchy!(ICoreWebView2Settings2, IUnknown, ICoreWebView2Settings);
#[repr(C)]
pub struct ICoreWebView2Settings2_Vtbl {
    pub base__: ICoreWebView2Settings_Vtbl,
    pub UserAgent: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub SetUserAgent: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
}
impl ICoreWebView2Settings2 {
    pub unsafe fn SetIsBuiltInErrorPageEnabled(&self, value: bool) -> Result<()> {
        (Interface::vtable(self).base__.SetIsBuiltInErrorPageEnabled)(
            Interface::as_raw(self),
            value.into(),
        )
        .ok()
    }
    pub unsafe fn UserAgent(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).UserAgent)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn SetUserAgent<P0>(&self, value: P0) -> Result<()>
    where
        P0: Param<PCWSTR>,
    {
        (Interface::vtable(self).SetUserAgent)(Interface::as_raw(self), value.param().abi()).ok()
    }
}

define_interface!(
    ICoreWebView2Settings4,
    ICoreWebView2Settings4_Vtbl,
    0xcb56846c_4168_4d53_b04f_03b6d6796ff2
);
interface_hierarchy!(ICoreWebView2Settings4, IUnknown);
#[repr(C)]
pub struct ICoreWebView2Settings4_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 23],
    pub SetIsPasswordAutosaveEnabled: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
    pub _pad1: [usize; 1],
    pub SetIsGeneralAutofillEnabled: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
}
impl ICoreWebView2Settings4 {
    pub unsafe fn SetIsPasswordAutosaveEnabled(&self, value: bool) -> Result<()> {
        (Interface::vtable(self).SetIsPasswordAutosaveEnabled)(
            Interface::as_raw(self),
            value.into(),
        )
        .ok()
    }
    pub unsafe fn SetIsGeneralAutofillEnabled(&self, value: bool) -> Result<()> {
        (Interface::vtable(self).SetIsGeneralAutofillEnabled)(Interface::as_raw(self), value.into())
            .ok()
    }
}

define_interface!(
    ICoreWebView2Profile,
    ICoreWebView2Profile_Vtbl,
    0x79110ad3_cd5d_4373_8bc3_c60658f17a5f
);
interface_hierarchy!(ICoreWebView2Profile, IUnknown);
#[repr(C)]
pub struct ICoreWebView2Profile_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 6],
    pub SetPreferredColorScheme:
        unsafe extern "system" fn(*mut c_void, COREWEBVIEW2_PREFERRED_COLOR_SCHEME) -> HRESULT,
}
impl ICoreWebView2Profile {
    pub unsafe fn SetPreferredColorScheme(
        &self,
        value: COREWEBVIEW2_PREFERRED_COLOR_SCHEME,
    ) -> Result<()> {
        (Interface::vtable(self).SetPreferredColorScheme)(Interface::as_raw(self), value).ok()
    }
}

define_interface!(
    ICoreWebView2Profile2,
    ICoreWebView2Profile2_Vtbl,
    0xfa740d4b_5eae_4344_a8ad_74be31925397
);
interface_hierarchy!(ICoreWebView2Profile2, IUnknown);
#[repr(C)]
pub struct ICoreWebView2Profile2_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 9],
    pub ClearBrowsingDataAll: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}
impl ICoreWebView2Profile2 {
    pub unsafe fn ClearBrowsingDataAll<P0>(&self, handler: P0) -> Result<()>
    where
        P0: Param<ICoreWebView2ClearBrowsingDataCompletedHandler>,
    {
        (Interface::vtable(self).ClearBrowsingDataAll)(
            Interface::as_raw(self),
            handler.param().abi(),
        )
        .ok()
    }
}

define_interface!(
    ICoreWebView2Profile7,
    ICoreWebView2Profile7_Vtbl,
    0x7b4c7906_a1aa_4cb4_b723_db09f813d541
);
interface_hierarchy!(ICoreWebView2Profile7, IUnknown);
#[repr(C)]
pub struct ICoreWebView2Profile7_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 19],
    pub AddBrowserExtension:
        unsafe extern "system" fn(*mut c_void, PCWSTR, *mut c_void) -> HRESULT,
    pub GetBrowserExtensions: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}
impl ICoreWebView2Profile7 {
    pub unsafe fn AddBrowserExtension<P0, P1>(&self, folder_path: P0, handler: P1) -> Result<()>
    where
        P0: Param<PCWSTR>,
        P1: Param<ICoreWebView2ProfileAddBrowserExtensionCompletedHandler>,
    {
        (Interface::vtable(self).AddBrowserExtension)(
            Interface::as_raw(self),
            folder_path.param().abi(),
            handler.param().abi(),
        )
        .ok()
    }
    pub unsafe fn GetBrowserExtensions<P0>(&self, handler: P0) -> Result<()>
    where
        P0: Param<ICoreWebView2ProfileGetBrowserExtensionsCompletedHandler>,
    {
        (Interface::vtable(self).GetBrowserExtensions)(
            Interface::as_raw(self),
            handler.param().abi(),
        )
        .ok()
    }
}

define_interface!(
    ICoreWebView2CookieManager,
    ICoreWebView2CookieManager_Vtbl,
    0x177cd9e7_b6f5_451a_94a0_5d7a3a4c4141
);
interface_hierarchy!(ICoreWebView2CookieManager, IUnknown);
#[repr(C)]
pub struct ICoreWebView2CookieManager_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 2],
    pub GetCookies: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut c_void) -> HRESULT,
}
impl ICoreWebView2CookieManager {
    pub unsafe fn GetCookies<P0, P1>(&self, uri: P0, handler: P1) -> Result<()>
    where
        P0: Param<PCWSTR>,
        P1: Param<ICoreWebView2GetCookiesCompletedHandler>,
    {
        (Interface::vtable(self).GetCookies)(
            Interface::as_raw(self),
            uri.param().abi(),
            handler.param().abi(),
        )
        .ok()
    }
}

define_interface!(
    ICoreWebView2CookieList,
    ICoreWebView2CookieList_Vtbl,
    0xf7f6f714_5d2a_43c6_9503_346ece02d186
);
interface_hierarchy!(ICoreWebView2CookieList, IUnknown);
#[repr(C)]
pub struct ICoreWebView2CookieList_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    pub GetValueAtIndex: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
}
impl ICoreWebView2CookieList {
    pub unsafe fn Count(&self, out: *mut u32) -> Result<()> {
        (Interface::vtable(self).Count)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn GetValueAtIndex(&self, index: u32) -> Result<ICoreWebView2Cookie> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).GetValueAtIndex)(Interface::as_raw(self), index, &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
}

define_interface!(
    ICoreWebView2Cookie,
    ICoreWebView2Cookie_Vtbl,
    0xad26d6be_1486_43e6_bf87_a2034006ca21
);
interface_hierarchy!(ICoreWebView2Cookie, IUnknown);
#[repr(C)]
pub struct ICoreWebView2Cookie_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Name: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub Value: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
}
impl ICoreWebView2Cookie {
    pub unsafe fn Name(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).Name)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn Value(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).Value)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2BrowserExtensionList,
    ICoreWebView2BrowserExtensionList_Vtbl,
    0x2ef3d2dc_bd5f_4f4d_90af_fd67798f0c2f
);
interface_hierarchy!(ICoreWebView2BrowserExtensionList, IUnknown);
#[repr(C)]
pub struct ICoreWebView2BrowserExtensionList_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    pub GetValueAtIndex: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
}
impl ICoreWebView2BrowserExtensionList {
    pub unsafe fn Count(&self, out: *mut u32) -> Result<()> {
        (Interface::vtable(self).Count)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn GetValueAtIndex(&self, index: u32) -> Result<ICoreWebView2BrowserExtension> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).GetValueAtIndex)(Interface::as_raw(self), index, &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
}

define_interface!(
    ICoreWebView2BrowserExtension,
    ICoreWebView2BrowserExtension_Vtbl,
    0x7ef7ffa0_fac5_462c_b189_3d9edbe575da
);
interface_hierarchy!(ICoreWebView2BrowserExtension, IUnknown);
#[repr(C)]
pub struct ICoreWebView2BrowserExtension_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Id: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub _pad0: [usize; 1],
    pub Remove: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub IsEnabled: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
    pub Enable: unsafe extern "system" fn(*mut c_void, BOOL, *mut c_void) -> HRESULT,
}
impl ICoreWebView2BrowserExtension {
    pub unsafe fn Id(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).Id)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn Remove<P0>(&self, handler: P0) -> Result<()>
    where
        P0: Param<ICoreWebView2BrowserExtensionRemoveCompletedHandler>,
    {
        (Interface::vtable(self).Remove)(Interface::as_raw(self), handler.param().abi()).ok()
    }
    pub unsafe fn IsEnabled(&self, out: *mut BOOL) -> Result<()> {
        (Interface::vtable(self).IsEnabled)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn Enable<P1>(&self, is_enabled: bool, handler: P1) -> Result<()>
    where
        P1: Param<ICoreWebView2BrowserExtensionEnableCompletedHandler>,
    {
        (Interface::vtable(self).Enable)(
            Interface::as_raw(self),
            is_enabled.into(),
            handler.param().abi(),
        )
        .ok()
    }
}

define_interface!(
    ICoreWebView2ProcessInfoCollection,
    ICoreWebView2ProcessInfoCollection_Vtbl,
    0x402b99cd_a0cc_4fa5_b7a5_51d86a1d2339
);
interface_hierarchy!(ICoreWebView2ProcessInfoCollection, IUnknown);
#[repr(C)]
pub struct ICoreWebView2ProcessInfoCollection_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    pub GetValueAtIndex: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
}
impl ICoreWebView2ProcessInfoCollection {
    pub unsafe fn Count(&self, out: *mut u32) -> Result<()> {
        (Interface::vtable(self).Count)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn GetValueAtIndex(&self, index: u32) -> Result<ICoreWebView2ProcessInfo> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).GetValueAtIndex)(Interface::as_raw(self), index, &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
}

define_interface!(
    ICoreWebView2ProcessInfo,
    ICoreWebView2ProcessInfo_Vtbl,
    0x84fa7612_3f3d_4fbf_889d_fad000492d72
);
interface_hierarchy!(ICoreWebView2ProcessInfo, IUnknown);
#[repr(C)]
pub struct ICoreWebView2ProcessInfo_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub ProcessId: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    pub Kind: unsafe extern "system" fn(*mut c_void, *mut COREWEBVIEW2_PROCESS_KIND) -> HRESULT,
}
impl ICoreWebView2ProcessInfo {
    pub unsafe fn ProcessId(&self, out: *mut i32) -> Result<()> {
        (Interface::vtable(self).ProcessId)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn Kind(&self, out: *mut COREWEBVIEW2_PROCESS_KIND) -> Result<()> {
        (Interface::vtable(self).Kind)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2DevToolsProtocolEventReceiver,
    ICoreWebView2DevToolsProtocolEventReceiver_Vtbl,
    0xb32ca51a_8371_45e9_9317_af021d080367
);
interface_hierarchy!(ICoreWebView2DevToolsProtocolEventReceiver, IUnknown);
#[repr(C)]
pub struct ICoreWebView2DevToolsProtocolEventReceiver_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub add_DevToolsProtocolEventReceived:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
}
impl ICoreWebView2DevToolsProtocolEventReceiver {
    pub unsafe fn add_DevToolsProtocolEventReceived<P0>(
        &self,
        handler: P0,
        token: *mut i64,
    ) -> Result<()>
    where
        P0: Param<ICoreWebView2DevToolsProtocolEventReceivedEventHandler>,
    {
        (Interface::vtable(self).add_DevToolsProtocolEventReceived)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
}

define_interface!(
    ICoreWebView2DevToolsProtocolEventReceivedEventArgs,
    ICoreWebView2DevToolsProtocolEventReceivedEventArgs_Vtbl,
    0x653c2959_bb3a_4377_8632_b58ada4e66c4
);
interface_hierarchy!(ICoreWebView2DevToolsProtocolEventReceivedEventArgs, IUnknown);
#[repr(C)]
pub struct ICoreWebView2DevToolsProtocolEventReceivedEventArgs_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub ParameterObjectAsJson: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
}
impl ICoreWebView2DevToolsProtocolEventReceivedEventArgs {
    pub unsafe fn ParameterObjectAsJson(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).ParameterObjectAsJson)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2DevToolsProtocolEventReceivedEventArgs2,
    ICoreWebView2DevToolsProtocolEventReceivedEventArgs2_Vtbl,
    0x2dc4959d_1494_4393_95ba_bea4cb9ebd1b
);
interface_hierarchy!(ICoreWebView2DevToolsProtocolEventReceivedEventArgs2, IUnknown);
#[repr(C)]
pub struct ICoreWebView2DevToolsProtocolEventReceivedEventArgs2_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 1],
    pub SessionId: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
}
impl ICoreWebView2DevToolsProtocolEventReceivedEventArgs2 {
    pub unsafe fn SessionId(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).SessionId)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2DownloadOperation,
    ICoreWebView2DownloadOperation_Vtbl,
    0x3d6b6cf2_afe1_44c7_a995_c65117714336
);
interface_hierarchy!(ICoreWebView2DownloadOperation, IUnknown);
#[repr(C)]
pub struct ICoreWebView2DownloadOperation_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 4],
    pub add_StateChanged: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    pub _pad1: [usize; 1],
    pub Uri: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub _pad2: [usize; 2],
    pub TotalBytesToReceive: unsafe extern "system" fn(*mut c_void, *mut i64) -> HRESULT,
    pub BytesReceived: unsafe extern "system" fn(*mut c_void, *mut i64) -> HRESULT,
    pub _pad3: [usize; 1],
    pub ResultFilePath: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub State: unsafe extern "system" fn(*mut c_void, *mut COREWEBVIEW2_DOWNLOAD_STATE) -> HRESULT,
    pub InterruptReason:
        unsafe extern "system" fn(*mut c_void, *mut COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON) -> HRESULT,
    pub Cancel: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub Pause: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub Resume: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub CanResume: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
}
impl ICoreWebView2DownloadOperation {
    pub unsafe fn add_StateChanged<P0>(&self, handler: P0, token: *mut i64) -> Result<()>
    where
        P0: Param<ICoreWebView2StateChangedEventHandler>,
    {
        (Interface::vtable(self).add_StateChanged)(
            Interface::as_raw(self),
            handler.param().abi(),
            token,
        )
        .ok()
    }
    pub unsafe fn Uri(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).Uri)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn TotalBytesToReceive(&self, out: *mut i64) -> Result<()> {
        (Interface::vtable(self).TotalBytesToReceive)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn BytesReceived(&self, out: *mut i64) -> Result<()> {
        (Interface::vtable(self).BytesReceived)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn ResultFilePath(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).ResultFilePath)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn State(&self, out: *mut COREWEBVIEW2_DOWNLOAD_STATE) -> Result<()> {
        (Interface::vtable(self).State)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn InterruptReason(
        &self,
        out: *mut COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON,
    ) -> Result<()> {
        (Interface::vtable(self).InterruptReason)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn Cancel(&self) -> Result<()> {
        (Interface::vtable(self).Cancel)(Interface::as_raw(self)).ok()
    }
    pub unsafe fn Pause(&self) -> Result<()> {
        (Interface::vtable(self).Pause)(Interface::as_raw(self)).ok()
    }
    pub unsafe fn Resume(&self) -> Result<()> {
        (Interface::vtable(self).Resume)(Interface::as_raw(self)).ok()
    }
    pub unsafe fn CanResume(&self, out: *mut BOOL) -> Result<()> {
        (Interface::vtable(self).CanResume)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2DownloadStartingEventArgs,
    ICoreWebView2DownloadStartingEventArgs_Vtbl,
    0xe99bbe21_43e9_4544_a732_282764eafa60
);
interface_hierarchy!(ICoreWebView2DownloadStartingEventArgs, IUnknown);
#[repr(C)]
pub struct ICoreWebView2DownloadStartingEventArgs_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub DownloadOperation: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub _pad0: [usize; 1],
    pub SetCancel: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
    pub ResultFilePath: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub _pad1: [usize; 2],
    pub SetHandled: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
}
impl ICoreWebView2DownloadStartingEventArgs {
    pub unsafe fn DownloadOperation(&self) -> Result<ICoreWebView2DownloadOperation> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).DownloadOperation)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
    pub unsafe fn SetCancel(&self, value: bool) -> Result<()> {
        (Interface::vtable(self).SetCancel)(Interface::as_raw(self), value.into()).ok()
    }
    pub unsafe fn ResultFilePath(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).ResultFilePath)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn SetHandled(&self, value: bool) -> Result<()> {
        (Interface::vtable(self).SetHandled)(Interface::as_raw(self), value.into()).ok()
    }
}

define_interface!(
    ICoreWebView2WebResourceRequest,
    ICoreWebView2WebResourceRequest_Vtbl,
    0x97055cd4_512c_4264_8b5f_e3f446cea6a5
);
interface_hierarchy!(ICoreWebView2WebResourceRequest, IUnknown);
#[repr(C)]
pub struct ICoreWebView2WebResourceRequest_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Uri: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub _pad0: [usize; 5],
    pub Headers: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}
impl ICoreWebView2WebResourceRequest {
    pub unsafe fn Uri(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).Uri)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn Headers(&self) -> Result<ICoreWebView2HttpRequestHeaders> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).Headers)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
}

define_interface!(
    ICoreWebView2WebResourceResponseView,
    ICoreWebView2WebResourceResponseView_Vtbl,
    0x79701053_7759_4162_8f7d_f1b3f084928d
);
interface_hierarchy!(ICoreWebView2WebResourceResponseView, IUnknown);
#[repr(C)]
pub struct ICoreWebView2WebResourceResponseView_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Headers: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub StatusCode: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
}
impl ICoreWebView2WebResourceResponseView {
    pub unsafe fn Headers(&self) -> Result<ICoreWebView2HttpResponseHeaders> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).Headers)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
    pub unsafe fn StatusCode(&self, out: *mut i32) -> Result<()> {
        (Interface::vtable(self).StatusCode)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2HttpRequestHeaders,
    ICoreWebView2HttpRequestHeaders_Vtbl,
    0xe86cac0e_5523_465c_b536_8fb9fc8c8c60
);
interface_hierarchy!(ICoreWebView2HttpRequestHeaders, IUnknown);
#[repr(C)]
pub struct ICoreWebView2HttpRequestHeaders_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub GetHeader: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut PWSTR) -> HRESULT,
}
impl ICoreWebView2HttpRequestHeaders {
    pub unsafe fn GetHeader<P0>(&self, name: P0, out: *mut PWSTR) -> Result<()>
    where
        P0: Param<PCWSTR>,
    {
        (Interface::vtable(self).GetHeader)(Interface::as_raw(self), name.param().abi(), out).ok()
    }
}

define_interface!(
    ICoreWebView2HttpResponseHeaders,
    ICoreWebView2HttpResponseHeaders_Vtbl,
    0x03c5ff5a_9b45_4a88_881c_89a9f328619c
);
interface_hierarchy!(ICoreWebView2HttpResponseHeaders, IUnknown);
#[repr(C)]
pub struct ICoreWebView2HttpResponseHeaders_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 2],
    pub GetHeader: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut PWSTR) -> HRESULT,
}
impl ICoreWebView2HttpResponseHeaders {
    pub unsafe fn GetHeader<P0>(&self, name: P0, out: *mut PWSTR) -> Result<()>
    where
        P0: Param<PCWSTR>,
    {
        (Interface::vtable(self).GetHeader)(Interface::as_raw(self), name.param().abi(), out).ok()
    }
}

define_interface!(
    ICoreWebView2WebResourceRequestedEventArgs,
    ICoreWebView2WebResourceRequestedEventArgs_Vtbl,
    0x453e667f_12c7_49d4_be6d_ddbe7956f57a
);
interface_hierarchy!(ICoreWebView2WebResourceRequestedEventArgs, IUnknown);
#[repr(C)]
pub struct ICoreWebView2WebResourceRequestedEventArgs_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Request: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub _pad0: [usize; 1],
    pub SetResponse: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub _pad1: [usize; 1],
    pub ResourceContext:
        unsafe extern "system" fn(*mut c_void, *mut COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> HRESULT,
}
impl ICoreWebView2WebResourceRequestedEventArgs {
    pub unsafe fn Request(&self) -> Result<ICoreWebView2WebResourceRequest> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).Request)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
    pub unsafe fn SetResponse<P0>(&self, response: P0) -> Result<()>
    where
        P0: Param<ICoreWebView2WebResourceResponse>,
    {
        (Interface::vtable(self).SetResponse)(Interface::as_raw(self), response.param().abi()).ok()
    }
    pub unsafe fn ResourceContext(&self, out: *mut COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> Result<()> {
        (Interface::vtable(self).ResourceContext)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2WebResourceResponseReceivedEventArgs,
    ICoreWebView2WebResourceResponseReceivedEventArgs_Vtbl,
    0xd1db483d_6796_4b8b_80fc_13712bb716f4
);
interface_hierarchy!(ICoreWebView2WebResourceResponseReceivedEventArgs, IUnknown);
#[repr(C)]
pub struct ICoreWebView2WebResourceResponseReceivedEventArgs_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Request: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub Response: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}
impl ICoreWebView2WebResourceResponseReceivedEventArgs {
    pub unsafe fn Request(&self) -> Result<ICoreWebView2WebResourceRequest> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).Request)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
    pub unsafe fn Response(&self) -> Result<ICoreWebView2WebResourceResponseView> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).Response)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
}

define_interface!(
    ICoreWebView2WebMessageReceivedEventArgs,
    ICoreWebView2WebMessageReceivedEventArgs_Vtbl,
    0x0f99a40c_e962_4207_9e92_e3d542eff849
);
interface_hierarchy!(ICoreWebView2WebMessageReceivedEventArgs, IUnknown);
#[repr(C)]
pub struct ICoreWebView2WebMessageReceivedEventArgs_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 1],
    pub WebMessageAsJson: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
}
impl ICoreWebView2WebMessageReceivedEventArgs {
    pub unsafe fn WebMessageAsJson(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).WebMessageAsJson)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2AcceleratorKeyPressedEventArgs,
    ICoreWebView2AcceleratorKeyPressedEventArgs_Vtbl,
    0x9f760f8a_fb79_42be_9990_7b56900fa9c7
);
interface_hierarchy!(ICoreWebView2AcceleratorKeyPressedEventArgs, IUnknown);
#[repr(C)]
pub struct ICoreWebView2AcceleratorKeyPressedEventArgs_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub KeyEventKind:
        unsafe extern "system" fn(*mut c_void, *mut COREWEBVIEW2_KEY_EVENT_KIND) -> HRESULT,
    pub VirtualKey: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    pub _pad0: [usize; 3],
    pub SetHandled: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
}
impl ICoreWebView2AcceleratorKeyPressedEventArgs {
    pub unsafe fn KeyEventKind(&self, out: *mut COREWEBVIEW2_KEY_EVENT_KIND) -> Result<()> {
        (Interface::vtable(self).KeyEventKind)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn VirtualKey(&self, out: *mut u32) -> Result<()> {
        (Interface::vtable(self).VirtualKey)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn SetHandled(&self, value: bool) -> Result<()> {
        (Interface::vtable(self).SetHandled)(Interface::as_raw(self), value.into()).ok()
    }
}

define_interface!(
    ICoreWebView2SourceChangedEventArgs,
    ICoreWebView2SourceChangedEventArgs_Vtbl,
    0x31e0e545_1dba_4266_8914_f63848a1f7d7
);
interface_hierarchy!(ICoreWebView2SourceChangedEventArgs, IUnknown);
#[repr(C)]
pub struct ICoreWebView2SourceChangedEventArgs_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub IsNewDocument: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
}
impl ICoreWebView2SourceChangedEventArgs {
    pub unsafe fn IsNewDocument(&self, out: *mut BOOL) -> Result<()> {
        (Interface::vtable(self).IsNewDocument)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2NavigationCompletedEventArgs,
    ICoreWebView2NavigationCompletedEventArgs_Vtbl,
    0x30d68b7d_20d9_4752_a9ca_ec8448fbb5c1
);
interface_hierarchy!(ICoreWebView2NavigationCompletedEventArgs, IUnknown);
#[repr(C)]
pub struct ICoreWebView2NavigationCompletedEventArgs_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub IsSuccess: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
    pub WebErrorStatus:
        unsafe extern "system" fn(*mut c_void, *mut COREWEBVIEW2_WEB_ERROR_STATUS) -> HRESULT,
}
impl ICoreWebView2NavigationCompletedEventArgs {
    pub unsafe fn IsSuccess(&self, out: *mut BOOL) -> Result<()> {
        (Interface::vtable(self).IsSuccess)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn WebErrorStatus(&self, out: *mut COREWEBVIEW2_WEB_ERROR_STATUS) -> Result<()> {
        (Interface::vtable(self).WebErrorStatus)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2NewWindowRequestedEventArgs,
    ICoreWebView2NewWindowRequestedEventArgs_Vtbl,
    0x34acb11c_fc37_4418_9132_f9c21d1eafb9
);
interface_hierarchy!(ICoreWebView2NewWindowRequestedEventArgs, IUnknown);
#[repr(C)]
pub struct ICoreWebView2NewWindowRequestedEventArgs_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Uri: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub _pad0: [usize; 2],
    pub SetHandled: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
    pub _pad1: [usize; 1],
    pub IsUserInitiated: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
    pub _pad2: [usize; 1],
    pub WindowFeatures: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}
impl ICoreWebView2NewWindowRequestedEventArgs {
    pub unsafe fn Uri(&self, out: *mut PWSTR) -> Result<()> {
        (Interface::vtable(self).Uri)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn SetHandled(&self, value: bool) -> Result<()> {
        (Interface::vtable(self).SetHandled)(Interface::as_raw(self), value.into()).ok()
    }
    pub unsafe fn IsUserInitiated(&self, out: *mut BOOL) -> Result<()> {
        (Interface::vtable(self).IsUserInitiated)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn WindowFeatures(&self) -> Result<ICoreWebView2WindowFeatures> {
        let mut out = core::ptr::null_mut();
        (Interface::vtable(self).WindowFeatures)(Interface::as_raw(self), &mut out)
            .and_then(|| windows_core::Type::from_abi(out))
    }
}

define_interface!(
    ICoreWebView2WindowFeatures,
    ICoreWebView2WindowFeatures_Vtbl,
    0x5eaf559f_b46e_4397_8860_e422f287ff1e
);
interface_hierarchy!(ICoreWebView2WindowFeatures, IUnknown);
#[repr(C)]
pub struct ICoreWebView2WindowFeatures_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub _pad0: [usize; 1],
    pub HasSize: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
}
impl ICoreWebView2WindowFeatures {
    pub unsafe fn HasSize(&self, out: *mut BOOL) -> Result<()> {
        (Interface::vtable(self).HasSize)(Interface::as_raw(self), out).ok()
    }
}

define_interface!(
    ICoreWebView2ProcessFailedEventArgs,
    ICoreWebView2ProcessFailedEventArgs_Vtbl,
    0x8155a9a4_1474_4a86_8cae_151b0fa6b8ca
);
interface_hierarchy!(ICoreWebView2ProcessFailedEventArgs, IUnknown);
#[repr(C)]
pub struct ICoreWebView2ProcessFailedEventArgs_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub ProcessFailedKind:
        unsafe extern "system" fn(*mut c_void, *mut COREWEBVIEW2_PROCESS_FAILED_KIND) -> HRESULT,
}
impl ICoreWebView2ProcessFailedEventArgs {
    pub unsafe fn ProcessFailedKind(&self, out: *mut COREWEBVIEW2_PROCESS_FAILED_KIND) -> Result<()> {
        (Interface::vtable(self).ProcessFailedKind)(Interface::as_raw(self), out).ok()
    }
}

// --- Incoming EnvironmentOptions interfaces ---

define_interface!(
    ICoreWebView2EnvironmentOptions,
    ICoreWebView2EnvironmentOptions_Vtbl,
    0x2fde08a8_1e9a_4766_8c05_95a9ceb9d1c5
);
interface_hierarchy!(ICoreWebView2EnvironmentOptions, IUnknown);
impl windows_core::RuntimeName for ICoreWebView2EnvironmentOptions {}
#[repr(C)]
pub struct ICoreWebView2EnvironmentOptions_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub AdditionalBrowserArguments: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub SetAdditionalBrowserArguments: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    pub Language: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub SetLanguage: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    pub TargetCompatibleBrowserVersion:
        unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub SetTargetCompatibleBrowserVersion:
        unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    pub AllowSingleSignOnUsingOSPrimaryAccount:
        unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
    pub SetAllowSingleSignOnUsingOSPrimaryAccount:
        unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
}
pub trait ICoreWebView2EnvironmentOptions_Impl: windows_core::IUnknownImpl {
    fn AdditionalBrowserArguments(&self, result: *mut PWSTR) -> Result<()>;
    fn SetAdditionalBrowserArguments(&self, value: &PCWSTR) -> Result<()>;
    fn Language(&self, result: *mut PWSTR) -> Result<()>;
    fn SetLanguage(&self, value: &PCWSTR) -> Result<()>;
    fn TargetCompatibleBrowserVersion(&self, result: *mut PWSTR) -> Result<()>;
    fn SetTargetCompatibleBrowserVersion(&self, value: &PCWSTR) -> Result<()>;
    fn AllowSingleSignOnUsingOSPrimaryAccount(&self, result: *mut BOOL) -> Result<()>;
    fn SetAllowSingleSignOnUsingOSPrimaryAccount(&self, value: BOOL) -> Result<()>;
}
impl ICoreWebView2EnvironmentOptions_Vtbl {
    pub const fn new<Identity: ICoreWebView2EnvironmentOptions_Impl, const OFFSET: isize>() -> Self
    {
        unsafe extern "system" fn AdditionalBrowserArguments<
            Identity: ICoreWebView2EnvironmentOptions_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            result: *mut PWSTR,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::AdditionalBrowserArguments(this, result).into()
        }
        unsafe extern "system" fn SetAdditionalBrowserArguments<
            Identity: ICoreWebView2EnvironmentOptions_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            value: PCWSTR,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::SetAdditionalBrowserArguments(this, &value).into()
        }
        unsafe extern "system" fn Language<
            Identity: ICoreWebView2EnvironmentOptions_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            result: *mut PWSTR,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::Language(this, result).into()
        }
        unsafe extern "system" fn SetLanguage<
            Identity: ICoreWebView2EnvironmentOptions_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            value: PCWSTR,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::SetLanguage(this, &value).into()
        }
        unsafe extern "system" fn TargetCompatibleBrowserVersion<
            Identity: ICoreWebView2EnvironmentOptions_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            result: *mut PWSTR,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::TargetCompatibleBrowserVersion(this, result).into()
        }
        unsafe extern "system" fn SetTargetCompatibleBrowserVersion<
            Identity: ICoreWebView2EnvironmentOptions_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            value: PCWSTR,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::SetTargetCompatibleBrowserVersion(this, &value).into()
        }
        unsafe extern "system" fn AllowSingleSignOnUsingOSPrimaryAccount<
            Identity: ICoreWebView2EnvironmentOptions_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            result: *mut BOOL,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::AllowSingleSignOnUsingOSPrimaryAccount(this, result).into()
        }
        unsafe extern "system" fn SetAllowSingleSignOnUsingOSPrimaryAccount<
            Identity: ICoreWebView2EnvironmentOptions_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            value: BOOL,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::SetAllowSingleSignOnUsingOSPrimaryAccount(this, value).into()
        }
        Self {
            base__: IUnknown_Vtbl::new::<Identity, OFFSET>(),
            AdditionalBrowserArguments: AdditionalBrowserArguments::<Identity, OFFSET>,
            SetAdditionalBrowserArguments: SetAdditionalBrowserArguments::<Identity, OFFSET>,
            Language: Language::<Identity, OFFSET>,
            SetLanguage: SetLanguage::<Identity, OFFSET>,
            TargetCompatibleBrowserVersion: TargetCompatibleBrowserVersion::<Identity, OFFSET>,
            SetTargetCompatibleBrowserVersion: SetTargetCompatibleBrowserVersion::<Identity, OFFSET>,
            AllowSingleSignOnUsingOSPrimaryAccount: AllowSingleSignOnUsingOSPrimaryAccount::<
                Identity,
                OFFSET,
            >,
            SetAllowSingleSignOnUsingOSPrimaryAccount: SetAllowSingleSignOnUsingOSPrimaryAccount::<
                Identity,
                OFFSET,
            >,
        }
    }
    pub fn matches(iid: &windows_core::GUID) -> bool {
        iid == &<ICoreWebView2EnvironmentOptions as Interface>::IID
    }
}

macro_rules! define_bool_option_iface {
    ($name:ident, $vtbl:ident, $impl_trait:ident, $iid:literal, $getter:ident, $setter:ident) => {
        define_interface!($name, $vtbl, $iid);
        interface_hierarchy!($name, IUnknown);
        impl windows_core::RuntimeName for $name {}
        #[repr(C)]
        pub struct $vtbl {
            pub base__: IUnknown_Vtbl,
            pub $getter: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
            pub $setter: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
        }
        pub trait $impl_trait: windows_core::IUnknownImpl {
            fn $getter(&self, value: *mut BOOL) -> Result<()>;
            fn $setter(&self, value: BOOL) -> Result<()>;
        }
        impl $vtbl {
            pub const fn new<Identity: $impl_trait, const OFFSET: isize>() -> Self {
                unsafe extern "system" fn get<Identity: $impl_trait, const OFFSET: isize>(
                    this: *mut c_void,
                    value: *mut BOOL,
                ) -> HRESULT {
                    let this: &Identity =
                        &*((this as *const *const ()).offset(OFFSET) as *const Identity);
                    Identity::$getter(this, value).into()
                }
                unsafe extern "system" fn set<Identity: $impl_trait, const OFFSET: isize>(
                    this: *mut c_void,
                    value: BOOL,
                ) -> HRESULT {
                    let this: &Identity =
                        &*((this as *const *const ()).offset(OFFSET) as *const Identity);
                    Identity::$setter(this, value).into()
                }
                Self {
                    base__: IUnknown_Vtbl::new::<Identity, OFFSET>(),
                    $getter: get::<Identity, OFFSET>,
                    $setter: set::<Identity, OFFSET>,
                }
            }
            pub fn matches(iid: &windows_core::GUID) -> bool {
                iid == &<$name as Interface>::IID
            }
        }
    };
}

define_bool_option_iface!(
    ICoreWebView2EnvironmentOptions2,
    ICoreWebView2EnvironmentOptions2_Vtbl,
    ICoreWebView2EnvironmentOptions2_Impl,
    0xff85c98a_1ba7_4a6b_90c8_2b752c89e9e2,
    ExclusiveUserDataFolderAccess,
    SetExclusiveUserDataFolderAccess
);
define_bool_option_iface!(
    ICoreWebView2EnvironmentOptions3,
    ICoreWebView2EnvironmentOptions3_Vtbl,
    ICoreWebView2EnvironmentOptions3_Impl,
    0x4a5c436e_a9e3_4a2e_89c3_910d3513f5cc,
    IsCustomCrashReportingEnabled,
    SetIsCustomCrashReportingEnabled
);
define_bool_option_iface!(
    ICoreWebView2EnvironmentOptions5,
    ICoreWebView2EnvironmentOptions5_Vtbl,
    ICoreWebView2EnvironmentOptions5_Impl,
    0x0ae35d64_c47f_4464_814e_259c345d1501,
    EnableTrackingPrevention,
    SetEnableTrackingPrevention
);
define_bool_option_iface!(
    ICoreWebView2EnvironmentOptions6,
    ICoreWebView2EnvironmentOptions6_Vtbl,
    ICoreWebView2EnvironmentOptions6_Impl,
    0x57d29cc3_c84f_42a0_b0e2_effbd5e179de,
    AreBrowserExtensionsEnabled,
    SetAreBrowserExtensionsEnabled
);

define_interface!(
    ICoreWebView2EnvironmentOptions4,
    ICoreWebView2EnvironmentOptions4_Vtbl,
    0xac52d13f_0d38_475a_9dca_876580d6793e
);
interface_hierarchy!(ICoreWebView2EnvironmentOptions4, IUnknown);
#[repr(C)]
pub struct ICoreWebView2EnvironmentOptions4_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub GetCustomSchemeRegistrations:
        unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut *mut c_void) -> HRESULT,
    pub SetCustomSchemeRegistrations:
        unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) -> HRESULT,
}
pub trait ICoreWebView2EnvironmentOptions4_Impl: windows_core::IUnknownImpl {
    fn GetCustomSchemeRegistrations(
        &self,
        count: *mut u32,
        results: *mut *mut *mut c_void,
    ) -> HRESULT;
    fn SetCustomSchemeRegistrations(&self, count: u32, values: *const *mut c_void) -> HRESULT;
}
impl ICoreWebView2EnvironmentOptions4_Vtbl {
    pub const fn new<Identity: ICoreWebView2EnvironmentOptions4_Impl, const OFFSET: isize>() -> Self
    {
        unsafe extern "system" fn GetCustomSchemeRegistrations<
            Identity: ICoreWebView2EnvironmentOptions4_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            count: *mut u32,
            results: *mut *mut *mut c_void,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::GetCustomSchemeRegistrations(this, count, results)
        }
        unsafe extern "system" fn SetCustomSchemeRegistrations<
            Identity: ICoreWebView2EnvironmentOptions4_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            count: u32,
            values: *const *mut c_void,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::SetCustomSchemeRegistrations(this, count, values)
        }
        Self {
            base__: IUnknown_Vtbl::new::<Identity, OFFSET>(),
            GetCustomSchemeRegistrations: GetCustomSchemeRegistrations::<Identity, OFFSET>,
            SetCustomSchemeRegistrations: SetCustomSchemeRegistrations::<Identity, OFFSET>,
        }
    }
    pub fn matches(iid: &windows_core::GUID) -> bool {
        iid == &<ICoreWebView2EnvironmentOptions4 as Interface>::IID
    }
}

define_interface!(
    ICoreWebView2EnvironmentOptions7,
    ICoreWebView2EnvironmentOptions7_Vtbl,
    0xc48d539f_e39f_441c_ae68_1f66e570bdc5
);
interface_hierarchy!(ICoreWebView2EnvironmentOptions7, IUnknown);
#[repr(C)]
pub struct ICoreWebView2EnvironmentOptions7_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub ChannelSearchKind:
        unsafe extern "system" fn(*mut c_void, *mut COREWEBVIEW2_CHANNEL_SEARCH_KIND) -> HRESULT,
    pub SetChannelSearchKind:
        unsafe extern "system" fn(*mut c_void, COREWEBVIEW2_CHANNEL_SEARCH_KIND) -> HRESULT,
    pub ReleaseChannels:
        unsafe extern "system" fn(*mut c_void, *mut COREWEBVIEW2_RELEASE_CHANNELS) -> HRESULT,
    pub SetReleaseChannels:
        unsafe extern "system" fn(*mut c_void, COREWEBVIEW2_RELEASE_CHANNELS) -> HRESULT,
}
impl ICoreWebView2EnvironmentOptions7 {
    pub unsafe fn ChannelSearchKind(
        &self,
        out: *mut COREWEBVIEW2_CHANNEL_SEARCH_KIND,
    ) -> Result<()> {
        (Interface::vtable(self).ChannelSearchKind)(Interface::as_raw(self), out).ok()
    }
    pub unsafe fn ReleaseChannels(&self, out: *mut COREWEBVIEW2_RELEASE_CHANNELS) -> Result<()> {
        (Interface::vtable(self).ReleaseChannels)(Interface::as_raw(self), out).ok()
    }
}
pub trait ICoreWebView2EnvironmentOptions7_Impl: windows_core::IUnknownImpl {
    fn ChannelSearchKind(&self, value: *mut COREWEBVIEW2_CHANNEL_SEARCH_KIND) -> Result<()>;
    fn SetChannelSearchKind(&self, value: COREWEBVIEW2_CHANNEL_SEARCH_KIND) -> Result<()>;
    fn ReleaseChannels(&self, value: *mut COREWEBVIEW2_RELEASE_CHANNELS) -> Result<()>;
    fn SetReleaseChannels(&self, value: COREWEBVIEW2_RELEASE_CHANNELS) -> Result<()>;
}
impl ICoreWebView2EnvironmentOptions7_Vtbl {
    pub const fn new<Identity: ICoreWebView2EnvironmentOptions7_Impl, const OFFSET: isize>() -> Self
    {
        unsafe extern "system" fn ChannelSearchKind<
            Identity: ICoreWebView2EnvironmentOptions7_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            value: *mut COREWEBVIEW2_CHANNEL_SEARCH_KIND,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::ChannelSearchKind(this, value).into()
        }
        unsafe extern "system" fn SetChannelSearchKind<
            Identity: ICoreWebView2EnvironmentOptions7_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            value: COREWEBVIEW2_CHANNEL_SEARCH_KIND,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::SetChannelSearchKind(this, value).into()
        }
        unsafe extern "system" fn ReleaseChannels<
            Identity: ICoreWebView2EnvironmentOptions7_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            value: *mut COREWEBVIEW2_RELEASE_CHANNELS,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::ReleaseChannels(this, value).into()
        }
        unsafe extern "system" fn SetReleaseChannels<
            Identity: ICoreWebView2EnvironmentOptions7_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            value: COREWEBVIEW2_RELEASE_CHANNELS,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::SetReleaseChannels(this, value).into()
        }
        Self {
            base__: IUnknown_Vtbl::new::<Identity, OFFSET>(),
            ChannelSearchKind: ChannelSearchKind::<Identity, OFFSET>,
            SetChannelSearchKind: SetChannelSearchKind::<Identity, OFFSET>,
            ReleaseChannels: ReleaseChannels::<Identity, OFFSET>,
            SetReleaseChannels: SetReleaseChannels::<Identity, OFFSET>,
        }
    }
    pub fn matches(iid: &windows_core::GUID) -> bool {
        iid == &<ICoreWebView2EnvironmentOptions7 as Interface>::IID
    }
}

define_interface!(
    ICoreWebView2EnvironmentOptions8,
    ICoreWebView2EnvironmentOptions8_Vtbl,
    0x7c7ecf51_e918_5caf_853c_e9a2bcc27775
);
interface_hierarchy!(ICoreWebView2EnvironmentOptions8, IUnknown);
#[repr(C)]
pub struct ICoreWebView2EnvironmentOptions8_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub ScrollBarStyle:
        unsafe extern "system" fn(*mut c_void, *mut COREWEBVIEW2_SCROLLBAR_STYLE) -> HRESULT,
    pub SetScrollBarStyle:
        unsafe extern "system" fn(*mut c_void, COREWEBVIEW2_SCROLLBAR_STYLE) -> HRESULT,
}
pub trait ICoreWebView2EnvironmentOptions8_Impl: windows_core::IUnknownImpl {
    fn ScrollBarStyle(&self, value: *mut COREWEBVIEW2_SCROLLBAR_STYLE) -> Result<()>;
    fn SetScrollBarStyle(&self, value: COREWEBVIEW2_SCROLLBAR_STYLE) -> Result<()>;
}
impl ICoreWebView2EnvironmentOptions8_Vtbl {
    pub const fn new<Identity: ICoreWebView2EnvironmentOptions8_Impl, const OFFSET: isize>() -> Self
    {
        unsafe extern "system" fn ScrollBarStyle<
            Identity: ICoreWebView2EnvironmentOptions8_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            value: *mut COREWEBVIEW2_SCROLLBAR_STYLE,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::ScrollBarStyle(this, value).into()
        }
        unsafe extern "system" fn SetScrollBarStyle<
            Identity: ICoreWebView2EnvironmentOptions8_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            value: COREWEBVIEW2_SCROLLBAR_STYLE,
        ) -> HRESULT {
            let this: &Identity =
                &*((this as *const *const ()).offset(OFFSET) as *const Identity);
            Identity::SetScrollBarStyle(this, value).into()
        }
        Self {
            base__: IUnknown_Vtbl::new::<Identity, OFFSET>(),
            ScrollBarStyle: ScrollBarStyle::<Identity, OFFSET>,
            SetScrollBarStyle: SetScrollBarStyle::<Identity, OFFSET>,
        }
    }
    pub fn matches(iid: &windows_core::GUID) -> bool {
        iid == &<ICoreWebView2EnvironmentOptions8 as Interface>::IID
    }
}

// --- Incoming handler interfaces ---

macro_rules! define_handler_iface {
    ($name:ident, $vtbl:ident, $impl_trait:ident, $iid:literal, $a1_abi:ty, $a1_ref:ty) => {
        define_interface!($name, $vtbl, $iid);
        interface_hierarchy!($name, IUnknown);
        impl windows_core::RuntimeName for $name {}
        #[repr(C)]
        pub struct $vtbl {
            pub base__: IUnknown_Vtbl,
            pub Invoke: unsafe extern "system" fn(*mut c_void, $a1_abi) -> HRESULT,
        }
        pub trait $impl_trait: windows_core::IUnknownImpl {
            fn Invoke(&self, arg1: $a1_ref) -> Result<()>;
        }
        impl $vtbl {
            pub const fn new<Identity: $impl_trait, const OFFSET: isize>() -> Self {
                unsafe extern "system" fn Invoke<Identity: $impl_trait, const OFFSET: isize>(
                    this: *mut c_void,
                    arg1: $a1_abi,
                ) -> HRESULT {
                    let this: &Identity =
                        &*((this as *const *const ()).offset(OFFSET) as *const Identity);
                    Identity::Invoke(this, core::mem::transmute_copy(&arg1)).into()
                }
                Self {
                    base__: IUnknown_Vtbl::new::<Identity, OFFSET>(),
                    Invoke: Invoke::<Identity, OFFSET>,
                }
            }
            pub fn matches(iid: &windows_core::GUID) -> bool {
                iid == &<$name as Interface>::IID
            }
        }
    };
    ($name:ident, $vtbl:ident, $impl_trait:ident, $iid:literal, $a1_abi:ty, $a1_ref:ty, $a2_abi:ty, $a2_ref:ty) => {
        define_interface!($name, $vtbl, $iid);
        interface_hierarchy!($name, IUnknown);
        impl windows_core::RuntimeName for $name {}
        #[repr(C)]
        pub struct $vtbl {
            pub base__: IUnknown_Vtbl,
            pub Invoke: unsafe extern "system" fn(*mut c_void, $a1_abi, $a2_abi) -> HRESULT,
        }
        pub trait $impl_trait: windows_core::IUnknownImpl {
            fn Invoke(&self, arg1: $a1_ref, arg2: $a2_ref) -> Result<()>;
        }
        impl $vtbl {
            pub const fn new<Identity: $impl_trait, const OFFSET: isize>() -> Self {
                unsafe extern "system" fn Invoke<Identity: $impl_trait, const OFFSET: isize>(
                    this: *mut c_void,
                    arg1: $a1_abi,
                    arg2: $a2_abi,
                ) -> HRESULT {
                    let this: &Identity =
                        &*((this as *const *const ()).offset(OFFSET) as *const Identity);
                    Identity::Invoke(
                        this,
                        core::mem::transmute_copy(&arg1),
                        core::mem::transmute_copy(&arg2),
                    )
                    .into()
                }
                Self {
                    base__: IUnknown_Vtbl::new::<Identity, OFFSET>(),
                    Invoke: Invoke::<Identity, OFFSET>,
                }
            }
            pub fn matches(iid: &windows_core::GUID) -> bool {
                iid == &<$name as Interface>::IID
            }
        }
    };
}

define_handler_iface!(
    ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler,
    ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler_Vtbl,
    ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler_Impl,
    0x4e8a3389_c9d8_4bd2_b6b5_124fee6cc14d,
    HRESULT,
    HRESULT,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2Environment>
);
impl ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler {
    pub unsafe fn Invoke<P1>(&self, error_code: HRESULT, created_environment: P1) -> Result<()>
    where
        P1: Param<ICoreWebView2Environment>,
    {
        (Interface::vtable(self).Invoke)(
            Interface::as_raw(self),
            error_code,
            created_environment.param().abi(),
        )
        .ok()
    }
}

define_handler_iface!(
    ICoreWebView2CreateCoreWebView2ControllerCompletedHandler,
    ICoreWebView2CreateCoreWebView2ControllerCompletedHandler_Vtbl,
    ICoreWebView2CreateCoreWebView2ControllerCompletedHandler_Impl,
    0x6c4819f3_c9b7_4260_8127_c9f5bde7f68c,
    HRESULT,
    HRESULT,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2Controller>
);
define_handler_iface!(
    ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler_Vtbl,
    ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler_Impl,
    0xb99369f3_9b11_47b5_bc6f_8e7895fcea17,
    HRESULT,
    HRESULT,
    PCWSTR,
    PCWSTR
);
define_handler_iface!(
    ICoreWebView2ExecuteScriptCompletedHandler,
    ICoreWebView2ExecuteScriptCompletedHandler_Vtbl,
    ICoreWebView2ExecuteScriptCompletedHandler_Impl,
    0x49511172_cc67_4bca_9923_137112f4c4cc,
    HRESULT,
    HRESULT,
    PCWSTR,
    PCWSTR
);
define_handler_iface!(
    ICoreWebView2CallDevToolsProtocolMethodCompletedHandler,
    ICoreWebView2CallDevToolsProtocolMethodCompletedHandler_Vtbl,
    ICoreWebView2CallDevToolsProtocolMethodCompletedHandler_Impl,
    0x5c4889f0_5ef6_4c5a_952c_d8f1b92d0574,
    HRESULT,
    HRESULT,
    PCWSTR,
    PCWSTR
);
define_handler_iface!(
    ICoreWebView2GetCookiesCompletedHandler,
    ICoreWebView2GetCookiesCompletedHandler_Vtbl,
    ICoreWebView2GetCookiesCompletedHandler_Impl,
    0x5a4f5069_5c15_47c3_8646_f4de1c116670,
    HRESULT,
    HRESULT,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2CookieList>
);
define_handler_iface!(
    ICoreWebView2GetFaviconCompletedHandler,
    ICoreWebView2GetFaviconCompletedHandler_Vtbl,
    ICoreWebView2GetFaviconCompletedHandler_Impl,
    0xa2508329_7da8_49d7_8c05_fa125e4aee8d,
    HRESULT,
    HRESULT,
    *mut c_void,
    windows_core::Ref<'_, IStream>
);
define_handler_iface!(
    ICoreWebView2TrySuspendCompletedHandler,
    ICoreWebView2TrySuspendCompletedHandler_Vtbl,
    ICoreWebView2TrySuspendCompletedHandler_Impl,
    0x00f206a7_9d17_4605_91f6_4e8e4de192e3,
    HRESULT,
    HRESULT,
    BOOL,
    BOOL
);
define_handler_iface!(
    ICoreWebView2ClearBrowsingDataCompletedHandler,
    ICoreWebView2ClearBrowsingDataCompletedHandler_Vtbl,
    ICoreWebView2ClearBrowsingDataCompletedHandler_Impl,
    0xe9710a06_1d1d_49b2_8234_226f35846ae5,
    HRESULT,
    HRESULT
);
define_handler_iface!(
    ICoreWebView2ProfileGetBrowserExtensionsCompletedHandler,
    ICoreWebView2ProfileGetBrowserExtensionsCompletedHandler_Vtbl,
    ICoreWebView2ProfileGetBrowserExtensionsCompletedHandler_Impl,
    0xfce16a1c_f107_4601_8b75_fc4940ae25d0,
    HRESULT,
    HRESULT,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2BrowserExtensionList>
);
define_handler_iface!(
    ICoreWebView2ProfileAddBrowserExtensionCompletedHandler,
    ICoreWebView2ProfileAddBrowserExtensionCompletedHandler_Vtbl,
    ICoreWebView2ProfileAddBrowserExtensionCompletedHandler_Impl,
    0xdf1aab27_82b9_4ab6_aae8_017a49398c14,
    HRESULT,
    HRESULT,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2BrowserExtension>
);
define_handler_iface!(
    ICoreWebView2BrowserExtensionRemoveCompletedHandler,
    ICoreWebView2BrowserExtensionRemoveCompletedHandler_Vtbl,
    ICoreWebView2BrowserExtensionRemoveCompletedHandler_Impl,
    0x8e41909a_9b18_4bb1_8cdf_930f467a50be,
    HRESULT,
    HRESULT
);
define_handler_iface!(
    ICoreWebView2BrowserExtensionEnableCompletedHandler,
    ICoreWebView2BrowserExtensionEnableCompletedHandler_Vtbl,
    ICoreWebView2BrowserExtensionEnableCompletedHandler_Impl,
    0x30c186ce_7fad_421f_a3bc_a8eaf071ddb8,
    HRESULT,
    HRESULT
);
define_handler_iface!(
    ICoreWebView2DocumentTitleChangedEventHandler,
    ICoreWebView2DocumentTitleChangedEventHandler_Vtbl,
    ICoreWebView2DocumentTitleChangedEventHandler_Impl,
    0xf5f2b923_953e_4042_9f95_f3a118e1afd4,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, IUnknown>
);
define_handler_iface!(
    ICoreWebView2SourceChangedEventHandler,
    ICoreWebView2SourceChangedEventHandler_Vtbl,
    ICoreWebView2SourceChangedEventHandler_Impl,
    0x3c067f9f_5388_4772_8b48_79f7ef1ab37c,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2SourceChangedEventArgs>
);
define_handler_iface!(
    ICoreWebView2NavigationStartingEventHandler,
    ICoreWebView2NavigationStartingEventHandler_Vtbl,
    ICoreWebView2NavigationStartingEventHandler_Impl,
    0x9adbe429_f36d_432b_9ddc_f8881fbd76e3,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2NavigationStartingEventArgs>
);
define_handler_iface!(
    ICoreWebView2NavigationCompletedEventHandler,
    ICoreWebView2NavigationCompletedEventHandler_Vtbl,
    ICoreWebView2NavigationCompletedEventHandler_Impl,
    0xd33a35bf_1c49_4f98_93ab_006e0533fe1c,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2NavigationCompletedEventArgs>
);
define_handler_iface!(
    ICoreWebView2HistoryChangedEventHandler,
    ICoreWebView2HistoryChangedEventHandler_Vtbl,
    ICoreWebView2HistoryChangedEventHandler_Impl,
    0xc79a420c_efd9_4058_9295_3e8b4bcab645,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, IUnknown>
);
define_handler_iface!(
    ICoreWebView2WindowCloseRequestedEventHandler,
    ICoreWebView2WindowCloseRequestedEventHandler_Vtbl,
    ICoreWebView2WindowCloseRequestedEventHandler_Impl,
    0x5c19e9e0_092f_486b_affa_ca8231913039,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, IUnknown>
);
define_handler_iface!(
    ICoreWebView2ContainsFullScreenElementChangedEventHandler,
    ICoreWebView2ContainsFullScreenElementChangedEventHandler_Vtbl,
    ICoreWebView2ContainsFullScreenElementChangedEventHandler_Impl,
    0xe45d98b1_afef_45be_8baf_6c7728867f73,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, IUnknown>
);
define_handler_iface!(
    ICoreWebView2NewWindowRequestedEventHandler,
    ICoreWebView2NewWindowRequestedEventHandler_Vtbl,
    ICoreWebView2NewWindowRequestedEventHandler_Impl,
    0xd4c185fe_c81c_4989_97af_2d3fa7ab5651,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2NewWindowRequestedEventArgs>
);
define_handler_iface!(
    ICoreWebView2ProcessFailedEventHandler,
    ICoreWebView2ProcessFailedEventHandler_Vtbl,
    ICoreWebView2ProcessFailedEventHandler_Impl,
    0x79e0aea4_990b_42d9_aa1d_0fcc2e5bc7f1,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2ProcessFailedEventArgs>
);
define_handler_iface!(
    ICoreWebView2DOMContentLoadedEventHandler,
    ICoreWebView2DOMContentLoadedEventHandler_Vtbl,
    ICoreWebView2DOMContentLoadedEventHandler_Impl,
    0x4bac7e9c_199e_49ed_87ed_249303acf019,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2DOMContentLoadedEventArgs>
);
define_handler_iface!(
    ICoreWebView2WebResourceResponseReceivedEventHandler,
    ICoreWebView2WebResourceResponseReceivedEventHandler_Vtbl,
    ICoreWebView2WebResourceResponseReceivedEventHandler_Impl,
    0x7de9898a_24f5_40c3_a2de_d4f458e69828,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2WebResourceResponseReceivedEventArgs>
);
define_handler_iface!(
    ICoreWebView2DownloadStartingEventHandler,
    ICoreWebView2DownloadStartingEventHandler_Vtbl,
    ICoreWebView2DownloadStartingEventHandler_Impl,
    0xefedc989_c396_41ca_83f7_07f845a55724,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2DownloadStartingEventArgs>
);
define_handler_iface!(
    ICoreWebView2StateChangedEventHandler,
    ICoreWebView2StateChangedEventHandler_Vtbl,
    ICoreWebView2StateChangedEventHandler_Impl,
    0x81336594_7ede_4ba9_bf71_acf0a95b58dd,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2DownloadOperation>,
    *mut c_void,
    windows_core::Ref<'_, IUnknown>
);
define_handler_iface!(
    ICoreWebView2IsDocumentPlayingAudioChangedEventHandler,
    ICoreWebView2IsDocumentPlayingAudioChangedEventHandler_Vtbl,
    ICoreWebView2IsDocumentPlayingAudioChangedEventHandler_Impl,
    0x5def109a_2f4b_49fa_b7f6_11c39e513328,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, IUnknown>
);
define_handler_iface!(
    ICoreWebView2FaviconChangedEventHandler,
    ICoreWebView2FaviconChangedEventHandler_Vtbl,
    ICoreWebView2FaviconChangedEventHandler_Impl,
    0x2913da94_833d_4de0_8dca_900fc524a1a4,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, IUnknown>
);
define_handler_iface!(
    ICoreWebView2WebResourceRequestedEventHandler,
    ICoreWebView2WebResourceRequestedEventHandler_Vtbl,
    ICoreWebView2WebResourceRequestedEventHandler_Impl,
    0xab00b74c_15f1_4646_80e8_e76341d25d71,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2WebResourceRequestedEventArgs>
);
define_handler_iface!(
    ICoreWebView2WebMessageReceivedEventHandler,
    ICoreWebView2WebMessageReceivedEventHandler_Vtbl,
    ICoreWebView2WebMessageReceivedEventHandler_Impl,
    0x57213f19_00e6_49fa_8e07_898ea01ecbd2,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2WebMessageReceivedEventArgs>
);
define_handler_iface!(
    ICoreWebView2AcceleratorKeyPressedEventHandler,
    ICoreWebView2AcceleratorKeyPressedEventHandler_Vtbl,
    ICoreWebView2AcceleratorKeyPressedEventHandler_Impl,
    0xb29c7e28_fa79_41a8_8e44_65811c76dcb2,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2Controller>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2AcceleratorKeyPressedEventArgs>
);
define_handler_iface!(
    ICoreWebView2DevToolsProtocolEventReceivedEventHandler,
    ICoreWebView2DevToolsProtocolEventReceivedEventHandler_Vtbl,
    ICoreWebView2DevToolsProtocolEventReceivedEventHandler_Impl,
    0xe2fda4be_5456_406c_a261_3d452138362c,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2>,
    *mut c_void,
    windows_core::Ref<'_, ICoreWebView2DevToolsProtocolEventReceivedEventArgs>
);

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{offset_of, size_of};

    macro_rules! check_slot {
        ($vtbl:ident, $method:ident, $slot:expr) => {
            assert_eq!(
                offset_of!($vtbl, $method),
                (3 + $slot) * size_of::<usize>(),
                "{}::{} offset mismatch",
                stringify!($vtbl),
                stringify!($method)
            );
        };
    }

    #[test]
    fn vtable_offsets_match_webview2_sdk() {
        check_slot!(ICoreWebView2Environment_Vtbl, CreateWebResourceResponse, 1);
        check_slot!(ICoreWebView2Environment8_Vtbl, GetProcessInfos, 15);
        check_slot!(ICoreWebView2Environment10_Vtbl, CreateCoreWebView2ControllerOptions, 17);
        check_slot!(ICoreWebView2Environment10_Vtbl, CreateCoreWebView2ControllerWithOptions, 18);
        check_slot!(ICoreWebView2ControllerOptions_Vtbl, SetIsInPrivateModeEnabled, 3);
        check_slot!(ICoreWebView2Controller_Vtbl, SetIsVisible, 1);
        check_slot!(ICoreWebView2Controller_Vtbl, SetBounds, 3);
        check_slot!(ICoreWebView2Controller_Vtbl, ZoomFactor, 4);
        check_slot!(ICoreWebView2Controller_Vtbl, SetZoomFactor, 5);
        check_slot!(ICoreWebView2Controller_Vtbl, MoveFocus, 9);
        check_slot!(ICoreWebView2Controller_Vtbl, add_AcceleratorKeyPressed, 16);
        check_slot!(ICoreWebView2Controller_Vtbl, NotifyParentWindowPositionChanged, 20);
        check_slot!(ICoreWebView2Controller_Vtbl, Close, 21);
        check_slot!(ICoreWebView2Controller_Vtbl, CoreWebView2, 22);
        check_slot!(ICoreWebView2Controller2_Vtbl, SetDefaultBackgroundColor, 24);
        check_slot!(ICoreWebView2_Vtbl, Settings, 0);
        check_slot!(ICoreWebView2_Vtbl, Source, 1);
        check_slot!(ICoreWebView2_Vtbl, Navigate, 2);
        check_slot!(ICoreWebView2_Vtbl, add_NavigationStarting, 4);
        check_slot!(ICoreWebView2_Vtbl, add_SourceChanged, 8);
        check_slot!(ICoreWebView2_Vtbl, add_HistoryChanged, 10);
        check_slot!(ICoreWebView2_Vtbl, add_NavigationCompleted, 12);
        check_slot!(ICoreWebView2_Vtbl, add_ProcessFailed, 22);
        check_slot!(ICoreWebView2_Vtbl, AddScriptToExecuteOnDocumentCreated, 24);
        check_slot!(ICoreWebView2_Vtbl, RemoveScriptToExecuteOnDocumentCreated, 25);
        check_slot!(ICoreWebView2_Vtbl, ExecuteScript, 26);
        check_slot!(ICoreWebView2_Vtbl, Reload, 28);
        check_slot!(ICoreWebView2_Vtbl, PostWebMessageAsJson, 29);
        check_slot!(ICoreWebView2_Vtbl, add_WebMessageReceived, 31);
        check_slot!(ICoreWebView2_Vtbl, CallDevToolsProtocolMethod, 33);
        check_slot!(ICoreWebView2_Vtbl, BrowserProcessId, 34);
        check_slot!(ICoreWebView2_Vtbl, CanGoBack, 35);
        check_slot!(ICoreWebView2_Vtbl, CanGoForward, 36);
        check_slot!(ICoreWebView2_Vtbl, GoBack, 37);
        check_slot!(ICoreWebView2_Vtbl, GoForward, 38);
        check_slot!(ICoreWebView2_Vtbl, GetDevToolsProtocolEventReceiver, 39);
        check_slot!(ICoreWebView2_Vtbl, Stop, 40);
        check_slot!(ICoreWebView2_Vtbl, add_NewWindowRequested, 41);
        check_slot!(ICoreWebView2_Vtbl, add_DocumentTitleChanged, 43);
        check_slot!(ICoreWebView2_Vtbl, DocumentTitle, 45);
        check_slot!(ICoreWebView2_Vtbl, add_ContainsFullScreenElementChanged, 49);
        check_slot!(ICoreWebView2_Vtbl, ContainsFullScreenElement, 51);
        check_slot!(ICoreWebView2_Vtbl, add_WebResourceRequested, 52);
        check_slot!(ICoreWebView2_Vtbl, AddWebResourceRequestedFilter, 54);
        check_slot!(ICoreWebView2_Vtbl, add_WindowCloseRequested, 56);
        check_slot!(ICoreWebView2_2_Vtbl, add_WebResourceResponseReceived, 58);
        check_slot!(ICoreWebView2_2_Vtbl, add_DOMContentLoaded, 61);
        check_slot!(ICoreWebView2_2_Vtbl, CookieManager, 63);
        check_slot!(ICoreWebView2_3_Vtbl, TrySuspend, 65);
        check_slot!(ICoreWebView2_3_Vtbl, Resume, 66);
        check_slot!(ICoreWebView2_4_Vtbl, add_DownloadStarting, 72);
        check_slot!(ICoreWebView2_8_Vtbl, SetIsMuted, 81);
        check_slot!(ICoreWebView2_8_Vtbl, add_IsDocumentPlayingAudioChanged, 82);
        check_slot!(ICoreWebView2_8_Vtbl, IsDocumentPlayingAudio, 84);
        check_slot!(ICoreWebView2_9_Vtbl, OpenDefaultDownloadDialog, 88);
        check_slot!(ICoreWebView2_11_Vtbl, CallDevToolsProtocolMethodForSession, 96);
        check_slot!(ICoreWebView2_13_Vtbl, Profile, 102);
        check_slot!(ICoreWebView2_15_Vtbl, add_FaviconChanged, 106);
        check_slot!(ICoreWebView2_15_Vtbl, GetFavicon, 109);
        check_slot!(ICoreWebView2_16_Vtbl, ShowPrintUI, 111);
        check_slot!(ICoreWebView2_19_Vtbl, SetMemoryUsageTargetLevel, 117);
        check_slot!(
            ICoreWebView2_22_Vtbl,
            AddWebResourceRequestedFilterWithRequestSourceKinds,
            120
        );
        check_slot!(ICoreWebView2Settings_Vtbl, SetIsBuiltInErrorPageEnabled, 17);
        check_slot!(ICoreWebView2Settings2_Vtbl, UserAgent, 18);
        check_slot!(ICoreWebView2Settings2_Vtbl, SetUserAgent, 19);
        check_slot!(ICoreWebView2Settings4_Vtbl, SetIsPasswordAutosaveEnabled, 23);
        check_slot!(ICoreWebView2Settings4_Vtbl, SetIsGeneralAutofillEnabled, 25);
        check_slot!(ICoreWebView2Profile_Vtbl, SetPreferredColorScheme, 6);
        check_slot!(ICoreWebView2Profile2_Vtbl, ClearBrowsingDataAll, 9);
        check_slot!(ICoreWebView2Profile7_Vtbl, AddBrowserExtension, 19);
        check_slot!(ICoreWebView2Profile7_Vtbl, GetBrowserExtensions, 20);
        check_slot!(ICoreWebView2CookieManager_Vtbl, GetCookies, 2);
        check_slot!(ICoreWebView2CookieList_Vtbl, Count, 0);
        check_slot!(ICoreWebView2CookieList_Vtbl, GetValueAtIndex, 1);
        check_slot!(ICoreWebView2Cookie_Vtbl, Name, 0);
        check_slot!(ICoreWebView2Cookie_Vtbl, Value, 1);
        check_slot!(ICoreWebView2BrowserExtensionList_Vtbl, Count, 0);
        check_slot!(ICoreWebView2BrowserExtensionList_Vtbl, GetValueAtIndex, 1);
        check_slot!(ICoreWebView2BrowserExtension_Vtbl, Id, 0);
        check_slot!(ICoreWebView2BrowserExtension_Vtbl, Remove, 2);
        check_slot!(ICoreWebView2BrowserExtension_Vtbl, IsEnabled, 3);
        check_slot!(ICoreWebView2BrowserExtension_Vtbl, Enable, 4);
        check_slot!(ICoreWebView2ProcessInfoCollection_Vtbl, Count, 0);
        check_slot!(ICoreWebView2ProcessInfoCollection_Vtbl, GetValueAtIndex, 1);
        check_slot!(ICoreWebView2ProcessInfo_Vtbl, ProcessId, 0);
        check_slot!(ICoreWebView2ProcessInfo_Vtbl, Kind, 1);
        check_slot!(
            ICoreWebView2DevToolsProtocolEventReceiver_Vtbl,
            add_DevToolsProtocolEventReceived,
            0
        );
        check_slot!(
            ICoreWebView2DevToolsProtocolEventReceivedEventArgs_Vtbl,
            ParameterObjectAsJson,
            0
        );
        check_slot!(
            ICoreWebView2DevToolsProtocolEventReceivedEventArgs2_Vtbl,
            SessionId,
            1
        );
        check_slot!(ICoreWebView2DownloadOperation_Vtbl, add_StateChanged, 4);
        check_slot!(ICoreWebView2DownloadOperation_Vtbl, Uri, 6);
        check_slot!(ICoreWebView2DownloadOperation_Vtbl, TotalBytesToReceive, 9);
        check_slot!(ICoreWebView2DownloadOperation_Vtbl, BytesReceived, 10);
        check_slot!(ICoreWebView2DownloadOperation_Vtbl, ResultFilePath, 12);
        check_slot!(ICoreWebView2DownloadOperation_Vtbl, State, 13);
        check_slot!(ICoreWebView2DownloadOperation_Vtbl, InterruptReason, 14);
        check_slot!(ICoreWebView2DownloadOperation_Vtbl, Cancel, 15);
        check_slot!(ICoreWebView2DownloadOperation_Vtbl, Pause, 16);
        check_slot!(ICoreWebView2DownloadOperation_Vtbl, Resume, 17);
        check_slot!(ICoreWebView2DownloadOperation_Vtbl, CanResume, 18);
        check_slot!(ICoreWebView2DownloadStartingEventArgs_Vtbl, DownloadOperation, 0);
        check_slot!(ICoreWebView2DownloadStartingEventArgs_Vtbl, SetCancel, 2);
        check_slot!(ICoreWebView2DownloadStartingEventArgs_Vtbl, ResultFilePath, 3);
        check_slot!(ICoreWebView2DownloadStartingEventArgs_Vtbl, SetHandled, 6);
        check_slot!(ICoreWebView2WebResourceRequest_Vtbl, Uri, 0);
        check_slot!(ICoreWebView2WebResourceRequest_Vtbl, Headers, 6);
        check_slot!(ICoreWebView2WebResourceResponseView_Vtbl, Headers, 0);
        check_slot!(ICoreWebView2WebResourceResponseView_Vtbl, StatusCode, 1);
        check_slot!(ICoreWebView2HttpRequestHeaders_Vtbl, GetHeader, 0);
        check_slot!(ICoreWebView2HttpResponseHeaders_Vtbl, GetHeader, 2);
        check_slot!(ICoreWebView2WebResourceRequestedEventArgs_Vtbl, Request, 0);
        check_slot!(ICoreWebView2WebResourceRequestedEventArgs_Vtbl, SetResponse, 2);
        check_slot!(ICoreWebView2WebResourceRequestedEventArgs_Vtbl, ResourceContext, 4);
        check_slot!(ICoreWebView2WebResourceResponseReceivedEventArgs_Vtbl, Request, 0);
        check_slot!(ICoreWebView2WebResourceResponseReceivedEventArgs_Vtbl, Response, 1);
        check_slot!(ICoreWebView2WebMessageReceivedEventArgs_Vtbl, WebMessageAsJson, 1);
        check_slot!(ICoreWebView2AcceleratorKeyPressedEventArgs_Vtbl, KeyEventKind, 0);
        check_slot!(ICoreWebView2AcceleratorKeyPressedEventArgs_Vtbl, VirtualKey, 1);
        check_slot!(ICoreWebView2AcceleratorKeyPressedEventArgs_Vtbl, SetHandled, 5);
        check_slot!(ICoreWebView2SourceChangedEventArgs_Vtbl, IsNewDocument, 0);
        check_slot!(ICoreWebView2NavigationCompletedEventArgs_Vtbl, IsSuccess, 0);
        check_slot!(ICoreWebView2NavigationCompletedEventArgs_Vtbl, WebErrorStatus, 1);
        check_slot!(ICoreWebView2NewWindowRequestedEventArgs_Vtbl, Uri, 0);
        check_slot!(ICoreWebView2NewWindowRequestedEventArgs_Vtbl, SetHandled, 3);
        check_slot!(ICoreWebView2NewWindowRequestedEventArgs_Vtbl, IsUserInitiated, 5);
        check_slot!(ICoreWebView2NewWindowRequestedEventArgs_Vtbl, WindowFeatures, 7);
        check_slot!(ICoreWebView2WindowFeatures_Vtbl, HasSize, 1);
        check_slot!(ICoreWebView2ProcessFailedEventArgs_Vtbl, ProcessFailedKind, 0);
        check_slot!(ICoreWebView2EnvironmentOptions_Vtbl, AdditionalBrowserArguments, 0);
        check_slot!(ICoreWebView2EnvironmentOptions_Vtbl, SetAdditionalBrowserArguments, 1);
        check_slot!(ICoreWebView2EnvironmentOptions_Vtbl, Language, 2);
        check_slot!(ICoreWebView2EnvironmentOptions_Vtbl, SetLanguage, 3);
        check_slot!(ICoreWebView2EnvironmentOptions_Vtbl, TargetCompatibleBrowserVersion, 4);
        check_slot!(ICoreWebView2EnvironmentOptions_Vtbl, SetTargetCompatibleBrowserVersion, 5);
        check_slot!(
            ICoreWebView2EnvironmentOptions_Vtbl,
            AllowSingleSignOnUsingOSPrimaryAccount,
            6
        );
        check_slot!(
            ICoreWebView2EnvironmentOptions_Vtbl,
            SetAllowSingleSignOnUsingOSPrimaryAccount,
            7
        );
        check_slot!(ICoreWebView2EnvironmentOptions2_Vtbl, ExclusiveUserDataFolderAccess, 0);
        check_slot!(
            ICoreWebView2EnvironmentOptions2_Vtbl,
            SetExclusiveUserDataFolderAccess,
            1
        );
        check_slot!(ICoreWebView2EnvironmentOptions3_Vtbl, IsCustomCrashReportingEnabled, 0);
        check_slot!(
            ICoreWebView2EnvironmentOptions3_Vtbl,
            SetIsCustomCrashReportingEnabled,
            1
        );
        check_slot!(ICoreWebView2EnvironmentOptions4_Vtbl, GetCustomSchemeRegistrations, 0);
        check_slot!(ICoreWebView2EnvironmentOptions4_Vtbl, SetCustomSchemeRegistrations, 1);
        check_slot!(ICoreWebView2EnvironmentOptions5_Vtbl, EnableTrackingPrevention, 0);
        check_slot!(ICoreWebView2EnvironmentOptions5_Vtbl, SetEnableTrackingPrevention, 1);
        check_slot!(ICoreWebView2EnvironmentOptions6_Vtbl, AreBrowserExtensionsEnabled, 0);
        check_slot!(ICoreWebView2EnvironmentOptions6_Vtbl, SetAreBrowserExtensionsEnabled, 1);
        check_slot!(ICoreWebView2EnvironmentOptions7_Vtbl, ChannelSearchKind, 0);
        check_slot!(ICoreWebView2EnvironmentOptions7_Vtbl, SetChannelSearchKind, 1);
        check_slot!(ICoreWebView2EnvironmentOptions7_Vtbl, ReleaseChannels, 2);
        check_slot!(ICoreWebView2EnvironmentOptions7_Vtbl, SetReleaseChannels, 3);
        check_slot!(ICoreWebView2EnvironmentOptions8_Vtbl, ScrollBarStyle, 0);
        check_slot!(ICoreWebView2EnvironmentOptions8_Vtbl, SetScrollBarStyle, 1);
    }
}
