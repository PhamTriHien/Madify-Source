#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals, dead_code)]

mod com;
mod handlers;
mod loader;
mod options;

pub use com::*;
pub use handlers::*;
pub use loader::*;
pub use options::*;

use windows::Win32::Globalization::lstrlenW;
use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree};
use windows_core::{PCWSTR, PWSTR};

pub fn string_from_pcwstr(source: &PCWSTR) -> String {
    if source.0.is_null() {
        return String::new();
    }
    unsafe {
        let len = lstrlenW(*source);
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(source.0, len as usize))
    }
}

pub fn take_pwstr(source: PWSTR) -> String {
    if source.0.is_null() {
        return String::new();
    }
    let text = string_from_pcwstr(&PCWSTR::from_raw(source.0));
    unsafe { CoTaskMemFree(Some(source.0 as *const _)) };
    text
}

pub fn pwstr_from_str(source: &str) -> PWSTR {
    if source.is_empty() {
        return PWSTR::null();
    }
    let encoded: Vec<u16> = source.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = encoded.len() * core::mem::size_of::<u16>();
    unsafe {
        let buf = CoTaskMemAlloc(bytes) as *mut u16;
        if buf.is_null() {
            return PWSTR::null();
        }
        core::ptr::copy_nonoverlapping(encoded.as_ptr(), buf, encoded.len());
        PWSTR::from_raw(buf)
    }
}
