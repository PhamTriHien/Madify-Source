use super::com::*;
use super::{pwstr_from_str, string_from_pcwstr};
use core::ffi::c_void;
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::{E_POINTER, S_OK};
use windows_core::{implement, BOOL, HRESULT, PCWSTR, PWSTR, Result};

#[implement(
    ICoreWebView2EnvironmentOptions,
    ICoreWebView2EnvironmentOptions2,
    ICoreWebView2EnvironmentOptions3,
    ICoreWebView2EnvironmentOptions4,
    ICoreWebView2EnvironmentOptions5,
    ICoreWebView2EnvironmentOptions6,
    ICoreWebView2EnvironmentOptions7,
    ICoreWebView2EnvironmentOptions8
)]
pub struct CoreWebView2EnvironmentOptions {
    additional_browser_arguments: RefCell<String>,
    language: RefCell<String>,
    target_compatible_browser_version: RefCell<String>,
    allow_single_sign_on_using_os_primary_account: Cell<bool>,
    exclusive_user_data_folder_access: Cell<bool>,
    is_custom_crash_reporting_enabled: Cell<bool>,
    enable_tracking_prevention: Cell<bool>,
    are_browser_extensions_enabled: Cell<bool>,
    channel_search_kind: Cell<COREWEBVIEW2_CHANNEL_SEARCH_KIND>,
    release_channels: Cell<COREWEBVIEW2_RELEASE_CHANNELS>,
    scroll_bar_style: Cell<COREWEBVIEW2_SCROLLBAR_STYLE>,
}

impl Default for CoreWebView2EnvironmentOptions {
    fn default() -> Self {
        Self {
            additional_browser_arguments: RefCell::new(String::new()),
            language: RefCell::new(String::new()),
            target_compatible_browser_version: RefCell::new(string_from_pcwstr(
                &CORE_WEBVIEW_TARGET_PRODUCT_VERSION,
            )),
            allow_single_sign_on_using_os_primary_account: Cell::new(false),
            exclusive_user_data_folder_access: Cell::new(false),
            is_custom_crash_reporting_enabled: Cell::new(false),
            enable_tracking_prevention: Cell::new(true),
            are_browser_extensions_enabled: Cell::new(false),
            channel_search_kind: Cell::new(COREWEBVIEW2_CHANNEL_SEARCH_KIND_MOST_STABLE),
            release_channels: Cell::new(
                COREWEBVIEW2_RELEASE_CHANNELS_STABLE
                    | COREWEBVIEW2_RELEASE_CHANNELS_BETA
                    | COREWEBVIEW2_RELEASE_CHANNELS_DEV
                    | COREWEBVIEW2_RELEASE_CHANNELS_CANARY,
            ),
            scroll_bar_style: Cell::new(COREWEBVIEW2_SCROLLBAR_STYLE_DEFAULT),
        }
    }
}

impl CoreWebView2EnvironmentOptions {
    pub fn set_additional_browser_arguments(&self, value: String) {
        *self.additional_browser_arguments.borrow_mut() = value;
    }
    pub fn set_language(&self, value: String) {
        *self.language.borrow_mut() = value;
    }
    pub fn set_are_browser_extensions_enabled(&self, value: bool) {
        self.are_browser_extensions_enabled.set(value);
    }
    pub fn set_scroll_bar_style(&self, value: COREWEBVIEW2_SCROLLBAR_STYLE) {
        self.scroll_bar_style.set(value);
    }
}

fn write_pwstr(result: *mut PWSTR, value: &str) -> Result<()> {
    if result.is_null() {
        return E_POINTER.ok();
    }
    unsafe { *result = pwstr_from_str(value) };
    Ok(())
}

fn write_val<T: Copy>(result: *mut T, value: T) -> Result<()> {
    if result.is_null() {
        return E_POINTER.ok();
    }
    unsafe { *result = value };
    Ok(())
}

impl ICoreWebView2EnvironmentOptions_Impl for CoreWebView2EnvironmentOptions_Impl {
    fn AdditionalBrowserArguments(&self, result: *mut PWSTR) -> Result<()> {
        write_pwstr(result, &self.additional_browser_arguments.borrow())
    }
    fn SetAdditionalBrowserArguments(&self, value: &PCWSTR) -> Result<()> {
        self.set_additional_browser_arguments(string_from_pcwstr(value));
        Ok(())
    }
    fn Language(&self, result: *mut PWSTR) -> Result<()> {
        write_pwstr(result, &self.language.borrow())
    }
    fn SetLanguage(&self, value: &PCWSTR) -> Result<()> {
        self.set_language(string_from_pcwstr(value));
        Ok(())
    }
    fn TargetCompatibleBrowserVersion(&self, result: *mut PWSTR) -> Result<()> {
        write_pwstr(result, &self.target_compatible_browser_version.borrow())
    }
    fn SetTargetCompatibleBrowserVersion(&self, value: &PCWSTR) -> Result<()> {
        *self.target_compatible_browser_version.borrow_mut() = string_from_pcwstr(value);
        Ok(())
    }
    fn AllowSingleSignOnUsingOSPrimaryAccount(&self, result: *mut BOOL) -> Result<()> {
        write_val(
            result,
            self.allow_single_sign_on_using_os_primary_account
                .get()
                .into(),
        )
    }
    fn SetAllowSingleSignOnUsingOSPrimaryAccount(&self, value: BOOL) -> Result<()> {
        self.allow_single_sign_on_using_os_primary_account
            .set(value.as_bool());
        Ok(())
    }
}

impl ICoreWebView2EnvironmentOptions2_Impl for CoreWebView2EnvironmentOptions_Impl {
    fn ExclusiveUserDataFolderAccess(&self, value: *mut BOOL) -> Result<()> {
        write_val(value, self.exclusive_user_data_folder_access.get().into())
    }
    fn SetExclusiveUserDataFolderAccess(&self, value: BOOL) -> Result<()> {
        self.exclusive_user_data_folder_access.set(value.as_bool());
        Ok(())
    }
}

impl ICoreWebView2EnvironmentOptions3_Impl for CoreWebView2EnvironmentOptions_Impl {
    fn IsCustomCrashReportingEnabled(&self, value: *mut BOOL) -> Result<()> {
        write_val(value, self.is_custom_crash_reporting_enabled.get().into())
    }
    fn SetIsCustomCrashReportingEnabled(&self, value: BOOL) -> Result<()> {
        self.is_custom_crash_reporting_enabled.set(value.as_bool());
        Ok(())
    }
}

impl ICoreWebView2EnvironmentOptions4_Impl for CoreWebView2EnvironmentOptions_Impl {
    fn GetCustomSchemeRegistrations(
        &self,
        count: *mut u32,
        results: *mut *mut *mut c_void,
    ) -> HRESULT {
        if count.is_null() || results.is_null() {
            return E_POINTER;
        }
        unsafe {
            *count = 0;
            *results = core::ptr::null_mut();
        }
        S_OK
    }
    fn SetCustomSchemeRegistrations(&self, _count: u32, _values: *const *mut c_void) -> HRESULT {
        S_OK
    }
}

impl ICoreWebView2EnvironmentOptions5_Impl for CoreWebView2EnvironmentOptions_Impl {
    fn EnableTrackingPrevention(&self, value: *mut BOOL) -> Result<()> {
        write_val(value, self.enable_tracking_prevention.get().into())
    }
    fn SetEnableTrackingPrevention(&self, value: BOOL) -> Result<()> {
        self.enable_tracking_prevention.set(value.as_bool());
        Ok(())
    }
}

impl ICoreWebView2EnvironmentOptions6_Impl for CoreWebView2EnvironmentOptions_Impl {
    fn AreBrowserExtensionsEnabled(&self, value: *mut BOOL) -> Result<()> {
        write_val(value, self.are_browser_extensions_enabled.get().into())
    }
    fn SetAreBrowserExtensionsEnabled(&self, value: BOOL) -> Result<()> {
        self.are_browser_extensions_enabled.set(value.as_bool());
        Ok(())
    }
}

impl ICoreWebView2EnvironmentOptions7_Impl for CoreWebView2EnvironmentOptions_Impl {
    fn ChannelSearchKind(&self, value: *mut COREWEBVIEW2_CHANNEL_SEARCH_KIND) -> Result<()> {
        write_val(value, self.channel_search_kind.get())
    }
    fn SetChannelSearchKind(&self, value: COREWEBVIEW2_CHANNEL_SEARCH_KIND) -> Result<()> {
        self.channel_search_kind.set(value);
        Ok(())
    }
    fn ReleaseChannels(&self, value: *mut COREWEBVIEW2_RELEASE_CHANNELS) -> Result<()> {
        write_val(value, self.release_channels.get())
    }
    fn SetReleaseChannels(&self, value: COREWEBVIEW2_RELEASE_CHANNELS) -> Result<()> {
        self.release_channels.set(value);
        Ok(())
    }
}

impl ICoreWebView2EnvironmentOptions8_Impl for CoreWebView2EnvironmentOptions_Impl {
    fn ScrollBarStyle(&self, value: *mut COREWEBVIEW2_SCROLLBAR_STYLE) -> Result<()> {
        write_val(value, self.scroll_bar_style.get())
    }
    fn SetScrollBarStyle(&self, value: COREWEBVIEW2_SCROLLBAR_STYLE) -> Result<()> {
        self.scroll_bar_style.set(value);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wv2::take_pwstr;
    use windows_core::Interface;

    #[test]
    fn options_qi_and_roundtrip() {
        let raw = CoreWebView2EnvironmentOptions::default();
        raw.set_additional_browser_arguments("--disk-cache-size=1".into());
        raw.set_language("vi-VN".into());
        raw.set_are_browser_extensions_enabled(true);
        raw.set_scroll_bar_style(COREWEBVIEW2_SCROLLBAR_STYLE_FLUENT_OVERLAY);

        let opts: ICoreWebView2EnvironmentOptions = raw.into();
        let o6: ICoreWebView2EnvironmentOptions6 = opts.cast().unwrap();
        let o7: ICoreWebView2EnvironmentOptions7 = opts.cast().unwrap();
        let o8: ICoreWebView2EnvironmentOptions8 = opts.cast().unwrap();
        let o4: ICoreWebView2EnvironmentOptions4 = opts.cast().unwrap();

        let (mut ext, mut sb, mut kind, mut ch) = (
            BOOL(0),
            COREWEBVIEW2_SCROLLBAR_STYLE::default(),
            COREWEBVIEW2_CHANNEL_SEARCH_KIND::default(),
            COREWEBVIEW2_RELEASE_CHANNELS::default(),
        );
        let (mut cnt, mut ptr) = (99u32, core::ptr::null_mut());
        unsafe {
            assert_eq!((o6.vtable().AreBrowserExtensionsEnabled)(o6.as_raw(), &mut ext), S_OK);
            assert!(ext.as_bool());
            assert_eq!((o8.vtable().ScrollBarStyle)(o8.as_raw(), &mut sb), S_OK);
            assert_eq!(sb, COREWEBVIEW2_SCROLLBAR_STYLE_FLUENT_OVERLAY);
            assert!(o7.ChannelSearchKind(&mut kind).is_ok());
            assert_eq!(kind, COREWEBVIEW2_CHANNEL_SEARCH_KIND_MOST_STABLE);
            assert!(o7.ReleaseChannels(&mut ch).is_ok());
            assert_eq!(
                ch,
                COREWEBVIEW2_RELEASE_CHANNELS_STABLE
                    | COREWEBVIEW2_RELEASE_CHANNELS_BETA
                    | COREWEBVIEW2_RELEASE_CHANNELS_DEV
                    | COREWEBVIEW2_RELEASE_CHANNELS_CANARY
            );
            assert_eq!(
                (o4.vtable().GetCustomSchemeRegistrations)(o4.as_raw(), &mut cnt, &mut ptr),
                S_OK
            );
            assert_eq!(cnt, 0);
            assert!(ptr.is_null());

            let mut p = PWSTR::null();
            assert_eq!((opts.vtable().Language)(opts.as_raw(), &mut p), S_OK);
            assert_eq!(take_pwstr(p), "vi-VN");
            let mut a = PWSTR::null();
            assert_eq!(
                (opts.vtable().AdditionalBrowserArguments)(opts.as_raw(), &mut a),
                S_OK
            );
            assert_eq!(take_pwstr(a), "--disk-cache-size=1");
        }
    }
}
