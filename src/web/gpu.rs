//! Hardware-accelerated Direct3D 11 / Direct2D 1.3 / DirectWrite / DirectComposition renderer.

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
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1DeviceContext5,
    ID2D1Factory1, ID2D1Geometry, ID2D1Image, ID2D1Layer, ID2D1RenderTarget, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_BRUSH_PROPERTIES, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_MAP_OPTIONS_READ, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT,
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
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGIOutput, IDXGISurface, IDXGISwapChain1,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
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
const IDENTITY_MAT: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

static GPU_GEN: AtomicU64 = AtomicU64::new(1);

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

fn is_unsupported_svg_css_decl(decl: &str) -> bool {
    let trimmed = decl.trim();
    if trimmed.is_empty() || trimmed.starts_with("--") {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    low.contains("var(")
        || low.contains("rgba(")
        || low.contains("calc(")
        || low.contains("color-mix(")
}

fn sanitize_inline_style_attr(val: &str) -> Option<String> {
    let mut kept = Vec::new();
    let mut removed_any = false;
    for decl in val.split(';') {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_unsupported_svg_css_decl(trimmed) {
            removed_any = true;
        } else {
            kept.push(trimmed);
        }
    }
    removed_any.then(|| kept.join(";"))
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

fn sanitize_svg_for_d2d(xml: &str) -> String {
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

        let is_style_tag = bytes.len() >= i + 6
            && bytes[i + 1..i + 6].eq_ignore_ascii_case(b"style")
            && matches!(
                bytes.get(i + 6).copied(),
                Some(b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>')
            );
        if is_style_tag {
            if tag.ends_with("/>") {
                i = j;
                continue;
            }
            let mut k = j;
            let mut found_end = None;
            while k + 7 < bytes.len() {
                if bytes[k] == b'<'
                    && bytes[k + 1] == b'/'
                    && bytes[k + 2..k + 7].eq_ignore_ascii_case(b"style")
                {
                    let mut m = k + 7;
                    while m < bytes.len() && bytes[m].is_ascii_whitespace() {
                        m += 1;
                    }
                    if m < bytes.len() && bytes[m] == b'>' {
                        found_end = Some(m + 1);
                        break;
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

struct SharedGpuContext {
    generation: u64,
    // Ordered child-before-parent so COM resources release cleanly on Drop.
    image_bitmaps: BoundedGpuMap<u64, ID2D1Bitmap1>,
    pbgra_bitmaps: BoundedGpuMap<u64, ID2D1Bitmap1>,
    svg_bitmaps: BoundedGpuMap<(u64, u32, u32), ID2D1Bitmap1>,
    frame_svgs: HashMap<(u64, u32, u32), ID2D1Bitmap1>,
    text_formats: HashMap<FormatKey, IDWriteTextFormat>,
    solid_brush: ID2D1SolidColorBrush,
    dc5: Option<ID2D1DeviceContext5>,
    dc: ID2D1DeviceContext,
    #[allow(dead_code)]
    d2d_device: ID2D1Device,
    d2d_factory: ID2D1Factory1,
    dcomp: Option<IDCompositionDevice>,
    #[allow(dead_code)]
    mf_dxgi_manager: Option<IMFDXGIDeviceManager>,
    dxgi_factory: IDXGIFactory2,
    #[allow(dead_code)]
    dxgi_device: IDXGIDevice,
    d3d_device: ID3D11Device,
    webfont_collection: Option<IDWriteFontCollection1>,
    mem_loader: Option<IDWriteInMemoryFontFileLoader>,
    kept_font_blobs: Vec<Arc<[u8]>>,
    cached_font_gen: Option<u64>,
    system_font_collection: Option<IDWriteFontCollection>,
    dwrite5: Option<IDWriteFactory5>,
    dwrite: IDWriteFactory,
}

impl Drop for SharedGpuContext {
    fn drop(&mut self) {
        self.text_formats.clear();
        self.webfont_collection = None;
        if let Some(loader) = self.mem_loader.take() {
            unsafe {
                let _ = self.dwrite.UnregisterFontFileLoader(&loader);
            }
        }
        self.kept_font_blobs.clear();
        self.image_bitmaps.clear();
        self.pbgra_bitmaps.clear();
        self.frame_svgs.clear();
        self.svg_bitmaps.clear();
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
            text_formats: HashMap::new(),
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

    fn push_rounded_clip_layer(&self, x: f32, y: f32, w: f32, h: f32, radius: f32) -> bool {
        let r = radius.min(w * 0.5).min(h * 0.5);
        let rr = D2D1_ROUNDED_RECT {
            rect: rect_f(x, y, w, h),
            radiusX: r,
            radiusY: r,
        };
        let Ok(rr_geom) = (unsafe { self.d2d_factory.CreateRoundedRectangleGeometry(&rr) }) else {
            return false;
        };
        let geom: ID2D1Geometry = rr_geom.into();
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

    fn draw_box_shadow(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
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
        let blur = blur.max(0.0);
        let target_alpha = ((color >> 24) & 0xFF) as f32 / 255.0;
        let r_ch = ((color >> 16) & 0xFF) as f32 / 255.0;
        let g_ch = ((color >> 8) & 0xFF) as f32 / 255.0;
        let b_ch = (color & 0xFF) as f32 / 255.0;
        let steps: usize = if blur <= 0.5 {
            1
        } else {
            (blur * 1.5).round().clamp(6.0, 24.0) as usize
        };

        if inset {
            let pushed_layer = if radius > 0.0 {
                self.push_rounded_clip_layer(x, y, w, h, radius)
            } else {
                false
            };
            if !pushed_layer {
                let clip = rect_f(x, y, w, h);
                unsafe {
                    self.dc
                        .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                }
            }
            let max_depth = (blur * 1.5 + spread.max(0.0)).max(1.0).min(w.min(h) * 0.5);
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
                    spread.max(1.0).min(w.min(h) * 0.5)
                } else {
                    spread.max(0.0) + max_depth * (1.0 - (i as f32 / steps as f32))
                };
                let inset_half = stroke * 0.5;
                let rr_rad = (radius - inset_half).max(0.0);
                let left = x + offset_x + inset_half;
                let top = y + offset_y + inset_half;
                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left,
                        top,
                        right: (x + offset_x + w - inset_half).max(left),
                        bottom: (y + offset_y + h - inset_half).max(top),
                    },
                    radiusX: rr_rad,
                    radiusY: rr_rad,
                };
                let c = D2D1_COLOR_F {
                    r: r_ch,
                    g: g_ch,
                    b: b_ch,
                    a: step_a,
                };
                unsafe {
                    self.solid_brush.SetColor(&c);
                    self.dc.DrawRoundedRectangle(
                        &rr,
                        &self.solid_brush,
                        stroke,
                        None::<&ID2D1StrokeStyle>,
                    );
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
        let pad = (blur * 1.5).ceil();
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
            let ew = base_w + expand * 2.0;
            let eh = base_h + expand * 2.0;
            let rx = (radius + spread + expand)
                .max(0.0)
                .min(ew * 0.5)
                .min(eh * 0.5);
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: left0 - expand,
                    top: top0 - expand,
                    right: left0 + base_w + expand,
                    bottom: top0 + base_h + expand,
                },
                radiusX: rx,
                radiusY: rx,
            };
            let c = D2D1_COLOR_F {
                r: r_ch,
                g: g_ch,
                b: b_ch,
                a: step_a,
            };
            unsafe {
                self.solid_brush.SetColor(&c);
                self.dc.FillRoundedRectangle(&rr, &self.solid_brush);
            }
        }
    }

    fn execute_commands(&mut self, cmds: &[DisplayCmd], depth: u32, base_mat: [f32; 6]) {
        if depth >= MAX_SUBLIST_DEPTH {
            return;
        }
        let mut scope_stack: Vec<ScopeKind> = Vec::new();
        let mut transform_stack: Vec<[f32; 6]> = Vec::new();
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
                    radius,
                    color,
                } => {
                    if *w <= 0.0 || *h <= 0.0 || (*color >> 24) == 0 {
                        continue;
                    }
                    let c = argb_to_d2d(*color);
                    unsafe {
                        self.solid_brush.SetColor(&c);
                        if *radius > 0.0 {
                            let rad = radius.min(*w * 0.5).min(*h * 0.5);
                            let rr = D2D1_ROUNDED_RECT {
                                rect: rect_f(*x, *y, *w, *h),
                                radiusX: rad,
                                radiusY: rad,
                            };
                            self.dc.FillRoundedRectangle(&rr, &self.solid_brush);
                        } else {
                            let r = rect_f(*x, *y, *w, *h);
                            self.dc.FillRectangle(&r, &self.solid_brush);
                        }
                    }
                }
                DisplayCmd::StrokeRoundedRect {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    thickness,
                    color,
                } => {
                    if *w <= 0.0 || *h <= 0.0 || *thickness <= 0.0 || (*color >> 24) == 0 {
                        continue;
                    }
                    let c = argb_to_d2d(*color);
                    unsafe {
                        self.solid_brush.SetColor(&c);
                        if *thickness * 2.0 >= *w || *thickness * 2.0 >= *h {
                            let rad = radius.min(*w * 0.5).min(*h * 0.5);
                            let rr = D2D1_ROUNDED_RECT {
                                rect: rect_f(*x, *y, *w, *h),
                                radiusX: rad,
                                radiusY: rad,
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
                            let rad = (*radius - half)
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
                }
                DisplayCmd::LinearGradient {
                    x,
                    y,
                    w,
                    h,
                    radius,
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
                    unsafe {
                        if *radius > 0.0 {
                            let rad = radius.min(*w * 0.5).min(*h * 0.5);
                            let rr = D2D1_ROUNDED_RECT {
                                rect: rect_f(*x, *y, *w, *h),
                                radiusX: rad,
                                radiusY: rad,
                            };
                            self.dc.FillRoundedRectangle(&rr, &brush);
                        } else {
                            let r = rect_f(*x, *y, *w, *h);
                            self.dc.FillRectangle(&r, &brush);
                        }
                    }
                }
                DisplayCmd::RadialGradient {
                    x,
                    y,
                    w,
                    h,
                    radius,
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
                    unsafe {
                        if *radius > 0.0 {
                            let rad = radius.min(*w * 0.5).min(*h * 0.5);
                            let rr = D2D1_ROUNDED_RECT {
                                rect: rect_f(*x, *y, *w, *h),
                                radiusX: rad,
                                radiusY: rad,
                            };
                            self.dc.FillRoundedRectangle(&rr, &brush);
                        } else {
                            let r = rect_f(*x, *y, *w, *h);
                            self.dc.FillRectangle(&r, &brush);
                        }
                    }
                }
                DisplayCmd::BoxShadow {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    offset_x,
                    offset_y,
                    blur,
                    spread,
                    color,
                    inset,
                } => {
                    self.draw_box_shadow(
                        *x, *y, *w, *h, *radius, *offset_x, *offset_y, *blur, *spread, *color,
                        *inset,
                    );
                }
                DisplayCmd::DrawImage {
                    image,
                    x,
                    y,
                    w,
                    h,
                    radius,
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
                    let clipped = *radius > 0.0 && self.push_rounded_clip_layer(*x, *y, *w, *h, *radius);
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
                    font,
                    align,
                    wrap,
                    ellipsis,
                    vcenter,
                } => {
                    if text.is_empty() || (*color >> 24) == 0 {
                        continue;
                    }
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
                        self.dwrite.CreateTextLayout(&utf16, &fmt, max_w, max_h)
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
                            if let Ok(sign) = self.dwrite.CreateEllipsisTrimmingSign(&fmt) {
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
                    radius,
                } => {
                    if *radius > 0.0
                        && *w > 0.0
                        && *h > 0.0
                        && self.push_rounded_clip_layer(*x, *y, *w, *h, *radius)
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
                DisplayCmd::SubList {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    scale_x,
                    scale_y,
                    list,
                } => {
                    if *w <= 0.0 || *h <= 0.0 || *scale_x == 0.0 || *scale_y == 0.0 {
                        continue;
                    }
                    let pushed_layer = if *radius > 0.0 {
                        self.push_rounded_clip_layer(*x, *y, *w, *h, *radius)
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
                    self.execute_commands(&list.cmds, depth + 1, sub_mat);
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
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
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
    swap_chain: IDXGISwapChain1,
    dcomp_target: IDCompositionTarget,
    dcomp_visual: IDCompositionVisual,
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
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };
            let swap_chain = unsafe {
                ctx.dxgi_factory
                    .CreateSwapChainForComposition(&ctx.d3d_device, &desc, None::<&IDXGIOutput>)
                    .ok()?
            };
            // `topmost = false` keeps MFPlay child `<video>` HWNDs visible above the page visual.
            let dcomp_target = unsafe { dcomp.CreateTargetForHwnd(hwnd, false).ok()? };
            let dcomp_visual = unsafe { dcomp.CreateVisual().ok()? };
            unsafe {
                dcomp_visual.SetContent(&swap_chain).ok()?;
                dcomp_target.SetRoot(&dcomp_visual).ok()?;
                dcomp.Commit().ok()?;
            }
            let target_bitmap = create_swap_chain_target_bitmap(&ctx.dc, &swap_chain).ok()?;
            Some(SurfaceResources {
                device_gen: ctx.generation,
                swap_chain,
                dcomp_target,
                dcomp_visual,
                target_bitmap: Some(target_bitmap),
            })
        })
    }

    fn detach_resources(&mut self) {
        if let Some(mut res) = self.res.take() {
            res.target_bitmap = None;
            unsafe {
                let _ = res.dcomp_visual.SetContent(None::<&IUnknown>);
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
            res.dcomp_visual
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
        if unsafe { res.dcomp_visual.RemoveVisual(visual) }.is_err() {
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
                    let clear = argb_to_d2d(list.clear_color);
                    ctx.dc.Clear(Some(&clear));
                }
                ctx.execute_commands(&list.cmds, 0, IDENTITY_MAT);
                let end_res = unsafe { ctx.dc.EndDraw(None, None) };
                unsafe { ctx.dc.SetTarget(None::<&ID2D1Image>) };
                ctx.frame_svgs.clear();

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
            ctx.execute_commands(&list.cmds, 0, IDENTITY_MAT);
            let end_res = unsafe { ctx.dc.EndDraw(None, None) };
            unsafe { ctx.dc.SetTarget(None::<&ID2D1Image>) };
            ctx.frame_svgs.clear();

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

    GPU_CTX.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.is_none() {
            *guard = SharedGpuContext::create();
        }
        let ctx = guard.as_mut()?;
        ctx.sync_webfonts(webfonts);
        let fmt = ctx.resolve_text_format(font)?;
        let (layout_w, wrapping) = match max_w {
            Some(mw) if mw.is_finite() && mw > 0.0 => (mw, DWRITE_WORD_WRAPPING_WRAP),
            _ => (1_000_000.0, DWRITE_WORD_WRAPPING_NO_WRAP),
        };
        let layout = unsafe {
            ctx.dwrite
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
                    radius: 8.0,
                    color: 0xFF00_FF00,
                },
                // Stroked rounded ring (blue)
                DisplayCmd::StrokeRoundedRect {
                    x: 4.0,
                    y: 34.0,
                    w: 56.0,
                    h: 26.0,
                    radius: 6.0,
                    thickness: 4.0,
                    color: 0xFF00_00FF,
                },
                // Linear gradient 90deg (left red -> right blue)
                DisplayCmd::LinearGradient {
                    x: 66.0,
                    y: 4.0,
                    w: 60.0,
                    h: 24.0,
                    radius: 0.0,
                    angle_deg: 90.0,
                    stops: vec![(0.0, 0xFFFF_0000), (1.0, 0xFF00_00FF)],
                },
                // Radial gradient (white center -> black edge)
                DisplayCmd::RadialGradient {
                    x: 66.0,
                    y: 34.0,
                    w: 60.0,
                    h: 26.0,
                    radius: 4.0,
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
                    radius: 4.0,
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
                    radius: 0.0,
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
                    font: text_font,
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
                    radius: 6.0,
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

        // Outset box shadow darkened white backing
        let (_, _, sr, _) = px_bgra(&pixels, w, 156, 20);
        assert!(sr < 200, "box shadow pixel should darken white backing, got r={sr}");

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
}
