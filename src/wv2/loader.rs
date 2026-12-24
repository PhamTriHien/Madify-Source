use super::com::*;
use super::{pwstr_from_str, string_from_pcwstr};
use core::ffi::c_void;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    E_INVALIDARG, E_POINTER, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, FreeLibrary, S_OK,
};
use windows::Win32::Storage::FileSystem::{
    GetFileAttributesW, GetFileVersionInfoSizeW, GetFileVersionInfoW, INVALID_FILE_ATTRIBUTES,
    VerQueryValueW, VS_FIXEDFILEINFO,
};
use windows::Win32::Storage::Packaging::Appx::{
    GetCurrentApplicationUserModelId, GetCurrentPackageInfo, PACKAGE_FILTER_HEAD, PACKAGE_INFO,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_READ, KEY_WOW64_32KEY,
    RegCloseKey, RegGetValueW, RegOpenKeyExW, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::GetCurrentProcessExplicitAppUserModelID;
use windows_core::{BOOL, HRESULT, HSTRING, IUnknownImpl, Interface, PCWSTR, PWSTR, Param, Result, implement, s, w};

const MIN_VERSION: [u32; 4] = [86, 0, 616, 0];

const RUNTIME_INSTALLED: u32 = 0;
const RUNTIME_REDISTRIBUTABLE: u32 = 1;

#[cfg(any(target_arch = "x86_64", target_arch = "arm64ec"))]
const EMBEDDED_DLL_SUBPATH: &str = r"EBWebView\x64\EmbeddedBrowserWebView.dll";
#[cfg(target_arch = "x86")]
const EMBEDDED_DLL_SUBPATH: &str = r"EBWebView\x86\EmbeddedBrowserWebView.dll";
#[cfg(target_arch = "aarch64")]
const EMBEDDED_DLL_SUBPATH: &str = r"EBWebView\arm64\EmbeddedBrowserWebView.dll";

struct Channel {
    suffix: &'static str,
    guid: &'static str,
    pfn: &'static str,
    mask: COREWEBVIEW2_RELEASE_CHANNELS,
}

const CHANNELS: [Channel; 5] = [
    Channel {
        suffix: "",
        guid: "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
        pfn: "Microsoft.WebView2Runtime.Stable_8wekyb3d8bbwe",
        mask: COREWEBVIEW2_RELEASE_CHANNELS_STABLE,
    },
    Channel {
        suffix: "beta",
        guid: "{2CD8A007-E189-409D-A2C8-9AF4EF3C72AA}",
        pfn: "Microsoft.WebView2Runtime.Beta_8wekyb3d8bbwe",
        mask: COREWEBVIEW2_RELEASE_CHANNELS_BETA,
    },
    Channel {
        suffix: "dev",
        guid: "{0D50BFEC-CD6A-4F9A-964C-C7416E3ACB10}",
        pfn: "Microsoft.WebView2Runtime.Dev_8wekyb3d8bbwe",
        mask: COREWEBVIEW2_RELEASE_CHANNELS_DEV,
    },
    Channel {
        suffix: "canary",
        guid: "{65C35B14-6C1D-4122-AC46-7148CC9D6497}",
        pfn: "Microsoft.WebView2Runtime.Canary_8wekyb3d8bbwe",
        mask: COREWEBVIEW2_RELEASE_CHANNELS_CANARY,
    },
    Channel {
        suffix: "internal",
        guid: "{BE59E8FD-089A-411B-A3B0-051D9E417818}",
        pfn: "Microsoft.WebView2Runtime.Internal_8wekyb3d8bbwe",
        mask: COREWEBVIEW2_RELEASE_CHANNELS_CANARY,
    },
];

const POLICY_KEY_BASE: &str = r"Software\Policies\Microsoft\Edge\WebView2\";
const LOADER_OVERRIDE_BASE: &str =
    r"Software\Policies\Microsoft\EmbeddedBrowserWebView\LoaderOverride\";

type CreateEnvInternalFn =
    unsafe extern "system" fn(BOOL, u32, PCWSTR, *mut c_void, *mut c_void) -> HRESULT;
type DllCanUnloadNowFn = unsafe extern "system" fn() -> HRESULT;

#[derive(Clone)]
struct EnvParams {
    browser_folder: Option<PathBuf>,
    user_data_folder: Option<String>,
    options: Option<ICoreWebView2EnvironmentOptions>,
    search_kind: COREWEBVIEW2_CHANNEL_SEARCH_KIND,
    release_channels: COREWEBVIEW2_RELEASE_CHANNELS,
}

#[implement(ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler)]
struct RetryHandler {
    params: EnvParams,
    original: ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler,
    retries: Cell<u8>,
}

impl ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler_Impl for RetryHandler_Impl {
    fn Invoke(
        &self,
        hr: HRESULT,
        env: windows_core::Ref<'_, ICoreWebView2Environment>,
    ) -> Result<()> {
        if hr.is_ok() || self.retries.get() == 0 {
            let mut final_hr = hr;
            let forwarded = if let Some(e) = env.cloned() {
                match e.cast::<ICoreWebView2Environment>() {
                    Ok(qi) => Some(qi),
                    Err(err) => {
                        final_hr = err.code();
                        None
                    }
                }
            } else {
                None
            };
            let _ = unsafe { self.original.Invoke(final_hr, forwarded.as_ref()) };
            return Ok(());
        }
        self.retries.set(self.retries.get() - 1);
        let me: ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler =
            self.to_interface();
        if let Err(err) = try_create_environment(&self.params, &me) {
            let _ = unsafe { self.original.Invoke(err.code(), None) };
        }
        Ok(())
    }
}

pub fn parse_version(s: &str) -> Option<[u32; 4]> {
    let mut parts = s.trim().split('.');
    let mut out = [0u32; 4];
    for slot in &mut out {
        let seg = parts.next()?;
        if seg.is_empty() {
            return None;
        }
        *slot = seg.parse::<u32>().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

pub fn compare_browser_versions(v1: &str, v2: &str) -> Result<i32> {
    let a = parse_version(v1).ok_or_else(|| windows_core::Error::from(E_INVALIDARG))?;
    let b = parse_version(v2).ok_or_else(|| windows_core::Error::from(E_INVALIDARG))?;
    Ok(match a.cmp(&b) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    })
}

fn is_compatible_version(v: [u32; 4]) -> bool {
    v >= MIN_VERSION
}

fn reg_get_string(root: HKEY, subkey: &str, value_name: &str, wow64_32: bool) -> Option<String> {
    let mut flags = KEY_READ;
    if wow64_32 {
        flags |= KEY_WOW64_32KEY;
    }
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(root, &HSTRING::from(subkey), None, flags, &mut hkey) }.is_err() {
        return None;
    }
    let name = HSTRING::from(value_name);
    let mut bytes = 0u32;
    let status = unsafe {
        RegGetValueW(hkey, None, &name, RRF_RT_REG_SZ, None, None, Some(&mut bytes))
    };
    let out = if status.is_ok() && bytes >= 2 {
        let mut buf = vec![0u16; (bytes as usize + 1) / 2];
        let mut actual = (buf.len() * 2) as u32;
        if unsafe {
            RegGetValueW(
                hkey,
                None,
                &name,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut c_void),
                Some(&mut actual),
            )
        }
        .is_ok()
        {
            let chars = (actual as usize / 2).min(buf.len());
            let end = buf[..chars].iter().position(|&c| c == 0).unwrap_or(chars);
            Some(String::from_utf16_lossy(&buf[..end]))
        } else {
            None
        }
    } else {
        None
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    out
}

fn reg_get_override_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(root, &HSTRING::from(subkey), None, KEY_QUERY_VALUE, &mut hkey)
    }
    .is_err()
    {
        return None;
    }
    let name = HSTRING::from(value_name);
    let mut bytes = 0u32;
    let out = if unsafe {
        RegGetValueW(hkey, None, &name, RRF_RT_REG_SZ, None, None, Some(&mut bytes))
    }
    .is_ok()
        && bytes >= 2
    {
        let mut buf = vec![0u16; (bytes as usize + 1) / 2];
        let mut actual = (buf.len() * 2) as u32;
        if unsafe {
            RegGetValueW(
                hkey,
                None,
                &name,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut c_void),
                Some(&mut actual),
            )
        }
        .is_ok()
        {
            let chars = (actual as usize / 2).min(buf.len());
            let end = buf[..chars].iter().position(|&c| c == 0).unwrap_or(chars);
            Some(String::from_utf16_lossy(&buf[..end]))
        } else {
            None
        }
    } else {
        None
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    out
}

fn reg_get_override_u32(root: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(root, &HSTRING::from(subkey), None, KEY_QUERY_VALUE, &mut hkey)
    }
    .is_err()
    {
        return None;
    }
    let name = HSTRING::from(value_name);
    let mut val = 0u32;
    let mut sz = core::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegGetValueW(
            hkey,
            None,
            &name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut c_void),
            Some(&mut sz),
        )
    }
    .is_ok();
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if ok {
        Some(val)
    } else {
        reg_get_override_string(root, subkey, value_name).and_then(|s| s.trim().parse::<u32>().ok())
    }
}

fn current_exe_path() -> Option<PathBuf> {
    let mut buf = vec![0u16; 260];
    loop {
        let len = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            return Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
        }
        if buf.len() >= 32_768 {
            return None;
        }
        buf.resize(buf.len() * 2, 0);
    }
}

fn current_app_user_model_id() -> Option<String> {
    let mut len = 0u32;
    let r = unsafe { GetCurrentApplicationUserModelId(&mut len, None) };
    if r == ERROR_INSUFFICIENT_BUFFER && len > 0 {
        let mut buf = vec![0u16; len as usize];
        if unsafe { GetCurrentApplicationUserModelId(&mut len, Some(PWSTR(buf.as_mut_ptr()))) }
            .is_ok()
        {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return Some(String::from_utf16_lossy(&buf[..end]));
        }
    }
    if let Ok(pw) = unsafe { GetCurrentProcessExplicitAppUserModelID() } {
        let s = string_from_pcwstr(&PCWSTR::from_raw(pw.0));
        unsafe { CoTaskMemFree(Some(pw.0 as *const c_void)) };
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

fn query_policy_or_loader_str(key: &str, aum_id: Option<&str>, exe_name: Option<&str>) -> Option<String> {
    let targets: Vec<&str> = aum_id
        .into_iter()
        .chain(exe_name)
        .chain(core::iter::once("*"))
        .collect();
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let policy_subkey = format!("{POLICY_KEY_BASE}{key}");
        for t in &targets {
            if let Some(v) = reg_get_override_string(root, &policy_subkey, t) {
                return Some(v);
            }
        }
        for t in &targets {
            let loader_subkey = format!("{LOADER_OVERRIDE_BASE}{t}");
            if let Some(v) = reg_get_override_string(root, &loader_subkey, key) {
                return Some(v);
            }
        }
    }
    None
}

fn query_policy_or_loader_u32(key: &str, aum_id: Option<&str>, exe_name: Option<&str>) -> Option<u32> {
    let targets: Vec<&str> = aum_id
        .into_iter()
        .chain(exe_name)
        .chain(core::iter::once("*"))
        .collect();
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let policy_subkey = format!("{POLICY_KEY_BASE}{key}");
        for t in &targets {
            if let Some(v) = reg_get_override_u32(root, &policy_subkey, t) {
                return Some(v);
            }
        }
        for t in &targets {
            let loader_subkey = format!("{LOADER_OVERRIDE_BASE}{t}");
            if let Some(v) = reg_get_override_u32(root, &loader_subkey, key) {
                return Some(v);
            }
        }
    }
    None
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn resolve_overrides(params: &mut EnvParams) {
    if let Some(opts) = &params.options {
        if let Ok(o7) = opts.cast::<ICoreWebView2EnvironmentOptions7>() {
            let mut kind = COREWEBVIEW2_CHANNEL_SEARCH_KIND::default();
            if unsafe { o7.ChannelSearchKind(&mut kind) }.is_ok() {
                params.search_kind = kind;
            }
            let mut ch = COREWEBVIEW2_RELEASE_CHANNELS::default();
            if unsafe { o7.ReleaseChannels(&mut ch) }.is_ok() {
                params.release_channels = ch;
            }
        }
    }

    let aum_id = current_app_user_model_id();
    let exe_name = current_exe_path()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));

    if let Some(v) = env_var("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER").or_else(|| {
        query_policy_or_loader_str("browserExecutableFolder", aum_id.as_deref(), exe_name.as_deref())
    }) {
        params.browser_folder = Some(PathBuf::from(v));
    }
    if let Some(v) = env_var("WEBVIEW2_USER_DATA_FOLDER").or_else(|| {
        query_policy_or_loader_str("userDataFolder", aum_id.as_deref(), exe_name.as_deref())
    }) {
        params.user_data_folder = Some(v);
    }
    if let Some(v) = env_var("WEBVIEW2_RELEASE_CHANNEL_PREFERENCE")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .or_else(|| {
            query_policy_or_loader_u32(
                "releaseChannelPreference",
                aum_id.as_deref(),
                exe_name.as_deref(),
            )
        })
    {
        if v == 1 {
            params.search_kind = COREWEBVIEW2_CHANNEL_SEARCH_KIND_LEAST_STABLE;
        }
    }
    if let Some(v) = env_var("WEBVIEW2_CHANNEL_SEARCH_KIND")
        .and_then(|s| s.trim().parse::<i32>().ok())
        .or_else(|| {
            query_policy_or_loader_u32("channelSearchKind", aum_id.as_deref(), exe_name.as_deref())
                .map(|n| n as i32)
        })
    {
        params.search_kind = COREWEBVIEW2_CHANNEL_SEARCH_KIND(v);
    }
    if let Some(v) = env_var("WEBVIEW2_RELEASE_CHANNELS")
        .and_then(|s| s.trim().parse::<i32>().ok())
        .or_else(|| {
            query_policy_or_loader_u32("releaseChannels", aum_id.as_deref(), exe_name.as_deref())
                .map(|n| n as i32)
        })
    {
        params.release_channels = COREWEBVIEW2_RELEASE_CHANNELS(v);
    }
}

fn dll_exists(path: &Path) -> bool {
    let attrs = unsafe { GetFileAttributesW(&HSTRING::from(path)) };
    attrs != INVALID_FILE_ATTRIBUTES
}

fn find_embedded_client_dll(folder: &Path) -> Result<PathBuf> {
    let raw = folder.to_string_lossy();
    let bytes = raw.as_bytes();
    let is_drive_rooted = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let is_unc = raw.starts_with(r"\\");
    let base = if is_drive_rooted || is_unc {
        folder.to_path_buf()
    } else {
        let exe = current_exe_path().ok_or_else(|| windows_core::Error::from(ERROR_FILE_NOT_FOUND))?;
        exe.parent()
            .ok_or_else(|| windows_core::Error::from(ERROR_FILE_NOT_FOUND))?
            .join(folder)
    };
    let dll = base.join(EMBEDDED_DLL_SUBPATH);
    if dll_exists(&dll) {
        Ok(dll)
    } else {
        Err(windows_core::Error::from(ERROR_FILE_NOT_FOUND))
    }
}

fn find_embedded_browser_version(dll_path: &Path) -> Result<String> {
    let path_h = HSTRING::from(dll_path);
    let mut handle = 0u32;
    let sz = unsafe { GetFileVersionInfoSizeW(&path_h, Some(&mut handle)) };
    if sz == 0 {
        return Err(windows_core::Error::from_thread());
    }
    let mut buf = vec![0u8; sz as usize];
    unsafe { GetFileVersionInfoW(&path_h, Some(handle), sz, buf.as_mut_ptr() as *mut c_void) }?;

    let mut ptr = core::ptr::null_mut();
    let mut len = 0u32;
    if unsafe {
        VerQueryValueW(
            buf.as_ptr() as *const c_void,
            w!(r"\StringFileInfo\040904B0\ProductVersion"),
            &mut ptr,
            &mut len,
        )
    }
    .as_bool()
        && !ptr.is_null()
        && len > 0
    {
        let s = string_from_pcwstr(&PCWSTR::from_raw(ptr as *const u16));
        if !s.is_empty() {
            return Ok(s);
        }
    }

    let (mut fptr, mut flen) = (core::ptr::null_mut(), 0u32);
    if unsafe {
        VerQueryValueW(buf.as_ptr() as *const c_void, w!(r"\"), &mut fptr, &mut flen)
    }
    .as_bool()
        && !fptr.is_null()
        && flen as usize >= core::mem::size_of::<VS_FIXEDFILEINFO>()
    {
        let info = unsafe { &*(fptr as *const VS_FIXEDFILEINFO) };
        let ms = info.dwProductVersionMS;
        let ls = info.dwProductVersionLS;
        return Ok(format!(
            "{}.{}.{}.{}",
            ms >> 16,
            ms & 0xffff,
            ls >> 16,
            ls & 0xffff
        ));
    }

    Err(windows_core::Error::from(ERROR_FILE_NOT_FOUND))
}

fn try_client_state(root: HKEY, guid: &str) -> Option<(PathBuf, String)> {
    let subkey = format!(r"Software\Microsoft\EdgeUpdate\ClientState\{guid}");
    let base = reg_get_string(root, &subkey, "EBWebView", true)?;
    let path = PathBuf::from(&base);
    let ver_str = path.file_name()?.to_string_lossy().into_owned();
    let ver = parse_version(&ver_str)?;
    if !is_compatible_version(ver) {
        return None;
    }
    let dll = path.join(EMBEDDED_DLL_SUBPATH);
    dll_exists(&dll).then_some((dll, ver_str))
}

fn try_clients(root: HKEY, guid: &str) -> Option<(PathBuf, String)> {
    let subkey = format!(r"Software\Microsoft\EdgeUpdate\Clients\{guid}");
    let loc = reg_get_string(root, &subkey, "location", true)?;
    let ver_str = reg_get_string(root, &subkey, "pv", true)?;
    let ver = parse_version(&ver_str)?;
    if !is_compatible_version(ver) {
        return None;
    }
    let dll = PathBuf::from(loc).join(&ver_str).join(EMBEDDED_DLL_SUBPATH);
    dll_exists(&dll).then_some((dll, ver_str))
}

fn try_appx_package(pfn: &str) -> Option<(PathBuf, String)> {
    let mut len = 0u32;
    let mut count = 0u32;
    if unsafe { GetCurrentPackageInfo(PACKAGE_FILTER_HEAD, &mut len, None, Some(&mut count)) }
        != ERROR_INSUFFICIENT_BUFFER
        || len == 0
    {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    if unsafe {
        GetCurrentPackageInfo(
            PACKAGE_FILTER_HEAD,
            &mut len,
            Some(buf.as_mut_ptr()),
            Some(&mut count),
        )
    }
        .is_err()
        || count == 0
    {
        return None;
    }
    let pkgs = unsafe { core::slice::from_raw_parts(buf.as_ptr() as *const PACKAGE_INFO, count as usize) };
    for pkg in pkgs {
        let name = string_from_pcwstr(&PCWSTR::from_raw(pkg.packageFamilyName.0));
        if !name.eq_ignore_ascii_case(pfn) {
            continue;
        }
        let v = unsafe { pkg.packageId.version.Anonymous.Anonymous };
        let ver = [v.Major as u32, v.Minor as u32, v.Build as u32, v.Revision as u32];
        if !is_compatible_version(ver) {
            continue;
        }
        let base = string_from_pcwstr(&PCWSTR::from_raw(pkg.path.0));
        let dll = PathBuf::from(base).join(EMBEDDED_DLL_SUBPATH);
        if dll_exists(&dll) {
            return Some((dll, format!("{}.{}.{}.{}", ver[0], ver[1], ver[2], ver[3])));
        }
    }
    None
}

fn find_installed_client_dll(
    search_kind: COREWEBVIEW2_CHANNEL_SEARCH_KIND,
    release_channels: COREWEBVIEW2_RELEASE_CHANNELS,
) -> Result<(PathBuf, String, &'static str)> {
    let least_stable = search_kind == COREWEBVIEW2_CHANNEL_SEARCH_KIND_LEAST_STABLE;
    for step in 0..CHANNELS.len() {
        let idx = if least_stable {
            CHANNELS.len() - 1 - step
        } else {
            step
        };
        let ch = &CHANNELS[idx];
        if (release_channels & ch.mask).0 == 0 {
            continue;
        }
        if let Some((dll, ver)) = try_client_state(HKEY_CURRENT_USER, ch.guid)
            .or_else(|| try_client_state(HKEY_LOCAL_MACHINE, ch.guid))
            .or_else(|| try_clients(HKEY_CURRENT_USER, ch.guid))
            .or_else(|| try_clients(HKEY_LOCAL_MACHINE, ch.guid))
            .or_else(|| try_appx_package(ch.pfn))
        {
            return Ok((dll, ver, ch.suffix));
        }
    }
    Err(windows_core::Error::from(ERROR_FILE_NOT_FOUND))
}

fn create_with_client_dll(
    dll_path: &Path,
    runtime_type: u32,
    user_data_folder: Option<&str>,
    options: Option<&ICoreWebView2EnvironmentOptions>,
    handler: &ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler,
) -> Result<()> {
    let hmod = unsafe { LoadLibraryW(&HSTRING::from(dll_path)) }?;
    let proc_ptr =
        unsafe { GetProcAddress(hmod, s!("CreateWebViewEnvironmentWithOptionsInternal")) };
    let Some(proc_ptr) = proc_ptr else {
        let err = windows_core::Error::from_thread();
        unsafe {
            let _ = FreeLibrary(hmod);
        }
        return Err(err);
    };
    let create_fn: CreateEnvInternalFn = unsafe { core::mem::transmute(proc_ptr) };
    let user_data_h = user_data_folder.map(HSTRING::from);
    let user_data_pcwstr = user_data_h
        .as_ref()
        .map_or(PCWSTR::null(), |h| PCWSTR::from_raw(h.as_ptr()));
    let opts_raw = options.map_or(core::ptr::null_mut(), Interface::as_raw);
    let hr = unsafe {
        create_fn(
            BOOL(1),
            runtime_type,
            user_data_pcwstr,
            opts_raw,
            Interface::as_raw(handler),
        )
    };
    if let Some(unload_ptr) = unsafe { GetProcAddress(hmod, s!("DllCanUnloadNow")) } {
        let can_unload: DllCanUnloadNowFn = unsafe { core::mem::transmute(unload_ptr) };
        if unsafe { can_unload() } == S_OK {
            unsafe {
                let _ = FreeLibrary(hmod);
            }
        }
    }
    hr.ok()
}

fn try_create_environment(
    params: &EnvParams,
    handler: &ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler,
) -> Result<()> {
    let (dll_path, runtime_type) = match &params.browser_folder {
        Some(folder) => (find_embedded_client_dll(folder)?, RUNTIME_REDISTRIBUTABLE),
        None => {
            let (dll, _, _) =
                find_installed_client_dll(params.search_kind, params.release_channels)?;
            (dll, RUNTIME_INSTALLED)
        }
    };
    create_with_client_dll(
        &dll_path,
        runtime_type,
        params.user_data_folder.as_deref(),
        params.options.as_ref(),
        handler,
    )
}

pub unsafe fn CreateCoreWebView2EnvironmentWithOptions<P0, P1, P2, P3>(
    browser_executable_folder: P0,
    user_data_folder: P1,
    environment_options: P2,
    environment_created_handler: P3,
) -> Result<()>
where
    P0: Param<PCWSTR>,
    P1: Param<PCWSTR>,
    P2: Param<ICoreWebView2EnvironmentOptions>,
    P3: Param<ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler>,
{
    let handler_raw = environment_created_handler.param().abi();
    if handler_raw.is_null() {
        return Err(windows_core::Error::from(E_POINTER));
    }
    let original = ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler::from_raw_borrowed(
        &handler_raw,
    )
    .ok_or_else(|| windows_core::Error::from(E_POINTER))?
    .clone();

    let browser_str = string_from_pcwstr(&browser_executable_folder.param().abi());
    let user_data_str = string_from_pcwstr(&user_data_folder.param().abi());
    let opts_raw = environment_options.param().abi();
    let options = ICoreWebView2EnvironmentOptions::from_raw_borrowed(&opts_raw).cloned();

    let mut params = EnvParams {
        browser_folder: (!browser_str.is_empty()).then(|| PathBuf::from(browser_str)),
        user_data_folder: (!user_data_str.is_empty()).then_some(user_data_str),
        options,
        search_kind: COREWEBVIEW2_CHANNEL_SEARCH_KIND_MOST_STABLE,
        release_channels: COREWEBVIEW2_RELEASE_CHANNELS_STABLE
            | COREWEBVIEW2_RELEASE_CHANNELS_BETA
            | COREWEBVIEW2_RELEASE_CHANNELS_DEV
            | COREWEBVIEW2_RELEASE_CHANNELS_CANARY,
    };
    resolve_overrides(&mut params);

    let retry: ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler = RetryHandler {
        params: params.clone(),
        original,
        retries: Cell::new(1),
    }
    .into();
    try_create_environment(&params, &retry)
}

pub unsafe fn GetAvailableCoreWebView2BrowserVersionString<P0>(
    browser_executable_folder: P0,
    version_info: *mut PWSTR,
) -> Result<()>
where
    P0: Param<PCWSTR>,
{
    if version_info.is_null() {
        return Err(windows_core::Error::from(E_POINTER));
    }
    *version_info = PWSTR::null();

    let browser_str = string_from_pcwstr(&browser_executable_folder.param().abi());
    let mut params = EnvParams {
        browser_folder: (!browser_str.is_empty()).then(|| PathBuf::from(browser_str)),
        user_data_folder: None,
        options: None,
        search_kind: COREWEBVIEW2_CHANNEL_SEARCH_KIND_MOST_STABLE,
        release_channels: COREWEBVIEW2_RELEASE_CHANNELS_STABLE
            | COREWEBVIEW2_RELEASE_CHANNELS_BETA
            | COREWEBVIEW2_RELEASE_CHANNELS_DEV
            | COREWEBVIEW2_RELEASE_CHANNELS_CANARY,
    };
    resolve_overrides(&mut params);

    let full = match &params.browser_folder {
        Some(folder) => {
            let dll = find_embedded_client_dll(folder)?;
            find_embedded_browser_version(&dll)?
        }
        None => {
            let (_, ver, suffix) =
                find_installed_client_dll(params.search_kind, params.release_channels)?;
            if suffix.is_empty() {
                ver
            } else {
                format!("{ver} {suffix}")
            }
        }
    };
    *version_info = pwstr_from_str(&full);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wv2::take_pwstr;

    #[test]
    fn version_parsing_and_comparison() {
        assert_eq!(parse_version("154.0.4258.62"), Some([154, 0, 4258, 62]));
        assert_eq!(parse_version("86.0.616.0"), Some([86, 0, 616, 0]));
        assert_eq!(parse_version("1.2.3"), None);
        assert_eq!(parse_version("1.2.3.4.5"), None);
        assert_eq!(parse_version("1.a.3.4"), None);
        assert_eq!(compare_browser_versions("1.0.0.0", "1.0.0.0").unwrap(), 0);
        assert_eq!(compare_browser_versions("1.0.0.0", "1.0.1.0").unwrap(), -1);
        assert_eq!(compare_browser_versions("2.0.0.0", "1.9.9.9").unwrap(), 1);
        assert!(compare_browser_versions("bad", "1.0.0.0").is_err());
        assert!(is_compatible_version([86, 0, 616, 0]));
        assert!(!is_compatible_version([86, 0, 615, 99]));
        assert!(is_compatible_version([154, 0, 4258, 62]));
    }

    #[test]
    fn detects_installed_runtime_version() {
        let mut p = PWSTR::null();
        let res = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut p) };
        res.expect("WebView2 Runtime must be discoverable on this machine");
        let ver = take_pwstr(p);
        let numeric = ver.split(' ').next().unwrap_or("");
        let parsed = parse_version(numeric).expect("runtime version must parse as 4-part version");
        assert!(is_compatible_version(parsed), "unexpected version: {ver}");
    }
}
