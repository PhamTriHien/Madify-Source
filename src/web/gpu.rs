//! Hardware-accelerated Direct3D 11 / Direct2D 1.3 / DirectWrite / DirectComposition renderer.

use crate::web::css::FilterOp;
use crate::web::display_list::{DisplayCmd, DisplayList, TextAlign, TextFontSpec};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::hash::Hash;
use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use windows::core::{w, IUnknown, Interface, BOOL, HRESULT, HSTRING};
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_2DAFFINETRANSFORM_INTERPOLATION_MODE_LINEAR, D2D1_ALPHA_MODE_PREMULTIPLIED,
    D2D1_BORDER_MODE_SOFT, D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT, D2D1_COLOR_F,
    D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
    D2D1_FILL_MODE_WINDING, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F,
    D2D_SIZE_U, ID2D1SimplifiedGeometrySink,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D12DAffineTransform, CLSID_D2D1ColorMatrix, CLSID_D2D1Composite,
    CLSID_D2D1GaussianBlur, CLSID_D2D1Shadow, D2D1CreateFactory, ID2D1Bitmap1, ID2D1Brush,
    ID2D1Device, ID2D1DeviceContext, ID2D1DeviceContext5, ID2D1Effect, ID2D1Factory1,
    ID2D1Geometry, ID2D1Image, ID2D1Layer, ID2D1RenderTarget, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_2DAFFINETRANSFORM_PROP_BORDER_MODE,
    D2D1_2DAFFINETRANSFORM_PROP_INTERPOLATION_MODE, D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL,
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_NONE,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_BRUSH_PROPERTIES,
    D2D1_COLORMATRIX_PROP_ALPHA_MODE, D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT,
    D2D1_COLORMATRIX_PROP_COLOR_MATRIX, D2D1_COMBINE_MODE_EXCLUDE, D2D1_COMBINE_MODE_INTERSECT,
    D2D1_COMPOSITE_PROP_MODE, D2D1_DEFAULT_FLATTENING_TOLERANCE, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_MAP_OPTIONS_READ, D2D1_PRIMITIVE_BLEND_COPY, D2D1_PRIMITIVE_BLEND_SOURCE_OVER,
    D2D1_PROPERTY_TYPE_BOOL, D2D1_PROPERTY_TYPE_ENUM, D2D1_PROPERTY_TYPE_FLOAT,
    D2D1_PROPERTY_TYPE_MATRIX_3X2, D2D1_PROPERTY_TYPE_MATRIX_5X4, D2D1_PROPERTY_TYPE_VECTOR4,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT, D2D1_SHADOW_OPTIMIZATION_BALANCED,
    D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION, D2D1_SHADOW_PROP_COLOR,
    D2D1_SHADOW_PROP_OPTIMIZATION, D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFactory5, IDWriteFontCollection,
    IDWriteFontCollection1, IDWriteInMemoryFontFileLoader, IDWriteTextFormat,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_ITALIC,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGIOutput, IDXGISurface,
    IDXGISwapChain1, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::Win32::System::Com::STREAM_SEEK_SET;
use windows::Win32::UI::Shell::SHCreateMemStream;

const IMAGE_CACHE_MAX_ENTRIES: usize = 256;
const IMAGE_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;
const PBGRA_CACHE_MAX_ENTRIES: usize = 128;
const PBGRA_CACHE_MAX_BYTES: usize = 12 * 1024 * 1024;
const SVG_CACHE_MAX_ENTRIES: usize = 256;
const SVG_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_TEXT_FORMATS: usize = 256;
const MAX_SVG_DIM: u32 = 2048;
const MAX_OFFSCREEN_DIM: u32 = 8192;
const MAX_SUBLIST_DEPTH: u32 = 32;
const MAX_FILTER_DIM: u32 = 2048;
const MAX_FILTER_POOL_ENTRIES: usize = 12;
const MAX_FILTER_POOL_BYTES: usize = 12 * 1024 * 1024;
const MAX_FILTER_DEPTH: usize = 8;
const IDENTITY_MAT: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

static GPU_GEN: AtomicU64 = AtomicU64::new(1);
static VISUAL_GEN: AtomicU64 = AtomicU64::new(1);

// Construct `windows_numerics::{Vector2, Matrix3x2}` without requiring a direct
// `windows-numerics` crate dependency in `Cargo.toml`.
macro_rules! vec2 {
    ($x:expr, $y:expr) => {{
        let mut v = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES::default().startPoint;
        v.X = $x;
        v.Y = $y;
        v
    }};
}

macro_rules! mat3x2 {
    ($m:expr) => {{
        let arr: [f32; 6] = $m;
        let mut mat = D2D1_BRUSH_PROPERTIES::default().transform;
        mat.M11 = arr[0];
        mat.M12 = arr[1];
        mat.M21 = arr[2];
        mat.M22 = arr[3];
        mat.M31 = arr[4];
        mat.M32 = arr[5];
        mat
    }};
}

#[inline]
fn argb_to_d2d(argb: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((argb >> 16) & 0xFF) as f32 / 255.0,
        g: ((argb >> 8) & 0xFF) as f32 / 255.0,
        b: (argb & 0xFF) as f32 / 255.0,
        a: ((argb >> 24) & 0xFF) as f32 / 255.0,
    }
}

#[inline]
fn rect_f(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

#[inline]
fn infinite_rect_f() -> D2D_RECT_F {
    D2D_RECT_F {
        left: -f32::MAX,
        top: -f32::MAX,
        right: f32::MAX,
        bottom: f32::MAX,
    }
}

#[inline]
fn mul_affine(a: [f32; 6], b: [f32; 6]) -> [f32; 6] {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

#[inline]
fn is_device_lost(hr: HRESULT) -> bool {
    hr == D2DERR_RECREATE_TARGET
        || hr == DXGI_ERROR_DEVICE_REMOVED
        || hr == DXGI_ERROR_DEVICE_RESET
}

/// Complementary error function (Abramowitz & Stegun 7.1.26, max error < 1.5e-7).
fn erfc_f64(x: f64) -> f64 {
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * ax);
    let poly = t
        * (0.254_829_592
            + t * (-0.284_496_736
                + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
    let res = poly * (-ax * ax).exp();
    if x >= 0.0 {
        res
    } else {
        2.0 - res
    }
}

/// W3C CSS Backgrounds & Borders §7.1.2 1D Gaussian edge falloff (`sigma = blur / 2`).
fn gaussian_shadow_falloff(dist: f32, blur: f32) -> f32 {
    if !blur.is_finite() || blur <= 0.0 {
        return if dist <= 0.0 { 1.0 } else { 0.0 };
    }
    let sigma = (blur as f64) * 0.5;
    let z = (dist as f64) / (sigma * std::f64::consts::SQRT_2);
    (0.5 * erfc_f64(z)).clamp(0.0, 1.0) as f32
}

/// Direct2D 5×4 row-vector color matrix (`[R G B A 1] * M = [R' G' B' A']`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct ColorMatrix5x4([f32; 20]);

impl ColorMatrix5x4 {
    const IDENTITY: Self = Self([
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
        0.0, 0.0, 0.0, 0.0,
    ]);

    /// Transposes W3C SVG/CSS 4×5 output-channel rows into Direct2D's 5×4 row-vector layout.
    #[inline]
    const fn from_svg_rows(r: [f32; 5], g: [f32; 5], b: [f32; 5], a: [f32; 5]) -> Self {
        Self([
            r[0], g[0], b[0], a[0],
            r[1], g[1], b[1], a[1],
            r[2], g[2], b[2], a[2],
            r[3], g[3], b[3], a[3],
            r[4], g[4], b[4], a[4],
        ])
    }

    fn is_identity(&self) -> bool {
        self.0
            .iter()
            .zip(Self::IDENTITY.0.iter())
            .all(|(a, b)| (a - b).abs() < 1e-5)
    }

    fn then(&self, next: &Self) -> Self {
        let a = &self.0;
        let b = &next.0;
        let mut out = [0.0f32; 20];
        for r in 0..4 {
            for c in 0..4 {
                out[r * 4 + c] = a[r * 4] * b[c]
                    + a[r * 4 + 1] * b[4 + c]
                    + a[r * 4 + 2] * b[8 + c]
                    + a[r * 4 + 3] * b[12 + c];
            }
        }
        for c in 0..4 {
            out[16 + c] = a[16] * b[c]
                + a[17] * b[4 + c]
                + a[18] * b[8 + c]
                + a[19] * b[12 + c]
                + b[16 + c];
        }
        Self(out)
    }

    /// W3C Filter Effects Level 1 §10 color matrix for supported color filter operations.
    fn from_filter_op(op: &FilterOp) -> Option<Self> {
        match *op {
            FilterOp::Brightness(amount) => {
                let v = if amount.is_finite() { amount.max(0.0) } else { 1.0 };
                Some(Self::from_svg_rows(
                    [v, 0.0, 0.0, 0.0, 0.0],
                    [0.0, v, 0.0, 0.0, 0.0],
                    [0.0, 0.0, v, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0, 0.0],
                ))
            }
            FilterOp::Contrast(amount) => {
                let v = if amount.is_finite() { amount.max(0.0) } else { 1.0 };
                let t = 0.5 * (1.0 - v);
                Some(Self::from_svg_rows(
                    [v, 0.0, 0.0, 0.0, t],
                    [0.0, v, 0.0, 0.0, t],
                    [0.0, 0.0, v, 0.0, t],
                    [0.0, 0.0, 0.0, 1.0, 0.0],
                ))
            }
            FilterOp::Grayscale(amount) => {
                let s = 1.0 - if amount.is_finite() { amount.clamp(0.0, 1.0) } else { 0.0 };
                Some(Self::from_svg_rows(
                    [0.2126 + 0.7874 * s, 0.7152 - 0.7152 * s, 0.0722 - 0.0722 * s, 0.0, 0.0],
                    [0.2126 - 0.2126 * s, 0.7152 + 0.2848 * s, 0.0722 - 0.0722 * s, 0.0, 0.0],
                    [0.2126 - 0.2126 * s, 0.7152 - 0.7152 * s, 0.0722 + 0.9278 * s, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0, 0.0],
                ))
            }
            FilterOp::Invert(amount) => {
                let v = if amount.is_finite() { amount.clamp(0.0, 1.0) } else { 0.0 };
                let k = 1.0 - 2.0 * v;
                Some(Self::from_svg_rows(
                    [k, 0.0, 0.0, 0.0, v],
                    [0.0, k, 0.0, 0.0, v],
                    [0.0, 0.0, k, 0.0, v],
                    [0.0, 0.0, 0.0, 1.0, 0.0],
                ))
            }
            FilterOp::Opacity(amount) => {
                let v = if amount.is_finite() { amount.clamp(0.0, 1.0) } else { 1.0 };
                Some(Self::from_svg_rows(
                    [1.0, 0.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0, v, 0.0],
                ))
            }
            FilterOp::Saturate(amount) => {
                let s = if amount.is_finite() { amount.max(0.0) } else { 1.0 };
                Some(Self::from_svg_rows(
                    [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s, 0.0, 0.0],
                    [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s, 0.0, 0.0],
                    [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0, 0.0],
                ))
            }
            FilterOp::Sepia(amount) => {
                let s = 1.0 - if amount.is_finite() { amount.clamp(0.0, 1.0) } else { 0.0 };
                Some(Self::from_svg_rows(
                    [0.393 + 0.607 * s, 0.769 - 0.769 * s, 0.189 - 0.189 * s, 0.0, 0.0],
                    [0.349 - 0.349 * s, 0.686 + 0.314 * s, 0.168 - 0.168 * s, 0.0, 0.0],
                    [0.272 - 0.272 * s, 0.534 - 0.534 * s, 0.131 + 0.869 * s, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0, 0.0],
                ))
            }
            FilterOp::HueRotate(rad) => {
                let rad = if rad.is_finite() { rad } else { 0.0 };
                let c = rad.cos();
                let s = rad.sin();
                Some(Self::from_svg_rows(
                    [
                        0.213 + 0.787 * c - 0.213 * s,
                        0.715 - 0.715 * c - 0.715 * s,
                        0.072 - 0.072 * c + 0.928 * s,
                        0.0,
                        0.0,
                    ],
                    [
                        0.213 - 0.213 * c + 0.143 * s,
                        0.715 + 0.285 * c + 0.140 * s,
                        0.072 - 0.072 * c - 0.283 * s,
                        0.0,
                        0.0,
                    ],
                    [
                        0.213 - 0.213 * c - 0.787 * s,
                        0.715 - 0.715 * c + 0.715 * s,
                        0.072 + 0.928 * c + 0.072 * s,
                        0.0,
                        0.0,
                    ],
                    [0.0, 0.0, 0.0, 1.0, 0.0],
                ))
            }
            FilterOp::Blur(_) | FilterOp::DropShadow { .. } => None,
        }
    }

    #[cfg(test)]
    fn apply(&self, rgba: [f32; 4]) -> [f32; 4] {
        let m = &self.0;
        let mut out = [0.0f32; 4];
        for c in 0..4 {
            out[c] = (rgba[0] * m[c]
                + rgba[1] * m[4 + c]
                + rgba[2] * m[8 + c]
                + rgba[3] * m[12 + c]
                + m[16 + c])
                .clamp(0.0, 1.0);
        }
        out
    }
}

#[inline]
unsafe fn set_effect_f32(effect: &ID2D1Effect, prop: i32, val: f32) -> windows::core::Result<()> {
    effect.SetValue(prop as u32, D2D1_PROPERTY_TYPE_FLOAT, &val.to_ne_bytes())
}

#[inline]
unsafe fn set_effect_enum(effect: &ID2D1Effect, prop: i32, val: i32) -> windows::core::Result<()> {
    effect.SetValue(prop as u32, D2D1_PROPERTY_TYPE_ENUM, &val.to_ne_bytes())
}

#[inline]
unsafe fn set_effect_bool(effect: &ID2D1Effect, prop: i32, val: bool) -> windows::core::Result<()> {
    let b: u32 = u32::from(val);
    effect.SetValue(prop as u32, D2D1_PROPERTY_TYPE_BOOL, &b.to_ne_bytes())
}

#[inline]
unsafe fn set_effect_vec4(
    effect: &ID2D1Effect,
    prop: i32,
    v: [f32; 4],
) -> windows::core::Result<()> {
    let bytes = std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), std::mem::size_of::<[f32; 4]>());
    effect.SetValue(prop as u32, D2D1_PROPERTY_TYPE_VECTOR4, bytes)
}

#[inline]
unsafe fn set_effect_mat3x2(
    effect: &ID2D1Effect,
    prop: i32,
    m: [f32; 6],
) -> windows::core::Result<()> {
    let bytes =
        std::slice::from_raw_parts(m.as_ptr().cast::<u8>(), std::mem::size_of::<[f32; 6]>());
    effect.SetValue(prop as u32, D2D1_PROPERTY_TYPE_MATRIX_3X2, bytes)
}

#[inline]
unsafe fn set_effect_mat5x4(
    effect: &ID2D1Effect,
    prop: i32,
    m: &ColorMatrix5x4,
) -> windows::core::Result<()> {
    let bytes =
        std::slice::from_raw_parts(m.0.as_ptr().cast::<u8>(), std::mem::size_of::<[f32; 20]>());
    effect.SetValue(prop as u32, D2D1_PROPERTY_TYPE_MATRIX_5X4, bytes)
}

#[inline]
fn svg_raster_size(w: f32, h: f32) -> (u32, u32) {
    let rw = (w.ceil().max(1.0) as u32).clamp(1, MAX_SVG_DIM);
    let rh = (h.ceil().max(1.0) as u32).clamp(1, MAX_SVG_DIM);
    (rw, rh)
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

fn normalize_svg_xml(xml: &str, target_w: u32, target_h: u32) -> String {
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
    let mut pos = 4;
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

fn is_allowed_svg_style_decl(decl: &str) -> bool {
    let Some((raw_prop, raw_val)) = decl.split_once(':') else {
        return false;
    };
    let prop = raw_prop.trim();
    let val = raw_val.trim();
    if prop.is_empty() || val.is_empty() || prop.starts_with("--") {
        return false;
    }
    let val_low = val.to_ascii_lowercase();
    if val_low.contains("var(")
        || val_low.contains("rgba(")
        || val_low.contains("hsla(")
        || val_low.contains("calc(")
        || val_low.contains("color-mix(")
        || val_low.contains("env(")
        || val_low.contains("!important")
    {
        return false;
    }
    let prop_low = prop.to_ascii_lowercase();
    match prop_low.as_str() {
        "fill"
        | "fill-opacity"
        | "fill-rule"
        | "stroke"
        | "stroke-opacity"
        | "stroke-width"
        | "stroke-linecap"
        | "stroke-linejoin"
        | "stroke-miterlimit"
        | "stroke-dasharray"
        | "stroke-dashoffset"
        | "opacity"
        | "visibility"
        | "clip-rule"
        | "stop-color"
        | "stop-opacity"
        | "color" => true,
        "display" => matches!(val_low.as_str(), "none" | "inline"),
        _ => false,
    }
}

fn sanitize_inline_style_attr(val: &str) -> Option<String> {
    let mut kept = Vec::new();
    let mut removed_any = false;
    for decl in val.split(';') {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_allowed_svg_style_decl(trimmed) {
            kept.push(trimmed);
        } else {
            removed_any = true;
        }
    }
    removed_any.then(|| kept.join(";"))
}

fn unsupported_svg_block_tag(after_lt: &[u8]) -> Option<&'static [u8]> {
    const BLOCK_TAGS: [&[u8]; 4] = [b"style", b"script", b"foreignobject", b"filter"];
    for &name in &BLOCK_TAGS {
        let n = name.len();
        if after_lt.len() > n
            && after_lt[..n].eq_ignore_ascii_case(name)
            && matches!(
                after_lt[n],
                b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>'
            )
        {
            return Some(name);
        }
    }
    None
}

fn sanitize_svg_open_tag(tag: &str) -> String {
    let inner_end = if tag.ends_with("/>") {
        tag.len() - 2
    } else {
        tag.len() - 1
    };
    let close_delim = &tag[inner_end..];
    let bytes = tag.as_bytes();
    let mut pos = 1;
    while pos < inner_end && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'/' {
        pos += 1;
    }
    let mut out = String::with_capacity(tag.len());
    let mut cursor = 0;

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
        let attr_val = if pos < inner_end && bytes[pos] == b'=' {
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
                Some((v, Some(q as char)))
            } else {
                let v_start = pos;
                while pos < inner_end && !bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                Some((&tag[v_start..pos], None))
            }
        } else {
            None
        };

        if name.eq_ignore_ascii_case("style") {
            if let Some((raw_val, quote)) = attr_val {
                if let Some(cleaned) = sanitize_inline_style_attr(raw_val) {
                    out.push_str(&tag[cursor..ws_start]);
                    if !cleaned.is_empty() {
                        if ws_start < name_start {
                            out.push_str(&tag[ws_start..name_start]);
                        } else {
                            out.push(' ');
                        }
                        let q = quote.unwrap_or('"');
                        out.push_str(name);
                        out.push('=');
                        out.push(q);
                        out.push_str(&cleaned);
                        out.push(q);
                    }
                    cursor = pos;
                }
            }
        }
    }

    out.push_str(&tag[cursor..inner_end]);
    out.push_str(close_delim);
    out
}

pub(crate) fn sanitize_svg_for_d2d(xml: &str) -> String {
    let bytes = xml.as_bytes();
    let mut out = String::with_capacity(xml.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let next_lt = bytes[i..]
                .iter()
                .position(|&b| b == b'<')
                .map_or(bytes.len(), |off| i + off);
            out.push_str(&xml[i..next_lt]);
            i = next_lt;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            let end = xml[i + 4..]
                .find("-->")
                .map_or(bytes.len(), |off| i + 4 + off + 3);
            out.push_str(&xml[i..end]);
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"<![CDATA[") {
            let end = xml[i + 9..]
                .find("]]>")
                .map_or(bytes.len(), |off| i + 9 + off + 3);
            out.push_str(&xml[i..end]);
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"<?") {
            let end = xml[i + 2..]
                .find("?>")
                .map_or(bytes.len(), |off| i + 2 + off + 2);
            out.push_str(&xml[i..end]);
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"<!") {
            let mut j = i + 2;
            let mut quote: Option<u8> = None;
            let mut bracket_depth = 0usize;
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
                        b'>' if bracket_depth == 0 => {
                            j += 1;
                            break;
                        }
                        _ => {}
                    }
                }
                j += 1;
            }
            out.push_str(&xml[i..j]);
            i = j;
            continue;
        }
        if bytes[i..].starts_with(b"</") {
            let end = bytes[i + 2..]
                .iter()
                .position(|&b| b == b'>')
                .map_or(bytes.len(), |off| i + 2 + off + 1);
            out.push_str(&xml[i..end]);
            i = end;
            continue;
        }

        let mut j = i + 1;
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
                j += 1;
                break;
            }
            j += 1;
        }
        let tag = &xml[i..j];
        if !tag.ends_with('>') {
            out.push_str(tag);
            i = j;
            continue;
        }

        if let Some(block_name) = unsupported_svg_block_tag(&bytes[i + 1..]) {
            if tag.ends_with("/>") {
                i = j;
                continue;
            }
            let n = block_name.len();
            let mut k = j;
            let mut depth = 1usize;
            let mut found_end = None;
            while k < bytes.len() {
                if bytes[k] != b'<' {
                    k += 1;
                    continue;
                }
                if k + 2 + n < bytes.len()
                    && bytes[k + 1] == b'/'
                    && bytes[k + 2..k + 2 + n].eq_ignore_ascii_case(block_name)
                {
                    let mut m = k + 2 + n;
                    while m < bytes.len() && bytes[m].is_ascii_whitespace() {
                        m += 1;
                    }
                    if m < bytes.len() && bytes[m] == b'>' {
                        depth -= 1;
                        k = m + 1;
                        if depth == 0 {
                            found_end = Some(k);
                            break;
                        }
                        continue;
                    }
                } else if k + 1 + n < bytes.len()
                    && bytes[k + 1..k + 1 + n].eq_ignore_ascii_case(block_name)
                    && matches!(
                        bytes[k + 1 + n],
                        b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>'
                    )
                {
                    let mut m = k + 1 + n;
                    let mut q: Option<u8> = None;
                    while m < bytes.len() {
                        let ch = bytes[m];
                        if let Some(qc) = q {
                            if ch == qc {
                                q = None;
                            }
                        } else if ch == b'"' || ch == b'\'' {
                            q = Some(ch);
                        } else if ch == b'>' {
                            break;
                        }
                        m += 1;
                    }
                    if m < bytes.len() {
                        let self_closing = m > k && bytes[m - 1] == b'/';
                        if !self_closing {
                            depth += 1;
                        }
                        k = m + 1;
                        continue;
                    }
                }
                k += 1;
            }
            i = found_end.unwrap_or(bytes.len());
            continue;
        }

        out.push_str(&sanitize_svg_open_tag(tag));
        i = j;
    }

    out
}

fn map_generic_family(raw: &str) -> Option<&str> {
    let trimmed = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "-apple-system"
        | "blinkmacsystemfont"
        | "system-ui"
        | "ui-sans-serif"
        | "sf pro"
        | "sf pro text"
        | "sf pro display"
        | "helvetica neue"
        | "sans-serif" => Some("Segoe UI"),
        "ui-serif" | "serif" => Some("Georgia"),
        "ui-monospace" | "sf mono" | "monospace" => Some("Consolas"),
        "cursive" => Some("Segoe Script"),
        "fantasy" => Some("Impact"),
        _ => Some(trimmed),
    }
}

struct BoundedGpuMap<K, V> {
    order: VecDeque<K>,
    entries: HashMap<K, (V, usize)>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl<K: Eq + Hash + Clone, V> BoundedGpuMap<K, V> {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            order: VecDeque::new(),
            entries: HashMap::new(),
            total_bytes: 0,
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
        }
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key).map(|(v, _)| v)
    }

    fn insert(&mut self, key: K, val: V, bytes: usize) {
        if let Some((old_val, old_bytes)) = self.entries.get_mut(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(*old_bytes);
            *old_val = val;
            *old_bytes = bytes;
            self.total_bytes = self.total_bytes.saturating_add(bytes);
            return;
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.total_bytes.saturating_add(bytes) > self.max_bytes)
        {
            let Some(old_key) = self.order.pop_front() else {
                break;
            };
            if let Some((_, old_bytes)) = self.entries.remove(&old_key) {
                self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, (val, bytes));
        self.total_bytes = self.total_bytes.saturating_add(bytes);
    }

    fn clear(&mut self) {
        self.order.clear();
        self.entries.clear();
        self.total_bytes = 0;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FormatKey {
    family: String,
    size_tenths: u32,
    weight: u16,
    italic: bool,
    webfont_gen: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    ClipRect,
    ClipRoundLayer,
    ClipRoundAxis,
    OpacityLayer,
}

enum FilterFrame {
    Active {
        parent_dc: ID2D1DeviceContext,
        parent_brush: ID2D1SolidColorBrush,
        parent_scopes: Vec<ScopeKind>,
        parent_transforms: Vec<[f32; 6]>,
        parent_mat: [f32; 6],
        offscreen_bmp: ID2D1Bitmap1,
        bmp_w: u32,
        bmp_h: u32,
        fx: f32,
        fy: f32,
        sx: f32,
        sy: f32,
        filters: Vec<FilterOp>,
    },
    Passthrough,
}

struct DWriteState {
    text_formats: HashMap<FormatKey, IDWriteTextFormat>,
    webfont_collection: Option<IDWriteFontCollection1>,
    mem_loader: Option<IDWriteInMemoryFontFileLoader>,
    kept_font_blobs: Vec<Arc<[u8]>>,
    cached_font_gen: Option<u64>,
    system_font_collection: Option<IDWriteFontCollection>,
    dwrite5: Option<IDWriteFactory5>,
    dwrite: IDWriteFactory,
}

impl Drop for DWriteState {
    fn drop(&mut self) {
        self.text_formats.clear();
        self.webfont_collection = None;
        if let Some(loader) = self.mem_loader.take() {
            unsafe {
                let _ = self.dwrite.UnregisterFontFileLoader(&loader);
            }
        }
        self.kept_font_blobs.clear();
    }
}

impl DWriteState {
    fn create() -> Option<Self> {
        let dwrite: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()? };
        let dwrite5: Option<IDWriteFactory5> = dwrite.cast().ok();
        let mut sys_coll: Option<IDWriteFontCollection> = None;
        let system_font_collection = unsafe {
            dwrite
                .GetSystemFontCollection(&mut sys_coll, false)
                .ok()
                .and(sys_coll)
        };
        Some(Self {
            text_formats: HashMap::new(),
            webfont_collection: None,
            mem_loader: None,
            kept_font_blobs: Vec::new(),
            cached_font_gen: None,
            system_font_collection,
            dwrite5,
            dwrite,
        })
    }

    fn sync_webfonts(&mut self, webfonts: Option<(u64, &[Arc<[u8]>])>) {
        let Some((font_gen, blobs)) = webfonts.filter(|(_, b)| !b.is_empty()) else {
            if self.cached_font_gen.is_some() || self.webfont_collection.is_some() {
                self.text_formats.clear();
                self.webfont_collection = None;
                self.kept_font_blobs.clear();
                self.cached_font_gen = None;
            }
            return;
        };

        if self.cached_font_gen == Some(font_gen) {
            return;
        }

        // Release formats and font collection referencing old blobs before replacing storage.
        self.text_formats.clear();
        self.webfont_collection = None;
        self.kept_font_blobs = blobs.to_vec();
        self.cached_font_gen = Some(font_gen);

        let Some(dw5) = self.dwrite5.as_ref() else {
            return;
        };
        if self.mem_loader.is_none() {
            if let Ok(loader) = unsafe { dw5.CreateInMemoryFontFileLoader() } {
                if unsafe { self.dwrite.RegisterFontFileLoader(&loader) }.is_ok() {
                    self.mem_loader = Some(loader);
                }
            }
        }
        let Some(loader) = self.mem_loader.as_ref() else {
            return;
        };
        let Ok(builder) = (unsafe { dw5.CreateFontSetBuilder() }) else {
            return;
        };
        let mut added = false;
        for blob in &self.kept_font_blobs {
            if blob.is_empty() {
                continue;
            }
            let Ok(len) = u32::try_from(blob.len()) else {
                continue;
            };
            if let Ok(font_file) = unsafe {
                loader.CreateInMemoryFontFileReference(
                    &self.dwrite,
                    blob.as_ptr().cast::<c_void>(),
                    len,
                    None::<&IUnknown>,
                )
            } {
                if unsafe { builder.AddFontFile(&font_file) }.is_ok() {
                    added = true;
                }
            }
        }
        if !added {
            return;
        }
        if let Ok(font_set) = unsafe { builder.CreateFontSet() } {
            if let Ok(coll) = unsafe { dw5.CreateFontCollectionFromFontSet(&font_set) } {
                self.webfont_collection = Some(coll);
            }
        }
    }

    fn is_family_in_collection(coll: &IDWriteFontCollection, family: &str) -> bool {
        let wide = HSTRING::from(family);
        let mut idx = 0u32;
        let mut exists = BOOL(0);
        unsafe { coll.FindFamilyName(&wide, &mut idx, &mut exists).is_ok() && exists.as_bool() }
    }

    fn resolve_system_family(&self, font: &TextFontSpec) -> String {
        if let Some(sys) = self.system_font_collection.as_ref() {
            for candidate in std::iter::once(font.family.as_str())
                .chain(font.fallbacks.iter().map(String::as_str))
            {
                if let Some(mapped) = map_generic_family(candidate) {
                    if Self::is_family_in_collection(sys, mapped) {
                        return mapped.to_string();
                    }
                }
            }
        } else if let Some(mapped) = map_generic_family(&font.family) {
            return mapped.to_string();
        }
        if font.mono {
            "Consolas".to_string()
        } else {
            "Segoe UI".to_string()
        }
    }

    fn resolve_text_format(&mut self, font: &TextFontSpec) -> Option<IDWriteTextFormat> {
        let size = if font.size.is_finite() {
            font.size.clamp(1.0, 512.0)
        } else {
            16.0
        };
        let weight = font.weight.clamp(1, 999);
        let use_webfont = font.family.starts_with("MDF_")
            && self
                .webfont_collection
                .as_deref()
                .is_some_and(|c| Self::is_family_in_collection(c, &font.family));

        let (family, webfont_gen) = if use_webfont {
            (font.family.clone(), self.cached_font_gen)
        } else {
            (self.resolve_system_family(font), None)
        };

        let key = FormatKey {
            family: family.clone(),
            size_tenths: (size * 10.0).round() as u32,
            weight,
            italic: font.italic,
            webfont_gen,
        };
        if let Some(existing) = self.text_formats.get(&key) {
            return Some(existing.clone());
        }

        let wide_family = HSTRING::from(family.as_str());
        let coll: Option<&IDWriteFontCollection> = if use_webfont {
            self.webfont_collection.as_deref()
        } else {
            None
        };
        let style = if font.italic {
            DWRITE_FONT_STYLE_ITALIC
        } else {
            DWRITE_FONT_STYLE_NORMAL
        };
        let fmt = unsafe {
            self.dwrite
                .CreateTextFormat(
                    &wide_family,
                    coll,
                    DWRITE_FONT_WEIGHT(weight as i32),
                    style,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!(""),
                )
                .ok()?
        };

        if self.text_formats.len() >= MAX_TEXT_FORMATS {
            self.text_formats.clear();
        }
        self.text_formats.insert(key, fmt.clone());
        Some(fmt)
    }
}

struct SharedGpuContext {
    generation: u64,
    // Ordered child-before-parent so COM resources release cleanly on Drop.
    image_bitmaps: BoundedGpuMap<u64, ID2D1Bitmap1>,
    pbgra_bitmaps: BoundedGpuMap<u64, ID2D1Bitmap1>,
    svg_bitmaps: BoundedGpuMap<(u64, u32, u32), ID2D1Bitmap1>,
    frame_svgs: HashMap<(u64, u32, u32), ID2D1Bitmap1>,
    frame_filter_bitmaps: Vec<(u32, u32, ID2D1Bitmap1)>,
    filter_bitmap_pool: Vec<(u32, u32, ID2D1Bitmap1)>,
    filter_dc_pool: Vec<(ID2D1DeviceContext, ID2D1SolidColorBrush)>,
    dw: DWriteState,
    solid_brush: ID2D1SolidColorBrush,
    dc5: Option<ID2D1DeviceContext5>,
    dc: ID2D1DeviceContext,
    d2d_device: ID2D1Device,
    d2d_factory: ID2D1Factory1,
    dcomp: Option<IDCompositionDevice>,
    #[allow(dead_code)]
    mf_dxgi_manager: Option<IMFDXGIDeviceManager>,
    dxgi_factory: IDXGIFactory2,
    dxgi_device: IDXGIDevice,
    d3d_device: ID3D11Device,
}

impl Drop for SharedGpuContext {
    fn drop(&mut self) {
        self.dw.text_formats.clear();
        self.image_bitmaps.clear();
        self.pbgra_bitmaps.clear();
        self.frame_svgs.clear();
        self.svg_bitmaps.clear();
        self.frame_filter_bitmaps.clear();
        self.filter_bitmap_pool.clear();
        for (dc, _) in self.filter_dc_pool.drain(..) {
            unsafe {
                dc.SetTarget(None::<&ID2D1Image>);
            }
        }
        unsafe {
            self.dc.SetTarget(None::<&ID2D1Image>);
        }
    }
}

fn create_d3d11_device() -> Option<ID3D11Device> {
    let attempts = [
        (
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        ),
        (D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_BGRA_SUPPORT),
        (D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT),
    ];
    for (driver, flags) in attempts {
        let mut device: Option<ID3D11Device> = None;
        let hr = unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                driver,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        };
        if hr.is_ok() {
            if let Some(dev) = device {
                if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
                    let _ = unsafe { mt.SetMultithreadProtected(true) };
                }
                return Some(dev);
            }
        }
    }
    None
}

fn create_mf_dxgi_device_manager(d3d_device: &ID3D11Device) -> Option<IMFDXGIDeviceManager> {
    let mut reset_token: u32 = 0;
    let mut mgr: Option<IMFDXGIDeviceManager> = None;
    unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr) }.ok()?;
    let mgr = mgr?;
    unsafe { mgr.ResetDevice(d3d_device, reset_token) }.ok()?;
    Some(mgr)
}

impl SharedGpuContext {
    fn create() -> Option<Self> {
        let d3d_device = create_d3d11_device()?;
        let dxgi_device: IDXGIDevice = d3d_device.cast().ok()?;
        let adapter = unsafe { dxgi_device.GetAdapter().ok()? };
        let dxgi_factory: IDXGIFactory2 = unsafe { adapter.GetParent().ok()? };

        let d2d_factory: ID2D1Factory1 =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()? };
        let d2d_device = unsafe { d2d_factory.CreateDevice(&dxgi_device).ok()? };
        let dc = unsafe {
            d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .ok()?
        };
        unsafe { dc.SetDpi(96.0, 96.0) };
        let dc5: Option<ID2D1DeviceContext5> = dc.cast().ok();

        let dw = DWriteState::create()?;

        let dcomp: Option<IDCompositionDevice> =
            unsafe { DCompositionCreateDevice(&dxgi_device).ok() };
        let mf_dxgi_manager = create_mf_dxgi_device_manager(&d3d_device);

        let init_color = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let solid_brush = unsafe { dc.CreateSolidColorBrush(&init_color, None).ok()? };

        Some(Self {
            generation: GPU_GEN.load(Ordering::Acquire),
            image_bitmaps: BoundedGpuMap::new(IMAGE_CACHE_MAX_ENTRIES, IMAGE_CACHE_MAX_BYTES),
            pbgra_bitmaps: BoundedGpuMap::new(PBGRA_CACHE_MAX_ENTRIES, PBGRA_CACHE_MAX_BYTES),
            svg_bitmaps: BoundedGpuMap::new(SVG_CACHE_MAX_ENTRIES, SVG_CACHE_MAX_BYTES),
            frame_svgs: HashMap::new(),
            frame_filter_bitmaps: Vec::new(),
            filter_bitmap_pool: Vec::new(),
            filter_dc_pool: Vec::new(),
            dw,
            solid_brush,
            dc5,
            dc,
            d2d_device,
            d2d_factory,
            dcomp,
            mf_dxgi_manager,
            dxgi_factory,
            dxgi_device,
            d3d_device,
        })
    }

    fn sync_webfonts(&mut self, webfonts: Option<(u64, &[Arc<[u8]>])>) {
        self.dw.sync_webfonts(webfonts);
    }

    fn resolve_text_format(&mut self, font: &TextFontSpec) -> Option<IDWriteTextFormat> {
        self.dw.resolve_text_format(font)
    }

    fn pre_rasterize_svgs(&mut self, list: &DisplayList) -> Result<(), HRESULT> {
        self.frame_svgs.clear();
        let res = self.pre_rasterize_cmds(&list.cmds, 0);
        if res.is_err() {
            self.frame_svgs.clear();
        }
        res
    }

    fn pre_rasterize_cmds(&mut self, cmds: &[DisplayCmd], depth: u32) -> Result<(), HRESULT> {
        if depth >= MAX_SUBLIST_DEPTH || self.dc5.is_none() {
            return Ok(());
        }
        for cmd in cmds {
            match cmd {
                DisplayCmd::DrawSvg {
                    key,
                    xml,
                    w,
                    h,
                    ..
                } => {
                    if *w <= 0.0 || *h <= 0.0 || xml.is_empty() {
                        continue;
                    }
                    let (rw, rh) = svg_raster_size(*w, *h);
                    let cache_key = (*key, rw, rh);
                    if self.frame_svgs.contains_key(&cache_key) {
                        continue;
                    }
                    if let Some(bmp) = self.svg_bitmaps.get(&cache_key).cloned() {
                        self.frame_svgs.insert(cache_key, bmp);
                        continue;
                    }
                    self.rasterize_svg_to_gpu_bitmap(cache_key, xml, rw, rh)?;
                }
                DisplayCmd::SubList { list, .. } => {
                    self.pre_rasterize_cmds(&list.cmds, depth + 1)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn rasterize_svg_to_gpu_bitmap(
        &mut self,
        cache_key: (u64, u32, u32),
        xml: &str,
        rw: u32,
        rh: u32,
    ) -> Result<(), HRESULT> {
        let Some(dc5) = self.dc5.clone() else {
            return Ok(());
        };
        let normalized = normalize_svg_xml(xml, rw, rh);
        let viewport = D2D_SIZE_F {
            width: rw as f32,
            height: rh as f32,
        };
        let Some(stream) = (unsafe { SHCreateMemStream(Some(normalized.as_bytes())) }) else {
            return Ok(());
        };
        let _ = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) };
        let svg_doc = match unsafe { dc5.CreateSvgDocument(&stream, viewport) } {
            Ok(doc) => doc,
            Err(e) => {
                if is_device_lost(e.code()) {
                    return Err(e.code());
                }
                let sanitized = sanitize_svg_for_d2d(&normalized);
                if sanitized == normalized {
                    return Ok(());
                }
                let Some(retry_stream) = (unsafe { SHCreateMemStream(Some(sanitized.as_bytes())) })
                else {
                    return Ok(());
                };
                let _ = unsafe { retry_stream.Seek(0, STREAM_SEEK_SET, None) };
                match unsafe { dc5.CreateSvgDocument(&retry_stream, viewport) } {
                    Ok(doc) => doc,
                    Err(e2) => {
                        if is_device_lost(e2.code()) {
                            return Err(e2.code());
                        }
                        return Ok(());
                    }
                }
            }
        };

        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: ManuallyDrop::new(None),
        };
        let bmp = match unsafe {
            self.dc
                .CreateBitmap(D2D_SIZE_U { width: rw, height: rh }, None, 0, &props)
        } {
            Ok(b) => b,
            Err(e) => {
                if is_device_lost(e.code()) {
                    return Err(e.code());
                }
                return Ok(());
            }
        };

        let prev_target = unsafe { self.dc.GetTarget().ok() };
        let mut prev_transform = mat3x2!(IDENTITY_MAT);
        unsafe {
            self.dc.GetTransform(&mut prev_transform);
            self.dc.SetDpi(96.0, 96.0);
            self.dc.SetTarget(&bmp);
            self.dc.BeginDraw();
            let id_mat = mat3x2!(IDENTITY_MAT);
            self.dc.SetTransform(&id_mat);
            let transparent = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
            self.dc.Clear(Some(&transparent));
            dc5.DrawSvgDocument(&svg_doc);
        }
        let end_res = unsafe { self.dc.EndDraw(None, None) };
        unsafe {
            self.dc.SetTarget(prev_target.as_ref());
            self.dc.SetTransform(&prev_transform);
        }
        if let Err(e) = end_res {
            if is_device_lost(e.code()) {
                return Err(e.code());
            }
            return Ok(());
        }
        let bytes = (rw as usize).saturating_mul(rh as usize).saturating_mul(4);
        self.frame_svgs.insert(cache_key, bmp.clone());
        self.svg_bitmaps.insert(cache_key, bmp, bytes);
        Ok(())
    }

    #[inline]
    fn normalize_radii(w: f32, h: f32, radii: [f32; 4]) -> [f32; 4] {
        let mut r = [
            if radii[0].is_finite() { radii[0].max(0.0) } else { 0.0 },
            if radii[1].is_finite() { radii[1].max(0.0) } else { 0.0 },
            if radii[2].is_finite() { radii[2].max(0.0) } else { 0.0 },
            if radii[3].is_finite() { radii[3].max(0.0) } else { 0.0 },
        ];
        if w <= 0.0 || h <= 0.0 {
            return [0.0; 4];
        }
        let mut f = 1.0f32;
        for (sum, dim) in [
            (r[0] + r[1], w),
            (r[2] + r[3], w),
            (r[0] + r[3], h),
            (r[1] + r[2], h),
        ] {
            if sum > dim && sum > 0.0 {
                f = f.min(dim / sum);
            }
        }
        if f < 1.0 {
            for v in &mut r {
                *v *= f;
            }
        }
        r
    }

    #[inline]
    fn normalize_elliptical_radii(w: f32, h: f32, mut r: [(f32, f32); 4]) -> [(f32, f32); 4] {
        if w <= 0.0 || h <= 0.0 {
            return [(0.0, 0.0); 4];
        }
        for pair in &mut r {
            if !pair.0.is_finite() || pair.0 < 0.0 {
                pair.0 = 0.0;
            }
            if !pair.1.is_finite() || pair.1 < 0.0 {
                pair.1 = 0.0;
            }
            if pair.0 == 0.0 || pair.1 == 0.0 {
                *pair = (0.0, 0.0);
            }
        }
        let mut f = 1.0f32;
        for (sum, dim) in [
            (r[0].0 + r[1].0, w),
            (r[2].0 + r[3].0, w),
            (r[0].1 + r[3].1, h),
            (r[1].1 + r[2].1, h),
        ] {
            if sum > dim && sum > 0.0 {
                f = f.min(dim / sum);
            }
        }
        if f < 1.0 {
            for pair in &mut r {
                pair.0 *= f;
                pair.1 *= f;
            }
        }
        r
    }

    #[inline]
    fn uniform_radius(radii: [f32; 4]) -> Option<f32> {
        let r0 = radii[0];
        if radii.iter().all(|&r| (r - r0).abs() <= 0.01) {
            Some(r0)
        } else {
            None
        }
    }

    fn create_elliptical_radii_geometry(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r_xy: [(f32, f32); 4],
    ) -> Option<ID2D1Geometry> {
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let r = Self::normalize_elliptical_radii(w, h, r_xy);
        let all_zero = r.iter().all(|&(rx, ry)| rx <= 0.001 || ry <= 0.001);
        if all_zero {
            let rect = rect_f(x, y, w, h);
            let g = unsafe { self.d2d_factory.CreateRectangleGeometry(&rect).ok()? };
            return Some(g.into());
        }
        let (tl, tr, br, bl) = (r[0], r[1], r[2], r[3]);
        if (tl.0 - tl.1).abs() <= 0.01
            && (tl.0 - tr.0).abs() <= 0.01
            && (tl.0 - tr.1).abs() <= 0.01
            && (tl.0 - br.0).abs() <= 0.01
            && (tl.0 - br.1).abs() <= 0.01
            && (tl.0 - bl.0).abs() <= 0.01
            && (tl.0 - bl.1).abs() <= 0.01
        {
            let rr = D2D1_ROUNDED_RECT {
                rect: rect_f(x, y, w, h),
                radiusX: tl.0,
                radiusY: tl.1,
            };
            let g = unsafe { self.d2d_factory.CreateRoundedRectangleGeometry(&rr).ok()? };
            return Some(g.into());
        }
        let path = unsafe { self.d2d_factory.CreatePathGeometry().ok()? };
        let sink = unsafe { path.Open().ok()? };
        unsafe {
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            sink.BeginFigure(vec2!(x + tl.0, y), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(vec2!(x + w - tr.0, y));
            if tr.0 > 0.001 && tr.1 > 0.001 {
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: vec2!(x + w, y + tr.1),
                    size: D2D_SIZE_F { width: tr.0, height: tr.1 },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
            }
            sink.AddLine(vec2!(x + w, y + h - br.1));
            if br.0 > 0.001 && br.1 > 0.001 {
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: vec2!(x + w - br.0, y + h),
                    size: D2D_SIZE_F { width: br.0, height: br.1 },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
            }
            sink.AddLine(vec2!(x + bl.0, y + h));
            if bl.0 > 0.001 && bl.1 > 0.001 {
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: vec2!(x, y + h - bl.1),
                    size: D2D_SIZE_F { width: bl.0, height: bl.1 },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
            }
            sink.AddLine(vec2!(x, y + tl.1));
            if tl.0 > 0.001 && tl.1 > 0.001 {
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: vec2!(x + tl.0, y),
                    size: D2D_SIZE_F { width: tl.0, height: tl.1 },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close().ok()?;
        }
        Some(path.into())
    }

    fn create_rounded_rect_geometry(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
    ) -> Option<ID2D1Geometry> {
        let nr = Self::normalize_radii(w, h, radii);
        self.create_elliptical_radii_geometry(
            x,
            y,
            w,
            h,
            [(nr[0], nr[0]), (nr[1], nr[1]), (nr[2], nr[2]), (nr[3], nr[3])],
        )
    }

    fn fill_radii_rect(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        brush: &ID2D1Brush,
    ) {
        let nr = Self::normalize_radii(w, h, radii);
        if nr.iter().all(|&r| r <= 0.001) {
            let r = rect_f(x, y, w, h);
            unsafe { self.dc.FillRectangle(&r, brush) };
        } else if let Some(u) = Self::uniform_radius(nr) {
            let rr = D2D1_ROUNDED_RECT {
                rect: rect_f(x, y, w, h),
                radiusX: u,
                radiusY: u,
            };
            unsafe { self.dc.FillRoundedRectangle(&rr, brush) };
        } else if let Some(geom) = self.create_rounded_rect_geometry(x, y, w, h, nr) {
            unsafe { self.dc.FillGeometry(&geom, brush, None::<&ID2D1Brush>) };
        }
    }

    fn create_quad_geometry(&self, pts: [(f32, f32); 4]) -> Option<ID2D1Geometry> {
        let path = unsafe { self.d2d_factory.CreatePathGeometry().ok()? };
        let sink = unsafe { path.Open().ok()? };
        unsafe {
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            sink.BeginFigure(vec2!(pts[0].0, pts[0].1), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(vec2!(pts[1].0, pts[1].1));
            sink.AddLine(vec2!(pts[2].0, pts[2].1));
            sink.AddLine(vec2!(pts[3].0, pts[3].1));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close().ok()?;
        }
        Some(path.into())
    }

    fn combine_geometries(
        &self,
        a: &ID2D1Geometry,
        b: &ID2D1Geometry,
        mode: windows::Win32::Graphics::Direct2D::D2D1_COMBINE_MODE,
    ) -> Option<ID2D1Geometry> {
        let path = unsafe { self.d2d_factory.CreatePathGeometry().ok()? };
        let sink = unsafe { path.Open().ok()? };
        let simp: &ID2D1SimplifiedGeometrySink = &sink;
        let combined = unsafe {
            a.CombineWithGeometry(b, mode, None, D2D1_DEFAULT_FLATTENING_TOLERANCE, simp)
        };
        let closed = unsafe { sink.Close() };
        if combined.is_ok() && closed.is_ok() {
            Some(path.into())
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_border_sides(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        widths: [f32; 4],
        colors: [u32; 4],
        radii: [f32; 4],
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let wt = widths[0].max(0.0).min(h);
        let wr = widths[1].max(0.0).min(w);
        let wb = widths[2].max(0.0).min(h);
        let wl = widths[3].max(0.0).min(w);
        let sw = [wt, wr, wb, wl];
        let visible_colors: Vec<u32> = (0..4)
            .filter(|&i| sw[i] > 0.0 && (colors[i] >> 24) != 0)
            .map(|i| colors[i])
            .collect();
        if visible_colors.is_empty() {
            return;
        }
        let nr = Self::normalize_radii(w, h, radii);
        let Some(outer_geom) = self.create_rounded_rect_geometry(x, y, w, h, nr) else {
            return;
        };
        let iw = (w - wl - wr).max(0.0);
        let ih = (h - wt - wb).max(0.0);
        let ring_geom: ID2D1Geometry = if iw > 0.0 && ih > 0.0 {
            let inner_r = [
                ((nr[0] - wl).max(0.0), (nr[0] - wt).max(0.0)),
                ((nr[1] - wr).max(0.0), (nr[1] - wt).max(0.0)),
                ((nr[2] - wr).max(0.0), (nr[2] - wb).max(0.0)),
                ((nr[3] - wl).max(0.0), (nr[3] - wb).max(0.0)),
            ];
            let Some(inner_geom) =
                self.create_elliptical_radii_geometry(x + wl, y + wt, iw, ih, inner_r)
            else {
                return;
            };
            let Some(combined) =
                self.combine_geometries(&outer_geom, &inner_geom, D2D1_COMBINE_MODE_EXCLUDE)
            else {
                return;
            };
            combined
        } else {
            outer_geom
        };

        let first_col = visible_colors[0];
        let uniform_col = visible_colors.iter().all(|&c| c == first_col);
        if uniform_col {
            let c = argb_to_d2d(first_col);
            unsafe {
                self.solid_brush.SetColor(&c);
                self.dc
                    .FillGeometry(&ring_geom, &self.solid_brush, None::<&ID2D1Brush>);
            }
            return;
        }

        let ox0 = x;
        let oy0 = y;
        let ox1 = x + w;
        let oy1 = y + h;
        let ix0 = x + wl.min(w * 0.5);
        let iy0 = y + wt.min(h * 0.5);
        let ix1 = (x + w - wr).max(ix0);
        let iy1 = (y + h - wb).max(iy0);

        let quads = [
            // Top
            [(ox0, oy0), (ox1, oy0), (ix1, iy0), (ix0, iy0)],
            // Right
            [(ox1, oy0), (ox1, oy1), (ix1, iy1), (ix1, iy0)],
            // Bottom
            [(ox1, oy1), (ox0, oy1), (ix0, iy1), (ix1, iy1)],
            // Left
            [(ox0, oy1), (ox0, oy0), (ix0, iy0), (ix0, iy1)],
        ];
        for i in 0..4 {
            if sw[i] <= 0.0 || (colors[i] >> 24) == 0 {
                continue;
            }
            let Some(quad) = self.create_quad_geometry(quads[i]) else {
                continue;
            };
            let Some(side_geom) =
                self.combine_geometries(&ring_geom, &quad, D2D1_COMBINE_MODE_INTERSECT)
            else {
                continue;
            };
            let c = argb_to_d2d(colors[i]);
            unsafe {
                self.solid_brush.SetColor(&c);
                self.dc
                    .FillGeometry(&side_geom, &self.solid_brush, None::<&ID2D1Brush>);
            }
        }
    }

    fn push_rounded_clip_layer(&self, x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) -> bool {
        let Some(geom) = self.create_rounded_rect_geometry(x, y, w, h, radii) else {
            return false;
        };
        let mut lp = D2D1_LAYER_PARAMETERS1 {
            contentBounds: rect_f(x, y, w, h),
            geometricMask: ManuallyDrop::new(Some(geom)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: mat3x2!(IDENTITY_MAT),
            opacity: 1.0,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        unsafe {
            self.dc.PushLayer(&lp, None::<&ID2D1Layer>);
            // D2D1 PushLayer synchronously AddRefs geometricMask; drop local COM handle to avoid leak.
            ManuallyDrop::drop(&mut lp.geometricMask);
        }
        true
    }

    fn upload_pbgra_bitmap(
        &self,
        w: u32,
        h: u32,
        data: *const c_void,
        pitch: u32,
    ) -> Option<ID2D1Bitmap1> {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            colorContext: ManuallyDrop::new(None),
        };
        unsafe {
            self.dc
                .CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(data), pitch, &props)
                .ok()
        }
    }

    fn build_gradient_stops(stops: &[(f32, u32)]) -> Vec<D2D1_GRADIENT_STOP> {
        let mut out: Vec<D2D1_GRADIENT_STOP> = stops
            .iter()
            .filter(|(pos, _)| pos.is_finite())
            .map(|&(pos, argb)| D2D1_GRADIENT_STOP {
                position: pos.clamp(0.0, 1.0),
                color: argb_to_d2d(argb),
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

    fn push_excluded_border_box_layer(
        &self,
        outer: D2D_RECT_F,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
    ) -> bool {
        let Ok(outer_geom) = (unsafe { self.d2d_factory.CreateRectangleGeometry(&outer) }) else {
            return false;
        };
        let Some(inner_geom) = self.create_rounded_rect_geometry(x, y, w, h, radii) else {
            return false;
        };
        let outer_g: ID2D1Geometry = outer_geom.into();
        let Some(mask) =
            self.combine_geometries(&outer_g, &inner_geom, D2D1_COMBINE_MODE_EXCLUDE)
        else {
            return false;
        };
        let mut lp = D2D1_LAYER_PARAMETERS1 {
            contentBounds: outer,
            geometricMask: ManuallyDrop::new(Some(mask)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: mat3x2!(IDENTITY_MAT),
            opacity: 1.0,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        unsafe {
            self.dc.PushLayer(&lp, None::<&ID2D1Layer>);
            ManuallyDrop::drop(&mut lp.geometricMask);
        }
        true
    }

    fn acquire_filter_bitmap(&mut self, min_w: u32, min_h: u32) -> Option<(u32, u32, ID2D1Bitmap1)> {
        let bucket_w = ((min_w.saturating_add(63)) & !63).clamp(64, MAX_FILTER_DIM);
        let bucket_h = ((min_h.saturating_add(63)) & !63).clamp(64, MAX_FILTER_DIM);
        if let Some(idx) = self.filter_bitmap_pool.iter().position(|&(pw, ph, _)| {
            pw >= min_w && ph >= min_h && pw <= bucket_w.saturating_mul(2) && ph <= bucket_h.saturating_mul(2)
        }) {
            return Some(self.filter_bitmap_pool.swap_remove(idx));
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: ManuallyDrop::new(None),
        };
        let bmp = unsafe {
            self.dc
                .CreateBitmap(
                    D2D_SIZE_U {
                        width: bucket_w,
                        height: bucket_h,
                    },
                    None,
                    0,
                    &props,
                )
                .ok()?
        };
        Some((bucket_w, bucket_h, bmp))
    }

    fn recycle_frame_filter_bitmaps(&mut self) {
        let mut total_bytes: usize = self
            .filter_bitmap_pool
            .iter()
            .map(|&(w, h, _)| (w as usize).saturating_mul(h as usize).saturating_mul(4))
            .sum();
        for entry in self.frame_filter_bitmaps.drain(..) {
            let bytes = (entry.0 as usize)
                .saturating_mul(entry.1 as usize)
                .saturating_mul(4);
            if self.filter_bitmap_pool.len() < MAX_FILTER_POOL_ENTRIES
                && total_bytes.saturating_add(bytes) <= MAX_FILTER_POOL_BYTES
            {
                total_bytes = total_bytes.saturating_add(bytes);
                self.filter_bitmap_pool.push(entry);
            }
        }
    }

    fn acquire_filter_dc(&mut self) -> Option<(ID2D1DeviceContext, ID2D1SolidColorBrush)> {
        if let Some(pair) = self.filter_dc_pool.pop() {
            return Some(pair);
        }
        let dc = unsafe {
            self.d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .ok()?
        };
        unsafe { dc.SetDpi(96.0, 96.0) };
        let init_color = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let brush = unsafe { dc.CreateSolidColorBrush(&init_color, None).ok()? };
        Some((dc, brush))
    }

    fn flush_color_matrix_effect(
        dc: &ID2D1DeviceContext,
        pending: &mut Option<ColorMatrix5x4>,
        current_img: &mut ID2D1Image,
        effects: &mut Vec<ID2D1Effect>,
    ) {
        let Some(mat) = pending.take() else {
            return;
        };
        if mat.is_identity() {
            return;
        }
        let Ok(fx) = (unsafe { dc.CreateEffect(&CLSID_D2D1ColorMatrix) }) else {
            return;
        };
        unsafe {
            fx.SetInput(0, &*current_img, true);
            let ok = set_effect_mat5x4(&fx, D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0, &mat).is_ok()
                && set_effect_enum(
                    &fx,
                    D2D1_COLORMATRIX_PROP_ALPHA_MODE.0,
                    D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT.0,
                )
                .is_ok()
                && set_effect_bool(&fx, D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT.0, true).is_ok();
            if ok {
                if let Ok(out) = fx.GetOutput() {
                    *current_img = out;
                    effects.push(fx);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_filtered_bitmap(
        &self,
        offscreen_bmp: &ID2D1Bitmap1,
        fx: f32,
        fy: f32,
        sx: f32,
        sy: f32,
        filters: &[FilterOp],
        cur_mat: [f32; 6],
    ) {
        let Ok(mut current_img) = offscreen_bmp.cast::<ID2D1Image>() else {
            return;
        };
        let mut effects: Vec<ID2D1Effect> = Vec::new();
        let mut pending_mat: Option<ColorMatrix5x4> = None;
        let sigma_scale = (sx + sy) * 0.5;

        for op in filters {
            if let Some(m) = ColorMatrix5x4::from_filter_op(op) {
                pending_mat = Some(match pending_mat {
                    Some(prev) => prev.then(&m),
                    None => m,
                });
                continue;
            }
            Self::flush_color_matrix_effect(
                &self.dc,
                &mut pending_mat,
                &mut current_img,
                &mut effects,
            );
            match *op {
                FilterOp::Blur(radius) => {
                    let sigma = (radius.max(0.0) * sigma_scale).clamp(0.0, 250.0);
                    if sigma <= 0.001 {
                        continue;
                    }
                    let Ok(blur_fx) = (unsafe { self.dc.CreateEffect(&CLSID_D2D1GaussianBlur) })
                    else {
                        continue;
                    };
                    unsafe {
                        blur_fx.SetInput(0, &current_img, true);
                        let ok = set_effect_f32(
                            &blur_fx,
                            D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0,
                            sigma,
                        )
                        .is_ok()
                            && set_effect_enum(
                                &blur_fx,
                                D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0,
                                D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0,
                            )
                            .is_ok()
                            && set_effect_enum(
                                &blur_fx,
                                D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0,
                                D2D1_BORDER_MODE_SOFT.0,
                            )
                            .is_ok();
                        if ok {
                            if let Ok(out) = blur_fx.GetOutput() {
                                current_img = out;
                                effects.push(blur_fx);
                            }
                        }
                    }
                }
                FilterOp::DropShadow {
                    dx,
                    dy,
                    blur,
                    color,
                } => {
                    if color.a == 0 {
                        continue;
                    }
                    let Ok(shadow_fx) = (unsafe { self.dc.CreateEffect(&CLSID_D2D1Shadow) }) else {
                        continue;
                    };
                    let Ok(offset_fx) =
                        (unsafe { self.dc.CreateEffect(&CLSID_D2D12DAffineTransform) })
                    else {
                        continue;
                    };
                    let Ok(comp_fx) = (unsafe { self.dc.CreateEffect(&CLSID_D2D1Composite) }) else {
                        continue;
                    };
                    let sigma = (blur.max(0.0) * 0.5 * sigma_scale).clamp(0.0, 250.0);
                    let col_v = [
                        color.r as f32 / 255.0,
                        color.g as f32 / 255.0,
                        color.b as f32 / 255.0,
                        color.a as f32 / 255.0,
                    ];
                    unsafe {
                        shadow_fx.SetInput(0, &current_img, true);
                        let shadow_ok = set_effect_f32(
                            &shadow_fx,
                            D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0,
                            sigma,
                        )
                        .is_ok()
                            && set_effect_vec4(&shadow_fx, D2D1_SHADOW_PROP_COLOR.0, col_v).is_ok()
                            && set_effect_enum(
                                &shadow_fx,
                                D2D1_SHADOW_PROP_OPTIMIZATION.0,
                                D2D1_SHADOW_OPTIMIZATION_BALANCED.0,
                            )
                            .is_ok();
                        if !shadow_ok {
                            continue;
                        }
                        let Ok(shadow_out) = shadow_fx.GetOutput() else {
                            continue;
                        };
                        offset_fx.SetInput(0, &shadow_out, true);
                        let offset_ok = set_effect_mat3x2(
                            &offset_fx,
                            D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX.0,
                            [1.0, 0.0, 0.0, 1.0, dx * sx, dy * sy],
                        )
                        .is_ok()
                            && set_effect_enum(
                                &offset_fx,
                                D2D1_2DAFFINETRANSFORM_PROP_INTERPOLATION_MODE.0,
                                D2D1_2DAFFINETRANSFORM_INTERPOLATION_MODE_LINEAR.0,
                            )
                            .is_ok()
                            && set_effect_enum(
                                &offset_fx,
                                D2D1_2DAFFINETRANSFORM_PROP_BORDER_MODE.0,
                                D2D1_BORDER_MODE_SOFT.0,
                            )
                            .is_ok();
                        if !offset_ok {
                            continue;
                        }
                        let Ok(offset_out) = offset_fx.GetOutput() else {
                            continue;
                        };
                        if comp_fx.SetInputCount(2).is_err() {
                            continue;
                        }
                        comp_fx.SetInput(0, &offset_out, true);
                        comp_fx.SetInput(1, &current_img, true);
                        let comp_ok = set_effect_enum(
                            &comp_fx,
                            D2D1_COMPOSITE_PROP_MODE.0,
                            D2D1_COMPOSITE_MODE_SOURCE_OVER.0,
                        )
                        .is_ok();
                        if !comp_ok {
                            continue;
                        }
                        if let Ok(comp_out) = comp_fx.GetOutput() {
                            current_img = comp_out;
                            effects.push(shadow_fx);
                            effects.push(offset_fx);
                            effects.push(comp_fx);
                        }
                    }
                }
                _ => {}
            }
        }

        Self::flush_color_matrix_effect(
            &self.dc,
            &mut pending_mat,
            &mut current_img,
            &mut effects,
        );

        if (sx - 1.0).abs() < 1e-5 && (sy - 1.0).abs() < 1e-5 {
            let offset = vec2!(fx, fy);
            unsafe {
                self.dc.DrawImage(
                    &current_img,
                    Some(&offset),
                    None,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
            }
        } else {
            let draw_mat = mul_affine([1.0 / sx, 0.0, 0.0, 1.0 / sy, fx, fy], cur_mat);
            let m = mat3x2!(draw_mat);
            let restore = mat3x2!(cur_mat);
            let zero = vec2!(0.0, 0.0);
            unsafe {
                self.dc.SetTransform(&m);
                self.dc.DrawImage(
                    &current_img,
                    Some(&zero),
                    None,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
                self.dc.SetTransform(&restore);
            }
        }
        drop(effects);
    }

    fn finish_filter_frame(
        &mut self,
        frame: FilterFrame,
        scope_stack: &mut Vec<ScopeKind>,
        transform_stack: &mut Vec<[f32; 6]>,
        cur_mat: &mut [f32; 6],
        composite: bool,
    ) {
        let FilterFrame::Active {
            parent_dc,
            parent_brush,
            parent_scopes,
            parent_transforms,
            parent_mat,
            offscreen_bmp,
            bmp_w,
            bmp_h,
            fx,
            fy,
            sx,
            sy,
            filters,
        } = frame
        else {
            return;
        };

        while let Some(scope) = scope_stack.pop() {
            unsafe {
                match scope {
                    ScopeKind::ClipRect | ScopeKind::ClipRoundAxis => {
                        self.dc.PopAxisAlignedClip();
                    }
                    ScopeKind::ClipRoundLayer | ScopeKind::OpacityLayer => {
                        self.dc.PopLayer();
                    }
                }
            }
        }
        let end_ok = unsafe {
            self.dc.PopAxisAlignedClip();
            let res = self.dc.EndDraw(None, None);
            self.dc.SetTarget(None::<&ID2D1Image>);
            res.is_ok()
        };

        let off_dc = std::mem::replace(&mut self.dc, parent_dc);
        let off_brush = std::mem::replace(&mut self.solid_brush, parent_brush);
        *scope_stack = parent_scopes;
        *transform_stack = parent_transforms;
        *cur_mat = parent_mat;

        if self.filter_dc_pool.len() < MAX_FILTER_DEPTH {
            self.filter_dc_pool.push((off_dc, off_brush));
        }
        if composite && end_ok {
            self.draw_filtered_bitmap(&offscreen_bmp, fx, fy, sx, sy, &filters, *cur_mat);
        }
        self.frame_filter_bitmaps.push((bmp_w, bmp_h, offscreen_bmp));
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_box_shadow(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        spread: f32,
        color: u32,
        inset: bool,
    ) {
        if w <= 0.0 || h <= 0.0 || (color >> 24) == 0 {
            return;
        }
        let nr = Self::normalize_radii(w, h, radii);
        let any_radius = nr.iter().any(|&r| r > 0.001);
        let blur = blur.max(0.0);
        let target_alpha = ((color >> 24) & 0xFF) as f32 / 255.0;
        let r_ch = ((color >> 16) & 0xFF) as f32 / 255.0;
        let g_ch = ((color >> 8) & 0xFF) as f32 / 255.0;
        let b_ch = (color & 0xFF) as f32 / 255.0;
        let min_step_delta = 0.6 / 255.0;

        if inset {
            let border_rect = rect_f(x, y, w, h);
            let Ok(border_geom) = (unsafe { self.d2d_factory.CreateRectangleGeometry(&border_rect) })
            else {
                return;
            };
            let border_g: ID2D1Geometry = border_geom.into();
            let pushed_layer = if any_radius {
                self.push_rounded_clip_layer(x, y, w, h, nr)
            } else {
                false
            };
            if !pushed_layer {
                unsafe {
                    self.dc
                        .PushAxisAlignedClip(&border_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                }
            }

            let cut_x = x + offset_x + spread;
            let cut_y = y + offset_y + spread;
            let cut_w = (w - spread * 2.0).max(0.0);
            let cut_h = (h - spread * 2.0).max(0.0);
            let cut_r = nr.map(|r| if r > 0.0 { (r - spread).max(0.0) } else { 0.0 });

            let fill_outside_hole = |dist: f32, step_a: f32| {
                let hole_l = cut_x + dist;
                let hole_t = cut_y + dist;
                let hole_w = (cut_w - dist * 2.0).max(0.0);
                let hole_h = (cut_h - dist * 2.0).max(0.0);
                let hole_r = cut_r.map(|r| if r > 0.0 { (r - dist).max(0.0) } else { 0.0 });
                let hole_norm = Self::normalize_radii(hole_w, hole_h, hole_r);
                if hole_w <= 0.0 || hole_h <= 0.0 {
                    let c = D2D1_COLOR_F {
                        r: r_ch,
                        g: g_ch,
                        b: b_ch,
                        a: step_a,
                    };
                    unsafe {
                        self.solid_brush.SetColor(&c);
                        self.dc.FillRectangle(&border_rect, &self.solid_brush);
                    }
                    return;
                }
                if hole_norm.iter().all(|&r| r <= 0.001)
                    && hole_l <= x
                    && hole_t <= y
                    && hole_l + hole_w >= x + w
                    && hole_t + hole_h >= y + h
                {
                    return;
                }
                let Some(hole_geom) =
                    self.create_rounded_rect_geometry(hole_l, hole_t, hole_w, hole_h, hole_norm)
                else {
                    return;
                };
                if let Some(path) =
                    self.combine_geometries(&border_g, &hole_geom, D2D1_COMBINE_MODE_EXCLUDE)
                {
                    let c = D2D1_COLOR_F {
                        r: r_ch,
                        g: g_ch,
                        b: b_ch,
                        a: step_a,
                    };
                    unsafe {
                        self.solid_brush.SetColor(&c);
                        self.dc
                            .FillGeometry(&path, &self.solid_brush, None::<&ID2D1Brush>);
                    }
                }
            };

            if blur <= 0.5 {
                fill_outside_hole(0.0, target_alpha);
            } else {
                let d_max = (blur * 1.5).ceil();
                let d_min = -d_max;
                let steps = ((blur * 2.5).round() as usize).clamp(12, 32);
                let mut acc = 0.0f32;
                for i in 0..steps {
                    let t = i as f32 / (steps - 1) as f32;
                    let dist = d_max - (d_max - d_min) * t;
                    let tgt = target_alpha * gaussian_shadow_falloff(dist, blur);
                    if tgt <= acc || acc >= 0.999 {
                        continue;
                    }
                    if (tgt - acc) < min_step_delta && i + 1 < steps {
                        continue;
                    }
                    let step_a = ((tgt - acc) / (1.0 - acc)).clamp(0.0, 1.0);
                    acc = tgt;
                    fill_outside_hole(dist, step_a);
                }
            }

            unsafe {
                if pushed_layer {
                    self.dc.PopLayer();
                } else {
                    self.dc.PopAxisAlignedClip();
                }
            }
            return;
        }

        let base_w = (w + spread * 2.0).max(0.0);
        let base_h = (h + spread * 2.0).max(0.0);
        if base_w <= 0.0 || base_h <= 0.0 {
            return;
        }
        let left0 = x + offset_x - spread;
        let top0 = y + offset_y - spread;
        let d_max = if blur <= 0.5 { 0.0 } else { (blur * 1.5).ceil() };
        let outer = D2D_RECT_F {
            left: (left0 - d_max).min(x) - 1.0,
            top: (top0 - d_max).min(y) - 1.0,
            right: (left0 + base_w + d_max).max(x + w) + 1.0,
            bottom: (top0 + base_h + d_max).max(y + h) + 1.0,
        };
        let excluded = self.push_excluded_border_box_layer(outer, x, y, w, h, nr);
        let base_r = nr.map(|r| {
            if r > 0.0 {
                if spread >= 0.0 {
                    r + spread
                } else {
                    let ratio = (r / (-spread)).min(1.0);
                    (r + spread * (1.0 - (1.0 - ratio).powi(3))).max(0.0)
                }
            } else {
                0.0
            }
        });

        let fill_shadow_band = |expand: f32, step_a: f32| {
            let ew = base_w + expand * 2.0;
            let eh = base_h + expand * 2.0;
            if ew <= 0.0 || eh <= 0.0 {
                return;
            }
            let er = base_r.map(|r| {
                if r > 0.0 {
                    (r + expand).max(0.0)
                } else {
                    expand.max(0.0)
                }
            });
            let c = D2D1_COLOR_F {
                r: r_ch,
                g: g_ch,
                b: b_ch,
                a: step_a,
            };
            unsafe {
                self.solid_brush.SetColor(&c);
            }
            let brush: &ID2D1Brush = &self.solid_brush;
            self.fill_radii_rect(left0 - expand, top0 - expand, ew, eh, er, brush);
        };

        if blur <= 0.5 {
            fill_shadow_band(0.0, target_alpha);
        } else {
            let d_min = -d_max.min(base_w.min(base_h) * 0.5);
            let steps = ((blur * 2.5).round() as usize).clamp(12, 36);
            let mut acc = 0.0f32;
            for i in 0..steps {
                let t = i as f32 / (steps - 1) as f32;
                let dist = d_max - (d_max - d_min) * t;
                let tgt = target_alpha * gaussian_shadow_falloff(dist, blur);
                if tgt <= acc || acc >= 0.999 {
                    continue;
                }
                if (tgt - acc) < min_step_delta && i + 1 < steps {
                    continue;
                }
                let step_a = ((tgt - acc) / (1.0 - acc)).clamp(0.0, 1.0);
                acc = tgt;
                fill_shadow_band(dist, step_a);
            }
        }

        if excluded {
            unsafe {
                self.dc.PopLayer();
            }
        }
    }

    fn execute_commands(
        &mut self,
        cmds: &[DisplayCmd],
        font_specs: &[TextFontSpec],
        depth: u32,
        base_mat: [f32; 6],
    ) {
        if depth >= MAX_SUBLIST_DEPTH {
            return;
        }
        let mut scope_stack: Vec<ScopeKind> = Vec::new();
        let mut transform_stack: Vec<[f32; 6]> = Vec::new();
        let mut filter_stack: Vec<FilterFrame> = Vec::new();
        let mut cur_mat = base_mat;

        for cmd in cmds {
            match cmd {
                DisplayCmd::FillRect { x, y, w, h, color } => {
                    if *w <= 0.0 || *h <= 0.0 || (*color >> 24) == 0 {
                        continue;
                    }
                    let c = argb_to_d2d(*color);
                    let r = rect_f(*x, *y, *w, *h);
                    unsafe {
                        self.solid_brush.SetColor(&c);
                        self.dc.FillRectangle(&r, &self.solid_brush);
                    }
                }
                DisplayCmd::FillRoundedRect {
                    x,
                    y,
                    w,
                    h,
                    radii,
                    color,
                } => {
                    if *w <= 0.0 || *h <= 0.0 || (*color >> 24) == 0 {
                        continue;
                    }
                    let c = argb_to_d2d(*color);
                    unsafe {
                        self.solid_brush.SetColor(&c);
                    }
                    let brush: &ID2D1Brush = &self.solid_brush;
                    self.fill_radii_rect(*x, *y, *w, *h, *radii, brush);
                }
                DisplayCmd::StrokeRoundedRect {
                    x,
                    y,
                    w,
                    h,
                    radii,
                    thickness,
                    color,
                } => {
                    if *w <= 0.0 || *h <= 0.0 || *thickness <= 0.0 || (*color >> 24) == 0 {
                        continue;
                    }
                    let nr = Self::normalize_radii(*w, *h, *radii);
                    if let Some(u) = Self::uniform_radius(nr) {
                        let c = argb_to_d2d(*color);
                        unsafe {
                            self.solid_brush.SetColor(&c);
                            if *thickness * 2.0 >= *w || *thickness * 2.0 >= *h {
                                let rr = D2D1_ROUNDED_RECT {
                                    rect: rect_f(*x, *y, *w, *h),
                                    radiusX: u,
                                    radiusY: u,
                                };
                                self.dc.FillRoundedRectangle(&rr, &self.solid_brush);
                            } else {
                                let half = *thickness * 0.5;
                                let inset_rect = D2D_RECT_F {
                                    left: *x + half,
                                    top: *y + half,
                                    right: *x + *w - half,
                                    bottom: *y + *h - half,
                                };
                                let rad = (u - half)
                                    .max(0.0)
                                    .min((*w - *thickness) * 0.5)
                                    .min((*h - *thickness) * 0.5);
                                if rad > 0.0 {
                                    let rr = D2D1_ROUNDED_RECT {
                                        rect: inset_rect,
                                        radiusX: rad,
                                        radiusY: rad,
                                    };
                                    self.dc.DrawRoundedRectangle(
                                        &rr,
                                        &self.solid_brush,
                                        *thickness,
                                        None::<&ID2D1StrokeStyle>,
                                    );
                                } else {
                                    self.dc.DrawRectangle(
                                        &inset_rect,
                                        &self.solid_brush,
                                        *thickness,
                                        None::<&ID2D1StrokeStyle>,
                                    );
                                }
                            }
                        }
                    } else {
                        self.draw_border_sides(*x, *y, *w, *h, [*thickness; 4], [*color; 4], nr);
                    }
                }
                DisplayCmd::StrokeBorderSides {
                    x,
                    y,
                    w,
                    h,
                    widths,
                    colors,
                    radii,
                } => {
                    self.draw_border_sides(*x, *y, *w, *h, *widths, *colors, *radii);
                }
                DisplayCmd::PunchVideoHole { x, y, w, h, radii } => {
                    if *w <= 0.0 || *h <= 0.0 {
                        continue;
                    }
                    let transparent = D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.0,
                    };
                    unsafe {
                        self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
                        self.solid_brush.SetColor(&transparent);
                    }
                    let brush: &ID2D1Brush = &self.solid_brush;
                    self.fill_radii_rect(*x, *y, *w, *h, *radii, brush);
                    unsafe {
                        self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
                    }
                }
                DisplayCmd::LinearGradient {
                    x,
                    y,
                    w,
                    h,
                    radii,
                    angle_deg,
                    stops,
                } => {
                    if *w <= 0.0 || *h <= 0.0 || stops.is_empty() {
                        continue;
                    }
                    let d2d_stops = Self::build_gradient_stops(stops);
                    if d2d_stops.is_empty() {
                        continue;
                    }
                    let rad = (*angle_deg - 90.0).to_radians();
                    let dx = rad.cos();
                    let dy = rad.sin();
                    let half_len = 0.5 * (*w * dx.abs() + *h * dy.abs());
                    let cx = *x + *w * 0.5;
                    let cy = *y + *h * 0.5;
                    let lg_props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: vec2!(cx - dx * half_len, cy - dy * half_len),
                        endPoint: vec2!(cx + dx * half_len, cy + dy * half_len),
                    };
                    let rt: &ID2D1RenderTarget = &self.dc;
                    let Ok(stop_coll) = (unsafe {
                        rt.CreateGradientStopCollection(
                            &d2d_stops,
                            D2D1_GAMMA_2_2,
                            D2D1_EXTEND_MODE_CLAMP,
                        )
                    }) else {
                        continue;
                    };
                    let Ok(brush) =
                        (unsafe { self.dc.CreateLinearGradientBrush(&lg_props, None, &stop_coll) })
                    else {
                        continue;
                    };
                    let b: &ID2D1Brush = &brush;
                    self.fill_radii_rect(*x, *y, *w, *h, *radii, b);
                }
                DisplayCmd::RadialGradient {
                    x,
                    y,
                    w,
                    h,
                    radii,
                    stops,
                } => {
                    if *w <= 0.0 || *h <= 0.0 || stops.is_empty() {
                        continue;
                    }
                    let d2d_stops = Self::build_gradient_stops(stops);
                    if d2d_stops.is_empty() {
                        continue;
                    }
                    let rg_props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                        center: vec2!(*x + *w * 0.5, *y + *h * 0.5),
                        gradientOriginOffset: vec2!(0.0, 0.0),
                        radiusX: *w * 0.5,
                        radiusY: *h * 0.5,
                    };
                    let rt: &ID2D1RenderTarget = &self.dc;
                    let Ok(stop_coll) = (unsafe {
                        rt.CreateGradientStopCollection(
                            &d2d_stops,
                            D2D1_GAMMA_2_2,
                            D2D1_EXTEND_MODE_CLAMP,
                        )
                    }) else {
                        continue;
                    };
                    let Ok(brush) =
                        (unsafe { self.dc.CreateRadialGradientBrush(&rg_props, None, &stop_coll) })
                    else {
                        continue;
                    };
                    let b: &ID2D1Brush = &brush;
                    self.fill_radii_rect(*x, *y, *w, *h, *radii, b);
                }
                DisplayCmd::BoxShadow {
                    x,
                    y,
                    w,
                    h,
                    radii,
                    offset_x,
                    offset_y,
                    blur,
                    spread,
                    color,
                    inset,
                } => {
                    self.draw_box_shadow(
                        *x, *y, *w, *h, *radii, *offset_x, *offset_y, *blur, *spread, *color,
                        *inset,
                    );
                }
                DisplayCmd::DrawImage {
                    image,
                    x,
                    y,
                    w,
                    h,
                    radii,
                } => {
                    if *w <= 0.0 || *h <= 0.0 || image.w == 0 || image.h == 0 {
                        continue;
                    }
                    let Some(pitch) = image.w.checked_mul(4) else {
                        continue;
                    };
                    let Some(needed) = (pitch as usize).checked_mul(image.h as usize) else {
                        continue;
                    };
                    if image.pixels.len() < needed {
                        continue;
                    }
                    let bmp = if image.id != 0 {
                        let cached = self.image_bitmaps.get(&image.id).filter(|b| {
                            let sz = unsafe { b.GetPixelSize() };
                            sz.width == image.w && sz.height == image.h
                        });
                        if let Some(b) = cached {
                            b.clone()
                        } else {
                            let Some(b) = self.upload_pbgra_bitmap(
                                image.w,
                                image.h,
                                image.pixels.as_ptr().cast::<c_void>(),
                                pitch,
                            ) else {
                                continue;
                            };
                            self.image_bitmaps.insert(image.id, b.clone(), needed);
                            b
                        }
                    } else {
                        let Some(b) = self.upload_pbgra_bitmap(
                            image.w,
                            image.h,
                            image.pixels.as_ptr().cast::<c_void>(),
                            pitch,
                        ) else {
                            continue;
                        };
                        b
                    };
                    let dst = rect_f(*x, *y, *w, *h);
                    let clipped = radii.iter().any(|&r| r > 0.001)
                        && self.push_rounded_clip_layer(*x, *y, *w, *h, *radii);
                    unsafe {
                        self.dc.DrawBitmap(
                            &bmp,
                            Some(&dst),
                            1.0,
                            D2D1_INTERPOLATION_MODE_LINEAR,
                            None,
                            None,
                        );
                        if clipped {
                            self.dc.PopLayer();
                        }
                    }
                }
                DisplayCmd::DrawPbgra {
                    cache_key,
                    src_w,
                    src_h,
                    pixels,
                    x,
                    y,
                    w,
                    h,
                } => {
                    if *w <= 0.0 || *h <= 0.0 || *src_w == 0 || *src_h == 0 {
                        continue;
                    }
                    let Some(pitch) = src_w.checked_mul(4) else {
                        continue;
                    };
                    let Some(pixel_count) = (*src_w as usize).checked_mul(*src_h as usize) else {
                        continue;
                    };
                    if pixels.len() < pixel_count {
                        continue;
                    }
                    let bytes = pixel_count.saturating_mul(4);
                    let bmp = if let Some(key) = *cache_key {
                        let cached = self.pbgra_bitmaps.get(&key).filter(|b| {
                            let sz = unsafe { b.GetPixelSize() };
                            sz.width == *src_w && sz.height == *src_h
                        });
                        if let Some(b) = cached {
                            b.clone()
                        } else {
                            let Some(b) = self.upload_pbgra_bitmap(
                                *src_w,
                                *src_h,
                                pixels.as_ptr().cast::<c_void>(),
                                pitch,
                            ) else {
                                continue;
                            };
                            self.pbgra_bitmaps.insert(key, b.clone(), bytes);
                            b
                        }
                    } else {
                        let Some(b) = self.upload_pbgra_bitmap(
                            *src_w,
                            *src_h,
                            pixels.as_ptr().cast::<c_void>(),
                            pitch,
                        ) else {
                            continue;
                        };
                        b
                    };
                    let dst = rect_f(*x, *y, *w, *h);
                    unsafe {
                        self.dc.DrawBitmap(
                            &bmp,
                            Some(&dst),
                            1.0,
                            D2D1_INTERPOLATION_MODE_LINEAR,
                            None,
                            None,
                        );
                    }
                }
                DisplayCmd::DrawSvg {
                    key,
                    xml: _,
                    x,
                    y,
                    w,
                    h,
                } => {
                    if *w <= 0.0 || *h <= 0.0 {
                        continue;
                    }
                    let (rw, rh) = svg_raster_size(*w, *h);
                    let cache_key = (*key, rw, rh);
                    let Some(bmp) = self
                        .svg_bitmaps
                        .get(&cache_key)
                        .or_else(|| self.frame_svgs.get(&cache_key))
                        .cloned()
                    else {
                        continue;
                    };
                    let dst = rect_f(*x, *y, *w, *h);
                    unsafe {
                        self.dc.DrawBitmap(
                            &bmp,
                            Some(&dst),
                            1.0,
                            D2D1_INTERPOLATION_MODE_LINEAR,
                            None,
                            None,
                        );
                    }
                }
                DisplayCmd::DrawText {
                    text,
                    x,
                    y,
                    w,
                    h,
                    color,
                    font_id,
                    align,
                    wrap,
                    ellipsis,
                    vcenter,
                } => {
                    if text.is_empty() || (*color >> 24) == 0 {
                        continue;
                    }
                    let Some(font) = font_specs.get(*font_id as usize) else {
                        continue;
                    };
                    let Some(fmt) = self.resolve_text_format(font) else {
                        continue;
                    };
                    let utf16: Vec<u16> = text.encode_utf16().collect();
                    let Ok(utf16_len) = u32::try_from(utf16.len()) else {
                        continue;
                    };
                    let max_w = if *w > 0.0 { *w } else { 1_000_000.0 };
                    let max_h = if *h > 0.0 { *h } else { 1_000_000.0 };
                    let Ok(layout) = (unsafe {
                        self.dw.dwrite.CreateTextLayout(&utf16, &fmt, max_w, max_h)
                    }) else {
                        continue;
                    };
                    let dwrite_align = match align {
                        TextAlign::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                        TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                        TextAlign::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
                    };
                    let para_align = if *vcenter && *h > 0.0 {
                        DWRITE_PARAGRAPH_ALIGNMENT_CENTER
                    } else {
                        DWRITE_PARAGRAPH_ALIGNMENT_NEAR
                    };
                    let wrapping = if *wrap {
                        DWRITE_WORD_WRAPPING_WRAP
                    } else {
                        DWRITE_WORD_WRAPPING_NO_WRAP
                    };
                    let range = DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: utf16_len,
                    };
                    unsafe {
                        let _ = layout.SetTextAlignment(dwrite_align);
                        let _ = layout.SetParagraphAlignment(para_align);
                        let _ = layout.SetWordWrapping(wrapping);
                        if font.underline {
                            let _ = layout.SetUnderline(true, range);
                        }
                        if font.line_through {
                            let _ = layout.SetStrikethrough(true, range);
                        }
                        if *ellipsis {
                            if let Ok(sign) = self.dw.dwrite.CreateEllipsisTrimmingSign(&fmt) {
                                let trim = DWRITE_TRIMMING {
                                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                                    delimiter: 0,
                                    delimiterCount: 0,
                                };
                                let _ = layout.SetTrimming(&trim, &sign);
                            }
                        }
                        let c = argb_to_d2d(*color);
                        self.solid_brush.SetColor(&c);
                        self.dc.DrawTextLayout(
                            vec2!(*x, *y),
                            &layout,
                            &self.solid_brush,
                            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                        );
                    }
                }
                DisplayCmd::PushClipRect { x, y, w, h } => {
                    let clip = rect_f(*x, *y, (*w).max(0.0), (*h).max(0.0));
                    unsafe {
                        self.dc
                            .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    }
                    scope_stack.push(ScopeKind::ClipRect);
                }
                DisplayCmd::PopClipRect => {
                    if scope_stack.last() == Some(&ScopeKind::ClipRect) {
                        scope_stack.pop();
                        unsafe { self.dc.PopAxisAlignedClip() };
                    }
                }
                DisplayCmd::PushClipRoundRect {
                    x,
                    y,
                    w,
                    h,
                    radii,
                } => {
                    if radii.iter().any(|&r| r > 0.001)
                        && *w > 0.0
                        && *h > 0.0
                        && self.push_rounded_clip_layer(*x, *y, *w, *h, *radii)
                    {
                        scope_stack.push(ScopeKind::ClipRoundLayer);
                    } else {
                        let clip = rect_f(*x, *y, (*w).max(0.0), (*h).max(0.0));
                        unsafe {
                            self.dc
                                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        }
                        scope_stack.push(ScopeKind::ClipRoundAxis);
                    }
                }
                DisplayCmd::PopClipRoundRect => match scope_stack.last() {
                    Some(ScopeKind::ClipRoundLayer) => {
                        scope_stack.pop();
                        unsafe { self.dc.PopLayer() };
                    }
                    Some(ScopeKind::ClipRoundAxis) => {
                        scope_stack.pop();
                        unsafe { self.dc.PopAxisAlignedClip() };
                    }
                    _ => {}
                },
                DisplayCmd::PushTransform { mat } => {
                    transform_stack.push(cur_mat);
                    cur_mat = mul_affine(*mat, cur_mat);
                    let m = mat3x2!(cur_mat);
                    unsafe { self.dc.SetTransform(&m) };
                }
                DisplayCmd::PopTransform => {
                    if let Some(prev) = transform_stack.pop() {
                        cur_mat = prev;
                        let m = mat3x2!(cur_mat);
                        unsafe { self.dc.SetTransform(&m) };
                    }
                }
                DisplayCmd::PushOpacity { x, y, w, h, alpha } => {
                    let bounds = if *w > 0.0 && *h > 0.0 {
                        rect_f(*x, *y, *w, *h)
                    } else {
                        infinite_rect_f()
                    };
                    let lp = D2D1_LAYER_PARAMETERS1 {
                        contentBounds: bounds,
                        geometricMask: ManuallyDrop::new(None),
                        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        maskTransform: mat3x2!(IDENTITY_MAT),
                        opacity: alpha.clamp(0.0, 1.0),
                        opacityBrush: ManuallyDrop::new(None),
                        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                    };
                    unsafe {
                        self.dc.PushLayer(&lp, None::<&ID2D1Layer>);
                    }
                    scope_stack.push(ScopeKind::OpacityLayer);
                }
                DisplayCmd::PopOpacity => {
                    if scope_stack.last() == Some(&ScopeKind::OpacityLayer) {
                        scope_stack.pop();
                        unsafe { self.dc.PopLayer() };
                    }
                }
                DisplayCmd::PushFilter {
                    x,
                    y,
                    w,
                    h,
                    filters,
                } => {
                    if filters.is_empty()
                        || !x.is_finite()
                        || !y.is_finite()
                        || !w.is_finite()
                        || !h.is_finite()
                        || *w <= 0.0
                        || *h <= 0.0
                        || filter_stack.len() >= MAX_FILTER_DEPTH
                    {
                        filter_stack.push(FilterFrame::Passthrough);
                        continue;
                    }
                    let fw = *w;
                    let fh = *h;
                    let bw = (fw.ceil() as u32).clamp(1, MAX_FILTER_DIM);
                    let bh = (fh.ceil() as u32).clamp(1, MAX_FILTER_DIM);
                    let (sx, sy) = if fw <= MAX_FILTER_DIM as f32 && fh <= MAX_FILTER_DIM as f32 {
                        (1.0, 1.0)
                    } else {
                        (bw as f32 / fw, bh as f32 / fh)
                    };
                    let Some((bmp_w, bmp_h, off_bmp)) = self.acquire_filter_bitmap(bw, bh) else {
                        filter_stack.push(FilterFrame::Passthrough);
                        continue;
                    };
                    let Some((off_dc, off_brush)) = self.acquire_filter_dc() else {
                        self.frame_filter_bitmaps.push((bmp_w, bmp_h, off_bmp));
                        filter_stack.push(FilterFrame::Passthrough);
                        continue;
                    };
                    let off_base_mat = [sx, 0.0, 0.0, sy, -(*x) * sx, -(*y) * sy];
                    unsafe {
                        off_dc.SetDpi(96.0, 96.0);
                        off_dc.SetTarget(&off_bmp);
                        off_dc.BeginDraw();
                        let id_mat = mat3x2!(IDENTITY_MAT);
                        off_dc.SetTransform(&id_mat);
                        let transparent = D2D1_COLOR_F {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        };
                        off_dc.Clear(Some(&transparent));
                        let clip = rect_f(0.0, 0.0, bw as f32, bh as f32);
                        off_dc.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        let m = mat3x2!(off_base_mat);
                        off_dc.SetTransform(&m);
                    }
                    let parent_dc = std::mem::replace(&mut self.dc, off_dc);
                    let parent_brush = std::mem::replace(&mut self.solid_brush, off_brush);
                    let parent_scopes = std::mem::take(&mut scope_stack);
                    let parent_transforms = std::mem::take(&mut transform_stack);
                    let parent_mat = cur_mat;
                    cur_mat = off_base_mat;
                    filter_stack.push(FilterFrame::Active {
                        parent_dc,
                        parent_brush,
                        parent_scopes,
                        parent_transforms,
                        parent_mat,
                        offscreen_bmp: off_bmp,
                        bmp_w,
                        bmp_h,
                        fx: *x,
                        fy: *y,
                        sx,
                        sy,
                        filters: filters.clone(),
                    });
                }
                DisplayCmd::PopFilter => {
                    if let Some(frame) = filter_stack.pop() {
                        self.finish_filter_frame(
                            frame,
                            &mut scope_stack,
                            &mut transform_stack,
                            &mut cur_mat,
                            true,
                        );
                    }
                }
                DisplayCmd::SubList {
                    x,
                    y,
                    w,
                    h,
                    radii,
                    scale_x,
                    scale_y,
                    list,
                } => {
                    if *w <= 0.0 || *h <= 0.0 || *scale_x == 0.0 || *scale_y == 0.0 {
                        continue;
                    }
                    let pushed_layer = if radii.iter().any(|&r| r > 0.001) {
                        self.push_rounded_clip_layer(*x, *y, *w, *h, *radii)
                    } else {
                        false
                    };
                    if !pushed_layer {
                        let clip = rect_f(*x, *y, *w, *h);
                        unsafe {
                            self.dc
                                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        }
                    }
                    if (list.clear_color >> 24) != 0 {
                        let c = argb_to_d2d(list.clear_color);
                        let bg = rect_f(*x, *y, *w, *h);
                        unsafe {
                            self.solid_brush.SetColor(&c);
                            self.dc.FillRectangle(&bg, &self.solid_brush);
                        }
                    }
                    let sub_local = [*scale_x, 0.0, 0.0, *scale_y, *x, *y];
                    let sub_mat = mul_affine(sub_local, cur_mat);
                    let m = mat3x2!(sub_mat);
                    unsafe { self.dc.SetTransform(&m) };
                    self.execute_commands(&list.cmds, &list.font_specs, depth + 1, sub_mat);
                    let restore = mat3x2!(cur_mat);
                    unsafe {
                        self.dc.SetTransform(&restore);
                        if pushed_layer {
                            self.dc.PopLayer();
                        } else {
                            self.dc.PopAxisAlignedClip();
                        }
                    }
                }
            }
        }

        while let Some(frame) = filter_stack.pop() {
            self.finish_filter_frame(
                frame,
                &mut scope_stack,
                &mut transform_stack,
                &mut cur_mat,
                false,
            );
        }

        while let Some(scope) = scope_stack.pop() {
            unsafe {
                match scope {
                    ScopeKind::ClipRect | ScopeKind::ClipRoundAxis => {
                        self.dc.PopAxisAlignedClip();
                    }
                    ScopeKind::ClipRoundLayer | ScopeKind::OpacityLayer => {
                        self.dc.PopLayer();
                    }
                }
            }
        }
        if !transform_stack.is_empty() {
            let restore = mat3x2!(base_mat);
            unsafe { self.dc.SetTransform(&restore) };
        }
    }
}

thread_local! {
    static GPU_CTX: RefCell<Option<SharedGpuContext>> = const { RefCell::new(None) };
    static DWRITE_MEASURE_TLS: RefCell<Option<DWriteState>> = const { RefCell::new(None) };
}

fn reset_gpu_tls_on_loss() {
    GPU_GEN.fetch_add(1, Ordering::AcqRel);
    let _ = GPU_CTX.try_with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = None;
        }
    });
}

#[allow(dead_code)]
pub fn shutdown_gpu_tls() {
    let _ = GPU_CTX.try_with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = None;
        }
    });
    let _ = DWRITE_MEASURE_TLS.try_with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = None;
        }
    });
}

#[allow(dead_code)]
pub fn trim_gpu_caches(clear_bitmaps: bool) {
    let _ = GPU_CTX.try_with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            return;
        };
        let Some(ctx) = guard.as_mut() else {
            return;
        };
        ctx.frame_svgs.clear();
        ctx.frame_filter_bitmaps.clear();
        if clear_bitmaps {
            ctx.image_bitmaps.clear();
            ctx.pbgra_bitmaps.clear();
            ctx.svg_bitmaps.clear();
            ctx.dw.text_formats.clear();
            ctx.filter_bitmap_pool.clear();
            for (dc, _) in ctx.filter_dc_pool.drain(..) {
                unsafe {
                    dc.SetTarget(None::<&ID2D1Image>);
                }
            }
        }
        if let Ok(dxgi3) = ctx.dxgi_device.cast::<IDXGIDevice3>() {
            unsafe {
                dxgi3.Trim();
            }
        }
    });
    if clear_bitmaps {
        let _ = DWRITE_MEASURE_TLS.try_with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                if let Some(dw) = guard.as_mut() {
                    dw.text_formats.clear();
                }
            }
        });
        crate::web::os_d2d::trim_d2d_shared();
    }
}

#[allow(dead_code)]
pub fn shared_d3d11_device() -> Option<ID3D11Device> {
    GPU_CTX
        .try_with(|slot| {
            let mut guard = slot.try_borrow_mut().ok()?;
            if guard.is_none() {
                *guard = SharedGpuContext::create();
            }
            guard.as_ref().map(|ctx| ctx.d3d_device.clone())
        })
        .ok()
        .flatten()
}

#[allow(dead_code)]
pub fn shared_dcomp_and_dxgi_manager() -> Option<(IDCompositionDevice, IMFDXGIDeviceManager)> {
    GPU_CTX
        .try_with(|slot| {
            let mut guard = slot.try_borrow_mut().ok()?;
            if guard.is_none() {
                *guard = SharedGpuContext::create();
            }
            let ctx = guard.as_ref()?;
            Some((
                ctx.dcomp.as_ref()?.clone(),
                ctx.mf_dxgi_manager.as_ref()?.clone(),
            ))
        })
        .ok()
        .flatten()
}

fn create_swap_chain_target_bitmap(
    dc: &ID2D1DeviceContext,
    swap_chain: &IDXGISwapChain1,
) -> windows::core::Result<ID2D1Bitmap1> {
    let surface: IDXGISurface = unsafe { swap_chain.GetBuffer(0)? };
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        colorContext: ManuallyDrop::new(None),
    };
    unsafe { dc.CreateBitmapFromDxgiSurface(&surface, Some(&props)) }
}

struct SurfaceResources {
    device_gen: u64,
    visual_gen: u64,
    swap_chain: IDXGISwapChain1,
    dcomp_target: IDCompositionTarget,
    root_visual: IDCompositionVisual,
    video_layer_visual: IDCompositionVisual,
    page_visual: IDCompositionVisual,
    target_bitmap: Option<ID2D1Bitmap1>,
}

enum PresentOutcome {
    Ok,
    DeviceLost,
    Failed,
}

#[allow(dead_code)]
pub struct GpuSurface {
    hwnd: HWND,
    width: u32,
    height: u32,
    res: Option<SurfaceResources>,
}

impl Drop for GpuSurface {
    fn drop(&mut self) {
        self.detach_resources();
    }
}

#[allow(dead_code)]
impl GpuSurface {
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Option<Self> {
        if hwnd.0.is_null() {
            return None;
        }
        let w = width.max(1);
        let h = height.max(1);
        let res = Self::create_resources(hwnd, w, h)?;
        Some(Self {
            hwnd,
            width: w,
            height: h,
            res: Some(res),
        })
    }

    pub fn visual_gen(&self) -> u64 {
        self.res.as_ref().map_or(0, |r| r.visual_gen)
    }

    fn create_resources(hwnd: HWND, width: u32, height: u32) -> Option<SurfaceResources> {
        GPU_CTX.with(|slot| {
            let mut guard = slot.borrow_mut();
            if guard.is_none() {
                *guard = SharedGpuContext::create();
            }
            let ctx = guard.as_ref()?;
            let dcomp = ctx.dcomp.as_ref()?;

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width.max(1),
                Height: height.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: BOOL(0),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap_chain = unsafe {
                ctx.dxgi_factory
                    .CreateSwapChainForComposition(&ctx.d3d_device, &desc, None::<&IDXGIOutput>)
                    .ok()?
            };
            // Layer order: video_layer_visual sits below page_visual; PunchVideoHole reveals video underneath CSS overlays.
            let dcomp_target = unsafe { dcomp.CreateTargetForHwnd(hwnd, false).ok()? };
            let root_visual = unsafe { dcomp.CreateVisual().ok()? };
            let video_layer_visual = unsafe { dcomp.CreateVisual().ok()? };
            let page_visual = unsafe { dcomp.CreateVisual().ok()? };
            unsafe {
                page_visual.SetContent(&swap_chain).ok()?;
                root_visual
                    .AddVisual(&video_layer_visual, false, None::<&IDCompositionVisual>)
                    .ok()?;
                root_visual
                    .AddVisual(&page_visual, true, Some(&video_layer_visual))
                    .ok()?;
                dcomp_target.SetRoot(&root_visual).ok()?;
                dcomp.Commit().ok()?;
            }
            let target_bitmap = create_swap_chain_target_bitmap(&ctx.dc, &swap_chain).ok()?;
            Some(SurfaceResources {
                device_gen: ctx.generation,
                visual_gen: VISUAL_GEN.fetch_add(1, Ordering::Relaxed),
                swap_chain,
                dcomp_target,
                root_visual,
                video_layer_visual,
                page_visual,
                target_bitmap: Some(target_bitmap),
            })
        })
    }

    fn detach_resources(&mut self) {
        if let Some(mut res) = self.res.take() {
            res.target_bitmap = None;
            unsafe {
                let _ = res.video_layer_visual.RemoveAllVisuals();
                let _ = res.page_visual.SetContent(None::<&IUnknown>);
                let _ = res.root_visual.RemoveAllVisuals();
                let _ = res.dcomp_target.SetRoot(None::<&IDCompositionVisual>);
            }
            drop(res);
            let _ = GPU_CTX.try_with(|slot| {
                if let Ok(guard) = slot.try_borrow() {
                    if let Some(ctx) = guard.as_ref() {
                        if let Some(dcomp) = ctx.dcomp.as_ref() {
                            let _ = unsafe { dcomp.Commit() };
                        }
                    }
                }
            });
        }
    }

    pub fn attach_child_visual(&self, visual: &IDCompositionVisual) -> bool {
        let Some(res) = self.res.as_ref() else {
            return false;
        };
        if unsafe {
            res.video_layer_visual
                .AddVisual(visual, true, None::<&IDCompositionVisual>)
        }
        .is_err()
        {
            return false;
        }
        self.commit_dcomp()
    }

    pub fn detach_child_visual(&self, visual: &IDCompositionVisual) -> bool {
        let Some(res) = self.res.as_ref() else {
            return false;
        };
        if unsafe { res.video_layer_visual.RemoveVisual(visual) }.is_err() {
            return false;
        }
        self.commit_dcomp()
    }

    pub fn commit_dcomp(&self) -> bool {
        if self.res.is_none() {
            return false;
        }
        GPU_CTX
            .try_with(|slot| {
                let Ok(guard) = slot.try_borrow() else {
                    return false;
                };
                let Some(dcomp) = guard.as_ref().and_then(|ctx| ctx.dcomp.as_ref()) else {
                    return false;
                };
                unsafe { dcomp.Commit() }.is_ok()
            })
            .unwrap_or(false)
    }

    fn rebuild(&mut self, width: u32, height: u32) -> bool {
        // Release the prior IDCompositionTarget before creating a new non-topmost target on hwnd.
        self.detach_resources();
        let w = width.max(1);
        let h = height.max(1);
        match Self::create_resources(self.hwnd, w, h) {
            Some(res) => {
                self.width = w;
                self.height = h;
                self.res = Some(res);
                true
            }
            None => false,
        }
    }

    pub fn present(
        &mut self,
        list: &DisplayList,
        webfonts: Option<(u64, &[Arc<[u8]>])>,
    ) -> bool {
        let w = list.width.max(1) as u32;
        let h = list.height.max(1) as u32;

        for attempt in 0..2 {
            let need_rebuild = GPU_CTX.with(|slot| {
                let mut guard = slot.borrow_mut();
                if guard.is_none() {
                    *guard = SharedGpuContext::create();
                }
                match (guard.as_ref(), self.res.as_ref()) {
                    (Some(ctx), Some(res)) => ctx.generation != res.device_gen,
                    _ => true,
                }
            });
            if need_rebuild && !self.rebuild(w, h) {
                return false;
            }

            let outcome = GPU_CTX.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(ctx) = guard.as_mut() else {
                    return PresentOutcome::Failed;
                };
                let Some(res) = self.res.as_mut() else {
                    return PresentOutcome::Failed;
                };

                if w != self.width || h != self.height || res.target_bitmap.is_none() {
                    unsafe { ctx.dc.SetTarget(None::<&ID2D1Image>) };
                    res.target_bitmap = None;
                    if let Err(e) = unsafe {
                        res.swap_chain.ResizeBuffers(
                            2,
                            w,
                            h,
                            DXGI_FORMAT_B8G8R8A8_UNORM,
                            DXGI_SWAP_CHAIN_FLAG(0),
                        )
                    } {
                        return if is_device_lost(e.code()) {
                            PresentOutcome::DeviceLost
                        } else {
                            PresentOutcome::Failed
                        };
                    }
                    match create_swap_chain_target_bitmap(&ctx.dc, &res.swap_chain) {
                        Ok(bmp) => res.target_bitmap = Some(bmp),
                        Err(e) => {
                            return if is_device_lost(e.code()) {
                                PresentOutcome::DeviceLost
                            } else {
                                PresentOutcome::Failed
                            };
                        }
                    }
                    self.width = w;
                    self.height = h;
                    if let Some(dcomp) = ctx.dcomp.as_ref() {
                        let _ = unsafe { dcomp.Commit() };
                    }
                }

                ctx.sync_webfonts(webfonts);
                if let Err(hr) = ctx.pre_rasterize_svgs(list) {
                    return if is_device_lost(hr) {
                        PresentOutcome::DeviceLost
                    } else {
                        PresentOutcome::Failed
                    };
                }

                let Some(target) = res.target_bitmap.as_ref() else {
                    ctx.frame_svgs.clear();
                    return PresentOutcome::Failed;
                };
                unsafe {
                    ctx.dc.SetDpi(96.0, 96.0);
                    ctx.dc.SetTarget(target);
                    ctx.dc.BeginDraw();
                    let id_mat = mat3x2!(IDENTITY_MAT);
                    ctx.dc.SetTransform(&id_mat);
                    let opaque_clear = 0xFF00_0000 | (list.clear_color & 0x00FF_FFFF);
                    let clear = argb_to_d2d(opaque_clear);
                    ctx.dc.Clear(Some(&clear));
                }
                ctx.execute_commands(&list.cmds, &list.font_specs, 0, IDENTITY_MAT);
                let end_res = unsafe { ctx.dc.EndDraw(None, None) };
                unsafe { ctx.dc.SetTarget(None::<&ID2D1Image>) };
                ctx.frame_svgs.clear();
                ctx.recycle_frame_filter_bitmaps();

                if let Err(e) = end_res {
                    return if is_device_lost(e.code()) {
                        PresentOutcome::DeviceLost
                    } else {
                        PresentOutcome::Failed
                    };
                }

                let present_hr = unsafe { res.swap_chain.Present(0, DXGI_PRESENT(0)) };
                if present_hr.is_err() {
                    return if is_device_lost(present_hr) {
                        PresentOutcome::DeviceLost
                    } else {
                        PresentOutcome::Failed
                    };
                }
                PresentOutcome::Ok
            });

            match outcome {
                PresentOutcome::Ok => return true,
                PresentOutcome::DeviceLost => {
                    self.detach_resources();
                    reset_gpu_tls_on_loss();
                    if attempt == 0 && self.rebuild(w, h) {
                        continue;
                    }
                    return false;
                }
                PresentOutcome::Failed => return false,
            }
        }
        false
    }
}

#[allow(dead_code)]
pub fn render_display_list_to_pbgra(
    list: &DisplayList,
    webfonts: Option<(u64, &[Arc<[u8]>])>,
) -> Option<(u32, u32, Vec<u8>)> {
    if list.width <= 0 || list.height <= 0 {
        return None;
    }
    let w = (list.width as u32).min(MAX_OFFSCREEN_DIM);
    let h = (list.height as u32).min(MAX_OFFSCREEN_DIM);
    let row_bytes = (w as usize).checked_mul(4)?;
    let total_bytes = row_bytes.checked_mul(h as usize)?;

    enum OffscreenOutcome {
        Ok(Vec<u8>),
        DeviceLost,
        Failed,
    }

    for attempt in 0..2 {
        let outcome = GPU_CTX.with(|slot| {
            let mut guard = slot.borrow_mut();
            if guard.is_none() {
                *guard = SharedGpuContext::create();
            }
            let Some(ctx) = guard.as_mut() else {
                return OffscreenOutcome::Failed;
            };

            ctx.sync_webfonts(webfonts);
            if let Err(hr) = ctx.pre_rasterize_svgs(list) {
                return if is_device_lost(hr) {
                    OffscreenOutcome::DeviceLost
                } else {
                    OffscreenOutcome::Failed
                };
            }

            let pixel_format = D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            };
            let target_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: pixel_format,
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                colorContext: ManuallyDrop::new(None),
            };
            let cpu_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: pixel_format,
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CANNOT_DRAW | D2D1_BITMAP_OPTIONS_CPU_READ,
                colorContext: ManuallyDrop::new(None),
            };
            let size = D2D_SIZE_U {
                width: w,
                height: h,
            };

            let target = match unsafe { ctx.dc.CreateBitmap(size, None, 0, &target_props) } {
                Ok(b) => b,
                Err(e) => {
                    ctx.frame_svgs.clear();
                    return if is_device_lost(e.code()) {
                        OffscreenOutcome::DeviceLost
                    } else {
                        OffscreenOutcome::Failed
                    };
                }
            };
            let staging = match unsafe { ctx.dc.CreateBitmap(size, None, 0, &cpu_props) } {
                Ok(b) => b,
                Err(e) => {
                    ctx.frame_svgs.clear();
                    return if is_device_lost(e.code()) {
                        OffscreenOutcome::DeviceLost
                    } else {
                        OffscreenOutcome::Failed
                    };
                }
            };

            unsafe {
                ctx.dc.SetDpi(96.0, 96.0);
                ctx.dc.SetTarget(&target);
                ctx.dc.BeginDraw();
                let id_mat = mat3x2!(IDENTITY_MAT);
                ctx.dc.SetTransform(&id_mat);
                let clear = argb_to_d2d(list.clear_color);
                ctx.dc.Clear(Some(&clear));
            }
            ctx.execute_commands(&list.cmds, &list.font_specs, 0, IDENTITY_MAT);
            let end_res = unsafe { ctx.dc.EndDraw(None, None) };
            unsafe { ctx.dc.SetTarget(None::<&ID2D1Image>) };
            ctx.frame_svgs.clear();
            ctx.recycle_frame_filter_bitmaps();

            if let Err(e) = end_res {
                return if is_device_lost(e.code()) {
                    OffscreenOutcome::DeviceLost
                } else {
                    OffscreenOutcome::Failed
                };
            }

            if let Err(e) = unsafe { staging.CopyFromBitmap(None, &target, None) } {
                return if is_device_lost(e.code()) {
                    OffscreenOutcome::DeviceLost
                } else {
                    OffscreenOutcome::Failed
                };
            }

            let mapped = match unsafe { staging.Map(D2D1_MAP_OPTIONS_READ) } {
                Ok(m) => m,
                Err(e) => {
                    return if is_device_lost(e.code()) {
                        OffscreenOutcome::DeviceLost
                    } else {
                        OffscreenOutcome::Failed
                    };
                }
            };
            let pitch = mapped.pitch as usize;
            let mut out = vec![0u8; total_bytes];
            let valid = !mapped.bits.is_null() && pitch >= row_bytes;
            if valid {
                for row in 0..(h as usize) {
                    unsafe {
                        ptr::copy_nonoverlapping(
                            mapped.bits.add(row * pitch),
                            out.as_mut_ptr().add(row * row_bytes),
                            row_bytes,
                        );
                    }
                }
            }
            let _ = unsafe { staging.Unmap() };

            if valid {
                OffscreenOutcome::Ok(out)
            } else {
                OffscreenOutcome::Failed
            }
        });

        match outcome {
            OffscreenOutcome::Ok(pixels) => return Some((w, h, pixels)),
            OffscreenOutcome::DeviceLost => {
                reset_gpu_tls_on_loss();
                if attempt == 0 {
                    continue;
                }
                return None;
            }
            OffscreenOutcome::Failed => return None,
        }
    }
    None
}

#[allow(dead_code)]
pub fn measure_text_dwrite(
    text: &str,
    font: &TextFontSpec,
    max_w: Option<f32>,
    webfonts: Option<(u64, &[Arc<[u8]>])>,
) -> Option<(f32, f32)> {
    let font_size = if font.size.is_finite() && font.size > 0.0 {
        font.size
    } else {
        16.0
    };
    if text.is_empty() {
        return Some((0.0, (font_size * 1.2).max(1.0)));
    }
    let utf16: Vec<u16> = text.encode_utf16().collect();
    if u32::try_from(utf16.len()).is_err() {
        return None;
    }

    DWRITE_MEASURE_TLS.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.is_none() {
            *guard = DWriteState::create();
        }
        let dw = guard.as_mut()?;
        dw.sync_webfonts(webfonts);
        let fmt = dw.resolve_text_format(font)?;
        let (layout_w, wrapping) = match max_w {
            Some(mw) if mw.is_finite() && mw > 0.0 => (mw, DWRITE_WORD_WRAPPING_WRAP),
            _ => (1_000_000.0, DWRITE_WORD_WRAPPING_NO_WRAP),
        };
        let layout = unsafe {
            dw.dwrite
                .CreateTextLayout(&utf16, &fmt, layout_w, 1_000_000.0)
                .ok()?
        };
        let _ = unsafe { layout.SetWordWrapping(wrapping) };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { layout.GetMetrics(&mut metrics).ok()? };
        let w = metrics
            .widthIncludingTrailingWhitespace
            .max(metrics.width)
            .max(0.0);
        let h = metrics.height.max(font_size);
        Some((w, h))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::PbgraImage;

    fn px_bgra(buf: &[u8], stride_w: u32, x: u32, y: u32) -> (u8, u8, u8, u8) {
        let idx = ((y * stride_w + x) * 4) as usize;
        (buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3])
    }

    fn base_font(size: f32, weight: u16) -> TextFontSpec {
        TextFontSpec {
            family: "Segoe UI".to_string(),
            fallbacks: vec!["Arial".to_string()],
            size,
            weight,
            italic: false,
            mono: false,
            underline: false,
            line_through: false,
        }
    }

    #[test]
    fn gpu_offscreen_renders_primitives_gradients_shadows_svg_image_text_opacity_and_sublist() {
        let cyan_img = Arc::new(PbgraImage {
            id: 101,
            w: 4,
            h: 4,
            pixels: [0xFFu8, 0xFF, 0x00, 0xFF].repeat(16),
        });
        let magenta_pbgra: Arc<[u32]> = Arc::from(vec![0xFFFF_00FFu32; 16]);
        let svg_xml: Arc<str> = Arc::from(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32"><rect width="32" height="32" fill="#ff0000"/></svg>"##,
        );

        let child_list = Arc::new(DisplayList {
            width: 24,
            height: 24,
            clear_color: 0xFF00_4080,
            font_specs: Vec::new(),
            cmds: vec![DisplayCmd::FillRect {
                x: 4.0,
                y: 4.0,
                w: 16.0,
                h: 16.0,
                color: 0xFFFF_8000,
            }],
        });

        let mut text_font = base_font(20.0, 600);
        text_font.underline = true;

        let list = DisplayList {
            width: 256,
            height: 256,
            clear_color: 0xFF10_1010,
            font_specs: vec![text_font],
            cmds: vec![
                // Solid rect (red)
                DisplayCmd::FillRect {
                    x: 4.0,
                    y: 4.0,
                    w: 24.0,
                    h: 24.0,
                    color: 0xFFFF_0000,
                },
                // Rounded rect (green)
                DisplayCmd::FillRoundedRect {
                    x: 34.0,
                    y: 4.0,
                    w: 26.0,
                    h: 26.0,
                    radii: [8.0; 4],
                    color: 0xFF00_FF00,
                },
                // Stroked rounded ring (blue)
                DisplayCmd::StrokeRoundedRect {
                    x: 4.0,
                    y: 34.0,
                    w: 56.0,
                    h: 26.0,
                    radii: [6.0; 4],
                    thickness: 4.0,
                    color: 0xFF00_00FF,
                },
                // Linear gradient 90deg (left red -> right blue)
                DisplayCmd::LinearGradient {
                    x: 66.0,
                    y: 4.0,
                    w: 60.0,
                    h: 24.0,
                    radii: [0.0; 4],
                    angle_deg: 90.0,
                    stops: vec![(0.0, 0xFFFF_0000), (1.0, 0xFF00_00FF)],
                },
                // Radial gradient (white center -> black edge)
                DisplayCmd::RadialGradient {
                    x: 66.0,
                    y: 34.0,
                    w: 60.0,
                    h: 26.0,
                    radii: [4.0; 4],
                    stops: vec![(0.0, 0xFFFF_FFFF), (1.0, 0xFF00_0000)],
                },
                // Outset box shadow on white backing
                DisplayCmd::FillRect {
                    x: 130.0,
                    y: 4.0,
                    w: 58.0,
                    h: 28.0,
                    color: 0xFFFF_FFFF,
                },
                DisplayCmd::BoxShadow {
                    x: 140.0,
                    y: 8.0,
                    w: 20.0,
                    h: 16.0,
                    radii: [4.0; 4],
                    offset_x: 6.0,
                    offset_y: 4.0,
                    blur: 6.0,
                    spread: 0.0,
                    color: 0xC000_0000,
                    inset: false,
                },
                // DrawImage (cyan) & DrawPbgra (magenta)
                DisplayCmd::DrawImage {
                    image: cyan_img,
                    x: 132.0,
                    y: 36.0,
                    w: 24.0,
                    h: 24.0,
                    radii: [0.0; 4],
                },
                DisplayCmd::DrawPbgra {
                    cache_key: Some(42),
                    src_w: 4,
                    src_h: 4,
                    pixels: magenta_pbgra,
                    x: 162.0,
                    y: 36.0,
                    w: 24.0,
                    h: 24.0,
                },
                // Inline SVG (red rect)
                DisplayCmd::DrawSvg {
                    key: 7,
                    xml: svg_xml,
                    x: 200.0,
                    y: 8.0,
                    w: 48.0,
                    h: 48.0,
                },
                // DirectWrite Vietnamese text on white banner
                DisplayCmd::FillRect {
                    x: 4.0,
                    y: 70.0,
                    w: 248.0,
                    h: 52.0,
                    color: 0xFFFF_FFFF,
                },
                DisplayCmd::DrawText {
                    text: "Xin chào Việt Nam".to_string(),
                    x: 10.0,
                    y: 76.0,
                    w: 236.0,
                    h: 40.0,
                    color: 0xFF00_0000,
                    font_id: 0,
                    align: TextAlign::Left,
                    wrap: false,
                    ellipsis: false,
                    vcenter: true,
                },
                // Clip rect
                DisplayCmd::PushClipRect {
                    x: 8.0,
                    y: 140.0,
                    w: 20.0,
                    h: 20.0,
                },
                DisplayCmd::FillRect {
                    x: 8.0,
                    y: 140.0,
                    w: 50.0,
                    h: 20.0,
                    color: 0xFFFF_FF00,
                },
                DisplayCmd::PopClipRect,
                // Transform
                DisplayCmd::PushTransform {
                    mat: [1.0, 0.0, 0.0, 1.0, 70.0, 140.0],
                },
                DisplayCmd::FillRect {
                    x: 0.0,
                    y: 0.0,
                    w: 24.0,
                    h: 24.0,
                    color: 0xFF00_FF80,
                },
                DisplayCmd::PopTransform,
                // Opacity layer (50% white over black -> mid-gray)
                DisplayCmd::FillRect {
                    x: 132.0,
                    y: 140.0,
                    w: 48.0,
                    h: 48.0,
                    color: 0xFF00_0000,
                },
                DisplayCmd::PushOpacity {
                    x: 132.0,
                    y: 140.0,
                    w: 48.0,
                    h: 48.0,
                    alpha: 0.5,
                },
                DisplayCmd::FillRect {
                    x: 132.0,
                    y: 140.0,
                    w: 48.0,
                    h: 48.0,
                    color: 0xFFFF_FFFF,
                },
                DisplayCmd::PopOpacity,
                // Nested SubList with rounded clip + 2x scale
                DisplayCmd::SubList {
                    x: 196.0,
                    y: 140.0,
                    w: 48.0,
                    h: 48.0,
                    radii: [6.0; 4],
                    scale_x: 2.0,
                    scale_y: 2.0,
                    list: child_list,
                },
            ],
        };

        let (w, h, pixels) =
            render_display_list_to_pbgra(&list, None).expect("offscreen GPU render");
        assert_eq!((w, h), (256, 256));
        assert_eq!(pixels.len(), 256 * 256 * 4);

        // Solid red rect
        let (b, g, r, a) = px_bgra(&pixels, w, 16, 16);
        assert!(r >= 250 && g <= 5 && b <= 5 && a == 255, "red rect: ({r},{g},{b},{a})");

        // Rounded green rect center & clipped corner
        let (b, g, r, a) = px_bgra(&pixels, w, 47, 17);
        assert!(g >= 250 && r <= 5 && b <= 5 && a == 255, "green rounded rect: ({r},{g},{b},{a})");
        let (b, g, r, _) = px_bgra(&pixels, w, 34, 4);
        assert!(r < 32 && g < 32 && b < 32, "rounded corner should stay dark: ({r},{g},{b})");

        // Stroked blue ring edge vs hollow interior
        let (b, g, r, a) = px_bgra(&pixels, w, 32, 35);
        assert!(b >= 240 && r <= 10 && g <= 10 && a == 255, "blue ring edge: ({r},{g},{b},{a})");
        let (b, g, r, _) = px_bgra(&pixels, w, 32, 47);
        assert!(r < 32 && g < 32 && b < 32, "ring interior should be hollow: ({r},{g},{b})");

        // Linear gradient left red -> right blue
        let (lb, _, lr, la) = px_bgra(&pixels, w, 68, 16);
        let (rb, _, rr, ra) = px_bgra(&pixels, w, 124, 16);
        assert!(la == 255 && lr > 200 && lb < 60, "linear grad left: ({lr},{lb})");
        assert!(ra == 255 && rb > 200 && rr < 60, "linear grad right: ({rr},{rb})");

        // Radial gradient center brighter than edge
        let (_, _, cr, _) = px_bgra(&pixels, w, 96, 47);
        let (_, _, er, _) = px_bgra(&pixels, w, 68, 47);
        assert!(cr > 210 && cr > er + 80, "radial grad center={cr}, edge={er}");

        // Outset box shadow darkened white backing outside border-box while excluding interior
        let (_, _, sr, _) = px_bgra(&pixels, w, 162, 20);
        assert!(sr < 200, "box shadow pixel outside border-box should darken white backing, got r={sr}");
        let (_, _, in_r, _) = px_bgra(&pixels, w, 150, 16);
        assert!(in_r >= 250, "outset box shadow must not darken element border-box interior, got r={in_r}");

        // DrawImage cyan & DrawPbgra magenta
        let (b, g, r, a) = px_bgra(&pixels, w, 144, 48);
        assert!(b >= 245 && g >= 245 && r <= 10 && a == 255, "cyan image: ({r},{g},{b},{a})");
        let (b, g, r, a) = px_bgra(&pixels, w, 174, 48);
        assert!(r >= 245 && b >= 245 && g <= 10 && a == 255, "magenta pbgra: ({r},{g},{b},{a})");

        // Inline SVG red rect
        let (b, g, r, a) = px_bgra(&pixels, w, 224, 32);
        assert!(r >= 240 && g <= 15 && b <= 15 && a >= 240, "svg rect: ({r},{g},{b},{a})");

        // DirectWrite Vietnamese text produced dark glyph ink on white banner
        let mut dark_ink_pixels = 0usize;
        for ty in 76..116 {
            for tx in 10..240 {
                let (b, g, r, _) = px_bgra(&pixels, w, tx, ty);
                if r < 100 && g < 100 && b < 100 {
                    dark_ink_pixels += 1;
                }
            }
        }
        assert!(
            dark_ink_pixels > 40,
            "expected DirectWrite Vietnamese text ink pixels, found {dark_ink_pixels}"
        );

        // Clip rect: inside yellow, outside stays background
        let (b, g, r, _) = px_bgra(&pixels, w, 18, 150);
        assert!(r >= 245 && g >= 245 && b <= 10, "inside clip yellow: ({r},{g},{b})");
        let (b, g, r, _) = px_bgra(&pixels, w, 45, 150);
        assert!(r < 32 && g < 32 && b < 32, "outside clip should stay dark: ({r},{g},{b})");

        // Transform translated rect
        let (b, g, r, _) = px_bgra(&pixels, w, 82, 152);
        assert!(r <= 10 && g >= 245 && (118..=138).contains(&b), "transformed rect: ({r},{g},{b})");

        // Opacity layer (~50% white over black)
        let (b, g, r, a) = px_bgra(&pixels, w, 156, 164);
        assert!(
            a == 255 && (110..=145).contains(&r) && (110..=145).contains(&g) && (110..=145).contains(&b),
            "opacity layer mid-gray: ({r},{g},{b},{a})"
        );

        // Nested SubList: scaled orange rect, navy clear_color border, rounded corner clipped
        let (b, g, r, _) = px_bgra(&pixels, w, 220, 164);
        assert!(r >= 245 && (118..=138).contains(&g) && b <= 10, "sublist orange: ({r},{g},{b})");
        let (b, g, r, _) = px_bgra(&pixels, w, 199, 164);
        assert!(r <= 10 && (56..=72).contains(&g) && (118..=138).contains(&b), "sublist navy bg: ({r},{g},{b})");
        let (b, g, r, _) = px_bgra(&pixels, w, 196, 140);
        assert!(r < 32 && g < 32 && b < 32, "sublist rounded corner should stay dark: ({r},{g},{b})");
    }

    #[test]
    fn gpu_measure_text_dwrite_scales_with_size_and_weight() {
        let f14 = base_font(14.0, 400);
        let f28 = base_font(28.0, 400);
        let (w14, h14) = measure_text_dwrite("Hello Madify GPU Renderer", &f14, None, None)
            .expect("measure 14px");
        let (w28, h28) = measure_text_dwrite("Hello Madify GPU Renderer", &f28, None, None)
            .expect("measure 28px");
        assert!(w14.is_finite() && h14.is_finite() && w14 > 0.0 && h14 > 0.0);
        assert!(w28.is_finite() && h28.is_finite() && w28 > w14 * 1.5 && h28 > h14 * 1.5);

        let f_reg = base_font(18.0, 400);
        let f_bold = base_font(18.0, 700);
        let (w_reg, _) = measure_text_dwrite("MMMMMMMMMM", &f_reg, None, None).expect("regular");
        let (w_bold, _) = measure_text_dwrite("MMMMMMMMMM", &f_bold, None, None).expect("bold");
        assert!(w_bold >= w_reg, "expected bold ({w_bold}) >= regular ({w_reg})");

        let long_text = "Xin chào Việt Nam — DirectWrite hardware text wrapping measurement test";
        let (w_line, h_line) = measure_text_dwrite(long_text, &f14, None, None).expect("single line");
        let (w_wrap, h_wrap) =
            measure_text_dwrite(long_text, &f14, Some(90.0), None).expect("wrapped");
        assert!(w_wrap < w_line && w_wrap <= 105.0, "wrapped w={w_wrap}, single w={w_line}");
        assert!(h_wrap > h_line * 1.5, "wrapped h={h_wrap}, single h={h_line}");

        shutdown_gpu_tls();
    }

    #[test]
    fn phase4b_gpu_shared_d3d11_multithread_and_mf_dxgi_device_manager() {
        let dev = shared_d3d11_device().expect("shared D3D11 device");
        let dev2 = shared_d3d11_device().expect("reused shared D3D11 device");
        assert_eq!(dev.as_raw(), dev2.as_raw());

        let mt: ID3D11Multithread = dev.cast().expect("ID3D11Multithread");
        assert!(
            unsafe { mt.GetMultithreadProtected() }.as_bool(),
            "shared D3D11 device should be multithread-protected"
        );

        let mgr = GPU_CTX
            .with(|slot| {
                slot.borrow()
                    .as_ref()
                    .and_then(|ctx| ctx.mf_dxgi_manager.clone())
            })
            .expect("SharedGpuContext should initialize IMFDXGIDeviceManager");
        let handle = unsafe { mgr.OpenDeviceHandle() }.expect("OpenDeviceHandle");
        unsafe { mgr.CloseDeviceHandle(handle) }.expect("CloseDeviceHandle");

        if let Some((dcomp, shared_mgr)) = shared_dcomp_and_dxgi_manager() {
            assert_eq!(shared_mgr.as_raw(), mgr.as_raw());
            let visual = unsafe { dcomp.CreateVisual() }.expect("CreateVisual");
            drop(visual);
        }

        drop(mgr);
        drop(mt);
        drop(dev2);
        drop(dev);
        shutdown_gpu_tls();
    }

    #[test]
    fn phase8_svg_frame_retention_and_css_sanitizer() {
        assert_eq!(IMAGE_CACHE_MAX_BYTES, 24 * 1024 * 1024);
        assert_eq!(PBGRA_CACHE_MAX_BYTES, 12 * 1024 * 1024);
        assert_eq!(SVG_CACHE_MAX_BYTES, 16 * 1024 * 1024);

        let dirty = concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" style="color: var(--fg)">"##,
            r##"<style type="text/css">.a { fill: var(--accent); }</style>"##,
            r##"<path font-style="italic" style="fill: #00ff00; stroke: rgba(0, 0, 0, 0.5); stroke-width: calc(1px + 1px); background: color-mix(in srgb, red, blue)" d="M0 0h24v24H0z"/>"##,
            r##"</svg>"##,
        );
        let cleaned = sanitize_svg_for_d2d(dirty);
        assert!(!cleaned.contains("<style"), "style block must be stripped: {cleaned}");
        assert!(!cleaned.contains("var("), "var() must be stripped: {cleaned}");
        assert!(!cleaned.contains("rgba("), "rgba() must be stripped: {cleaned}");
        assert!(!cleaned.contains("calc("), "calc() must be stripped: {cleaned}");
        assert!(!cleaned.contains("color-mix("), "color-mix() must be stripped: {cleaned}");
        assert!(
            cleaned.contains(r#"font-style="italic""#),
            "font-style attribute must be preserved: {cleaned}"
        );
        assert!(
            cleaned.contains(r##"style="fill: #00ff00""##),
            "valid SVG 1.1 style declaration must remain: {cleaned}"
        );
        assert!(
            cleaned.contains(r#"d="M0 0h24v24H0z""#),
            "path geometry must remain: {cleaned}"
        );

        let red_svg: Arc<str> = Arc::from(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect width="16" height="16" fill="#ff0000"/></svg>"##,
        );
        let blue_svg: Arc<str> = Arc::from(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect width="16" height="16" fill="#0000ff"/></svg>"##,
        );
        let mut cmds = Vec::with_capacity(SVG_CACHE_MAX_ENTRIES + 16);
        cmds.push(DisplayCmd::DrawSvg {
            key: 900_000,
            xml: Arc::clone(&red_svg),
            x: 0.0,
            y: 0.0,
            w: 16.0,
            h: 16.0,
        });
        for i in 1..(SVG_CACHE_MAX_ENTRIES + 16) {
            cmds.push(DisplayCmd::DrawSvg {
                key: 900_000 + i as u64,
                xml: Arc::clone(&blue_svg),
                x: 16.0,
                y: 0.0,
                w: 16.0,
                h: 16.0,
            });
        }
        let list = DisplayList {
            width: 32,
            height: 16,
            clear_color: 0xFF00_0000,
            font_specs: Vec::new(),
            cmds,
        };
        let (w, h, pixels) =
            render_display_list_to_pbgra(&list, None).expect("offscreen GPU render >256 SVGs");
        assert_eq!((w, h), (32, 16));
        let (b0, g0, r0, a0) = px_bgra(&pixels, w, 8, 8);
        assert!(
            r0 >= 240 && g0 <= 15 && b0 <= 15 && a0 >= 240,
            "first SVG must survive >256 intra-frame SVG eviction, got ({r0},{g0},{b0},{a0})"
        );
        let (b1, g1, r1, a1) = px_bgra(&pixels, w, 24, 8);
        assert!(
            b1 >= 240 && r1 <= 15 && g1 <= 15 && a1 >= 240,
            "trailing SVGs must also render, got ({r1},{g1},{b1},{a1})"
        );
        let frame_svgs_empty = GPU_CTX.with(|slot| {
            slot.borrow()
                .as_ref()
                .map_or(true, |ctx| ctx.frame_svgs.is_empty())
        });
        assert!(frame_svgs_empty, "frame_svgs must be cleared after EndDraw");
    }

    #[test]
    fn phase9_gaussian_box_shadow_erfc_falloff_and_border_box_exclusion() {
        let blur = 12.0f32;
        let sigma = blur * 0.5;
        assert!((gaussian_shadow_falloff(0.0, blur) - 0.5).abs() < 1e-5);
        assert!((gaussian_shadow_falloff(sigma, blur) - 0.158_655).abs() < 1e-4);
        assert!((gaussian_shadow_falloff(2.0 * sigma, blur) - 0.022_750).abs() < 1e-4);
        assert!((gaussian_shadow_falloff(-sigma, blur) - 0.841_345).abs() < 1e-4);
        assert!((gaussian_shadow_falloff(-2.0 * sigma, blur) - 0.977_250).abs() < 1e-4);
        assert_eq!(gaussian_shadow_falloff(0.0, 0.0), 1.0);
        assert_eq!(gaussian_shadow_falloff(1.0, 0.0), 0.0);

        // Outset shadow with blur=12 (sigma=6) over white background.
        let list = DisplayList {
            width: 160,
            height: 120,
            clear_color: 0xFFFF_FFFF,
            font_specs: Vec::new(),
            cmds: vec![
                DisplayCmd::BoxShadow {
                    x: 30.0,
                    y: 30.0,
                    w: 40.0,
                    h: 40.0,
                    radii: [0.0; 4],
                    offset_x: 0.0,
                    offset_y: 0.0,
                    blur: 12.0,
                    spread: 0.0,
                    color: 0xFF00_0000,
                    inset: false,
                },
                // Inset shadow on second box at x=104..136, y=30..62 (outside box 1 blur extent).
                DisplayCmd::BoxShadow {
                    x: 104.0,
                    y: 30.0,
                    w: 32.0,
                    h: 32.0,
                    radii: [4.0; 4],
                    offset_x: 0.0,
                    offset_y: 0.0,
                    blur: 8.0,
                    spread: 0.0,
                    color: 0xC000_0000,
                    inset: true,
                },
            ],
        };
        let (w, h, px) = render_display_list_to_pbgra(&list, None).expect("shadow render");
        assert_eq!((w, h), (160, 120));

        // Element border-box interior (30..70, 30..70) must remain un-darkened white.
        let (_, _, interior_r, _) = px_bgra(&px, w, 50, 50);
        assert!(interior_r >= 250, "interior must stay white, got r={interior_r}");

        // Sample outward from right edge x=70 at y=50: edge, +1sigma(6px), +2sigma(12px).
        let (_, _, edge_r, _) = px_bgra(&px, w, 70, 50);
        let (_, _, s1_r, _) = px_bgra(&px, w, 76, 50);
        let (_, _, s2_r, _) = px_bgra(&px, w, 82, 50);
        assert!(
            edge_r < s1_r && s1_r < s2_r,
            "Gaussian falloff must lighten monotonically: edge={edge_r}, 1s={s1_r}, 2s={s2_r}"
        );
        // At +1sigma (alpha ~ 0.159), white*(1-0.159) ~ 214; old smoothstep over-darkened to ~66.
        assert!(
            (195..=235).contains(&s1_r),
            "1-sigma pixel should match W3C Gaussian (~214), got {s1_r}"
        );
        // At +2sigma (alpha ~ 0.023), white*(1-0.023) ~ 249.
        assert!(
            s2_r >= 240,
            "2-sigma pixel should match W3C Gaussian (~249), got {s2_r}"
        );

        // Inset shadow: near edge x=105, y=46 should be darker than center x=120, y=46.
        let (_, _, in_edge_r, _) = px_bgra(&px, w, 105, 46);
        let (_, _, in_mid_r, _) = px_bgra(&px, w, 120, 46);
        assert!(
            in_edge_r + 30 < in_mid_r,
            "inset shadow edge ({in_edge_r}) must be darker than center ({in_mid_r})"
        );
    }

    #[test]
    fn phase9_css_filter_color_matrix_math_and_gpu_pipeline() {
        use crate::web::css::Color;

        let approx = |a: [f32; 4], b: [f32; 4], eps: f32| {
            a.iter()
                .zip(b.iter())
                .all(|(x, y)| (x - y).abs() <= eps)
        };

        assert!(ColorMatrix5x4::IDENTITY.is_identity());
        assert!(approx(
            ColorMatrix5x4::IDENTITY.apply([0.2, 0.4, 0.6, 0.8]),
            [0.2, 0.4, 0.6, 0.8],
            1e-5
        ));

        let bright = ColorMatrix5x4::from_filter_op(&FilterOp::Brightness(0.5)).unwrap();
        assert!(approx(bright.apply([0.8, 0.4, 0.2, 1.0]), [0.4, 0.2, 0.1, 1.0], 1e-5));

        let contrast0 = ColorMatrix5x4::from_filter_op(&FilterOp::Contrast(0.0)).unwrap();
        assert!(approx(contrast0.apply([0.9, 0.1, 0.3, 1.0]), [0.5, 0.5, 0.5, 1.0], 1e-5));

        let gray = ColorMatrix5x4::from_filter_op(&FilterOp::Grayscale(1.0)).unwrap();
        assert!(approx(
            gray.apply([1.0, 0.0, 0.0, 1.0]),
            [0.2126, 0.2126, 0.2126, 1.0],
            1e-4
        ));

        let inv = ColorMatrix5x4::from_filter_op(&FilterOp::Invert(1.0)).unwrap();
        assert!(approx(inv.apply([1.0, 0.25, 0.0, 0.7]), [0.0, 0.75, 1.0, 0.7], 1e-5));

        let sepia = ColorMatrix5x4::from_filter_op(&FilterOp::Sepia(1.0)).unwrap();
        assert!(approx(
            sepia.apply([1.0, 0.0, 0.0, 1.0]),
            [0.393, 0.349, 0.272, 1.0],
            1e-4
        ));

        let hue0 = ColorMatrix5x4::from_filter_op(&FilterOp::HueRotate(0.0)).unwrap();
        assert!(hue0.is_identity());
        let hue360 =
            ColorMatrix5x4::from_filter_op(&FilterOp::HueRotate(std::f32::consts::TAU)).unwrap();
        assert!(hue360.is_identity());
        let hue90 = ColorMatrix5x4::from_filter_op(&FilterOp::HueRotate(
            std::f32::consts::FRAC_PI_2,
        ))
        .unwrap();
        // Neutral gray must be preserved under any hue rotation.
        assert!(approx(hue90.apply([0.5, 0.5, 0.5, 1.0]), [0.5, 0.5, 0.5, 1.0], 1e-4));

        // Consecutive matrix multiplication preserves exact order.
        let inv_then_half = inv.then(&bright);
        assert!(approx(
            inv_then_half.apply([0.0, 1.0, 0.5, 1.0]),
            [0.5, 0.0, 0.25, 1.0],
            1e-5
        ));
        let half_then_inv = bright.then(&inv);
        assert!(approx(
            half_then_inv.apply([0.0, 1.0, 0.5, 1.0]),
            [1.0, 0.5, 0.75, 1.0],
            1e-5
        ));

        // GPU end-to-end PushFilter/PopFilter test: invert, grayscale, blur, drop-shadow.
        let list = DisplayList {
            width: 192,
            height: 64,
            clear_color: 0xFF00_0000,
            font_specs: Vec::new(),
            cmds: vec![
                // 1) Invert(1.0) on red square -> cyan
                DisplayCmd::PushFilter {
                    x: 4.0,
                    y: 8.0,
                    w: 32.0,
                    h: 32.0,
                    filters: vec![FilterOp::Invert(1.0)],
                },
                DisplayCmd::FillRect {
                    x: 4.0,
                    y: 8.0,
                    w: 32.0,
                    h: 32.0,
                    color: 0xFFFF_0000,
                },
                DisplayCmd::PopFilter,
                // 2) Grayscale(1.0) on pure green -> neutral gray (~182)
                DisplayCmd::PushFilter {
                    x: 44.0,
                    y: 8.0,
                    w: 32.0,
                    h: 32.0,
                    filters: vec![FilterOp::Grayscale(1.0)],
                },
                DisplayCmd::FillRect {
                    x: 44.0,
                    y: 8.0,
                    w: 32.0,
                    h: 32.0,
                    color: 0xFF00_FF00,
                },
                DisplayCmd::PopFilter,
                // 3) Blur(4.0) on white square -> bleeds gray outside edge
                DisplayCmd::PushFilter {
                    x: 80.0,
                    y: 0.0,
                    w: 48.0,
                    h: 48.0,
                    filters: vec![FilterOp::Blur(4.0)],
                },
                DisplayCmd::FillRect {
                    x: 92.0,
                    y: 12.0,
                    w: 24.0,
                    h: 24.0,
                    color: 0xFFFF_FFFF,
                },
                DisplayCmd::PopFilter,
                // 4) DropShadow(8, 8, 2, blue) on red square
                DisplayCmd::PushFilter {
                    x: 132.0,
                    y: 4.0,
                    w: 56.0,
                    h: 56.0,
                    filters: vec![FilterOp::DropShadow {
                        dx: 8.0,
                        dy: 8.0,
                        blur: 2.0,
                        color: Color {
                            r: 0,
                            g: 0,
                            b: 255,
                            a: 255,
                        },
                    }],
                },
                DisplayCmd::FillRect {
                    x: 140.0,
                    y: 12.0,
                    w: 24.0,
                    h: 24.0,
                    color: 0xFFFF_0000,
                },
                DisplayCmd::PopFilter,
            ],
        };
        let (w, h, px) = render_display_list_to_pbgra(&list, None).expect("filter pipeline render");
        assert_eq!((w, h), (192, 64));

        // 1) Red inverted -> cyan
        let (b1, g1, r1, _) = px_bgra(&px, w, 20, 24);
        assert!(r1 <= 10 && g1 >= 245 && b1 >= 245, "inverted red->cyan: ({r1},{g1},{b1})");

        // 2) Green grayscaled -> neutral gray
        let (b2, g2, r2, _) = px_bgra(&px, w, 60, 24);
        assert!(
            (r2 as i32 - g2 as i32).abs() <= 4
                && (g2 as i32 - b2 as i32).abs() <= 4
                && (165..=200).contains(&r2),
            "grayscale green: ({r2},{g2},{b2})"
        );

        // 3) Blur bled outward past x=116
        let (_, _, bleed_r, _) = px_bgra(&px, w, 118, 24);
        assert!(bleed_r > 20 && bleed_r < 230, "blur bleed pixel expected mid-gray, got {bleed_r}");

        // 4) DropShadow: red foreground intact at (152, 24), blue shadow offset at (168, 38)
        let (b4f, g4f, r4f, _) = px_bgra(&px, w, 152, 24);
        assert!(r4f >= 240 && g4f <= 15 && b4f <= 15, "drop-shadow fg red: ({r4f},{g4f},{b4f})");
        let (b4s, g4s, r4s, _) = px_bgra(&px, w, 168, 38);
        assert!(b4s >= 120 && r4s <= 20 && g4s <= 20, "drop-shadow blue offset: ({r4s},{g4s},{b4s})");

        // GPU cache trim releases pooled filter targets cleanly.
        trim_gpu_caches(false);
        trim_gpu_caches(true);
        let pools_empty = GPU_CTX.with(|slot| {
            slot.borrow().as_ref().map_or(true, |ctx| {
                ctx.filter_bitmap_pool.is_empty()
                    && ctx.filter_dc_pool.is_empty()
                    && ctx.frame_filter_bitmaps.is_empty()
            })
        });
        assert!(pools_empty, "trim_gpu_caches(true) must clear filter pools");
    }

    #[test]
    fn phase9_svg_allowlist_sanitizer_strips_non_d2d_props_and_blocks() {
        let raw = concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" style="pointer-events: none; display: inherit; width: 100%; height: 100%;">"##,
            r##"<script>alert(1)</script>"##,
            r##"<foreignObject width="10" height="10"><div>hi</div></foreignObject>"##,
            r##"<filter id="blur"><feGaussianBlur stdDeviation="2"/></filter>"##,
            r##"<style>.x { fill: red; }</style>"##,
            r##"<path style="fill: #123456; opacity: 0.75; pointer-events: auto; display: block; width: 100%; --tw-x: 1" d="M0 0h24v24H0z"/>"##,
            r##"<rect style="display: none; stroke: #000000; display: inline" width="10" height="10"/>"##,
            r##"</svg>"##,
        );
        let cleaned = sanitize_svg_for_d2d(raw);
        assert!(!cleaned.contains("pointer-events"), "pointer-events must be stripped: {cleaned}");
        assert!(!cleaned.contains("display: inherit"), "display: inherit must be stripped: {cleaned}");
        assert!(!cleaned.contains("display: block"), "display: block must be stripped: {cleaned}");
        assert!(!cleaned.contains("width: 100%"), "CSS width must be stripped: {cleaned}");
        assert!(!cleaned.contains("height: 100%"), "CSS height must be stripped: {cleaned}");
        assert!(!cleaned.contains("--tw-x"), "CSS custom prop must be stripped: {cleaned}");
        assert!(!cleaned.contains("<script"), "script block must be stripped: {cleaned}");
        assert!(!cleaned.contains("<foreignObject"), "foreignObject block must be stripped: {cleaned}");
        assert!(!cleaned.contains("<filter"), "filter block must be stripped: {cleaned}");
        assert!(!cleaned.contains("<style"), "style block must be stripped: {cleaned}");
        assert!(
            cleaned.contains(r##"style="fill: #123456;opacity: 0.75""##),
            "allowed fill and opacity must be preserved: {cleaned}"
        );
        assert!(
            cleaned.contains(r##"style="display: none; stroke: #000000; display: inline""##),
            "display: none/inline and stroke must be preserved: {cleaned}"
        );
        assert!(
            !cleaned.contains(r#"viewBox="0 0 24 24" style="#),
            "empty style attribute on root svg must be removed: {cleaned}"
        );
    }

    #[test]
    fn phase10_punch_hole_asymmetric_border_and_dwrite_only_tls() {
        assert_eq!(MAX_FILTER_POOL_BYTES, 12 * 1024 * 1024);

        let gpu_created = std::thread::spawn(|| {
            let f = base_font(14.0, 400);
            let res = measure_text_dwrite("DWrite TLS check", &f, None, None);
            assert!(res.is_some());
            let created = GPU_CTX.with(|slot| slot.borrow().is_some());
            shutdown_gpu_tls();
            created
        })
        .join()
        .expect("worker thread");
        assert!(!gpu_created, "measure_text_dwrite must not create D3D/D2D/DComp GPU_CTX");

        let list = DisplayList {
            width: 160,
            height: 80,
            clear_color: 0xFFFF_FFFF,
            font_specs: Vec::new(),
            cmds: vec![
                DisplayCmd::PunchVideoHole {
                    x: 10.0,
                    y: 10.0,
                    w: 60.0,
                    h: 60.0,
                    radii: [12.0, 0.0, 0.0, 12.0],
                },
                DisplayCmd::StrokeBorderSides {
                    x: 80.0,
                    y: 10.0,
                    w: 60.0,
                    h: 60.0,
                    widths: [4.0, 0.0, 4.0, 4.0],
                    colors: [0xFFFF_0000, 0x0000_0000, 0xFFFF_0000, 0xFFFF_0000],
                    radii: [20.0, 0.0, 0.0, 20.0],
                },
            ],
        };
        let (w, h, px) = render_display_list_to_pbgra(&list, None).expect("phase10 render");
        assert_eq!((w, h), (160, 80));

        let (_, _, _, hole_a) = px_bgra(&px, w, 40, 40);
        assert_eq!(hole_a, 0, "PunchVideoHole center must be transparent");
        let (_, _, cr, ca) = px_bgra(&px, w, 10, 10);
        assert!(ca == 255 && cr >= 250, "corner outside rounded hole must stay opaque white: r={cr}, a={ca}");

        let (_, _, lr, la) = px_bgra(&px, w, 82, 40);
        assert!(la == 255 && lr >= 240, "left border must be red: r={lr}, a={la}");
        let (rb, rg, rr, ra) = px_bgra(&px, w, 138, 40);
        assert!(ra == 255 && rr >= 250 && rg >= 250 && rb >= 250, "missing right border must stay white: ({rr},{rg},{rb},{ra})");
        let (tlb, tlg, tlr, _) = px_bgra(&px, w, 80, 10);
        assert!(tlr >= 250 && tlg >= 250 && tlb >= 250, "outer TL rounded corner must stay white");
    }
}
