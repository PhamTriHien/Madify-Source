use crate::web::layout::TextMetrics;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Once, OnceLock};
use windows::core::{s, w, Interface};
use windows::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromScan0, GdipDisposeImage, GdipSaveImageToStream, GdiplusStartup,
    GdiplusStartupInput, GpBitmap, Status,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{IStream, STATFLAG, STREAM_SEEK_SET};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows_core::GUID;

const DWRITE_FACTORY_TYPE_SHARED: u32 = 0;
const DWRITE_CONTAINER_TYPE_WOFF: u32 = 1;
const DWRITE_CONTAINER_TYPE_WOFF2: u32 = 2;
const DWRITE_FONT_WEIGHT_NORMAL: u32 = 400;
const DWRITE_FONT_WEIGHT_BOLD: u32 = 700;
const DWRITE_FONT_STYLE_NORMAL: u32 = 0;
const DWRITE_FONT_STYLE_ITALIC: u32 = 2;
const DWRITE_FONT_STRETCH_NORMAL: u32 = 5;
const DWRITE_WORD_WRAPPING_NO_WRAP: u32 = 1;

const D3D_DRIVER_TYPE_HARDWARE: u32 = 1;
const D3D_DRIVER_TYPE_WARP: u32 = 5;
const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
const D3D11_SDK_VERSION: u32 = 7;

const D2D1_FACTORY_TYPE_SINGLE_THREADED: u32 = 0;
const D2D1_DEVICE_CONTEXT_OPTIONS_NONE: u32 = 0;
const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 87;
const D2D1_ALPHA_MODE_PREMULTIPLIED: u32 = 1;
const D2D1_BITMAP_OPTIONS_TARGET: u32 = 0x0000_0001;
const D2D1_BITMAP_OPTIONS_CANNOT_DRAW: u32 = 0x0000_0002;
const D2D1_BITMAP_OPTIONS_CPU_READ: u32 = 0x0000_0004;
const D2D1_MAP_OPTIONS_READ: u32 = 1;
const D2D1_GAMMA_2_2: u32 = 0;
const D2D1_EXTEND_MODE_CLAMP: u32 = 0;
const D2DERR_RECREATE_TARGET: i32 = 0x8899_000Cu32 as i32;
const PIXEL_FORMAT_32BPP_PARGB: i32 = 11 | (32 << 8) | 0x0004_0000 | 0x0008_0000 | 0x0002_0000;

const MAX_WOFF_INPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_SFNT_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RASTER_DIM: u32 = 2048;
const MAX_DWRITE_FORMATS: usize = 256;

const IID_IDWRITE_FACTORY: GUID = GUID::from_u128(0xb859ee5a_d838_4b5b_a2e8_1adc7d93db48);
const IID_IDWRITE_FACTORY5: GUID = GUID::from_u128(0x958db99a_be2a_4f09_af7d_65189803d1d3);
const IID_IDXGI_DEVICE: GUID = GUID::from_u128(0x54ec77fa_1377_44e6_8c32_88fd5f44c84c);
const IID_ID2D1_FACTORY1: GUID = GUID::from_u128(0xbb12d362_daee_4b9a_aa1d_14ba401cfa1f);
const IID_ID2D1_DEVICE_CONTEXT5: GUID = GUID::from_u128(0x7836d248_68cc_4df6_b9e8_de991bf62eb7);
const CLSID_PNG_ENCODER: GUID = GUID::from_u128(0x557cf406_1a04_11d3_9a73_0000f81ef32e);

const SLOT_QUERY_INTERFACE: usize = 0;
const SLOT_RELEASE: usize = 2;

const SLOT_FACTORY_CREATE_TEXT_FORMAT: usize = 15;
const SLOT_FACTORY_CREATE_TEXT_LAYOUT: usize = 18;
const SLOT_FACTORY5_ANALYZE_CONTAINER_TYPE: usize = 46;
const SLOT_FACTORY5_UNPACK_FONT_FILE: usize = 47;
const SLOT_TEXT_FORMAT_SET_WORD_WRAPPING: usize = 5;
const SLOT_TEXT_LAYOUT_GET_METRICS: usize = 60;
const SLOT_STREAM_READ_FILE_FRAGMENT: usize = 3;
const SLOT_STREAM_RELEASE_FILE_FRAGMENT: usize = 4;
const SLOT_STREAM_GET_FILE_SIZE: usize = 5;

const SLOT_D2D_FACTORY1_CREATE_DEVICE: usize = 17;
const SLOT_D2D_DEVICE_CREATE_DEVICE_CONTEXT: usize = 4;
const SLOT_D2D_RT_CREATE_SOLID_COLOR_BRUSH: usize = 8;
const SLOT_D2D_RT_CREATE_GRADIENT_STOP_COLLECTION: usize = 9;
const SLOT_D2D_RT_CREATE_LINEAR_GRADIENT_BRUSH: usize = 10;
const SLOT_D2D_RT_CREATE_RADIAL_GRADIENT_BRUSH: usize = 11;
const SLOT_D2D_RT_FILL_RECTANGLE: usize = 17;
const SLOT_D2D_RT_DRAW_ROUNDED_RECTANGLE: usize = 18;
const SLOT_D2D_RT_FILL_ROUNDED_RECTANGLE: usize = 19;
const SLOT_D2D_RT_CLEAR: usize = 47;
const SLOT_D2D_RT_BEGIN_DRAW: usize = 48;
const SLOT_D2D_RT_END_DRAW: usize = 49;
const SLOT_D2D_DC_CREATE_BITMAP: usize = 57;
const SLOT_D2D_DC_SET_TARGET: usize = 74;
const SLOT_D2D_DC5_CREATE_SVG_DOCUMENT: usize = 115;
const SLOT_D2D_DC5_DRAW_SVG_DOCUMENT: usize = 116;
const SLOT_D2D_BITMAP_COPY_FROM_BITMAP: usize = 8;
const SLOT_D2D_BITMAP1_MAP: usize = 14;
const SLOT_D2D_BITMAP1_UNMAP: usize = 15;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DWriteTextMetrics {
    left: f32,
    top: f32,
    width: f32,
    width_including_trailing_whitespace: f32,
    height: f32,
    layout_width: f32,
    layout_height: f32,
    max_bidi_reordering_depth: u32,
    line_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D2D1SizeF {
    width: f32,
    height: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D2D1SizeU {
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D2D1Point2F {
    x: f32,
    y: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D2D1RectF {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D2D1RoundedRect {
    rect: D2D1RectF,
    radius_x: f32,
    radius_y: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D2D1ColorF {
    r: f32,
    g: f32,
    b: f32,
    a: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D2D1PixelFormat {
    format: u32,
    alpha_mode: u32,
}

#[repr(C)]
struct D2D1BitmapProperties1 {
    pixel_format: D2D1PixelFormat,
    dpi_x: f32,
    dpi_y: f32,
    bitmap_options: u32,
    color_context: *mut c_void,
}

#[repr(C)]
struct D2D1MappedRect {
    pitch: u32,
    bits: *mut u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D2D1GradientStop {
    position: f32,
    color: D2D1ColorF,
}

#[repr(C)]
struct D2D1LinearGradientBrushProperties {
    start: D2D1Point2F,
    end: D2D1Point2F,
}

#[repr(C)]
struct D2D1RadialGradientBrushProperties {
    center: D2D1Point2F,
    offset: D2D1Point2F,
    radius_x: f32,
    radius_y: f32,
}

type DWriteCreateFactoryFn =
    unsafe extern "system" fn(factory_type: u32, iid: *const GUID, factory: *mut *mut c_void) -> i32;
type D3D11CreateDeviceFn = unsafe extern "system" fn(
    adapter: *mut c_void,
    driver_type: u32,
    software: *mut c_void,
    flags: u32,
    feature_levels: *const u32,
    feature_level_count: u32,
    sdk_version: u32,
    device: *mut *mut c_void,
    feature_level: *mut u32,
    immediate_context: *mut *mut c_void,
) -> i32;
type D2D1CreateFactoryFn = unsafe extern "system" fn(
    factory_type: u32,
    iid: *const GUID,
    options: *const c_void,
    factory: *mut *mut c_void,
) -> i32;
type QueryInterfaceFn =
    unsafe extern "system" fn(this: *mut c_void, riid: *const GUID, ppv: *mut *mut c_void) -> i32;
type ReleaseFn = unsafe extern "system" fn(this: *mut c_void) -> u32;
type CreateTextFormatFn = unsafe extern "system" fn(
    this: *mut c_void,
    family: *const u16,
    font_collection: *mut c_void,
    weight: u32,
    style: u32,
    stretch: u32,
    font_size: f32,
    locale: *const u16,
    out: *mut *mut c_void,
) -> i32;
type CreateTextLayoutFn = unsafe extern "system" fn(
    this: *mut c_void,
    text: *const u16,
    text_len: u32,
    format: *mut c_void,
    max_w: f32,
    max_h: f32,
    out: *mut *mut c_void,
) -> i32;
type SetWordWrappingFn = unsafe extern "system" fn(this: *mut c_void, wrapping: u32) -> i32;
type GetTextMetricsFn =
    unsafe extern "system" fn(this: *mut c_void, out: *mut DWriteTextMetrics) -> i32;
type AnalyzeContainerTypeFn =
    unsafe extern "system" fn(this: *mut c_void, file_data: *const c_void, file_data_size: u32) -> u32;
type UnpackFontFileFn = unsafe extern "system" fn(
    this: *mut c_void,
    container_type: u32,
    file_data: *const c_void,
    file_data_size: u32,
    unpacked_stream: *mut *mut c_void,
) -> i32;
type ReadFileFragmentFn = unsafe extern "system" fn(
    this: *mut c_void,
    fragment_start: *mut *const c_void,
    file_offset: u64,
    fragment_size: u64,
    fragment_context: *mut *mut c_void,
) -> i32;
type ReleaseFileFragmentFn =
    unsafe extern "system" fn(this: *mut c_void, fragment_context: *mut c_void);
type GetFileSizeFn = unsafe extern "system" fn(this: *mut c_void, file_size: *mut u64) -> i32;

type D2DCreateDeviceFn = unsafe extern "system" fn(
    this: *mut c_void,
    dxgi_device: *mut c_void,
    out: *mut *mut c_void,
) -> i32;
type D2DCreateDeviceContextFn =
    unsafe extern "system" fn(this: *mut c_void, options: u32, out: *mut *mut c_void) -> i32;
type D2DCreateBitmap1Fn = unsafe extern "system" fn(
    this: *mut c_void,
    size: D2D1SizeU,
    source_data: *const c_void,
    pitch: u32,
    props: *const D2D1BitmapProperties1,
    out: *mut *mut c_void,
) -> i32;
type D2DSetTargetFn = unsafe extern "system" fn(this: *mut c_void, target: *mut c_void);
type D2DBeginDrawFn = unsafe extern "system" fn(this: *mut c_void);
type D2DClearFn = unsafe extern "system" fn(this: *mut c_void, color: *const D2D1ColorF);
type D2DEndDrawFn =
    unsafe extern "system" fn(this: *mut c_void, tag1: *mut u64, tag2: *mut u64) -> i32;
type D2DCreateSvgDocumentFn = unsafe extern "system" fn(
    this: *mut c_void,
    stream: *mut c_void,
    viewport_size: D2D1SizeF,
    out: *mut *mut c_void,
) -> i32;
type D2DDrawSvgDocumentFn = unsafe extern "system" fn(this: *mut c_void, svg_doc: *mut c_void);
type D2DCopyFromBitmapFn = unsafe extern "system" fn(
    this: *mut c_void,
    dest_point: *const c_void,
    src_bitmap: *mut c_void,
    src_rect: *const c_void,
) -> i32;
type D2DMapBitmapFn =
    unsafe extern "system" fn(this: *mut c_void, options: u32, out: *mut D2D1MappedRect) -> i32;
type D2DUnmapBitmapFn = unsafe extern "system" fn(this: *mut c_void) -> i32;
type D2DCreateSolidColorBrushFn = unsafe extern "system" fn(
    this: *mut c_void,
    color: *const D2D1ColorF,
    brush_props: *const c_void,
    out: *mut *mut c_void,
) -> i32;
type D2DCreateGradientStopCollectionFn = unsafe extern "system" fn(
    this: *mut c_void,
    stops: *const D2D1GradientStop,
    count: u32,
    gamma: u32,
    extend_mode: u32,
    out: *mut *mut c_void,
) -> i32;
type D2DCreateLinearGradientBrushFn = unsafe extern "system" fn(
    this: *mut c_void,
    props: *const D2D1LinearGradientBrushProperties,
    brush_props: *const c_void,
    stops: *mut c_void,
    out: *mut *mut c_void,
) -> i32;
type D2DCreateRadialGradientBrushFn = unsafe extern "system" fn(
    this: *mut c_void,
    props: *const D2D1RadialGradientBrushProperties,
    brush_props: *const c_void,
    stops: *mut c_void,
    out: *mut *mut c_void,
) -> i32;
type D2DFillRectangleFn =
    unsafe extern "system" fn(this: *mut c_void, rect: *const D2D1RectF, brush: *mut c_void);
type D2DDrawRoundedRectangleFn = unsafe extern "system" fn(
    this: *mut c_void,
    rect: *const D2D1RoundedRect,
    brush: *mut c_void,
    stroke_width: f32,
    stroke_style: *mut c_void,
);
type D2DFillRoundedRectangleFn = unsafe extern "system" fn(
    this: *mut c_void,
    rect: *const D2D1RoundedRect,
    brush: *mut c_void,
);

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

struct FragmentGuard {
    stream: *mut c_void,
    ctx: *mut c_void,
}

impl Drop for FragmentGuard {
    fn drop(&mut self) {
        unsafe {
            let vtbl = com_vtable(self.stream);
            let release_fragment: ReleaseFileFragmentFn =
                std::mem::transmute(*vtbl.add(SLOT_STREAM_RELEASE_FILE_FRAGMENT));
            release_fragment(self.stream, self.ctx);
        }
    }
}

// DWRITE_FACTORY_TYPE_SHARED factories are thread-safe and live for the process lifetime.
struct SharedFactory(*mut c_void);
unsafe impl Send for SharedFactory {}
unsafe impl Sync for SharedFactory {}

fn create_factory5() -> Result<SharedFactory, String> {
    unsafe {
        let module = LoadLibraryW(w!("dwrite.dll"))
            .map_err(|e| format!("failed to load dwrite.dll: {e}"))?;
        let proc = GetProcAddress(module, s!("DWriteCreateFactory"))
            .ok_or_else(|| "DWriteCreateFactory export not found".to_string())?;
        let create: DWriteCreateFactoryFn =
            std::mem::transmute::<unsafe extern "system" fn() -> isize, DWriteCreateFactoryFn>(
                proc,
            );

        let mut f5_ptr: *mut c_void = ptr::null_mut();
        let hr = create(DWRITE_FACTORY_TYPE_SHARED, &IID_IDWRITE_FACTORY5, &mut f5_ptr);
        if hr >= 0 && !f5_ptr.is_null() {
            return Ok(SharedFactory(f5_ptr));
        }

        let mut base_ptr: *mut c_void = ptr::null_mut();
        let base_hr = create(DWRITE_FACTORY_TYPE_SHARED, &IID_IDWRITE_FACTORY, &mut base_ptr);
        if base_hr < 0 || base_ptr.is_null() {
            return Err(format!(
                "DWriteCreateFactory failed: factory5=0x{:08x}, factory=0x{:08x}",
                hr as u32, base_hr as u32
            ));
        }
        let base = ComPtr::from_raw(base_ptr).unwrap();
        let vtbl = com_vtable(base.as_ptr());
        let qi: QueryInterfaceFn = std::mem::transmute(*vtbl.add(SLOT_QUERY_INTERFACE));
        let qi_hr = qi(base.as_ptr(), &IID_IDWRITE_FACTORY5, &mut f5_ptr);
        if qi_hr < 0 || f5_ptr.is_null() {
            return Err(format!(
                "QueryInterface(IDWriteFactory5) failed: 0x{:08x}",
                qi_hr as u32
            ));
        }
        Ok(SharedFactory(f5_ptr))
    }
}

fn factory5() -> Result<*mut c_void, String> {
    static FACTORY: OnceLock<Result<SharedFactory, String>> = OnceLock::new();
    match FACTORY.get_or_init(create_factory5) {
        Ok(f) => Ok(f.0),
        Err(e) => Err(e.clone()),
    }
}

pub fn unpack_woff_to_sfnt(raw: &[u8]) -> Result<Vec<u8>, String> {
    if raw.is_empty() {
        return Err("font data is empty".into());
    }
    if raw.len() > MAX_WOFF_INPUT_BYTES {
        return Err("WOFF input exceeds 32 MiB limit".into());
    }

    let factory = factory5()?;
    unsafe {
        let f_vtbl = com_vtable(factory);
        let analyze: AnalyzeContainerTypeFn =
            std::mem::transmute(*f_vtbl.add(SLOT_FACTORY5_ANALYZE_CONTAINER_TYPE));
        let ctype = analyze(factory, raw.as_ptr().cast(), raw.len() as u32);
        if ctype != DWRITE_CONTAINER_TYPE_WOFF && ctype != DWRITE_CONTAINER_TYPE_WOFF2 {
            return Err(format!("unsupported font container type: {ctype}"));
        }

        let unpack: UnpackFontFileFn =
            std::mem::transmute(*f_vtbl.add(SLOT_FACTORY5_UNPACK_FONT_FILE));
        let mut stream_ptr: *mut c_void = ptr::null_mut();
        let hr = unpack(
            factory,
            ctype,
            raw.as_ptr().cast(),
            raw.len() as u32,
            &mut stream_ptr,
        );
        if hr < 0 {
            return Err(format!("UnpackFontFile failed: 0x{:08x}", hr as u32));
        }
        let stream = ComPtr::from_raw(stream_ptr)
            .ok_or_else(|| "UnpackFontFile returned null stream".to_string())?;

        let s_vtbl = com_vtable(stream.as_ptr());
        let get_size: GetFileSizeFn = std::mem::transmute(*s_vtbl.add(SLOT_STREAM_GET_FILE_SIZE));
        let mut file_size = 0u64;
        let size_hr = get_size(stream.as_ptr(), &mut file_size);
        if size_hr < 0 {
            return Err(format!("GetFileSize failed: 0x{:08x}", size_hr as u32));
        }
        if file_size == 0 || file_size > MAX_SFNT_OUTPUT_BYTES {
            return Err(format!("unpacked SFNT size out of range: {file_size}"));
        }

        let read_fragment: ReadFileFragmentFn =
            std::mem::transmute(*s_vtbl.add(SLOT_STREAM_READ_FILE_FRAGMENT));
        let mut frag_start: *const c_void = ptr::null();
        let mut frag_ctx: *mut c_void = ptr::null_mut();
        let read_hr = read_fragment(
            stream.as_ptr(),
            &mut frag_start,
            0,
            file_size,
            &mut frag_ctx,
        );
        if read_hr < 0 {
            return Err(format!("ReadFileFragment failed: 0x{:08x}", read_hr as u32));
        }
        let _fragment = FragmentGuard {
            stream: stream.as_ptr(),
            ctx: frag_ctx,
        };
        if frag_start.is_null() {
            return Err("ReadFileFragment returned null pointer".into());
        }

        let len = usize::try_from(file_size).map_err(|_| "unpacked SFNT size overflow")?;
        let mut out = Vec::new();
        out.try_reserve_exact(len)
            .map_err(|_| "failed to allocate buffer for unpacked SFNT".to_string())?;
        out.extend_from_slice(std::slice::from_raw_parts(frag_start as *const u8, len));
        Ok(out)
    }
}

fn resolve_dwrite_family(families: &[String], mono: bool) -> String {
    for fam in families {
        let trimmed = fam.trim();
        let low = trimmed.to_ascii_lowercase();
        match low.as_str() {
            ""
            | "-apple-system"
            | "blinkmacsystemfont"
            | "system-ui"
            | "ui-sans-serif"
            | "ui-serif"
            | "ui-monospace"
            | "sf pro"
            | "sf pro text"
            | "sf pro display"
            | "sf mono"
            | "helvetica neue" => {}
            "sans-serif" => return "Segoe UI".into(),
            "serif" => return "Georgia".into(),
            "monospace" => return "Consolas".into(),
            _ => return trimmed.to_string(),
        }
    }
    if mono {
        "Consolas".into()
    } else {
        "Segoe UI".into()
    }
}

fn create_base_dwrite_factory() -> Result<SharedFactory, String> {
    unsafe {
        let module = LoadLibraryW(w!("dwrite.dll"))
            .map_err(|e| format!("failed to load dwrite.dll: {e}"))?;
        let proc = GetProcAddress(module, s!("DWriteCreateFactory"))
            .ok_or_else(|| "DWriteCreateFactory export not found".to_string())?;
        let create: DWriteCreateFactoryFn =
            std::mem::transmute::<unsafe extern "system" fn() -> isize, DWriteCreateFactoryFn>(
                proc,
            );
        let mut ptr_out: *mut c_void = ptr::null_mut();
        let hr = create(DWRITE_FACTORY_TYPE_SHARED, &IID_IDWRITE_FACTORY, &mut ptr_out);
        if hr < 0 || ptr_out.is_null() {
            return Err(format!("DWriteCreateFactory failed: 0x{:08x}", hr as u32));
        }
        Ok(SharedFactory(ptr_out))
    }
}

fn dwrite_factory() -> Result<*mut c_void, String> {
    if let Ok(f) = factory5() {
        return Ok(f);
    }
    static BASE: OnceLock<Result<SharedFactory, String>> = OnceLock::new();
    match BASE.get_or_init(create_base_dwrite_factory) {
        Ok(f) => Ok(f.0),
        Err(e) => Err(e.clone()),
    }
}

pub struct DWriteTextMeasurer {
    factory: *mut c_void,
    formats: RefCell<HashMap<(String, u32, bool, bool), ComPtr>>,
}

impl DWriteTextMeasurer {
    pub fn new() -> Option<Self> {
        let factory = dwrite_factory().ok()?;
        Some(Self {
            factory,
            formats: RefCell::new(HashMap::new()),
        })
    }

    pub fn clear_cache(&mut self) {
        self.formats.get_mut().clear();
    }

    fn get_or_create_format(
        &self,
        family: &str,
        size_px: f32,
        bold: bool,
        italic: bool,
    ) -> Option<*mut c_void> {
        let clamped = size_px.clamp(8.0, 96.0);
        let key = (family.to_string(), (clamped * 10.0).round() as u32, bold, italic);
        if let Some(existing) = self.formats.borrow().get(&key) {
            return Some(existing.as_ptr());
        }
        let fam_w: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
        let weight = if bold {
            DWRITE_FONT_WEIGHT_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        };
        let style = if italic {
            DWRITE_FONT_STYLE_ITALIC
        } else {
            DWRITE_FONT_STYLE_NORMAL
        };
        let fmt = unsafe {
            let f_vtbl = com_vtable(self.factory);
            let create_fmt: CreateTextFormatFn =
                std::mem::transmute(*f_vtbl.add(SLOT_FACTORY_CREATE_TEXT_FORMAT));
            let mut fmt_ptr: *mut c_void = ptr::null_mut();
            let hr = create_fmt(
                self.factory,
                fam_w.as_ptr(),
                ptr::null_mut(),
                weight,
                style,
                DWRITE_FONT_STRETCH_NORMAL,
                clamped,
                w!("").as_ptr(),
                &mut fmt_ptr,
            );
            if hr < 0 {
                return None;
            }
            let fmt = ComPtr::from_raw(fmt_ptr)?;
            let fmt_vtbl = com_vtable(fmt.as_ptr());
            let set_wrap: SetWordWrappingFn =
                std::mem::transmute(*fmt_vtbl.add(SLOT_TEXT_FORMAT_SET_WORD_WRAPPING));
            let _ = set_wrap(fmt.as_ptr(), DWRITE_WORD_WRAPPING_NO_WRAP);
            fmt
        };
        let raw = fmt.as_ptr();
        let mut formats = self.formats.borrow_mut();
        if formats.len() >= MAX_DWRITE_FORMATS {
            formats.clear();
        }
        formats.insert(key, fmt);
        Some(raw)
    }
}

impl TextMetrics for DWriteTextMeasurer {
    fn measure(
        &self,
        text: &str,
        font_px: f32,
        bold: bool,
        italic: bool,
        mono: bool,
        families: &[String],
    ) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, font_px * 1.2);
        }
        let family = resolve_dwrite_family(families, mono);
        let Some(fmt) = self
            .get_or_create_format(&family, font_px, bold, italic)
            .or_else(|| self.get_or_create_format("Segoe UI", font_px, bold, italic))
        else {
            return (0.0, font_px.max(1.0));
        };
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let Ok(len) = u32::try_from(utf16.len()) else {
            return (0.0, font_px.max(1.0));
        };
        unsafe {
            let f_vtbl = com_vtable(self.factory);
            let create_layout: CreateTextLayoutFn =
                std::mem::transmute(*f_vtbl.add(SLOT_FACTORY_CREATE_TEXT_LAYOUT));
            let mut layout_ptr: *mut c_void = ptr::null_mut();
            let hr = create_layout(
                self.factory,
                utf16.as_ptr(),
                len,
                fmt,
                1_000_000.0,
                1_000_000.0,
                &mut layout_ptr,
            );
            if hr < 0 {
                return (0.0, font_px.max(1.0));
            }
            let Some(layout) = ComPtr::from_raw(layout_ptr) else {
                return (0.0, font_px.max(1.0));
            };
            let l_vtbl = com_vtable(layout.as_ptr());
            let get_metrics: GetTextMetricsFn =
                std::mem::transmute(*l_vtbl.add(SLOT_TEXT_LAYOUT_GET_METRICS));
            let mut metrics = DWriteTextMetrics::default();
            if get_metrics(layout.as_ptr(), &mut metrics) < 0 {
                return (0.0, font_px.max(1.0));
            }
            let w = metrics
                .width_including_trailing_whitespace
                .max(metrics.width)
                .max(0.0)
                .ceil();
            let h = metrics.height.max(font_px).ceil();
            (w, h)
        }
    }
}

struct D2dGpuContext {
    dc5: ComPtr,
}

impl D2dGpuContext {
    fn create() -> Option<Self> {
        unsafe {
            let d3d_mod = LoadLibraryW(w!("d3d11.dll")).ok()?;
            let d3d_proc = GetProcAddress(d3d_mod, s!("D3D11CreateDevice"))?;
            let create_d3d: D3D11CreateDeviceFn =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, D3D11CreateDeviceFn>(
                    d3d_proc,
                );

            let mut d3d_dev_ptr: *mut c_void = ptr::null_mut();
            let mut hr = create_d3d(
                ptr::null_mut(),
                D3D_DRIVER_TYPE_HARDWARE,
                ptr::null_mut(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                ptr::null(),
                0,
                D3D11_SDK_VERSION,
                &mut d3d_dev_ptr,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            if hr < 0 || d3d_dev_ptr.is_null() {
                hr = create_d3d(
                    ptr::null_mut(),
                    D3D_DRIVER_TYPE_WARP,
                    ptr::null_mut(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    ptr::null(),
                    0,
                    D3D11_SDK_VERSION,
                    &mut d3d_dev_ptr,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
            }
            if hr < 0 {
                return None;
            }
            let d3d_dev = ComPtr::from_raw(d3d_dev_ptr)?;

            let d3d_vtbl = com_vtable(d3d_dev.as_ptr());
            let qi_dxgi: QueryInterfaceFn = std::mem::transmute(*d3d_vtbl.add(SLOT_QUERY_INTERFACE));
            let mut dxgi_dev_ptr: *mut c_void = ptr::null_mut();
            if qi_dxgi(d3d_dev.as_ptr(), &IID_IDXGI_DEVICE, &mut dxgi_dev_ptr) < 0 {
                return None;
            }
            let dxgi_dev = ComPtr::from_raw(dxgi_dev_ptr)?;

            let d2d_mod = LoadLibraryW(w!("d2d1.dll")).ok()?;
            let d2d_proc = GetProcAddress(d2d_mod, s!("D2D1CreateFactory"))?;
            let create_d2d: D2D1CreateFactoryFn =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, D2D1CreateFactoryFn>(
                    d2d_proc,
                );
            let mut fac_ptr: *mut c_void = ptr::null_mut();
            if create_d2d(
                D2D1_FACTORY_TYPE_SINGLE_THREADED,
                &IID_ID2D1_FACTORY1,
                ptr::null(),
                &mut fac_ptr,
            ) < 0
            {
                return None;
            }
            let fac = ComPtr::from_raw(fac_ptr)?;

            let fac_vtbl = com_vtable(fac.as_ptr());
            let create_dev: D2DCreateDeviceFn =
                std::mem::transmute(*fac_vtbl.add(SLOT_D2D_FACTORY1_CREATE_DEVICE));
            let mut d2d_dev_ptr: *mut c_void = ptr::null_mut();
            if create_dev(fac.as_ptr(), dxgi_dev.as_ptr(), &mut d2d_dev_ptr) < 0 {
                return None;
            }
            let d2d_dev = ComPtr::from_raw(d2d_dev_ptr)?;

            let dev_vtbl = com_vtable(d2d_dev.as_ptr());
            let create_dc: D2DCreateDeviceContextFn =
                std::mem::transmute(*dev_vtbl.add(SLOT_D2D_DEVICE_CREATE_DEVICE_CONTEXT));
            let mut dc_ptr: *mut c_void = ptr::null_mut();
            if create_dc(
                d2d_dev.as_ptr(),
                D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
                &mut dc_ptr,
            ) < 0
            {
                return None;
            }
            let dc = ComPtr::from_raw(dc_ptr)?;

            let dc_vtbl = com_vtable(dc.as_ptr());
            let qi_dc5: QueryInterfaceFn = std::mem::transmute(*dc_vtbl.add(SLOT_QUERY_INTERFACE));
            let mut dc5_ptr: *mut c_void = ptr::null_mut();
            if qi_dc5(dc.as_ptr(), &IID_ID2D1_DEVICE_CONTEXT5, &mut dc5_ptr) < 0 {
                return None;
            }
            Some(Self {
                dc5: ComPtr::from_raw(dc5_ptr)?,
            })
        }
    }

    fn render_offscreen<F>(&self, width: u32, height: u32, mut draw: F) -> Result<Vec<u32>, i32>
    where
        F: FnMut(*mut c_void) -> bool,
    {
        let fmt = D2D1PixelFormat {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alpha_mode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        };
        let target_props = D2D1BitmapProperties1 {
            pixel_format: fmt,
            dpi_x: 96.0,
            dpi_y: 96.0,
            bitmap_options: D2D1_BITMAP_OPTIONS_TARGET,
            color_context: ptr::null_mut(),
        };
        let cpu_props = D2D1BitmapProperties1 {
            pixel_format: fmt,
            dpi_x: 96.0,
            dpi_y: 96.0,
            bitmap_options: D2D1_BITMAP_OPTIONS_CANNOT_DRAW | D2D1_BITMAP_OPTIONS_CPU_READ,
            color_context: ptr::null_mut(),
        };
        let size = D2D1SizeU { width, height };
        unsafe {
            let dc = self.dc5.as_ptr();
            let vtbl = com_vtable(dc);
            let create_bmp: D2DCreateBitmap1Fn =
                std::mem::transmute(*vtbl.add(SLOT_D2D_DC_CREATE_BITMAP));

            let mut target_ptr: *mut c_void = ptr::null_mut();
            let hr = create_bmp(dc, size, ptr::null(), 0, &target_props, &mut target_ptr);
            if hr < 0 {
                return Err(hr);
            }
            let target = ComPtr::from_raw(target_ptr).ok_or(-1)?;

            let mut staging_ptr: *mut c_void = ptr::null_mut();
            let hr = create_bmp(dc, size, ptr::null(), 0, &cpu_props, &mut staging_ptr);
            if hr < 0 {
                return Err(hr);
            }
            let staging = ComPtr::from_raw(staging_ptr).ok_or(-1)?;

            let set_target: D2DSetTargetFn = std::mem::transmute(*vtbl.add(SLOT_D2D_DC_SET_TARGET));
            let begin_draw: D2DBeginDrawFn = std::mem::transmute(*vtbl.add(SLOT_D2D_RT_BEGIN_DRAW));
            let clear: D2DClearFn = std::mem::transmute(*vtbl.add(SLOT_D2D_RT_CLEAR));
            let end_draw: D2DEndDrawFn = std::mem::transmute(*vtbl.add(SLOT_D2D_RT_END_DRAW));

            set_target(dc, target.as_ptr());
            begin_draw(dc);
            let transparent = D2D1ColorF {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
            clear(dc, &transparent);
            let drew = draw(dc);
            let end_hr = end_draw(dc, ptr::null_mut(), ptr::null_mut());
            set_target(dc, ptr::null_mut());
            if end_hr < 0 {
                return Err(end_hr);
            }
            if !drew {
                return Err(-1);
            }

            let st_vtbl = com_vtable(staging.as_ptr());
            let copy: D2DCopyFromBitmapFn =
                std::mem::transmute(*st_vtbl.add(SLOT_D2D_BITMAP_COPY_FROM_BITMAP));
            let copy_hr = copy(staging.as_ptr(), ptr::null(), target.as_ptr(), ptr::null());
            if copy_hr < 0 {
                return Err(copy_hr);
            }

            let map: D2DMapBitmapFn = std::mem::transmute(*st_vtbl.add(SLOT_D2D_BITMAP1_MAP));
            let unmap: D2DUnmapBitmapFn = std::mem::transmute(*st_vtbl.add(SLOT_D2D_BITMAP1_UNMAP));
            let mut mapped = D2D1MappedRect {
                pitch: 0,
                bits: ptr::null_mut(),
            };
            let map_hr = map(staging.as_ptr(), D2D1_MAP_OPTIONS_READ, &mut mapped);
            if map_hr < 0 || mapped.bits.is_null() {
                return Err(map_hr);
            }

            let w = width as usize;
            let h = height as usize;
            let pitch = mapped.pitch as usize;
            let mut pixels = vec![0u32; w * h];
            if pitch >= w * 4 {
                for row in 0..h {
                    let src = mapped.bits.add(row * pitch) as *const u32;
                    ptr::copy_nonoverlapping(src, pixels.as_mut_ptr().add(row * w), w);
                }
            }
            let _ = unmap(staging.as_ptr());
            if pitch < w * 4 {
                return Err(-1);
            }
            Ok(pixels)
        }
    }
}

thread_local! {
    static D2D_TLS_CTX: RefCell<Option<D2dGpuContext>> = const { RefCell::new(None) };
}

pub fn shutdown_d2d_tls() {
    D2D_TLS_CTX.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

fn with_d2d_gpu<F>(width: u32, height: u32, mut draw: F) -> Option<Vec<u32>>
where
    F: FnMut(*mut c_void) -> bool,
{
    D2D_TLS_CTX.with(|slot| {
        for attempt in 0..2 {
            if slot.borrow().is_none() {
                *slot.borrow_mut() = D2dGpuContext::create();
            }
            let res = slot
                .borrow()
                .as_ref()?
                .render_offscreen(width, height, &mut draw);
            match res {
                Ok(px) => return Some(px),
                Err(hr) if hr == D2DERR_RECREATE_TARGET && attempt == 0 => {
                    *slot.borrow_mut() = None;
                }
                Err(hr) => {
                    if hr == D2DERR_RECREATE_TARGET {
                        *slot.borrow_mut() = None;
                    }
                    return None;
                }
            }
        }
        None
    })
}

fn parse_svg_length(val: &str) -> Option<f64> {
    let trimmed = val.trim();
    let num = if trimmed.len() >= 2
        && trimmed.is_char_boundary(trimmed.len() - 2)
        && trimmed[trimmed.len() - 2..].eq_ignore_ascii_case("px")
    {
        trimmed[..trimmed.len() - 2].trim_end()
    } else {
        trimmed
    };
    let parsed: f64 = num.parse().ok()?;
    (parsed.is_finite() && parsed > 0.0).then_some(parsed)
}

fn find_root_svg_open_tag(xml: &str) -> Option<(usize, usize)> {
    let bytes = xml.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            let end = xml[i + 4..].find("-->")?;
            i = i + 4 + end + 3;
            continue;
        }
        if bytes[i..].starts_with(b"<?") {
            let end = xml[i + 2..].find("?>")?;
            i = i + 2 + end + 2;
            continue;
        }
        if bytes[i..].starts_with(b"<!") {
            let mut j = i + 2;
            let mut bracket_depth = 0usize;
            let mut quote: Option<u8> = None;
            while j < bytes.len() {
                let b = bytes[j];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else {
                    match b {
                        b'"' | b'\'' => quote = Some(b),
                        b'[' => bracket_depth += 1,
                        b']' if bracket_depth > 0 => bracket_depth -= 1,
                        b'>' if bracket_depth == 0 => break,
                        _ => {}
                    }
                }
                j += 1;
            }
            if j >= bytes.len() {
                return None;
            }
            i = j + 1;
            continue;
        }
        let after_lt = i + 1;
        if bytes.len() < after_lt + 3 || !bytes[after_lt..after_lt + 3].eq_ignore_ascii_case(b"svg")
        {
            return None;
        }
        let next = bytes.get(after_lt + 3).copied();
        if !matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>')) {
            return None;
        }
        let mut j = after_lt + 3;
        let mut quote: Option<u8> = None;
        while j < bytes.len() {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                return Some((i, j + 1));
            }
            j += 1;
        }
        return None;
    }
    None
}

fn normalize_svg_viewport(xml: &str, target_w: u32, target_h: u32) -> String {
    let Some((tag_start, tag_end)) = find_root_svg_open_tag(xml) else {
        return xml.to_string();
    };
    let tag = &xml[tag_start..tag_end];
    let inner_end = if tag.ends_with("/>") {
        tag.len() - 2
    } else {
        tag.len() - 1
    };
    let close_delim = &tag[inner_end..];
    let bytes = tag.as_bytes();
    let mut pos = 4; // skip "<svg"
    let mut remove_spans: Vec<(usize, usize)> = Vec::new();
    let mut raw_width: Option<&str> = None;
    let mut raw_height: Option<&str> = None;
    let mut has_viewbox = false;

    while pos < inner_end {
        let ws_start = pos;
        while pos < inner_end && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= inner_end {
            break;
        }
        let name_start = pos;
        while pos < inner_end
            && !bytes[pos].is_ascii_whitespace()
            && bytes[pos] != b'='
            && bytes[pos] != b'/'
        {
            pos += 1;
        }
        if pos == name_start {
            pos += 1;
            continue;
        }
        let name = &tag[name_start..pos];
        while pos < inner_end && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let val = if pos < inner_end && bytes[pos] == b'=' {
            pos += 1;
            while pos < inner_end && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < inner_end && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
                let q = bytes[pos];
                pos += 1;
                let v_start = pos;
                while pos < inner_end && bytes[pos] != q {
                    pos += 1;
                }
                let v = &tag[v_start..pos];
                if pos < inner_end {
                    pos += 1;
                }
                Some(v)
            } else {
                let v_start = pos;
                while pos < inner_end && !bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                Some(&tag[v_start..pos])
            }
        } else {
            None
        };

        if name.eq_ignore_ascii_case("width") {
            raw_width = val;
            remove_spans.push((ws_start, pos));
        } else if name.eq_ignore_ascii_case("height") {
            raw_height = val;
            remove_spans.push((ws_start, pos));
        } else if name.eq_ignore_ascii_case("viewbox") {
            has_viewbox = true;
        }
    }

    let mut out = String::with_capacity(xml.len() + 64);
    out.push_str(&xml[..tag_start]);
    let mut cursor = 0;
    for (s, e) in remove_spans {
        out.push_str(&tag[cursor..s]);
        cursor = e;
    }
    out.push_str(&tag[cursor..inner_end]);
    if !has_viewbox {
        if let (Some(w_val), Some(h_val)) = (
            raw_width.and_then(parse_svg_length),
            raw_height.and_then(parse_svg_length),
        ) {
            out.push_str(&format!(" viewBox=\"0 0 {w_val} {h_val}\""));
        }
    }
    out.push_str(&format!(" width=\"{target_w}\" height=\"{target_h}\""));
    out.push_str(close_delim);
    out.push_str(&xml[tag_end..]);
    out
}

pub fn rasterize_svg(xml: &str, width: u32, height: u32) -> Option<(u32, u32, Vec<u32>)> {
    if xml.is_empty() {
        return None;
    }
    let w = width.clamp(1, MAX_RASTER_DIM);
    let h = height.clamp(1, MAX_RASTER_DIM);
    let normalized = normalize_svg_viewport(xml, w, h);
    let stream = unsafe { SHCreateMemStream(Some(normalized.as_bytes()))? };
    let pixels = with_d2d_gpu(w, h, |dc| unsafe {
        let _ = stream.Seek(0, STREAM_SEEK_SET, None);
        let vtbl = com_vtable(dc);
        let create_svg: D2DCreateSvgDocumentFn =
            std::mem::transmute(*vtbl.add(SLOT_D2D_DC5_CREATE_SVG_DOCUMENT));
        let draw_svg: D2DDrawSvgDocumentFn =
            std::mem::transmute(*vtbl.add(SLOT_D2D_DC5_DRAW_SVG_DOCUMENT));
        let mut svg_ptr: *mut c_void = ptr::null_mut();
        let hr = create_svg(
            dc,
            stream.as_raw(),
            D2D1SizeF {
                width: w as f32,
                height: h as f32,
            },
            &mut svg_ptr,
        );
        if hr < 0 {
            return false;
        }
        let Some(svg) = ComPtr::from_raw(svg_ptr) else {
            return false;
        };
        draw_svg(dc, svg.as_ptr());
        true
    })?;
    Some((w, h, pixels))
}

fn ensure_gdiplus_started() {
    static START: Once = Once::new();
    START.call_once(|| unsafe {
        let mut token = 0usize;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        let _ = GdiplusStartup(&mut token, &input, ptr::null_mut());
    });
}

struct GpBitmapGuard(*mut GpBitmap);

impl Drop for GpBitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = GdipDisposeImage(self.0 as _);
            }
        }
    }
}

pub fn rasterize_svg_to_png(xml: &str, width: u32, height: u32) -> Option<Vec<u8>> {
    let (w, h, pixels) = rasterize_svg(xml, width, height)?;
    ensure_gdiplus_started();
    unsafe {
        let mut bmp: *mut GpBitmap = ptr::null_mut();
        let stride = i32::try_from(w.checked_mul(4)?).ok()?;
        let st = GdipCreateBitmapFromScan0(
            w as i32,
            h as i32,
            stride,
            PIXEL_FORMAT_32BPP_PARGB,
            Some(pixels.as_ptr() as *mut u8),
            &mut bmp,
        );
        if st != Status(0) || bmp.is_null() {
            return None;
        }
        let _bmp_guard = GpBitmapGuard(bmp);
        let stream: IStream = CreateStreamOnHGlobal(Default::default(), true).ok()?;
        let save_st = GdipSaveImageToStream(bmp as _, &stream, &CLSID_PNG_ENCODER, ptr::null());
        if save_st != Status(0) {
            return None;
        }
        let mut stat = std::mem::zeroed();
        stream.Stat(&mut stat, STATFLAG(1)).ok()?;
        let len = usize::try_from(stat.cbSize).ok()?;
        if len == 0 {
            return None;
        }
        let _ = stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut out = vec![0u8; len];
        let mut total = 0usize;
        while total < len {
            let mut read = 0u32;
            let hr = stream.Read(
                out[total..].as_mut_ptr().cast(),
                (len - total) as u32,
                Some(&mut read),
            );
            if hr.is_err() || read == 0 {
                break;
            }
            total += read as usize;
        }
        out.truncate(total);
        (!out.is_empty()).then_some(out)
    }
}

fn color_from_rgb_alpha(rgb: u32, alpha: u8) -> D2D1ColorF {
    D2D1ColorF {
        r: ((rgb >> 16) & 0xff) as f32 / 255.0,
        g: ((rgb >> 8) & 0xff) as f32 / 255.0,
        b: (rgb & 0xff) as f32 / 255.0,
        a: alpha as f32 / 255.0,
    }
}

fn build_gradient_stops(stops: &[(f32, u32, u8)]) -> Vec<D2D1GradientStop> {
    let mut out: Vec<D2D1GradientStop> = stops
        .iter()
        .map(|&(pos, rgb, alpha)| D2D1GradientStop {
            position: pos.clamp(0.0, 1.0),
            color: color_from_rgb_alpha(rgb, alpha),
        })
        .collect();
    if out.len() == 1 {
        let mut end = out[0];
        out[0].position = 0.0;
        end.position = 1.0;
        out.push(end);
    }
    out
}

unsafe fn fill_rect_or_rounded(dc: *mut c_void, w: f32, h: f32, radius: f32, brush: *mut c_void) {
    let vtbl = com_vtable(dc);
    let rect = D2D1RectF {
        left: 0.0,
        top: 0.0,
        right: w,
        bottom: h,
    };
    if radius > 0.0 {
        let r = radius.min(w * 0.5).min(h * 0.5);
        let rr = D2D1RoundedRect {
            rect,
            radius_x: r,
            radius_y: r,
        };
        let fill_rr: D2DFillRoundedRectangleFn =
            std::mem::transmute(*vtbl.add(SLOT_D2D_RT_FILL_ROUNDED_RECTANGLE));
        fill_rr(dc, &rr, brush);
    } else {
        let fill_r: D2DFillRectangleFn = std::mem::transmute(*vtbl.add(SLOT_D2D_RT_FILL_RECTANGLE));
        fill_r(dc, &rect, brush);
    }
}

pub fn draw_linear_gradient_bgra(
    w: u32,
    h: u32,
    angle_deg: f32,
    radius: f32,
    stops: &[(f32, u32, u8)],
) -> Option<Vec<u32>> {
    if w == 0 || h == 0 || stops.is_empty() {
        return None;
    }
    let width = w.clamp(1, MAX_RASTER_DIM);
    let height = h.clamp(1, MAX_RASTER_DIM);
    let wf = width as f32;
    let hf = height as f32;
    let rad = angle_deg.to_radians();
    let dx = rad.sin();
    let dy = -rad.cos();
    let half_len = (dx.abs() * wf + dy.abs() * hf) * 0.5;
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let lg_props = D2D1LinearGradientBrushProperties {
        start: D2D1Point2F {
            x: cx - dx * half_len,
            y: cy - dy * half_len,
        },
        end: D2D1Point2F {
            x: cx + dx * half_len,
            y: cy + dy * half_len,
        },
    };
    let d2d_stops = build_gradient_stops(stops);

    with_d2d_gpu(width, height, |dc| unsafe {
        let vtbl = com_vtable(dc);
        let create_stops: D2DCreateGradientStopCollectionFn =
            std::mem::transmute(*vtbl.add(SLOT_D2D_RT_CREATE_GRADIENT_STOP_COLLECTION));
        let create_brush: D2DCreateLinearGradientBrushFn =
            std::mem::transmute(*vtbl.add(SLOT_D2D_RT_CREATE_LINEAR_GRADIENT_BRUSH));
        let mut coll_ptr: *mut c_void = ptr::null_mut();
        if create_stops(
            dc,
            d2d_stops.as_ptr(),
            d2d_stops.len() as u32,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
            &mut coll_ptr,
        ) < 0
        {
            return false;
        }
        let Some(coll) = ComPtr::from_raw(coll_ptr) else {
            return false;
        };
        let mut brush_ptr: *mut c_void = ptr::null_mut();
        if create_brush(dc, &lg_props, ptr::null(), coll.as_ptr(), &mut brush_ptr) < 0 {
            return false;
        }
        let Some(brush) = ComPtr::from_raw(brush_ptr) else {
            return false;
        };
        fill_rect_or_rounded(dc, wf, hf, radius, brush.as_ptr());
        true
    })
}

pub fn draw_radial_gradient_bgra(
    w: u32,
    h: u32,
    radius: f32,
    stops: &[(f32, u32, u8)],
) -> Option<Vec<u32>> {
    if w == 0 || h == 0 || stops.is_empty() {
        return None;
    }
    let width = w.clamp(1, MAX_RASTER_DIM);
    let height = h.clamp(1, MAX_RASTER_DIM);
    let wf = width as f32;
    let hf = height as f32;
    let rg_props = D2D1RadialGradientBrushProperties {
        center: D2D1Point2F {
            x: wf * 0.5,
            y: hf * 0.5,
        },
        offset: D2D1Point2F { x: 0.0, y: 0.0 },
        radius_x: wf * 0.5,
        radius_y: hf * 0.5,
    };
    let d2d_stops = build_gradient_stops(stops);

    with_d2d_gpu(width, height, |dc| unsafe {
        let vtbl = com_vtable(dc);
        let create_stops: D2DCreateGradientStopCollectionFn =
            std::mem::transmute(*vtbl.add(SLOT_D2D_RT_CREATE_GRADIENT_STOP_COLLECTION));
        let create_brush: D2DCreateRadialGradientBrushFn =
            std::mem::transmute(*vtbl.add(SLOT_D2D_RT_CREATE_RADIAL_GRADIENT_BRUSH));
        let mut coll_ptr: *mut c_void = ptr::null_mut();
        if create_stops(
            dc,
            d2d_stops.as_ptr(),
            d2d_stops.len() as u32,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
            &mut coll_ptr,
        ) < 0
        {
            return false;
        }
        let Some(coll) = ComPtr::from_raw(coll_ptr) else {
            return false;
        };
        let mut brush_ptr: *mut c_void = ptr::null_mut();
        if create_brush(dc, &rg_props, ptr::null(), coll.as_ptr(), &mut brush_ptr) < 0 {
            return false;
        }
        let Some(brush) = ComPtr::from_raw(brush_ptr) else {
            return false;
        };
        fill_rect_or_rounded(dc, wf, hf, radius, brush.as_ptr());
        true
    })
}

pub fn draw_rounded_shadow_bgra(
    box_w: u32,
    box_h: u32,
    radius: f32,
    blur: f32,
    spread: f32,
    rgb: u32,
    alpha: u8,
    inset: bool,
) -> Option<(u32, u32, Vec<u32>)> {
    if box_w == 0 || box_h == 0 || alpha == 0 {
        return None;
    }
    let blur = blur.max(0.0);
    let target_alpha = alpha as f32 / 255.0;
    let r = ((rgb >> 16) & 0xff) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xff) as f32 / 255.0;
    let b = (rgb & 0xff) as f32 / 255.0;

    if inset {
        let w = box_w.clamp(1, MAX_RASTER_DIM);
        let h = box_h.clamp(1, MAX_RASTER_DIM);
        let wf = w as f32;
        let hf = h as f32;
        let max_depth = (blur * 1.5 + spread.max(0.0)).max(1.0).min(wf.min(hf) * 0.5);
        let steps = if blur <= 0.5 {
            1
        } else {
            (blur * 1.5).round().clamp(6.0, 24.0) as usize
        };
        let pixels = with_d2d_gpu(w, h, |dc| unsafe {
            let vtbl = com_vtable(dc);
            let create_solid: D2DCreateSolidColorBrushFn =
                std::mem::transmute(*vtbl.add(SLOT_D2D_RT_CREATE_SOLID_COLOR_BRUSH));
            let draw_rr: D2DDrawRoundedRectangleFn =
                std::mem::transmute(*vtbl.add(SLOT_D2D_RT_DRAW_ROUNDED_RECTANGLE));
            let mut acc = 0.0f32;
            for i in 0..steps {
                let d = (i + 1) as f32 / steps as f32;
                let tgt = if steps == 1 {
                    target_alpha
                } else {
                    target_alpha * d * d * (3.0 - 2.0 * d)
                };
                if tgt <= acc || acc >= 0.999 {
                    continue;
                }
                let step_a = ((tgt - acc) / (1.0 - acc)).clamp(0.0, 1.0);
                acc = tgt;
                let stroke = if steps == 1 {
                    spread.max(1.0).min(wf.min(hf) * 0.5)
                } else {
                    spread.max(0.0) + max_depth * (1.0 - (i as f32 / steps as f32))
                };
                let inset_half = stroke * 0.5;
                let rr_rad = (radius - inset_half).max(0.0);
                let rr = D2D1RoundedRect {
                    rect: D2D1RectF {
                        left: inset_half,
                        top: inset_half,
                        right: (wf - inset_half).max(inset_half),
                        bottom: (hf - inset_half).max(inset_half),
                    },
                    radius_x: rr_rad,
                    radius_y: rr_rad,
                };
                let color = D2D1ColorF { r, g, b, a: step_a };
                let mut brush_ptr: *mut c_void = ptr::null_mut();
                if create_solid(dc, &color, ptr::null(), &mut brush_ptr) < 0 {
                    return false;
                }
                if let Some(brush) = ComPtr::from_raw(brush_ptr) {
                    draw_rr(dc, &rr, brush.as_ptr(), stroke, ptr::null_mut());
                }
            }
            true
        })?;
        return Some((w, h, pixels));
    }

    let pad = (blur * 1.5).ceil() as f32;
    let base_w = (box_w as f32 + spread * 2.0).max(1.0);
    let base_h = (box_h as f32 + spread * 2.0).max(1.0);
    let out_w = (base_w + pad * 2.0).ceil().clamp(1.0, MAX_RASTER_DIM as f32) as u32;
    let out_h = (base_h + pad * 2.0).ceil().clamp(1.0, MAX_RASTER_DIM as f32) as u32;
    let ow = out_w as f32;
    let oh = out_h as f32;
    let left0 = (ow - base_w) * 0.5;
    let top0 = (oh - base_h) * 0.5;
    let steps = if blur <= 0.5 {
        1
    } else {
        (blur * 1.5).round().clamp(6.0, 24.0) as usize
    };
    let pixels = with_d2d_gpu(out_w, out_h, |dc| unsafe {
        let vtbl = com_vtable(dc);
        let create_solid: D2DCreateSolidColorBrushFn =
            std::mem::transmute(*vtbl.add(SLOT_D2D_RT_CREATE_SOLID_COLOR_BRUSH));
        let fill_rr: D2DFillRoundedRectangleFn =
            std::mem::transmute(*vtbl.add(SLOT_D2D_RT_FILL_ROUNDED_RECTANGLE));
        let mut acc = 0.0f32;
        for i in 0..steps {
            let d = (i + 1) as f32 / steps as f32;
            let tgt = if steps == 1 {
                target_alpha
            } else {
                target_alpha * d * d * (3.0 - 2.0 * d)
            };
            if tgt <= acc || acc >= 0.999 {
                continue;
            }
            let step_a = ((tgt - acc) / (1.0 - acc)).clamp(0.0, 1.0);
            acc = tgt;
            let expand = if steps == 1 {
                0.0
            } else {
                pad * (1.0 - (i as f32 / steps as f32))
            };
            let rx = (radius + spread + expand)
                .max(0.0)
                .min((base_w + expand * 2.0) * 0.5)
                .min((base_h + expand * 2.0) * 0.5);
            let rr = D2D1RoundedRect {
                rect: D2D1RectF {
                    left: left0 - expand,
                    top: top0 - expand,
                    right: left0 + base_w + expand,
                    bottom: top0 + base_h + expand,
                },
                radius_x: rx,
                radius_y: rx,
            };
            let color = D2D1ColorF { r, g, b, a: step_a };
            let mut brush_ptr: *mut c_void = ptr::null_mut();
            if create_solid(dc, &color, ptr::null(), &mut brush_ptr) < 0 {
                return false;
            }
            if let Some(brush) = ComPtr::from_raw(brush_ptr) {
                fill_rr(dc, &rr, brush.as_ptr());
            }
        }
        true
    })?;
    Some((out_w, out_h, pixels))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dwrite_factory5_initializes() {
        assert!(factory5().is_ok());
    }

    #[test]
    fn rejects_truncated_woff2() {
        assert!(unpack_woff_to_sfnt(b"wOF21234").is_err());
    }

    #[test]
    fn dwrite_measures_hello_world() {
        let measurer = DWriteTextMeasurer::new().expect("DWriteTextMeasurer::new");
        let (w, h) = measurer.measure("Hello World", 16.0, false, false, false, &[]);
        assert!(w > 0.0, "expected positive width, got {w}");
        assert!(h > 0.0, "expected positive height, got {h}");
    }

    #[test]
    fn rasterize_svg_red_rect() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32"><rect width="32" height="32" fill="#ff0000"/></svg>"##;
        let (w, h, px) = rasterize_svg(svg, 32, 32).expect("rasterize_svg");
        assert_eq!((w, h), (32, 32));
        assert_eq!(px.len(), 32 * 32);
        let center = px[16 * 32 + 16];
        let a = (center >> 24) & 0xff;
        let r = (center >> 16) & 0xff;
        let g = (center >> 8) & 0xff;
        let b = center & 0xff;
        assert!(a > 240 && r > 240 && g < 16 && b < 16, "unexpected pixel: 0x{center:08x}");
    }

    #[test]
    fn rasterize_svg_scales_to_target() {
        let svg = r##"<svg width="16" height="16" viewBox="0 0 16 16"><rect width="16" height="16" fill="#00ff00"/></svg>"##;
        let (w, h, px) = rasterize_svg(svg, 64, 64).expect("rasterize_svg");
        assert_eq!((w, h), (64, 64));
        let corner = px[60 * 64 + 60];
        let a = (corner >> 24) & 0xff;
        let r = (corner >> 16) & 0xff;
        let g = (corner >> 8) & 0xff;
        let b = corner & 0xff;
        assert!(a > 240 && g > 240 && r < 16 && b < 16, "unexpected pixel: 0x{corner:08x}");
    }

    #[test]
    fn rasterize_svg_synthesizes_viewbox_when_missing() {
        let svg = r##"<svg width="16" height="16"><rect width="16" height="16" fill="#0000ff"/></svg>"##;
        let (w, h, px) = rasterize_svg(svg, 64, 64).expect("rasterize_svg");
        assert_eq!((w, h), (64, 64));
        let corner = px[60 * 64 + 60];
        let a = (corner >> 24) & 0xff;
        let r = (corner >> 16) & 0xff;
        let g = (corner >> 8) & 0xff;
        let b = corner & 0xff;
        assert!(a > 240 && b > 240 && r < 16 && g < 16, "unexpected pixel: 0x{corner:08x}");
    }

    #[test]
    fn rasterize_svg_to_png_signature() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect width="16" height="16" fill="#00ff00"/></svg>"##;
        let png = rasterize_svg_to_png(svg, 16, 16).expect("rasterize_svg_to_png");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
    }

    #[test]
    fn linear_gradient_differs_left_to_right() {
        let px = draw_linear_gradient_bgra(64, 16, 90.0, 0.0, &[(0.0, 0xff0000, 255), (1.0, 0x0000ff, 255)])
            .expect("draw_linear_gradient_bgra");
        let left = px[8 * 64 + 1];
        let right = px[8 * 64 + 62];
        assert_eq!(left >> 24, 255);
        assert_eq!(right >> 24, 255);
        assert_ne!(left, right);
    }

    #[test]
    fn radial_gradient_and_shadow_render() {
        let rg = draw_radial_gradient_bgra(32, 32, 0.0, &[(0.0, 0xffffff, 255), (1.0, 0x000000, 255)])
            .expect("draw_radial_gradient_bgra");
        assert_ne!(rg[16 * 32 + 16], rg[0]);
        let (sw, sh, spx) = draw_rounded_shadow_bgra(24, 24, 4.0, 6.0, 0.0, 0x000000, 180, false)
            .expect("draw_rounded_shadow_bgra");
        assert!(sw > 24 && sh > 24);
        assert!((spx[(sh as usize / 2) * sw as usize + sw as usize / 2] >> 24) > 100);
    }

    #[test]
    fn svg_non_ascii_width_does_not_panic() {
        assert_eq!(parse_svg_length("あ"), None);
        assert_eq!(parse_svg_length("あpx"), None);
        assert_eq!(parse_svg_length("10px"), Some(10.0));
        let svg = r##"<svg width="あ" height="10"><rect width="10" height="10" fill="red"/></svg>"##;
        let norm = normalize_svg_viewport(svg, 16, 16);
        assert!(norm.contains("width=\"16\" height=\"16\""));
        let _ = rasterize_svg(svg, 16, 16);
    }
}
