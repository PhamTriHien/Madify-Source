use std::ffi::{c_char, c_void, CString};
use std::ptr;
use std::sync::OnceLock;
use windows::core::{s, w};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

const U_ZERO_ERROR: i32 = 0;
const U_BUFFER_OVERFLOW_ERROR: i32 = 15;

const UNUM_DECIMAL: i32 = 1;
const UNUM_CURRENCY: i32 = 2;
const UNUM_PERCENT: i32 = 3;
const UNUM_SCIENTIFIC: i32 = 4;

const UNUM_GROUPING_USED: i32 = 1;
const UNUM_MIN_INTEGER_DIGITS: i32 = 4;
const UNUM_MAX_FRACTION_DIGITS: i32 = 6;
const UNUM_MIN_FRACTION_DIGITS: i32 = 7;

const UNUM_CURRENCY_CODE: i32 = 5;

const UDAT_FULL: i32 = 0;
const UDAT_LONG: i32 = 1;
const UDAT_MEDIUM: i32 = 2;
const UDAT_SHORT: i32 = 3;
const UDAT_NONE: i32 = -1;
const UDAT_PATTERN: i32 = -2;

const UCOL_PRIMARY: i32 = 0;
const UCOL_SECONDARY: i32 = 1;
const UCOL_TERTIARY: i32 = 2;
const UCOL_OFF: i32 = 16;
const UCOL_ON: i32 = 17;
const UCOL_CASE_LEVEL: i32 = 3;
const UCOL_NUMERIC_COLLATION: i32 = 7;

const UPLURAL_TYPE_CARDINAL: i32 = 0;
const UPLURAL_TYPE_ORDINAL: i32 = 1;

const UBRK_CHARACTER: i32 = 0;
const UBRK_WORD: i32 = 1;
const UBRK_SENTENCE: i32 = 3;
const UBRK_DONE: i32 = -1;
const UBRK_WORD_NONE_LIMIT: i32 = 100;

const ULISTFMT_TYPE_AND: i32 = 0;
const ULISTFMT_TYPE_OR: i32 = 1;
const ULISTFMT_TYPE_UNITS: i32 = 2;
const ULISTFMT_WIDTH_WIDE: i32 = 0;
const ULISTFMT_WIDTH_SHORT: i32 = 1;
const ULISTFMT_WIDTH_NARROW: i32 = 2;

const UDAT_STYLE_LONG: i32 = 0;
const UDAT_STYLE_SHORT: i32 = 1;
const UDAT_STYLE_NARROW: i32 = 2;
const UDISPCTX_CAPITALIZATION_NONE: i32 = 256;

const UDAT_REL_UNIT_YEAR: i32 = 0;
const UDAT_REL_UNIT_QUARTER: i32 = 1;
const UDAT_REL_UNIT_MONTH: i32 = 2;
const UDAT_REL_UNIT_WEEK: i32 = 3;
const UDAT_REL_UNIT_DAY: i32 = 4;
const UDAT_REL_UNIT_HOUR: i32 = 5;
const UDAT_REL_UNIT_MINUTE: i32 = 6;
const UDAT_REL_UNIT_SECOND: i32 = 7;

#[repr(C)]
struct UCollator {
    _data: [u8; 0],
}

#[repr(C)]
struct UNumberFormat {
    _data: [u8; 0],
}

#[repr(C)]
struct UDateFormat {
    _data: [u8; 0],
}

#[repr(C)]
struct UDateTimePatternGenerator {
    _data: [u8; 0],
}

#[repr(C)]
struct UPluralRules {
    _data: [u8; 0],
}

#[repr(C)]
struct UBreakIterator {
    _data: [u8; 0],
}

#[repr(C)]
struct UListFormatter {
    _data: [u8; 0],
}

#[repr(C)]
struct URelativeDateTimeFormatter {
    _data: [u8; 0],
}

struct IcuGuard<T> {
    ptr: *mut T,
    close: unsafe extern "C" fn(*mut T),
}

impl<T> IcuGuard<T> {
    #[inline]
    fn new(ptr: *mut T, close: unsafe extern "C" fn(*mut T)) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self { ptr, close })
        }
    }

    #[inline]
    fn as_ptr(&self) -> *mut T {
        self.ptr
    }

    #[inline]
    fn as_const_ptr(&self) -> *const T {
        self.ptr as *const T
    }
}

impl<T> Drop for IcuGuard<T> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.close)(self.ptr) };
        }
    }
}

struct IcuApi {
    uloc_canonicalize: unsafe extern "C" fn(*const c_char, *mut c_char, i32, *mut i32) -> i32,

    ucol_open: unsafe extern "C" fn(*const c_char, *mut i32) -> *mut UCollator,
    ucol_set_strength: unsafe extern "C" fn(*mut UCollator, i32),
    ucol_set_attribute: unsafe extern "C" fn(*mut UCollator, i32, i32, *mut i32),
    ucol_strcoll: unsafe extern "C" fn(*const UCollator, *const u16, i32, *const u16, i32) -> i32,
    ucol_close: unsafe extern "C" fn(*mut UCollator),

    unum_open: unsafe extern "C" fn(
        i32,
        *const u16,
        i32,
        *const c_char,
        *mut c_void,
        *mut i32,
    ) -> *mut UNumberFormat,
    unum_set_attribute: unsafe extern "C" fn(*mut UNumberFormat, i32, i32),
    unum_set_text_attribute:
        unsafe extern "C" fn(*mut UNumberFormat, i32, *const u16, i32, *mut i32),
    unum_format_double:
        unsafe extern "C" fn(*const UNumberFormat, f64, *mut u16, i32, *mut c_void, *mut i32)
            -> i32,
    unum_format_double_currency: unsafe extern "C" fn(
        *const UNumberFormat,
        f64,
        *mut u16,
        *mut u16,
        i32,
        *mut c_void,
        *mut i32,
    ) -> i32,
    unum_close: unsafe extern "C" fn(*mut UNumberFormat),

    udatpg_open: unsafe extern "C" fn(*const c_char, *mut i32) -> *mut UDateTimePatternGenerator,
    udatpg_get_best_pattern: unsafe extern "C" fn(
        *mut UDateTimePatternGenerator,
        *const u16,
        i32,
        *mut u16,
        i32,
        *mut i32,
    ) -> i32,
    udatpg_close: unsafe extern "C" fn(*mut UDateTimePatternGenerator),
    udat_open: unsafe extern "C" fn(
        i32,
        i32,
        *const c_char,
        *const u16,
        i32,
        *const u16,
        i32,
        *mut i32,
    ) -> *mut UDateFormat,
    udat_format:
        unsafe extern "C" fn(*const UDateFormat, f64, *mut u16, i32, *mut c_void, *mut i32) -> i32,
    udat_close: unsafe extern "C" fn(*mut UDateFormat),

    uplrules_open_for_type: unsafe extern "C" fn(*const c_char, i32, *mut i32) -> *mut UPluralRules,
    uplrules_select:
        unsafe extern "C" fn(*const UPluralRules, f64, *mut u16, i32, *mut i32) -> i32,
    uplrules_close: unsafe extern "C" fn(*mut UPluralRules),

    ubrk_open:
        unsafe extern "C" fn(i32, *const c_char, *const u16, i32, *mut i32) -> *mut UBreakIterator,
    ubrk_set_text: unsafe extern "C" fn(*mut UBreakIterator, *const u16, i32, *mut i32),
    ubrk_first: unsafe extern "C" fn(*mut UBreakIterator) -> i32,
    ubrk_next: unsafe extern "C" fn(*mut UBreakIterator) -> i32,
    ubrk_get_rule_status: unsafe extern "C" fn(*mut UBreakIterator) -> i32,
    ubrk_close: unsafe extern "C" fn(*mut UBreakIterator),

    ulistfmt_open_for_type:
        unsafe extern "C" fn(*const c_char, i32, i32, *mut i32) -> *mut UListFormatter,
    ulistfmt_format: unsafe extern "C" fn(
        *const UListFormatter,
        *const *const u16,
        *const i32,
        i32,
        *mut u16,
        i32,
        *mut i32,
    ) -> i32,
    ulistfmt_close: unsafe extern "C" fn(*mut UListFormatter),

    ureldatefmt_open: unsafe extern "C" fn(
        *const c_char,
        *mut UNumberFormat,
        i32,
        i32,
        *mut i32,
    ) -> *mut URelativeDateTimeFormatter,
    ureldatefmt_format: unsafe extern "C" fn(
        *const URelativeDateTimeFormatter,
        f64,
        i32,
        *mut u16,
        i32,
        *mut i32,
    ) -> i32,
    ureldatefmt_format_numeric: unsafe extern "C" fn(
        *const URelativeDateTimeFormatter,
        f64,
        i32,
        *mut u16,
        i32,
        *mut i32,
    ) -> i32,
    ureldatefmt_close: unsafe extern "C" fn(*mut URelativeDateTimeFormatter),
}

fn load_icu() -> Option<IcuApi> {
    unsafe {
        let lib = LoadLibraryExW(w!("icu.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        macro_rules! sym {
            ($name:literal, $ty:ty) => {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(GetProcAddress(
                    lib,
                    s!($name),
                )?)
            };
        }
        Some(IcuApi {
            uloc_canonicalize: sym!(
                "uloc_canonicalize",
                unsafe extern "C" fn(*const c_char, *mut c_char, i32, *mut i32) -> i32
            ),

            ucol_open: sym!(
                "ucol_open",
                unsafe extern "C" fn(*const c_char, *mut i32) -> *mut UCollator
            ),
            ucol_set_strength: sym!(
                "ucol_setStrength",
                unsafe extern "C" fn(*mut UCollator, i32)
            ),
            ucol_set_attribute: sym!(
                "ucol_setAttribute",
                unsafe extern "C" fn(*mut UCollator, i32, i32, *mut i32)
            ),
            ucol_strcoll: sym!(
                "ucol_strcoll",
                unsafe extern "C" fn(*const UCollator, *const u16, i32, *const u16, i32) -> i32
            ),
            ucol_close: sym!("ucol_close", unsafe extern "C" fn(*mut UCollator)),

            unum_open: sym!(
                "unum_open",
                unsafe extern "C" fn(
                    i32,
                    *const u16,
                    i32,
                    *const c_char,
                    *mut c_void,
                    *mut i32,
                ) -> *mut UNumberFormat
            ),
            unum_set_attribute: sym!(
                "unum_setAttribute",
                unsafe extern "C" fn(*mut UNumberFormat, i32, i32)
            ),
            unum_set_text_attribute: sym!(
                "unum_setTextAttribute",
                unsafe extern "C" fn(*mut UNumberFormat, i32, *const u16, i32, *mut i32)
            ),
            unum_format_double: sym!(
                "unum_formatDouble",
                unsafe extern "C" fn(
                    *const UNumberFormat,
                    f64,
                    *mut u16,
                    i32,
                    *mut c_void,
                    *mut i32,
                ) -> i32
            ),
            unum_format_double_currency: sym!(
                "unum_formatDoubleCurrency",
                unsafe extern "C" fn(
                    *const UNumberFormat,
                    f64,
                    *mut u16,
                    *mut u16,
                    i32,
                    *mut c_void,
                    *mut i32,
                ) -> i32
            ),
            unum_close: sym!("unum_close", unsafe extern "C" fn(*mut UNumberFormat)),

            udatpg_open: sym!(
                "udatpg_open",
                unsafe extern "C" fn(*const c_char, *mut i32) -> *mut UDateTimePatternGenerator
            ),
            udatpg_get_best_pattern: sym!(
                "udatpg_getBestPattern",
                unsafe extern "C" fn(
                    *mut UDateTimePatternGenerator,
                    *const u16,
                    i32,
                    *mut u16,
                    i32,
                    *mut i32,
                ) -> i32
            ),
            udatpg_close: sym!(
                "udatpg_close",
                unsafe extern "C" fn(*mut UDateTimePatternGenerator)
            ),
            udat_open: sym!(
                "udat_open",
                unsafe extern "C" fn(
                    i32,
                    i32,
                    *const c_char,
                    *const u16,
                    i32,
                    *const u16,
                    i32,
                    *mut i32,
                ) -> *mut UDateFormat
            ),
            udat_format: sym!(
                "udat_format",
                unsafe extern "C" fn(
                    *const UDateFormat,
                    f64,
                    *mut u16,
                    i32,
                    *mut c_void,
                    *mut i32,
                ) -> i32
            ),
            udat_close: sym!("udat_close", unsafe extern "C" fn(*mut UDateFormat)),

            uplrules_open_for_type: sym!(
                "uplrules_openForType",
                unsafe extern "C" fn(*const c_char, i32, *mut i32) -> *mut UPluralRules
            ),
            uplrules_select: sym!(
                "uplrules_select",
                unsafe extern "C" fn(*const UPluralRules, f64, *mut u16, i32, *mut i32) -> i32
            ),
            uplrules_close: sym!("uplrules_close", unsafe extern "C" fn(*mut UPluralRules)),

            ubrk_open: sym!(
                "ubrk_open",
                unsafe extern "C" fn(
                    i32,
                    *const c_char,
                    *const u16,
                    i32,
                    *mut i32,
                ) -> *mut UBreakIterator
            ),
            ubrk_set_text: sym!(
                "ubrk_setText",
                unsafe extern "C" fn(*mut UBreakIterator, *const u16, i32, *mut i32)
            ),
            ubrk_first: sym!("ubrk_first", unsafe extern "C" fn(*mut UBreakIterator) -> i32),
            ubrk_next: sym!("ubrk_next", unsafe extern "C" fn(*mut UBreakIterator) -> i32),
            ubrk_get_rule_status: sym!(
                "ubrk_getRuleStatus",
                unsafe extern "C" fn(*mut UBreakIterator) -> i32
            ),
            ubrk_close: sym!("ubrk_close", unsafe extern "C" fn(*mut UBreakIterator)),

            ulistfmt_open_for_type: sym!(
                "ulistfmt_openForType",
                unsafe extern "C" fn(*const c_char, i32, i32, *mut i32) -> *mut UListFormatter
            ),
            ulistfmt_format: sym!(
                "ulistfmt_format",
                unsafe extern "C" fn(
                    *const UListFormatter,
                    *const *const u16,
                    *const i32,
                    i32,
                    *mut u16,
                    i32,
                    *mut i32,
                ) -> i32
            ),
            ulistfmt_close: sym!("ulistfmt_close", unsafe extern "C" fn(*mut UListFormatter)),

            ureldatefmt_open: sym!(
                "ureldatefmt_open",
                unsafe extern "C" fn(
                    *const c_char,
                    *mut UNumberFormat,
                    i32,
                    i32,
                    *mut i32,
                ) -> *mut URelativeDateTimeFormatter
            ),
            ureldatefmt_format: sym!(
                "ureldatefmt_format",
                unsafe extern "C" fn(
                    *const URelativeDateTimeFormatter,
                    f64,
                    i32,
                    *mut u16,
                    i32,
                    *mut i32,
                ) -> i32
            ),
            ureldatefmt_format_numeric: sym!(
                "ureldatefmt_formatNumeric",
                unsafe extern "C" fn(
                    *const URelativeDateTimeFormatter,
                    f64,
                    i32,
                    *mut u16,
                    i32,
                    *mut i32,
                ) -> i32
            ),
            ureldatefmt_close: sym!(
                "ureldatefmt_close",
                unsafe extern "C" fn(*mut URelativeDateTimeFormatter)
            ),
        })
    }
}

fn icu() -> Option<&'static IcuApi> {
    static API: OnceLock<Option<IcuApi>> = OnceLock::new();
    API.get_or_init(load_icu).as_ref()
}

#[inline]
fn u_success(status: i32) -> bool {
    status <= U_ZERO_ERROR
}

fn canonicalize_locale(api: &IcuApi, locale: &str) -> Option<CString> {
    let raw = CString::new(locale).ok()?;
    if locale.is_empty() {
        return Some(raw);
    }
    let mut buf = vec![0u8; 64];
    let mut status = U_ZERO_ERROR;
    let mut len = unsafe {
        (api.uloc_canonicalize)(
            raw.as_ptr(),
            buf.as_mut_ptr() as *mut c_char,
            buf.len() as i32,
            &mut status,
        )
    };
    if status == U_BUFFER_OVERFLOW_ERROR {
        let needed = usize::try_from(len).ok()?.checked_add(1)?;
        buf.resize(needed, 0);
        status = U_ZERO_ERROR;
        let cap = i32::try_from(buf.len()).ok()?;
        len = unsafe {
            (api.uloc_canonicalize)(
                raw.as_ptr(),
                buf.as_mut_ptr() as *mut c_char,
                cap,
                &mut status,
            )
        };
    }
    if u_success(status) && len >= 0 {
        let out_len = len as usize;
        if out_len <= buf.len() {
            if let Ok(canon) = CString::new(&buf[..out_len]) {
                return Some(canon);
            }
        }
    }
    Some(raw)
}

fn call_utf16_vec<F>(initial_cap: usize, mut f: F) -> Option<Vec<u16>>
where
    F: FnMut(*mut u16, i32, &mut i32) -> i32,
{
    let mut buf = vec![0u16; initial_cap.max(16)];
    let mut status = U_ZERO_ERROR;
    let cap = i32::try_from(buf.len()).ok()?;
    let mut len = f(buf.as_mut_ptr(), cap, &mut status);
    if status == U_BUFFER_OVERFLOW_ERROR {
        let needed = usize::try_from(len).ok()?.checked_add(1)?;
        buf.resize(needed, 0);
        status = U_ZERO_ERROR;
        let retry_cap = i32::try_from(buf.len()).ok()?;
        len = f(buf.as_mut_ptr(), retry_cap, &mut status);
    }
    if !u_success(status) || len < 0 {
        return None;
    }
    let out_len = len as usize;
    if out_len > buf.len() {
        return None;
    }
    buf.truncate(out_len);
    Some(buf)
}

fn call_utf16_string<F>(initial_cap: usize, f: F) -> Option<String>
where
    F: FnMut(*mut u16, i32, &mut i32) -> i32,
{
    let units = call_utf16_vec(initial_cap, f)?;
    Some(String::from_utf16_lossy(&units))
}

#[cfg(test)]
pub fn is_available() -> bool {
    icu().is_some()
}

pub struct NumberFormatOpts<'a> {
    pub locale: &'a str,
    pub style: &'a str,
    pub currency: Option<&'a str>,
    pub use_grouping: bool,
    pub min_int: Option<i32>,
    pub min_frac: Option<i32>,
    pub max_frac: Option<i32>,
}

pub fn format_number(opts: &NumberFormatOpts<'_>, val: f64) -> Option<String> {
    let api = icu()?;
    let locale_c = canonicalize_locale(api, opts.locale)?;
    let style = match opts.style {
        "decimal" | "" => UNUM_DECIMAL,
        "currency" => UNUM_CURRENCY,
        "percent" => UNUM_PERCENT,
        "scientific" => UNUM_SCIENTIFIC,
        _ => return None,
    };

    let mut status = U_ZERO_ERROR;
    let raw = unsafe {
        (api.unum_open)(
            style,
            ptr::null(),
            0,
            locale_c.as_ptr(),
            ptr::null_mut(),
            &mut status,
        )
    };
    let guard = IcuGuard::new(raw, api.unum_close)?;
    if !u_success(status) {
        return None;
    }

    let mut currency_u16: Option<Vec<u16>> = None;
    if style == UNUM_CURRENCY {
        if let Some(code) = opts.currency {
            if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
                return None;
            }
            let units: Vec<u16> = code
                .bytes()
                .map(|b| b.to_ascii_uppercase() as u16)
                .chain(std::iter::once(0))
                .collect();
            let mut attr_status = U_ZERO_ERROR;
            unsafe {
                (api.unum_set_text_attribute)(
                    guard.as_ptr(),
                    UNUM_CURRENCY_CODE,
                    units.as_ptr(),
                    3,
                    &mut attr_status,
                );
            }
            if !u_success(attr_status) {
                return None;
            }
            currency_u16 = Some(units);
        }
    }

    unsafe {
        (api.unum_set_attribute)(
            guard.as_ptr(),
            UNUM_GROUPING_USED,
            if opts.use_grouping { 1 } else { 0 },
        );
        if let Some(min_int) = opts.min_int {
            (api.unum_set_attribute)(guard.as_ptr(), UNUM_MIN_INTEGER_DIGITS, min_int.clamp(1, 21));
        }
        let min_f = opts.min_frac.map(|v| v.clamp(0, 20));
        let max_f = opts
            .max_frac
            .map(|v| v.clamp(0, 20))
            .map(|v| min_f.map_or(v, |lo| v.max(lo)));
        if let Some(max_frac) = max_f {
            (api.unum_set_attribute)(guard.as_ptr(), UNUM_MAX_FRACTION_DIGITS, max_frac);
        }
        if let Some(min_frac) = min_f {
            (api.unum_set_attribute)(guard.as_ptr(), UNUM_MIN_FRACTION_DIGITS, min_frac);
        }
    }

    // Use unum_formatDoubleCurrency when caller relies on currency default fraction digits,
    // and unum_formatDouble when explicit min/max fraction digits were applied above.
    if opts.min_frac.is_none() && opts.max_frac.is_none() {
        if let Some(mut curr) = currency_u16 {
            return call_utf16_string(64, |buf, cap, st| unsafe {
                (api.unum_format_double_currency)(
                    guard.as_const_ptr(),
                    val,
                    curr.as_mut_ptr(),
                    buf,
                    cap,
                    ptr::null_mut(),
                    st,
                )
            });
        }
    }

    call_utf16_string(64, |buf, cap, st| unsafe {
        (api.unum_format_double)(
            guard.as_const_ptr(),
            val,
            buf,
            cap,
            ptr::null_mut(),
            st,
        )
    })
}

pub struct DateTimeFormatOpts<'a> {
    pub locale: &'a str,
    pub time_zone: Option<&'a str>,
    pub date_style: Option<&'a str>,
    pub time_style: Option<&'a str>,
    pub year: Option<&'a str>,
    pub month: Option<&'a str>,
    pub day: Option<&'a str>,
    pub weekday: Option<&'a str>,
    pub hour: Option<&'a str>,
    pub minute: Option<&'a str>,
    pub second: Option<&'a str>,
    pub hour12: Option<bool>,
}

fn parse_date_style(style: Option<&str>) -> Option<i32> {
    match style {
        None => Some(UDAT_NONE),
        Some("full") => Some(UDAT_FULL),
        Some("long") => Some(UDAT_LONG),
        Some("medium") => Some(UDAT_MEDIUM),
        Some("short") => Some(UDAT_SHORT),
        Some(_) => None,
    }
}

fn build_datetime_skeleton(opts: &DateTimeFormatOpts<'_>) -> Option<String> {
    let mut skel = String::new();
    if let Some(w) = opts.weekday {
        skel.push_str(match w {
            "narrow" => "EEEEE",
            "short" => "EEE",
            "long" => "EEEE",
            _ => return None,
        });
    }
    if let Some(y) = opts.year {
        skel.push_str(match y {
            "2-digit" => "yy",
            "numeric" => "y",
            _ => return None,
        });
    }
    if let Some(m) = opts.month {
        skel.push_str(match m {
            "numeric" => "M",
            "2-digit" => "MM",
            "narrow" => "MMMMM",
            "short" => "MMM",
            "long" => "MMMM",
            _ => return None,
        });
    }
    if let Some(d) = opts.day {
        skel.push_str(match d {
            "2-digit" => "dd",
            "numeric" => "d",
            _ => return None,
        });
    }
    if let Some(h) = opts.hour {
        skel.push_str(match (h, opts.hour12) {
            ("2-digit", Some(true)) => "hh",
            ("2-digit", Some(false)) => "HH",
            ("2-digit", None) => "jj",
            ("numeric", Some(true)) => "h",
            ("numeric", Some(false)) => "H",
            ("numeric", None) => "j",
            _ => return None,
        });
    }
    if let Some(min) = opts.minute {
        skel.push_str(match min {
            "2-digit" => "mm",
            "numeric" => "m",
            _ => return None,
        });
    }
    if let Some(sec) = opts.second {
        skel.push_str(match sec {
            "2-digit" => "ss",
            "numeric" => "s",
            _ => return None,
        });
    }
    if skel.is_empty() {
        skel.push_str("yMd");
    }
    Some(skel)
}

pub fn format_datetime(opts: &DateTimeFormatOpts<'_>, epoch_ms: f64) -> Option<String> {
    if !epoch_ms.is_finite() {
        return None;
    }
    let api = icu()?;

    let has_components = opts.year.is_some()
        || opts.month.is_some()
        || opts.day.is_some()
        || opts.weekday.is_some()
        || opts.hour.is_some()
        || opts.minute.is_some()
        || opts.second.is_some();
    let use_styles = !has_components && (opts.date_style.is_some() || opts.time_style.is_some());

    let locale_owned: String;
    let locale_arg = if use_styles
        && opts.time_style.is_some()
        && opts.hour12.is_some()
        && !opts.locale.is_empty()
        && !opts.locale.contains("-u-")
        && !opts.locale.contains('@')
    {
        let hc = if opts.hour12 == Some(true) {
            "h12"
        } else {
            "h23"
        };
        locale_owned = format!("{}-u-hc-{hc}", opts.locale);
        locale_owned.as_str()
    } else {
        opts.locale
    };
    let locale_c = canonicalize_locale(api, locale_arg)?;

    let tz_u16: Option<Vec<u16>> = opts
        .time_zone
        .filter(|s| !s.is_empty())
        .map(|s| s.encode_utf16().collect());
    let (tz_ptr, tz_len) = match &tz_u16 {
        Some(v) => (v.as_ptr(), i32::try_from(v.len()).ok()?),
        None => (ptr::null(), 0),
    };

    let guard = if use_styles {
        let time_style = parse_date_style(opts.time_style)?;
        let date_style = parse_date_style(opts.date_style)?;
        let mut status = U_ZERO_ERROR;
        let raw = unsafe {
            (api.udat_open)(
                time_style,
                date_style,
                locale_c.as_ptr(),
                tz_ptr,
                tz_len,
                ptr::null(),
                0,
                &mut status,
            )
        };
        let g = IcuGuard::new(raw, api.udat_close)?;
        if !u_success(status) {
            return None;
        }
        g
    } else {
        let skeleton = build_datetime_skeleton(opts)?;
        let skel_u16: Vec<u16> = skeleton.encode_utf16().collect();
        let skel_len = i32::try_from(skel_u16.len()).ok()?;

        let mut pg_status = U_ZERO_ERROR;
        let pg_raw = unsafe { (api.udatpg_open)(locale_c.as_ptr(), &mut pg_status) };
        let pg_guard = IcuGuard::new(pg_raw, api.udatpg_close)?;
        if !u_success(pg_status) {
            return None;
        }
        let pattern_u16 = call_utf16_vec(64, |buf, cap, st| unsafe {
            (api.udatpg_get_best_pattern)(
                pg_guard.as_ptr(),
                skel_u16.as_ptr(),
                skel_len,
                buf,
                cap,
                st,
            )
        })?;
        let pat_len = i32::try_from(pattern_u16.len()).ok()?;

        let mut status = U_ZERO_ERROR;
        let raw = unsafe {
            (api.udat_open)(
                UDAT_PATTERN,
                UDAT_PATTERN,
                locale_c.as_ptr(),
                tz_ptr,
                tz_len,
                pattern_u16.as_ptr(),
                pat_len,
                &mut status,
            )
        };
        let g = IcuGuard::new(raw, api.udat_close)?;
        if !u_success(status) {
            return None;
        }
        g
    };

    call_utf16_string(128, |buf, cap, st| unsafe {
        (api.udat_format)(
            guard.as_const_ptr(),
            epoch_ms,
            buf,
            cap,
            ptr::null_mut(),
            st,
        )
    })
}

pub struct CollatorOpts<'a> {
    pub locale: &'a str,
    pub sensitivity: &'a str,
    pub numeric: bool,
}

pub fn compare_strings(opts: &CollatorOpts<'_>, a: &str, b: &str) -> Option<i32> {
    let api = icu()?;
    let locale_c = canonicalize_locale(api, opts.locale)?;

    let mut status = U_ZERO_ERROR;
    let raw = unsafe { (api.ucol_open)(locale_c.as_ptr(), &mut status) };
    let guard = IcuGuard::new(raw, api.ucol_close)?;
    if !u_success(status) {
        return None;
    }

    let (strength, case_level) = match opts.sensitivity {
        "base" => (UCOL_PRIMARY, UCOL_OFF),
        "accent" => (UCOL_SECONDARY, UCOL_OFF),
        "case" => (UCOL_PRIMARY, UCOL_ON),
        "variant" | "" => (UCOL_TERTIARY, UCOL_OFF),
        _ => return None,
    };

    let mut attr_status = U_ZERO_ERROR;
    unsafe {
        (api.ucol_set_strength)(guard.as_ptr(), strength);
        (api.ucol_set_attribute)(guard.as_ptr(), UCOL_CASE_LEVEL, case_level, &mut attr_status);
        if !u_success(attr_status) {
            return None;
        }
        (api.ucol_set_attribute)(
            guard.as_ptr(),
            UCOL_NUMERIC_COLLATION,
            if opts.numeric { UCOL_ON } else { UCOL_OFF },
            &mut attr_status,
        );
    }
    if !u_success(attr_status) {
        return None;
    }

    let a_u16: Vec<u16> = a.encode_utf16().collect();
    let b_u16: Vec<u16> = b.encode_utf16().collect();
    let a_len = i32::try_from(a_u16.len()).ok()?;
    let b_len = i32::try_from(b_u16.len()).ok()?;

    let cmp = unsafe {
        (api.ucol_strcoll)(
            guard.as_const_ptr(),
            a_u16.as_ptr(),
            a_len,
            b_u16.as_ptr(),
            b_len,
        )
    };
    Some(cmp.signum())
}

pub fn select_plural(locale: &str, plural_type: &str, val: f64) -> Option<String> {
    let api = icu()?;
    let locale_c = canonicalize_locale(api, locale)?;
    let ptype = match plural_type {
        "cardinal" | "" => UPLURAL_TYPE_CARDINAL,
        "ordinal" => UPLURAL_TYPE_ORDINAL,
        _ => return None,
    };

    let mut status = U_ZERO_ERROR;
    let raw = unsafe { (api.uplrules_open_for_type)(locale_c.as_ptr(), ptype, &mut status) };
    let guard = IcuGuard::new(raw, api.uplrules_close)?;
    if !u_success(status) {
        return None;
    }

    call_utf16_string(16, |buf, cap, st| unsafe {
        (api.uplrules_select)(guard.as_const_ptr(), val, buf, cap, st)
    })
}

pub fn format_list(locale: &str, list_type: &str, style: &str, items: &[String]) -> Option<String> {
    let api = icu()?;
    let locale_c = canonicalize_locale(api, locale)?;
    let ltype = match list_type {
        "conjunction" | "" => ULISTFMT_TYPE_AND,
        "disjunction" => ULISTFMT_TYPE_OR,
        "unit" => ULISTFMT_TYPE_UNITS,
        _ => return None,
    };
    let width = match style {
        "long" | "" => ULISTFMT_WIDTH_WIDE,
        "short" => ULISTFMT_WIDTH_SHORT,
        "narrow" => ULISTFMT_WIDTH_NARROW,
        _ => return None,
    };

    let mut status = U_ZERO_ERROR;
    let raw =
        unsafe { (api.ulistfmt_open_for_type)(locale_c.as_ptr(), ltype, width, &mut status) };
    let guard = IcuGuard::new(raw, api.ulistfmt_close)?;
    if !u_success(status) {
        return None;
    }

    if items.is_empty() {
        return Some(String::new());
    }

    let encoded: Vec<Vec<u16>> = items.iter().map(|s| s.encode_utf16().collect()).collect();
    let ptrs: Vec<*const u16> = encoded.iter().map(|v| v.as_ptr()).collect();
    let lens: Vec<i32> = encoded
        .iter()
        .map(|v| i32::try_from(v.len()).ok())
        .collect::<Option<_>>()?;
    let count = i32::try_from(items.len()).ok()?;
    let initial_cap = items
        .iter()
        .map(String::len)
        .sum::<usize>()
        .saturating_add(64);

    call_utf16_string(initial_cap, |buf, cap, st| unsafe {
        (api.ulistfmt_format)(
            guard.as_const_ptr(),
            ptrs.as_ptr(),
            lens.as_ptr(),
            count,
            buf,
            cap,
            st,
        )
    })
}

pub fn format_relative_time(
    locale: &str,
    style: &str,
    numeric: &str,
    val: f64,
    unit: &str,
) -> Option<String> {
    if !val.is_finite() {
        return None;
    }
    let api = icu()?;
    let locale_c = canonicalize_locale(api, locale)?;
    let width = match style {
        "long" | "" => UDAT_STYLE_LONG,
        "short" => UDAT_STYLE_SHORT,
        "narrow" => UDAT_STYLE_NARROW,
        _ => return None,
    };
    let use_auto = match numeric {
        "auto" => true,
        "always" | "" => false,
        _ => return None,
    };
    let rel_unit = match unit {
        "year" | "years" => UDAT_REL_UNIT_YEAR,
        "quarter" | "quarters" => UDAT_REL_UNIT_QUARTER,
        "month" | "months" => UDAT_REL_UNIT_MONTH,
        "week" | "weeks" => UDAT_REL_UNIT_WEEK,
        "day" | "days" => UDAT_REL_UNIT_DAY,
        "hour" | "hours" => UDAT_REL_UNIT_HOUR,
        "minute" | "minutes" => UDAT_REL_UNIT_MINUTE,
        "second" | "seconds" => UDAT_REL_UNIT_SECOND,
        _ => return None,
    };

    let mut status = U_ZERO_ERROR;
    let raw = unsafe {
        (api.ureldatefmt_open)(
            locale_c.as_ptr(),
            ptr::null_mut(),
            width,
            UDISPCTX_CAPITALIZATION_NONE,
            &mut status,
        )
    };
    let guard = IcuGuard::new(raw, api.ureldatefmt_close)?;
    if !u_success(status) {
        return None;
    }

    call_utf16_string(64, |buf, cap, st| unsafe {
        if use_auto {
            (api.ureldatefmt_format)(guard.as_const_ptr(), val, rel_unit, buf, cap, st)
        } else {
            (api.ureldatefmt_format_numeric)(guard.as_const_ptr(), val, rel_unit, buf, cap, st)
        }
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentItem {
    pub segment: String,
    pub index: usize,
    pub is_word_like: Option<bool>,
}

pub fn segment_text(locale: &str, granularity: &str, input: &str) -> Option<Vec<SegmentItem>> {
    let api = icu()?;
    let locale_c = canonicalize_locale(api, locale)?;
    let (brk_type, is_word) = match granularity {
        "grapheme" | "" => (UBRK_CHARACTER, false),
        "word" => (UBRK_WORD, true),
        "sentence" => (UBRK_SENTENCE, false),
        _ => return None,
    };

    // Keep utf16 declared before guard so ubrk_close always runs while the buffer is alive.
    let utf16: Vec<u16> = input.encode_utf16().collect();
    let utf16_len = i32::try_from(utf16.len()).ok()?;

    let mut status = U_ZERO_ERROR;
    let raw = unsafe {
        (api.ubrk_open)(brk_type, locale_c.as_ptr(), ptr::null(), 0, &mut status)
    };
    let guard = IcuGuard::new(raw, api.ubrk_close)?;
    if !u_success(status) {
        return None;
    }

    if input.is_empty() {
        return Some(Vec::new());
    }

    let mut set_status = U_ZERO_ERROR;
    unsafe {
        (api.ubrk_set_text)(guard.as_ptr(), utf16.as_ptr(), utf16_len, &mut set_status);
    }
    if !u_success(set_status) {
        return None;
    }

    let mut prev = unsafe { (api.ubrk_first)(guard.as_ptr()) };
    if prev == UBRK_DONE || prev < 0 {
        return Some(Vec::new());
    }

    let mut chars = input.char_indices().peekable();
    let mut cur_u16: usize = 0;
    let mut byte_start: usize = 0;
    let mut cursor_synced = true;
    let mut out = Vec::new();

    loop {
        let next = unsafe { (api.ubrk_next)(guard.as_ptr()) };
        if next == UBRK_DONE {
            break;
        }
        if next <= prev {
            return None;
        }
        let start = prev as usize;
        let end = next as usize;
        if end > utf16.len() {
            return None;
        }

        let segment = if cursor_synced {
            while cur_u16 < end {
                match chars.next() {
                    Some((_, ch)) => cur_u16 += ch.len_utf16(),
                    None => break,
                }
            }
            if cur_u16 == end {
                let byte_end = chars.peek().map_or(input.len(), |&(idx, _)| idx);
                let s = input[byte_start..byte_end].to_string();
                byte_start = byte_end;
                s
            } else {
                cursor_synced = false;
                String::from_utf16_lossy(&utf16[start..end])
            }
        } else {
            String::from_utf16_lossy(&utf16[start..end])
        };

        let is_word_like = if is_word {
            let rule_status = unsafe { (api.ubrk_get_rule_status)(guard.as_ptr()) };
            Some(rule_status >= UBRK_WORD_NONE_LIMIT)
        } else {
            None
        };

        out.push(SegmentItem {
            segment,
            index: start,
            is_word_like,
        });
        prev = next;
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase3a_icu_win_number_currency_datetime_timezone_collator_plural_list_reltime_segmenter() {
        assert!(is_available(), "Windows System32 icu.dll must be available");

        let usd = format_number(
            &NumberFormatOpts {
                locale: "en-US",
                style: "currency",
                currency: Some("USD"),
                use_grouping: true,
                min_int: None,
                min_frac: None,
                max_frac: None,
            },
            1234.5,
        );
        assert_eq!(usd.as_deref(), Some("$1,234.50"));

        let padded = format_number(
            &NumberFormatOpts {
                locale: "en-US",
                style: "decimal",
                currency: None,
                use_grouping: false,
                min_int: Some(4),
                min_frac: Some(1),
                max_frac: Some(1),
            },
            42.0,
        );
        assert_eq!(padded.as_deref(), Some("0042.0"));

        // 2024-06-15T05:30:00Z
        let epoch_ms = 1_718_429_400_000.0;
        let utc_time = format_datetime(
            &DateTimeFormatOpts {
                locale: "en-US",
                time_zone: Some("UTC"),
                date_style: None,
                time_style: None,
                year: None,
                month: None,
                day: None,
                weekday: None,
                hour: Some("2-digit"),
                minute: Some("2-digit"),
                second: None,
                hour12: Some(false),
            },
            epoch_ms,
        )
        .expect("UTC datetime formatting");
        let hcm_time = format_datetime(
            &DateTimeFormatOpts {
                locale: "en-US",
                time_zone: Some("Asia/Ho_Chi_Minh"),
                date_style: None,
                time_style: None,
                year: None,
                month: None,
                day: None,
                weekday: None,
                hour: Some("2-digit"),
                minute: Some("2-digit"),
                second: None,
                hour12: Some(false),
            },
            epoch_ms,
        )
        .expect("Asia/Ho_Chi_Minh datetime formatting");
        let utc_hour: i32 = utc_time
            .split(':')
            .next()
            .and_then(|s| s.parse().ok())
            .expect("UTC hour");
        let hcm_hour: i32 = hcm_time
            .split(':')
            .next()
            .and_then(|s| s.parse().ok())
            .expect("Asia/Ho_Chi_Minh hour");
        assert_eq!(utc_hour, 5, "unexpected UTC time: {utc_time}");
        assert_eq!(hcm_hour, 12, "unexpected Asia/Ho_Chi_Minh time: {hcm_time}");
        assert_eq!(hcm_hour - utc_hour, 7);

        let styled_dt = format_datetime(
            &DateTimeFormatOpts {
                locale: "en-US",
                time_zone: Some("UTC"),
                date_style: Some("medium"),
                time_style: Some("short"),
                year: None,
                month: None,
                day: None,
                weekday: None,
                hour: None,
                minute: None,
                second: None,
                hour12: Some(false),
            },
            epoch_ms,
        )
        .expect("styled datetime formatting");
        assert!(
            styled_dt.contains("2024") && styled_dt.contains("5:30"),
            "unexpected styled datetime: {styled_dt}"
        );

        let vi_coll = CollatorOpts {
            locale: "vi",
            sensitivity: "variant",
            numeric: false,
        };
        assert_eq!(compare_strings(&vi_coll, "a", "ă"), Some(-1));
        assert_eq!(compare_strings(&vi_coll, "ă", "â"), Some(-1));
        assert_eq!(compare_strings(&vi_coll, "â", "b"), Some(-1));

        let num_coll = CollatorOpts {
            locale: "en",
            sensitivity: "variant",
            numeric: true,
        };
        assert_eq!(compare_strings(&num_coll, "file2", "file10"), Some(-1));

        assert_eq!(
            select_plural("en", "ordinal", 2.0).as_deref(),
            Some("two")
        );

        assert_eq!(
            format_list(
                "en",
                "conjunction",
                "long",
                &["a".to_string(), "b".to_string(), "c".to_string()]
            )
            .as_deref(),
            Some("a, b, and c")
        );

        assert_eq!(
            format_relative_time("en", "long", "auto", -1.0, "day").as_deref(),
            Some("yesterday")
        );
        assert_eq!(
            format_relative_time("en", "long", "always", -1.0, "days").as_deref(),
            Some("1 day ago")
        );

        let words = segment_text("en", "word", "Hello, world!").expect("word segmentation");
        let word_like: Vec<(&str, usize)> = words
            .iter()
            .filter(|s| s.is_word_like == Some(true))
            .map(|s| (s.segment.as_str(), s.index))
            .collect();
        assert_eq!(word_like, vec![("Hello", 0), ("world", 7)]);
        assert!(words.iter().any(|s| s.segment == "," && s.is_word_like == Some(false)));

        let graphemes =
            segment_text("en", "grapheme", "e\u{0301}😀a").expect("grapheme segmentation");
        assert_eq!(
            graphemes,
            vec![
                SegmentItem {
                    segment: "e\u{0301}".to_string(),
                    index: 0,
                    is_word_like: None,
                },
                SegmentItem {
                    segment: "😀".to_string(),
                    index: 2,
                    is_word_like: None,
                },
                SegmentItem {
                    segment: "a".to_string(),
                    index: 4,
                    is_word_like: None,
                },
            ]
        );
    }
}
