use crate::gfx::{Image, PbgraImage};
use crate::web::css::{
    parse_color, BackgroundImage, BgPos, BgRepeat, BgSize, Color, FilterOp, GradientStop,
    ObjectFit, Overflow, Position, SizeVal, TextDeco, Visibility,
};
use crate::web::display_list::{
    argb_from_rgb, DisplayList, DisplayRecorder, TextAlign, TextFontSpec,
};
use crate::web::dom::{CanvasBuffer, NodeId};
use crate::web::font::WebFontRegistry;
use crate::web::gpu::measure_text_dwrite;
use crate::web::layout::{
    collect_stacking_layers, is_promoted_child, is_scrollable_style, sticky_delta_in_port,
    text_run_sel_span, BoxKind, FindMatch, LayoutBox, Mat2D, RectF, TextMetrics, TextSel,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use windows::core::HSTRING;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateFontW, DeleteDC, DeleteObject, DrawTextW, EnumFontFamiliesExW,
    SelectObject, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DT_CALCRECT,
    DT_NOPREFIX, DT_SINGLELINE, DT_WORDBREAK, HDC, HFONT, LOGFONTW, OUT_DEFAULT_PRECIS,
    TEXTMETRICW,
};

#[cfg(test)]
const MAX_RASTER_CACHE: usize = 256;
#[cfg(test)]
const MAX_RASTER_CACHE_BYTES: usize = 24 * 1024 * 1024;
const MAX_FONT_PX: f32 = 256.0;
const MAX_PAINT_DEPTH: usize = 64;
const MAX_TINTED_MASK_ENTRIES: usize = 128;
const MAX_TINTED_MASK_BYTES: usize = 8 * 1024 * 1024;

fn installed_fonts() -> &'static HashSet<String> {
    static SET: OnceLock<HashSet<String>> = OnceLock::new();
    SET.get_or_init(|| {
        unsafe extern "system" fn cb(
            lf: *const LOGFONTW,
            _tm: *const TEXTMETRICW,
            _ft: u32,
            lp: LPARAM,
        ) -> i32 {
            let set = &mut *(lp.0 as *mut HashSet<String>);
            let raw = &(*lf).lfFaceName;
            let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
            let name = String::from_utf16_lossy(&raw[..len])
                .trim()
                .to_ascii_lowercase();
            if !name.is_empty() && !name.starts_with('@') {
                set.insert(name);
            }
            1
        }
        let mut set = HashSet::new();
        unsafe {
            let dc = CreateCompatibleDC(None);
            if !dc.is_invalid() {
                let lf = LOGFONTW {
                    lfCharSet: DEFAULT_CHARSET,
                    ..Default::default()
                };
                let _ = EnumFontFamiliesExW(
                    dc,
                    &lf,
                    Some(cb),
                    LPARAM(&mut set as *mut HashSet<String> as isize),
                    0,
                );
                let _ = DeleteDC(dc);
            }
        }
        set
    })
}

fn resolve_face(
    webfonts: &WebFontRegistry,
    families: &[String],
    mono: bool,
    weight: u16,
    italic: bool,
    sample_text: &str,
) -> String {
    for fam in families {
        if let Some(gdi) = webfonts.resolve_ext(fam, weight, italic, sample_text) {
            return gdi.to_string();
        }
    }
    let installed = installed_fonts();
    for fam in families {
        let low = fam.trim().to_ascii_lowercase();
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
            _ => {
                if installed.is_empty() || installed.contains(&low) {
                    return fam.trim().to_string();
                }
            }
        }
    }
    if mono {
        "Consolas".into()
    } else {
        "Segoe UI".into()
    }
}

#[allow(clippy::too_many_arguments)]
fn build_font_spec(
    webfonts: &WebFontRegistry,
    families: &[String],
    size: f32,
    weight: u16,
    italic: bool,
    mono: bool,
    underline: bool,
    line_through: bool,
    sample_text: &str,
) -> TextFontSpec {
    let w = weight.clamp(100, 900);
    let primary = resolve_face(webfonts, families, mono, w, italic, sample_text);
    let mut fallbacks = Vec::new();
    for fam in families {
        let trimmed = fam.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(&primary) {
            fallbacks.push(trimmed.to_string());
        }
    }
    let clamped_size = if size.is_finite() && size > 0.0 {
        size.min(MAX_FONT_PX)
    } else {
        0.0
    };
    TextFontSpec {
        family: primary,
        fallbacks,
        size: clamped_size,
        weight: w,
        italic,
        mono,
        underline,
        line_through,
    }
}

unsafe fn make_font(
    face: &str,
    px: f32,
    weight: u16,
    italic: bool,
    underline: bool,
    strike: bool,
) -> HFONT {
    let hface = HSTRING::from(face);
    CreateFontW(
        -(px.round().max(8.0) as i32),
        0,
        0,
        0,
        weight.clamp(100, 900) as i32,
        italic as u32,
        underline as u32,
        strike as u32,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        0,
        &hface,
    )
}

fn measure_with_gdi_face(
    dc: HDC,
    fonts: &RefCell<HashMap<(String, u16, u16, bool), HFONT>>,
    face: &str,
    text: &str,
    font_px: f32,
    weight: u16,
    italic: bool,
) -> (f32, f32) {
    if text.is_empty() || dc.is_invalid() {
        return (0.0, font_px * 1.2);
    }
    let w = weight.clamp(100, 900);
    let key = (face.to_string(), font_px.round().clamp(8.0, MAX_FONT_PX) as u16, w, italic);
    let font = {
        let mut cache = fonts.borrow_mut();
        *cache.entry(key.clone()).or_insert_with(|| unsafe {
            make_font(&key.0, key.1 as f32, key.2, key.3, false, false)
        })
    };
    unsafe {
        let old = SelectObject(dc, font.into());
        let mut buf: Vec<u16> = text.encode_utf16().collect();
        let mut r = RECT::default();
        DrawTextW(dc, &mut buf, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(dc, old);
        (r.right.max(0) as f32, r.bottom.max(font_px as i32) as f32)
    }
}

#[allow(clippy::too_many_arguments)]
fn measure_with_gdi(
    dc: HDC,
    webfonts: &WebFontRegistry,
    fonts: &RefCell<HashMap<(String, u16, u16, bool), HFONT>>,
    text: &str,
    font_px: f32,
    weight: u16,
    italic: bool,
    mono: bool,
    families: &[String],
) -> (f32, f32) {
    if text.is_empty() {
        return (0.0, font_px * 1.2);
    }
    let w = weight.clamp(100, 900);
    let face = resolve_face(webfonts, families, mono, w, italic, text);
    measure_with_gdi_face(dc, fonts, &face, text, font_px, w, italic)
}

pub struct SmartMetrics<'a> {
    cached: &'a FontCache,
}

impl<'a> SmartMetrics<'a> {
    pub fn with_font_cache(cache: &'a FontCache) -> Self {
        Self { cached: cache }
    }
}

impl TextMetrics for SmartMetrics<'_> {
    fn measure(
        &self,
        text: &str,
        font_px: f32,
        weight: u16,
        italic: bool,
        mono: bool,
        families: &[String],
    ) -> (f32, f32) {
        if !font_px.is_finite() || font_px <= 0.0 {
            return (0.0, 0.0);
        }
        if text.is_empty() {
            return (0.0, font_px * 1.2);
        }
        let fc = self.cached;
        let weight = weight.clamp(100, 900);
        let spec = build_font_spec(
            &fc.webfonts,
            families,
            font_px,
            weight,
            italic,
            mono,
            false,
            false,
            text,
        );
        if let Some((w, h)) =
            measure_text_dwrite(text, &spec, None, Some(fc.webfonts.sfnt_blobs()))
        {
            return (w, h);
        }
        measure_with_gdi(
            fc.scratch_dc,
            &fc.webfonts,
            &fc.measure_fonts,
            text,
            font_px,
            weight,
            italic,
            mono,
            families,
        )
    }
}

#[cfg(test)]
type RasterKey = (u64, u32, u32);

#[cfg(test)]
trait RasterBytes {
    fn raster_bytes(&self) -> usize;
}

#[cfg(test)]
impl RasterBytes for Vec<u32> {
    fn raster_bytes(&self) -> usize {
        self.len().saturating_mul(std::mem::size_of::<u32>())
    }
}

#[cfg(test)]
impl RasterBytes for (u32, u32, Vec<u32>) {
    fn raster_bytes(&self) -> usize {
        let from_dims = (self.0 as usize)
            .saturating_mul(self.1 as usize)
            .saturating_mul(std::mem::size_of::<u32>());
        let from_vec = self.2.len().saturating_mul(std::mem::size_of::<u32>());
        from_dims.max(from_vec)
    }
}

#[cfg(test)]
impl RasterBytes for u32 {
    fn raster_bytes(&self) -> usize {
        std::mem::size_of::<u32>()
    }
}

#[cfg(test)]
struct BoundedRasterCache<V> {
    map: HashMap<RasterKey, (V, usize)>,
    order: std::collections::VecDeque<RasterKey>,
    cap: usize,
    max_bytes: usize,
    total_bytes: usize,
}

#[cfg(test)]
impl<V> BoundedRasterCache<V> {
    fn new(cap: usize, max_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: std::collections::VecDeque::new(),
            cap: cap.max(1),
            max_bytes,
            total_bytes: 0,
        }
    }

    fn get(&self, key: &RasterKey) -> Option<&V> {
        self.map.get(key).map(|(v, _)| v)
    }

    fn insert(&mut self, key: RasterKey, val: V)
    where
        V: RasterBytes,
    {
        let entry_bytes = val.raster_bytes();
        if let Some((_, old_bytes)) = self.map.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
            self.order.retain(|k| k != &key);
        }
        if entry_bytes > self.max_bytes {
            return;
        }
        while self.map.len() >= self.cap
            || self.total_bytes.saturating_add(entry_bytes) > self.max_bytes
        {
            if let Some(oldest) = self.order.pop_front() {
                if let Some((_, old_bytes)) = self.map.remove(&oldest) {
                    self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
                }
            } else {
                self.map.clear();
                self.total_bytes = 0;
                break;
            }
        }
        self.map.insert(key, (val, entry_bytes));
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.order.push_back(key);
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.total_bytes = 0;
    }

    fn len(&self) -> usize {
        self.map.len()
    }

    fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

type TintedMaskKey = (u64, u64, u32, u32, u32);

fn tinted_mask_image_id(src_id: u64, url_hash: u64, tint_argb: u32, w: u32, h: u32) -> u64 {
    let mut buf = [0u8; 28];
    buf[0..8].copy_from_slice(&src_id.to_le_bytes());
    buf[8..16].copy_from_slice(&url_hash.to_le_bytes());
    buf[16..20].copy_from_slice(&tint_argb.to_le_bytes());
    buf[20..24].copy_from_slice(&w.to_le_bytes());
    buf[24..28].copy_from_slice(&h.to_le_bytes());
    // Bit 63 separates synthetic tinted mask IDs from sequential Image IDs.
    fnv1a_64(&buf) | (1u64 << 63)
}

fn tint_pbgra_alpha(src_pixels: &[u8], tint: Color) -> Vec<u8> {
    let mut out = vec![0u8; src_pixels.len()];
    let tr = u16::from(tint.r);
    let tg = u16::from(tint.g);
    let tb = u16::from(tint.b);
    let ta = u16::from(tint.a);
    for (src, dst) in src_pixels.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
        let a = u16::from(src[3]);
        if a == 0 || ta == 0 {
            continue;
        }
        let out_a = (a * ta + 127) / 255;
        dst[0] = ((tb * out_a + 127) / 255) as u8;
        dst[1] = ((tg * out_a + 127) / 255) as u8;
        dst[2] = ((tr * out_a + 127) / 255) as u8;
        dst[3] = out_a as u8;
    }
    out
}

#[derive(Default)]
struct TintedMaskCache {
    entries: HashMap<TintedMaskKey, (Arc<PbgraImage>, usize)>,
    order: VecDeque<TintedMaskKey>,
    total_bytes: usize,
}

impl TintedMaskCache {
    fn get_or_tint(&mut self, url: &str, src: &PbgraImage, tint: Color) -> Option<Arc<PbgraImage>> {
        let expected_len = (src.w as usize)
            .checked_mul(src.h as usize)?
            .checked_mul(4)?;
        if src.w == 0 || src.h == 0 || src.pixels.len() != expected_len {
            return None;
        }
        let url_hash = fnv1a_64(url.as_bytes());
        let tint_argb = tint.argb();
        let key = (src.id, url_hash, tint_argb, src.w, src.h);
        if let Some((cached, _)) = self.entries.get(&key) {
            return Some(Arc::clone(cached));
        }
        let pixels = tint_pbgra_alpha(&src.pixels, tint);
        let id = tinted_mask_image_id(src.id, url_hash, tint_argb, src.w, src.h);
        let img = Arc::new(PbgraImage {
            id,
            w: src.w,
            h: src.h,
            pixels,
        });
        let bytes = img.pixels.len();
        if bytes <= MAX_TINTED_MASK_BYTES {
            while !self.entries.is_empty()
                && (self.entries.len() >= MAX_TINTED_MASK_ENTRIES
                    || self.total_bytes.saturating_add(bytes) > MAX_TINTED_MASK_BYTES)
            {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                if let Some((_, old_bytes)) = self.entries.remove(&oldest) {
                    self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
                }
            }
            self.entries.insert(key, (Arc::clone(&img), bytes));
            self.order.push_back(key);
            self.total_bytes = self.total_bytes.saturating_add(bytes);
        }
        Some(img)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}

pub struct FontCache {
    pub webfonts: WebFontRegistry,
    measure_fonts: RefCell<HashMap<(String, u16, u16, bool), HFONT>>,
    tinted_masks: RefCell<TintedMaskCache>,
    scratch_dc: HDC,
}

impl Default for FontCache {
    fn default() -> Self {
        Self {
            webfonts: WebFontRegistry::default(),
            measure_fonts: RefCell::new(HashMap::new()),
            tinted_masks: RefCell::new(TintedMaskCache::default()),
            scratch_dc: unsafe { CreateCompatibleDC(None) },
        }
    }
}

impl FontCache {
    pub fn metrics(&self) -> SmartMetrics<'_> {
        SmartMetrics::with_font_cache(self)
    }

    fn tinted_mask_image(&self, url: &str, img: &Image, tint: Color) -> Option<Arc<PbgraImage>> {
        let pbgra = img.pbgra_data()?;
        self.tinted_masks.borrow_mut().get_or_tint(url, &pbgra, tint)
    }

    pub fn hfont_count(&self) -> usize {
        self.measure_fonts.borrow().len()
    }

    pub fn clear_hfonts(&mut self) {
        unsafe {
            for (_, f) in self.measure_fonts.get_mut().drain() {
                let _ = DeleteObject(f.into());
            }
        }
    }

    pub fn clear_all(&mut self) {
        self.clear_hfonts();
        self.tinted_masks.get_mut().clear();
        self.webfonts.clear();
    }
}

impl Drop for FontCache {
    fn drop(&mut self) {
        self.clear_hfonts();
        if !self.scratch_dc.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.scratch_dc);
            }
        }
    }
}

pub struct FindOverlay<'a> {
    pub query: &'a str,
    pub active_idx: usize,
    pub total: usize,
}

pub struct QuickTip<'a> {
    pub x: i32,
    pub y: i32,
    pub text: &'a str,
    pub src_lang: &'a str,
    pub dst_lang: &'a str,
    pub phonetic: &'a str,
    pub dict: &'a [(String, Vec<String>)],
    pub dark: bool,
    pub error: bool,
}

pub struct InspectorOverlay<'a> {
    pub console: &'a [(u8, String)],
    pub dom_summary: &'a str,
    pub network: &'a [(u16, String, usize)],
    pub repl_input: &'a str,
    pub dark: bool,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputCaret {
    pub node: NodeId,
    pub caret: usize,
    pub sel_anchor: Option<usize>,
}

pub struct PaintOverlay<'a> {
    pub selection_2d: Option<TextSel>,
    pub find_matches: &'a [FindMatch],
    pub find_cur: usize,
    pub caret: Option<InputCaret>,
    pub ime_preedit: Option<&'a str>,
    pub iframes: &'a HashMap<NodeId, (Arc<DisplayList>, i32, i32)>,
}

struct PaintEnv<'a> {
    images: &'a HashMap<String, Rc<Image>>,
    vw: f32,
    vh: f32,
    scroll_x: f32,
    scroll_y: f32,
    canvases: Option<&'a HashMap<NodeId, CanvasBuffer>>,
    media_states: Option<&'a HashMap<NodeId, (bool, f64, f64, bool)>>,
    active_video_nodes: Option<&'a HashSet<NodeId>>,
    caret: Option<&'a InputCaret>,
    selection_2d: Option<TextSel>,
    ime_preedit: Option<&'a str>,
    iframes: Option<&'a HashMap<NodeId, (Arc<DisplayList>, i32, i32)>>,
}

#[inline]
fn any_radius(radii: [f32; 4]) -> bool {
    radii.iter().any(|&r| r > 0.001)
}

#[inline]
fn push_box_clip(rec: &mut DisplayRecorder, x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) -> bool {
    if any_radius(radii) {
        rec.push_clip_round_rect(x, y, w, h, radii);
        true
    } else {
        rec.push_clip_rect(x, y, w, h);
        false
    }
}

#[inline]
fn pop_box_clip(rec: &mut DisplayRecorder, is_round: bool) {
    if is_round {
        rec.pop_clip_round_rect();
    } else {
        rec.pop_clip_rect();
    }
}

#[inline]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn record_page_v2(
    root: &LayoutBox,
    images: &HashMap<String, Rc<Image>>,
    vw: i32,
    vh: i32,
    scroll_x: f32,
    scroll_y: f32,
    total_w: f32,
    total_h: f32,
    overlay: &PaintOverlay<'_>,
    find_bar: Option<&FindOverlay<'_>>,
    quick_tip: Option<&QuickTip<'_>>,
    paper_rgb: u32,
    fonts: &mut FontCache,
    canvases: Option<&HashMap<NodeId, CanvasBuffer>>,
    media_states: Option<&HashMap<NodeId, (bool, f64, f64, bool)>>,
) -> DisplayList {
    record_page_v2_with_videos(
        root,
        images,
        vw,
        vh,
        scroll_x,
        scroll_y,
        total_w,
        total_h,
        overlay,
        find_bar,
        quick_tip,
        paper_rgb,
        fonts,
        canvases,
        media_states,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn record_page_v2_with_videos(
    root: &LayoutBox,
    images: &HashMap<String, Rc<Image>>,
    vw: i32,
    vh: i32,
    scroll_x: f32,
    scroll_y: f32,
    total_w: f32,
    total_h: f32,
    overlay: &PaintOverlay<'_>,
    find_bar: Option<&FindOverlay<'_>>,
    quick_tip: Option<&QuickTip<'_>>,
    paper_rgb: u32,
    fonts: &mut FontCache,
    canvases: Option<&HashMap<NodeId, CanvasBuffer>>,
    media_states: Option<&HashMap<NodeId, (bool, f64, f64, bool)>>,
    active_video_nodes: Option<&HashSet<NodeId>>,
) -> DisplayList {
    let bg = if root.style.background.is_visible() {
        root.style.background.rgb()
    } else {
        paper_rgb
    };
    let mut rec = DisplayRecorder::new(vw, vh, argb_from_rgb(bg));

    let env = PaintEnv {
        images,
        vw: vw as f32,
        vh: vh as f32,
        scroll_x,
        scroll_y,
        canvases,
        media_states,
        active_video_nodes,
        caret: overlay.caret.as_ref(),
        selection_2d: overlay.selection_2d,
        ime_preedit: overlay.ime_preedit,
        iframes: Some(overlay.iframes),
    };
    paint_box(&mut rec, &env, root, scroll_x, scroll_y, 0.0, scroll_y, true, false, None, fonts, 0);

    let vw_f = vw as f32;
    let vh_f = vh as f32;
    for (idx, m) in overlay.find_matches.iter().enumerate() {
        let active = idx == overlay.find_cur;
        let mx = if m.is_fixed {
            m.rect.x - m.scroll_dx
        } else {
            m.rect.x - scroll_x - m.scroll_dx
        };
        let my = if m.is_fixed {
            m.rect.y - m.scroll_dy
        } else {
            m.rect.y - scroll_y - m.scroll_dy
        };
        let mut x0 = mx;
        let mut y0 = my;
        let mut x1 = mx + m.rect.w;
        let mut y1 = my + m.rect.h;
        if let Some(cr) = m.clip_rect {
            let cx0 = if m.is_fixed { cr.x } else { cr.x - scroll_x };
            let cy0 = if m.is_fixed { cr.y } else { cr.y - scroll_y };
            x0 = x0.max(cx0);
            y0 = y0.max(cy0);
            x1 = x1.min(cx0 + cr.w);
            y1 = y1.min(cy0 + cr.h);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
        }
        if x1 > 0.0 && x0 < vw_f && y1 > 0.0 && y0 < vh_f && x1 > x0 && y1 > y0 {
            rec.fill_rounded_rect(
                x0,
                y0,
                x1 - x0,
                y1 - y0,
                [2.0; 4],
                if active { 0xccff_9800 } else { 0x88ff_e066 },
            );
        }
    }

    let find_ime = if overlay.caret.is_none() { overlay.ime_preedit } else { None };
    paint_chrome_overlays(
        &mut rec,
        vw,
        vh,
        scroll_x,
        scroll_y,
        total_w,
        total_h,
        find_bar,
        find_ime,
        quick_tip,
        fonts,
    );
    rec.finish()
}

#[allow(clippy::too_many_arguments)]
fn paint_chrome_overlays(
    rec: &mut DisplayRecorder,
    vw: i32,
    vh: i32,
    scroll_x: f32,
    scroll_y: f32,
    total_w: f32,
    total_h: f32,
    find_bar: Option<&FindOverlay<'_>>,
    find_ime: Option<&str>,
    quick_tip: Option<&QuickTip<'_>>,
    fonts: &FontCache,
) {
    let has_v = total_h > vh as f32;
    let has_h = total_w > vw as f32 + 1.0;
    if has_v {
        let track_h = if has_h { (vh - 8).max(16) } else { vh };
        let ratio = (vh as f32 / total_h).clamp(0.06, 1.0);
        let thumb_h = (track_h as f32 * ratio) as i32;
        let max_scroll = (total_h - vh as f32).max(1.0);
        let thumb_y = ((scroll_y / max_scroll) * (track_h - thumb_h) as f32) as i32;
        let top = (thumb_y + 2) as f32;
        let bottom = (thumb_y + thumb_h - 2).min(track_h) as f32;
        if bottom > top {
            rec.fill_rounded_rect((vw - 8) as f32, top, 6.0, bottom - top, [3.0; 4], 0x5588_8888);
        }
    }
    if has_h {
        let track_w = if has_v { (vw - 8).max(16) } else { vw };
        let ratio = (vw as f32 / total_w).clamp(0.06, 1.0);
        let thumb_w = (track_w as f32 * ratio) as i32;
        let max_scroll = (total_w - vw as f32).max(1.0);
        let thumb_x = ((scroll_x / max_scroll) * (track_w - thumb_w) as f32) as i32;
        let left = (thumb_x + 2) as f32;
        let right = (thumb_x + thumb_w - 2).min(track_w) as f32;
        if right > left {
            rec.fill_rounded_rect(left, (vh - 8) as f32, right - left, 6.0, [3.0; 4], 0x5588_8888);
        }
    }

    if let Some(fb) = find_bar {
        draw_find_bar(rec, fb, find_ime, vw, vh, has_v, fonts);
    }
    if let Some(tip) = quick_tip {
        draw_quick_tip(rec, tip, vw, vh, fonts);
    }
}

fn filter_bounds_padding(filters: &[FilterOp]) -> (f32, f32, f32, f32) {
    let mut pad_l = 0.0f32;
    let mut pad_t = 0.0f32;
    let mut pad_r = 0.0f32;
    let mut pad_b = 0.0f32;
    for op in filters {
        match *op {
            FilterOp::Blur(r) if r.is_finite() && r > 0.0 => {
                let p = (r * 3.0).ceil();
                pad_l += p;
                pad_t += p;
                pad_r += p;
                pad_b += p;
            }
            FilterOp::DropShadow {
                dx,
                dy,
                blur,
                color,
            } if color.a > 0 => {
                let p = if blur.is_finite() && blur > 0.0 {
                    (blur * 1.5).ceil()
                } else {
                    0.0
                };
                let dx = if dx.is_finite() { dx } else { 0.0 };
                let dy = if dy.is_finite() { dy } else { 0.0 };
                pad_l += (-dx + p).max(0.0);
                pad_t += (-dy + p).max(0.0);
                pad_r += (dx + p).max(0.0);
                pad_b += (dy + p).max(0.0);
            }
            _ => {}
        }
    }
    (pad_l, pad_t, pad_r, pad_b)
}

#[allow(clippy::too_many_arguments)]
fn expand_unclipped_desc_bounds(
    b: &LayoutBox,
    sx: f32,
    sy: f32,
    sticky: f32,
    parent_tf: Option<Mat2D>,
    l: &mut f32,
    t: &mut f32,
    r: &mut f32,
    bot: &mut f32,
    budget: &mut usize,
) {
    if *budget == 0 {
        return;
    }
    let child_sx = sx + b.scroll_x;
    let child_sy = sy + b.scroll_y;
    for child in &b.children {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let child_sr = RectF {
            x: child.rect.x - child_sx,
            y: child.rect.y - child_sy + sticky,
            w: child.rect.w,
            h: child.rect.h,
        };
        let child_tf = if !child.style.transform().is_empty() {
            let local = Mat2D::for_box(child_sr, &child.style);
            Some(match parent_tf {
                Some(pm) => pm.mul(local),
                None => local,
            })
        } else {
            parent_tf
        };
        if child_sr.w > 0.0 && child_sr.h > 0.0 {
            let (bx0, by0, bx1, by1) = if let Some(m) = child_tf {
                let (x0, y0) = m.apply(child_sr.x, child_sr.y);
                let (x1, y1) = m.apply(child_sr.x + child_sr.w, child_sr.y);
                let (x2, y2) = m.apply(child_sr.x, child_sr.y + child_sr.h);
                let (x3, y3) = m.apply(child_sr.x + child_sr.w, child_sr.y + child_sr.h);
                let min_x = x0.min(x1).min(x2).min(x3);
                let min_y = y0.min(y1).min(y2).min(y3);
                let max_x = x0.max(x1).max(x2).max(x3);
                let max_y = y0.max(y1).max(y2).max(y3);
                if min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()
                {
                    (min_x, min_y, max_x, max_y)
                } else {
                    (child_sr.x, child_sr.y, child_sr.x + child_sr.w, child_sr.y + child_sr.h)
                }
            } else {
                (child_sr.x, child_sr.y, child_sr.x + child_sr.w, child_sr.y + child_sr.h)
            };
            if bx1 > bx0 && by1 > by0 {
                if *r <= *l || *bot <= *t {
                    *l = bx0;
                    *t = by0;
                    *r = bx1;
                    *bot = by1;
                } else {
                    *l = l.min(bx0);
                    *t = t.min(by0);
                    *r = r.max(bx1);
                    *bot = bot.max(by1);
                }
            }
        }
        if !child.style.clips_overflow() {
            expand_unclipped_desc_bounds(
                child,
                child_sx,
                child_sy,
                sticky,
                child_tf,
                l,
                t,
                r,
                bot,
                budget,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_box(
    rec: &mut DisplayRecorder,
    env: &PaintEnv<'_>,
    b: &LayoutBox,
    scroll_x: f32,
    scroll_y: f32,
    sticky_off: f32,
    scrollport_top: f32,
    as_sc: bool,
    has_transform_cb: bool,
    ellipsis_right: Option<f32>,
    fonts: &FontCache,
    depth: usize,
) {
    let (folded_filter_opacity, active_filters): (f32, Option<&[FilterOp]>) =
        match b.style.filters() {
            [] => (1.0, None),
            [FilterOp::Opacity(a)] => (
                if a.is_finite() { a.clamp(0.0, 1.0) } else { 1.0 },
                None,
            ),
            ops => (1.0, Some(ops)),
        };
    let eff_opacity = b.style.opacity * folded_filter_opacity;
    if depth > MAX_PAINT_DEPTH || eff_opacity <= 0.001 {
        return;
    }
    let is_fixed = b.style.position == Position::Fixed;
    let (eff_sx, eff_sy, next_sticky, cur_sp_top) = if is_fixed && !has_transform_cb {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        (scroll_x, scroll_y, sticky_off + sticky_delta_in_port(b, scrollport_top), scrollport_top)
    };
    let screen_rect = RectF {
        x: b.rect.x - eff_sx,
        y: b.rect.y - eff_sy + next_sticky,
        w: b.rect.w,
        h: b.rect.h,
    };

    let can_cull = !b.has_special_desc
        && b.style.transform().is_empty()
        && b.style.box_shadows().is_empty()
        && active_filters.is_none()
        && !is_fixed
        && b.style.position == Position::Static;
    let can_cull_x = can_cull && (b.children.is_empty() || (depth > 0 && b.style.clips_overflow()));
    if can_cull && (screen_rect.y + screen_rect.h < -40.0 || screen_rect.y > env.vh + 40.0) {
        return;
    }
    if can_cull_x && (screen_rect.x + screen_rect.w < -40.0 || screen_rect.x > env.vw + 40.0) {
        return;
    }

    let next_tf_cb = has_transform_cb || !b.style.transform().is_empty() || !b.style.filters().is_empty();
    let mat = (!b.style.transform().is_empty()).then(|| Mat2D::for_box(screen_rect, &b.style));
    let has_tf = mat.is_some();
    if let Some(m) = mat {
        rec.push_transform(m.0);
    }

    let filter_bounds = active_filters.map(|ops| {
        let mut l = screen_rect.x;
        let mut t = screen_rect.y;
        let mut r = screen_rect.x + screen_rect.w;
        let mut bot = screen_rect.y + screen_rect.h;
        if !b.style.clips_overflow() && !b.children.is_empty() {
            let mut budget = 256usize;
            expand_unclipped_desc_bounds(
                b,
                eff_sx,
                eff_sy,
                next_sticky,
                None,
                &mut l,
                &mut t,
                &mut r,
                &mut bot,
                &mut budget,
            );
        }
        for sh in b.style.box_shadows() {
            if !sh.inset && sh.color.a > 0 {
                let pad = (sh.blur.max(0.0) * 1.5).ceil() + sh.spread.max(0.0);
                l = l.min(screen_rect.x + sh.offset_x - pad);
                t = t.min(screen_rect.y + sh.offset_y - pad);
                r = r.max(screen_rect.x + screen_rect.w + sh.offset_x + pad);
                bot = bot.max(screen_rect.y + screen_rect.h + sh.offset_y + pad);
            }
        }
        let (pad_l, pad_t, pad_r, pad_b) = filter_bounds_padding(ops);
        l -= pad_l;
        t -= pad_t;
        r += pad_r;
        bot += pad_b;
        (l, t, (r - l).max(0.0), (bot - t).max(0.0))
    });

    let has_opacity = eff_opacity < 0.999;
    if has_opacity {
        let (ox, oy, ow, oh) = if let Some(fb) = filter_bounds {
            fb
        } else if (!b.style.clips_overflow() && b.has_special_desc)
            || screen_rect.w <= 0.0
            || screen_rect.h <= 0.0
        {
            (0.0, 0.0, 0.0, 0.0)
        } else {
            let mut l = screen_rect.x;
            let mut t = screen_rect.y;
            let mut r = screen_rect.x + screen_rect.w;
            let mut bot = screen_rect.y + screen_rect.h;
            for sh in b.style.box_shadows() {
                if !sh.inset && sh.color.a > 0 {
                    let pad = (sh.blur.max(0.0) * 1.5).ceil() + sh.spread.max(0.0);
                    l = l.min(screen_rect.x + sh.offset_x - pad);
                    t = t.min(screen_rect.y + sh.offset_y - pad);
                    r = r.max(screen_rect.x + screen_rect.w + sh.offset_x + pad);
                    bot = bot.max(screen_rect.y + screen_rect.h + sh.offset_y + pad);
                }
            }
            (l, t, (r - l).max(0.0), (bot - t).max(0.0))
        };
        rec.push_opacity(ox, oy, ow, oh, eff_opacity);
    }

    if let (Some(ops), Some((fx, fy, fw, fh))) = (active_filters, filter_bounds) {
        rec.push_filter(fx, fy, fw, fh, ops.to_vec());
    }

    paint_box_contents(
        rec,
        env,
        b,
        screen_rect,
        eff_sx,
        eff_sy,
        next_sticky,
        cur_sp_top,
        as_sc,
        next_tf_cb,
        ellipsis_right,
        fonts,
        depth,
    );

    if active_filters.is_some() {
        rec.pop_filter();
    }
    if has_opacity {
        rec.pop_opacity();
    }
    if has_tf {
        rec.pop_transform();
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_stacking_path(
    rec: &mut DisplayRecorder,
    env: &PaintEnv<'_>,
    sc: &LayoutBox,
    path: &[usize],
    child_sx: f32,
    child_sy: f32,
    sticky_off: f32,
    scrollport_top: f32,
    has_transform_cb: bool,
    ellipsis_right: Option<f32>,
    fonts: &FontCache,
    depth: usize,
) {
    let target_is_fixed = {
        let mut probe = sc;
        let mut fixed = false;
        for (i, &idx) in path.iter().enumerate() {
            let Some(next) = probe.children.get(idx) else { break };
            if i + 1 == path.len() {
                fixed = next.style.position == Position::Fixed;
            }
            probe = next;
        }
        fixed
    };
    let mut cur = sc;
    let mut sx = child_sx;
    let mut sy = child_sy;
    let mut st = sticky_off;
    let mut sp_top = scrollport_top;
    let mut tf_cb = has_transform_cb;
    let mut ell_r = ellipsis_right;
    let mut pushed_clips: Vec<bool> = Vec::new();
    for &idx in &path[..path.len().saturating_sub(1)] {
        let Some(anc) = cur.children.get(idx) else {
            for is_round in pushed_clips.into_iter().rev() {
                pop_box_clip(rec, is_round);
            }
            return;
        };
        let (eff_sx, eff_sy, next_st, cur_sp_top) = if anc.style.position == Position::Fixed && !tf_cb {
            (0.0, 0.0, 0.0, 0.0)
        } else {
            (sx, sy, st + sticky_delta_in_port(anc, sp_top), sp_top)
        };
        let anc_has_tf = !anc.style.transform().is_empty() || !anc.style.filters().is_empty();
        if anc.style.clips_overflow() && (!target_is_fixed || tf_cb || anc_has_tf) {
            let sr = RectF {
                x: anc.rect.x - eff_sx,
                y: anc.rect.y - eff_sy + next_st,
                w: anc.rect.w,
                h: anc.rect.h,
            };
            let radii = anc.style.resolve_border_radii(sr.w, sr.h);
            pushed_clips.push(push_box_clip(rec, sr.x, sr.y, sr.w, sr.h, radii));
            if anc.style.text_overflow_ellipsis {
                let right = sr.x + sr.w;
                ell_r = Some(ell_r.map_or(right, |prev| prev.min(right)));
            }
        }
        tf_cb = tf_cb || anc_has_tf;
        sx = eff_sx + anc.scroll_x;
        sy = eff_sy + anc.scroll_y;
        st = next_st;
        sp_top = if is_scrollable_style(&anc.style) { anc.rect.y + anc.scroll_y } else { cur_sp_top };
        cur = anc;
    }
    if let Some(&last) = path.last() {
        if let Some(target) = cur.children.get(last) {
            paint_box(
                rec,
                env,
                target,
                sx,
                sy,
                st,
                sp_top,
                target.style.is_stacking_context(),
                tf_cb,
                ell_r,
                fonts,
                depth,
            );
        }
    }
    for is_round in pushed_clips.into_iter().rev() {
        pop_box_clip(rec, is_round);
    }
}

pub(crate) fn normalize_gradient_stops(stops: &[GradientStop]) -> Vec<(f32, u32, u8)> {
    if stops.is_empty() {
        return Vec::new();
    }
    let n = stops.len();
    let mut positions: Vec<Option<f32>> = stops
        .iter()
        .map(|s| s.pos.filter(|p| p.is_finite()).map(|p| p.clamp(0.0, 1.0)))
        .collect();
    if positions[0].is_none() {
        positions[0] = Some(0.0);
    }
    if n > 1 && positions[n - 1].is_none() {
        positions[n - 1] = Some(1.0);
    }
    let mut i = 0;
    while i < n {
        if positions[i].is_some() {
            i += 1;
            continue;
        }
        let start = i - 1;
        let mut end = i;
        while end < n && positions[end].is_none() {
            end += 1;
        }
        let p0 = positions[start].unwrap_or(0.0);
        let p1 = positions.get(end).copied().flatten().unwrap_or(1.0);
        let span = (end - start) as f32;
        for (offset, pos) in positions[start + 1..end].iter_mut().enumerate() {
            *pos = Some(p0 + (p1 - p0) * ((offset + 1) as f32 / span));
        }
        i = end;
    }
    let mut prev = 0.0f32;
    let mut out = Vec::with_capacity(n.max(2));
    for (stop, opt_p) in stops.iter().zip(positions.into_iter()) {
        prev = if prev.is_finite() { prev.clamp(0.0, 1.0) } else { 0.0 };
        let p = opt_p
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.0))
            .unwrap_or(prev)
            .clamp(prev, 1.0);
        prev = p;
        out.push((p, stop.color.rgb(), stop.color.a));
    }
    if out.len() == 1 {
        let (_, rgb, a) = out[0];
        out[0].0 = 0.0;
        out.push((1.0, rgb, a));
    }
    out
}

fn paint_box_shadows(rec: &mut DisplayRecorder, b: &LayoutBox, sr: RectF, radii: [f32; 4], inset: bool) {
    let shadows = b.style.box_shadows();
    if sr.w <= 0.0 || sr.h <= 0.0 || shadows.is_empty() {
        return;
    }
    for sh in shadows.iter().rev() {
        if sh.inset != inset || sh.color.a == 0 {
            continue;
        }
        rec.box_shadow(
            sr.x,
            sr.y,
            sr.w,
            sr.h,
            radii,
            sh.offset_x,
            sh.offset_y,
            sh.blur.max(0.0),
            sh.spread,
            sh.color.argb(),
            inset,
        );
    }
}

fn draw_pbgra_image_fitted(
    rec: &mut DisplayRecorder,
    pbgra: Arc<PbgraImage>,
    sr: RectF,
    radii: [f32; 4],
    fit: ObjectFit,
) {
    if sr.w <= 0.0 || sr.h <= 0.0 {
        return;
    }
    let iw = pbgra.w as f32;
    let ih = pbgra.h as f32;
    if iw <= 0.0 || ih <= 0.0 || fit == ObjectFit::Fill {
        rec.draw_image(pbgra, sr.x, sr.y, sr.w, sr.h, radii);
        return;
    }
    let (dw, dh) = match fit {
        ObjectFit::Contain => {
            let s = (sr.w / iw).min(sr.h / ih);
            (iw * s, ih * s)
        }
        ObjectFit::Cover => {
            let s = (sr.w / iw).max(sr.h / ih);
            (iw * s, ih * s)
        }
        ObjectFit::None => (iw, ih),
        ObjectFit::ScaleDown => {
            if iw > sr.w || ih > sr.h {
                let s = (sr.w / iw).min(sr.h / ih);
                (iw * s, ih * s)
            } else {
                (iw, ih)
            }
        }
        ObjectFit::Fill => (sr.w, sr.h),
    };
    let dx = sr.x + (sr.w - dw) * 0.5;
    let dy = sr.y + (sr.h - dh) * 0.5;
    let is_round = push_box_clip(rec, sr.x, sr.y, sr.w, sr.h, radii);
    rec.draw_image(pbgra, dx, dy, dw.max(1.0), dh.max(1.0), [0.0; 4]);
    pop_box_clip(rec, is_round);
}

fn draw_image_fitted(rec: &mut DisplayRecorder, img: &Image, sr: RectF, radii: [f32; 4], fit: ObjectFit) {
    if sr.w <= 0.0 || sr.h <= 0.0 {
        return;
    }
    let Some(pbgra) = img.pbgra_data() else {
        return;
    };
    draw_pbgra_image_fitted(rec, pbgra, sr, radii, fit);
}

#[allow(clippy::too_many_arguments)]
fn paint_bg_url(
    rec: &mut DisplayRecorder,
    img: &Image,
    sr: RectF,
    radii: [f32; 4],
    size: BgSize,
    repeat: BgRepeat,
    pos_x: BgPos,
    pos_y: BgPos,
) {
    if sr.w <= 0.0 || sr.h <= 0.0 {
        return;
    }
    let Some(pbgra) = img.pbgra_data() else {
        return;
    };
    let iw = pbgra.w as f32;
    let ih = pbgra.h as f32;
    if iw <= 0.0 || ih <= 0.0 {
        return;
    }
    let (tw, th) = match size {
        BgSize::Cover => {
            let s = (sr.w / iw).max(sr.h / ih);
            ((iw * s).max(1.0), (ih * s).max(1.0))
        }
        BgSize::Contain => {
            let s = (sr.w / iw).min(sr.h / ih);
            ((iw * s).max(1.0), (ih * s).max(1.0))
        }
        BgSize::Auto => (iw.max(1.0), ih.max(1.0)),
        BgSize::Dims(sw, sh) => {
            let rw = match sw {
                SizeVal::Px(px) => Some(px),
                SizeVal::Pct(p) => Some(sr.w * p / 100.0),
                SizeVal::Auto => None,
            };
            let rh = match sh {
                SizeVal::Px(px) => Some(px),
                SizeVal::Pct(p) => Some(sr.h * p / 100.0),
                SizeVal::Auto => None,
            };
            let (fw, fh) = match (rw, rh) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, w * ih / iw),
                (None, Some(h)) => (h * iw / ih, h),
                (None, None) => (iw, ih),
            };
            (fw.max(1.0), fh.max(1.0))
        }
    };
    let ox = sr.x
        + match pos_x {
            BgPos::Pct(p) => (sr.w - tw) * p / 100.0,
            BgPos::Px(px) => px,
        };
    let oy = sr.y
        + match pos_y {
            BgPos::Pct(p) => (sr.h - th) * p / 100.0,
            BgPos::Px(py) => py,
        };
    let right = sr.x + sr.w;
    let bottom = sr.y + sr.h;
    let is_round = push_box_clip(rec, sr.x, sr.y, sr.w, sr.h, radii);
    match repeat {
        BgRepeat::NoRepeat => {
            rec.draw_image(pbgra, ox, oy, tw, th, [0.0; 4]);
        }
        BgRepeat::RepeatX => {
            let mut x = ox;
            if x > sr.x {
                x -= ((x - sr.x) / tw).ceil() * tw;
            }
            let mut n = 0;
            while x < right && n < 256 {
                rec.draw_image(Arc::clone(&pbgra), x, oy, tw, th, [0.0; 4]);
                x += tw;
                n += 1;
            }
        }
        BgRepeat::RepeatY => {
            let mut y = oy;
            if y > sr.y {
                y -= ((y - sr.y) / th).ceil() * th;
            }
            let mut n = 0;
            while y < bottom && n < 256 {
                rec.draw_image(Arc::clone(&pbgra), ox, y, tw, th, [0.0; 4]);
                y += th;
                n += 1;
            }
        }
        BgRepeat::Repeat => {
            let mut start_x = ox;
            if start_x > sr.x {
                start_x -= ((start_x - sr.x) / tw).ceil() * tw;
            }
            let mut y = oy;
            if y > sr.y {
                y -= ((y - sr.y) / th).ceil() * th;
            }
            let mut ny = 0;
            while y < bottom && ny < 256 {
                let mut x = start_x;
                let mut nx = 0;
                while x < right && nx < 256 {
                    rec.draw_image(Arc::clone(&pbgra), x, y, tw, th, [0.0; 4]);
                    x += tw;
                    nx += 1;
                }
                y += th;
                ny += 1;
            }
        }
    }
    pop_box_clip(rec, is_round);
}

fn paint_background_image(
    rec: &mut DisplayRecorder,
    env: &PaintEnv<'_>,
    b: &LayoutBox,
    sr: RectF,
    radii: [f32; 4],
) {
    if sr.w <= 0.0 || sr.h <= 0.0 {
        return;
    }
    match b.style.background_image() {
        BackgroundImage::None => {}
        BackgroundImage::Url(url) => {
            if let Some(img) = env.images.get(url) {
                paint_bg_url(
                    rec,
                    img,
                    sr,
                    radii,
                    b.style.background_size(),
                    b.style.background_repeat,
                    b.style.bg_pos_x(),
                    b.style.bg_pos_y(),
                );
            }
        }
        BackgroundImage::LinearGradient { angle_deg, stops } => {
            let norm = normalize_gradient_stops(stops);
            if norm.is_empty() {
                return;
            }
            let argb_stops: Vec<(f32, u32)> = norm
                .into_iter()
                .map(|(p, rgb, a)| (p, ((a as u32) << 24) | (rgb & 0x00FF_FFFF)))
                .collect();
            rec.linear_gradient(sr.x, sr.y, sr.w, sr.h, radii, *angle_deg, argb_stops);
        }
        BackgroundImage::RadialGradient { stops } => {
            let norm = normalize_gradient_stops(stops);
            if norm.is_empty() {
                return;
            }
            let argb_stops: Vec<(f32, u32)> = norm
                .into_iter()
                .map(|(p, rgb, a)| (p, ((a as u32) << 24) | (rgb & 0x00FF_FFFF)))
                .collect();
            rec.radial_gradient(sr.x, sr.y, sr.w, sr.h, radii, argb_stops);
        }
    }
}

fn format_media_time(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "0:00".to_string();
    }
    let total = secs.floor() as u64;
    let m = total / 60;
    let s = total % 60;
    if m >= 60 {
        format!("{}:{:02}:{:02}", m / 60, m % 60, s)
    } else {
        format!("{}:{:02}", m, s)
    }
}

fn draw_play_pause_icon(rec: &mut DisplayRecorder, cx: f32, cy: f32, playing: bool, color: u32) {
    if playing {
        rec.fill_rect(cx - 5.0, cy - 5.0, 3.0, 10.0, color);
        rec.fill_rect(cx + 2.0, cy - 5.0, 3.0, 10.0, color);
    } else {
        for col in 0..9 {
            let half = ((8 - col) / 2) as f32;
            rec.fill_rect(cx - 4.0 + col as f32, cy - half, 1.0, half * 2.0 + 1.0, color);
        }
    }
}

fn draw_mute_icon(rec: &mut DisplayRecorder, cx: f32, cy: f32, muted: bool, color: u32) {
    rec.fill_rect(cx - 6.0, cy - 3.0, 4.0, 6.0, color);
    rec.fill_rect(cx - 2.0, cy - 5.0, 2.0, 10.0, color);
    if muted {
        let mut i = -4;
        while i <= 4 {
            let d = (i / 2) as f32;
            rec.fill_rect(cx + 3.0 + d, cy + d, 2.0, 2.0, 0xffff_6b6b);
            i += 2;
        }
        rec.fill_rect(cx + 2.0, cy - 3.0, 2.0, 6.0, 0xffff_6b6b);
    } else {
        rec.fill_rect(cx + 2.0, cy - 3.0, 1.0, 6.0, color);
        rec.fill_rect(cx + 4.0, cy - 5.0, 1.0, 10.0, color);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_video_box(
    rec: &mut DisplayRecorder,
    env: &PaintEnv<'_>,
    node: NodeId,
    poster: Option<&str>,
    controls: bool,
    fit: ObjectFit,
    sr: RectF,
    radii: [f32; 4],
    fonts: &FontCache,
) {
    if sr.w <= 0.0 || sr.h <= 0.0 {
        return;
    }
    let has_active_video = env.active_video_nodes.is_some_and(|s| s.contains(&node));
    if has_active_video {
        rec.punch_video_hole(sr.x, sr.y, sr.w, sr.h, radii);
    } else {
        if any_radius(radii) {
            rec.fill_rounded_rect(sr.x, sr.y, sr.w, sr.h, radii, 0xff10_1014);
        } else {
            rec.fill_rect(sr.x, sr.y, sr.w, sr.h, 0xff10_1014);
        }
        if let Some(poster_url) = poster {
            if let Some(img) = env.images.get(poster_url) {
                draw_image_fitted(rec, img, sr, radii, fit);
            }
        }
    }
    if !controls {
        return;
    }
    let (playing, pos, dur, muted) = env
        .media_states
        .and_then(|m| m.get(&node).copied())
        .unwrap_or((false, 0.0, 0.0, false));
    if sr.h < 36.0 || sr.w < 80.0 {
        return;
    }
    let bar_h = 34.0f32.min(sr.h * 0.5).max(24.0);
    let bar_top = sr.y + sr.h - bar_h;
    let bar_right = sr.x + sr.w;
    rec.fill_rect(sr.x, bar_top, sr.w, bar_h, 0xcc14_141a);
    let cy = bar_top + bar_h * 0.5;
    draw_play_pause_icon(rec, sr.x + 18.0, cy, playing, 0xffff_ffff);

    let right_icons_w = if sr.w >= 180.0 { 52.0 } else { 28.0 };
    let time_w = if sr.w >= 260.0 { 84.0 } else { 0.0 };
    let track_l = sr.x + 36.0;
    let track_r = (bar_right - right_icons_w - time_w - 8.0).max(track_l + 16.0);
    let track_w = track_r - track_l;
    rec.fill_rounded_rect(track_l, cy - 2.0, track_w, 4.0, [2.0; 4], 0x66ff_ffff);
    let frac = if dur > 0.0 { (pos / dur).clamp(0.0, 1.0) } else { 0.0 };
    let fill_w = (track_w as f64 * frac) as f32;
    if fill_w > 0.0 {
        rec.fill_rounded_rect(track_l, cy - 2.0, fill_w.min(track_w), 4.0, [2.0; 4], 0xff4f_8cff);
    }

    if time_w > 0.0 {
        let label = format!("{} / {}", format_media_time(pos), format_media_time(dur));
        let spec = build_font_spec(&fonts.webfonts, &[], 11.0, 400, false, false, false, false, &label);
        let tr_l = track_r + 6.0;
        let tr_w = (bar_right - right_icons_w - 2.0 - tr_l).max(0.0);
        if tr_w > 0.0 {
            rec.draw_text(
                label,
                tr_l,
                bar_top,
                tr_w,
                bar_h,
                Color { r: 220, g: 220, b: 230, a: 255 }.argb(),
                spec,
                TextAlign::Right,
                false,
                false,
                true,
            );
        }
    }

    draw_mute_icon(
        rec,
        bar_right - if sr.w >= 180.0 { 40.0 } else { 16.0 },
        cy,
        muted,
        0xffe8_e8f0,
    );
    if sr.w >= 180.0 {
        let fx = bar_right - 16.0;
        rec.stroke_rounded_rect(fx - 5.0, cy - 4.0, 10.0, 8.0, [1.0; 4], 1.0, 0xffe8_e8f0);
    }
}

fn draw_audio_box(
    rec: &mut DisplayRecorder,
    env: &PaintEnv<'_>,
    node: NodeId,
    sr: RectF,
    fonts: &FontCache,
) {
    if sr.w <= 0.0 || sr.h <= 0.0 {
        return;
    }
    let pill_rad = (sr.h * 0.5).min(20.0);
    rec.fill_rounded_rect(sr.x, sr.y, sr.w, sr.h, [pill_rad; 4], 0xff1e_1e26);
    rec.stroke_rounded_rect(sr.x, sr.y, sr.w, sr.h, [pill_rad; 4], 1.0, 0xff3a_3a46);
    let (playing, pos, dur, muted) = env
        .media_states
        .and_then(|m| m.get(&node).copied())
        .unwrap_or((false, 0.0, 0.0, false));
    let cy = sr.y + sr.h * 0.5;
    let right = sr.x + sr.w;
    draw_play_pause_icon(rec, sr.x + 20.0, cy, playing, 0xffff_ffff);

    let time_w = if sr.w >= 200.0 { 80.0 } else { 0.0 };
    let track_l = sr.x + 38.0;
    let track_r = (right - 34.0 - time_w).max(track_l + 12.0);
    if sr.w >= 80.0 {
        let track_w = track_r - track_l;
        rec.fill_rounded_rect(track_l, cy - 2.0, track_w, 4.0, [2.0; 4], 0x55ff_ffff);
        let frac = if dur > 0.0 { (pos / dur).clamp(0.0, 1.0) } else { 0.0 };
        let fill_w = (track_w as f64 * frac) as f32;
        if fill_w > 0.0 {
            rec.fill_rounded_rect(track_l, cy - 2.0, fill_w.min(track_w), 4.0, [2.0; 4], 0xff4f_8cff);
        }
    }
    if time_w > 0.0 {
        let label = format!("{} / {}", format_media_time(pos), format_media_time(dur));
        let spec = build_font_spec(&fonts.webfonts, &[], 11.0, 400, false, false, false, false, &label);
        let tr_l = track_r + 6.0;
        let tr_w = (right - 30.0 - tr_l).max(0.0);
        if tr_w > 0.0 {
            rec.draw_text(
                label,
                tr_l,
                sr.y,
                tr_w,
                sr.h,
                Color { r: 220, g: 220, b: 230, a: 255 }.argb(),
                spec,
                TextAlign::Right,
                false,
                false,
                true,
            );
        }
    }
    draw_mute_icon(rec, right - 18.0, cy, muted, 0xffe8_e8f0);
}

#[allow(clippy::too_many_arguments)]
fn paint_box_contents(
    rec: &mut DisplayRecorder,
    env: &PaintEnv<'_>,
    b: &LayoutBox,
    sr: RectF,
    eff_sx: f32,
    eff_sy: f32,
    next_sticky: f32,
    cur_sp_top: f32,
    as_sc: bool,
    has_transform_cb: bool,
    ellipsis_right: Option<f32>,
    fonts: &FontCache,
    depth: usize,
) {
    if depth > MAX_PAINT_DEPTH {
        return;
    }
    let radii = b.style.resolve_border_radii(sr.w, sr.h);
    let self_visible = b.style.visibility == Visibility::Visible;
    let is_bg_box = !matches!(
        b.kind,
        BoxKind::TextRun { .. } | BoxKind::Hr | BoxKind::Input { input_kind: 1, .. }
    );

    if self_visible {
        if is_bg_box {
            paint_box_shadows(rec, b, sr, radii, false);
            if b.style.has_mask_image {
                if let Some(url) = b.style.mask_image() {
                    if b.style.background.is_visible() {
                        if let Some(img) = env.images.get(url) {
                            if let Some(tinted) =
                                fonts.tinted_mask_image(url, img, b.style.background)
                            {
                                let fit = match b.style.background_size() {
                                    BgSize::Cover => ObjectFit::Cover,
                                    _ => ObjectFit::Contain,
                                };
                                draw_pbgra_image_fitted(rec, tinted, sr, radii, fit);
                            }
                        }
                    }
                }
            } else {
                if b.style.background.is_visible() {
                    let argb = b.style.background.argb();
                    if any_radius(radii) {
                        rec.fill_rounded_rect(sr.x, sr.y, sr.w, sr.h, radii, argb);
                    } else {
                        rec.fill_rect(sr.x, sr.y, sr.w, sr.h, argb);
                    }
                }
                paint_background_image(rec, env, b, sr, radii);
            }
            paint_box_shadows(rec, b, sr, radii, true);
        }

        let bw = &b.style.border_width;
        if !matches!(b.kind, BoxKind::Hr | BoxKind::Input { input_kind: 1, .. })
            && (bw.top > 0.0 || bw.right > 0.0 || bw.bottom > 0.0 || bw.left > 0.0)
        {
            let has_side_colors = b.style.border_colors.iter().any(|col| col.is_visible());
            let side_col = |idx: usize| {
                if has_side_colors {
                    b.style.border_colors[idx].argb()
                } else {
                    b.style.border_color.argb()
                }
            };
            let ct = side_col(0);
            let cr = side_col(1);
            let cb_col = side_col(2);
            let cl = side_col(3);
            let all_pos = bw.top > 0.0 && bw.right > 0.0 && bw.bottom > 0.0 && bw.left > 0.0;
            let uniform_w = (bw.top - bw.right).abs() < 0.5
                && (bw.top - bw.bottom).abs() < 0.5
                && (bw.top - bw.left).abs() < 0.5;
            let uniform_c = ct == cr && ct == cb_col && ct == cl;
            if all_pos && uniform_w && uniform_c {
                let t = bw.top.round().max(1.0);
                rec.stroke_rounded_rect(sr.x, sr.y, sr.w, sr.h, radii, t, ct);
            } else {
                rec.stroke_border_sides(
                    sr.x,
                    sr.y,
                    sr.w,
                    sr.h,
                    [bw.top, bw.right, bw.bottom, bw.left],
                    [ct, cr, cb_col, cl],
                    radii,
                );
            }
        }

        match &b.kind {
            BoxKind::Container => {}
            BoxKind::Hr => {
                let col = if b.style.border_color.is_visible() {
                    b.style.border_color.argb()
                } else {
                    0xffd0_d0d5
                };
                rec.fill_rect(sr.x, sr.y, sr.w, 1.0, col);
            }
            BoxKind::TextRun { text, .. } => {
                if !b.style.has_mask_image && b.style.background.is_visible() {
                    rec.fill_rect(sr.x, sr.y, sr.w, sr.h, b.style.background.argb());
                }
                if let Some(sel_doc) = env.selection_2d {
                    let sel_screen = TextSel {
                        x0: sel_doc.x0 - env.scroll_x,
                        y0: sel_doc.y0 - env.scroll_y,
                        x1: sel_doc.x1 - env.scroll_x,
                        y1: sel_doc.y1 - env.scroll_y,
                    };
                    if let Some((lx, rx)) = text_run_sel_span(sr, sel_screen) {
                        if rx > lx && sr.h > 0.0 {
                            rec.fill_rect(lx, sr.y, rx - lx, sr.h, 0x5533_99ff);
                        }
                    }
                }
                let spec = build_font_spec(
                    &fonts.webfonts,
                    &b.style.font_family,
                    b.style.font_size,
                    b.style.font_weight,
                    b.style.font_italic,
                    b.style.font_mono,
                    b.style.text_deco == TextDeco::Underline,
                    b.style.text_deco == TextDeco::LineThrough,
                    text,
                );
                let right = sr.x + sr.w;
                let own_ell =
                    (b.style.clips_overflow() && b.style.text_overflow_ellipsis).then_some(right);
                if let Some(ell_r) = ellipsis_right.or(own_ell).filter(|&er| right > er) {
                    let avail_w = (ell_r - sr.x).max(0.0);
                    if avail_w > 0.0 {
                        rec.draw_text(
                            text.as_str(),
                            sr.x,
                            sr.y,
                            avail_w,
                            sr.h,
                            b.style.color.argb(),
                            spec,
                            TextAlign::Left,
                            false,
                            true,
                            true,
                        );
                    }
                } else {
                    rec.draw_text(
                        text.as_str(),
                        sr.x,
                        sr.y,
                        sr.w,
                        sr.h,
                        b.style.color.argb(),
                        spec,
                        TextAlign::Left,
                        false,
                        false,
                        true,
                    );
                }
            }
            BoxKind::Image { src, alt, .. } => {
                if let Some(img) = env.images.get(src) {
                    draw_image_fitted(rec, img, sr, radii, b.style.object_fit);
                } else if !alt.trim().is_empty() {
                    rec.stroke_rounded_rect(sr.x, sr.y, sr.w, sr.h, [3.0; 4], 1.0, 0xffcc_ccd2);
                    let spec = build_font_spec(
                        &fonts.webfonts,
                        &[],
                        12.0,
                        400,
                        false,
                        false,
                        false,
                        false,
                        alt,
                    );
                    let avail_w = (sr.w - 8.0).max(0.0);
                    if avail_w > 0.0 {
                        rec.draw_text(
                            alt.as_str(),
                            sr.x + 4.0,
                            sr.y,
                            avail_w,
                            sr.h,
                            Color { r: 100, g: 100, b: 110, a: 255 }.argb(),
                            spec,
                            TextAlign::Left,
                            false,
                            false,
                            true,
                        );
                    }
                }
            }
            BoxKind::Svg { xml, .. } => {
                if sr.w > 0.0 && sr.h > 0.0 && !xml.is_empty() {
                    let key = fnv1a_64(xml.as_bytes());
                    rec.draw_svg(key, Arc::from(xml.as_str()), sr.x, sr.y, sr.w, sr.h);
                }
            }
            BoxKind::Canvas { node } => {
                if let Some(cb) = env.canvases.and_then(|m| m.get(node)) {
                    if sr.w > 0.0 && sr.h > 0.0 && cb.width > 0 && cb.height > 0 {
                        rec.draw_pbgra(
                            None,
                            cb.width,
                            cb.height,
                            Arc::from(cb.pixels.as_slice()),
                            sr.x,
                            sr.y,
                            sr.w,
                            sr.h,
                        );
                    }
                }
            }
            BoxKind::Iframe { node } => {
                let bw = &b.style.border_width;
                let pad = &b.style.padding;
                let ix = sr.x + bw.left + pad.left;
                let iy = sr.y + bw.top + pad.top;
                let iw = sr.w - (bw.left + pad.left + bw.right + pad.right);
                let ih = sr.h - (bw.top + pad.top + bw.bottom + pad.bottom);
                let has_border = bw.top > 0.0 || bw.right > 0.0 || bw.bottom > 0.0 || bw.left > 0.0;
                if let Some((sub_list, sw, sh)) = env.iframes.and_then(|m| m.get(node)) {
                    if iw > 0.0 && ih > 0.0 {
                        let eff_sw = if *sw > 0 { *sw } else { sub_list.width };
                        let eff_sh = if *sh > 0 { *sh } else { sub_list.height };
                        let sx = if eff_sw > 0 { iw / eff_sw as f32 } else { 1.0 };
                        let sy = if eff_sh > 0 { ih / eff_sh as f32 } else { 1.0 };
                        rec.sub_list(ix, iy, iw, ih, radii, sx, sy, Arc::clone(sub_list));
                    }
                } else {
                    let fb_radii = if any_radius(radii) { radii } else { [2.0; 4] };
                    if !b.style.background.is_visible() && iw > 0.0 && ih > 0.0 {
                        rec.fill_rounded_rect(ix, iy, iw, ih, fb_radii, 0xfff6_f7f9);
                    }
                    if !has_border {
                        rec.stroke_rounded_rect(sr.x, sr.y, sr.w, sr.h, fb_radii, 1.0, 0xffc8_cdd5);
                    }
                }
            }
            BoxKind::Video { node, poster, controls, .. } => {
                draw_video_box(
                    rec,
                    env,
                    *node,
                    poster.as_deref(),
                    *controls,
                    b.style.object_fit,
                    sr,
                    radii,
                    fonts,
                );
            }
            BoxKind::Audio { node, .. } => {
                draw_audio_box(rec, env, *node, sr, fonts);
            }
            BoxKind::Input { value, placeholder, password, focused, multiline, input_kind } => {
                draw_input_box(
                    rec,
                    env,
                    b,
                    value,
                    placeholder,
                    *password,
                    *focused,
                    *multiline,
                    *input_kind,
                    sr,
                    radii,
                    fonts,
                );
            }
            BoxKind::Button { label } => {
                if !b.style.has_mask_image {
                    let bg = if b.style.background.is_visible() {
                        b.style.background.argb()
                    } else {
                        0xffef_eff2
                    };
                    let br = if any_radius(radii) { radii } else { [4.0; 4] };
                    rec.fill_rounded_rect(sr.x, sr.y, sr.w, sr.h, br, bg);
                    rec.stroke_rounded_rect(sr.x, sr.y, sr.w, sr.h, br, 1.0, 0xff9a_9aa4);
                }
                let spec = build_font_spec(
                    &fonts.webfonts,
                    &b.style.font_family,
                    b.style.font_size,
                    b.style.font_weight,
                    b.style.font_italic,
                    b.style.font_mono,
                    false,
                    false,
                    label,
                );
                rec.draw_text(
                    label.as_str(),
                    sr.x,
                    sr.y,
                    sr.w,
                    sr.h,
                    b.style.color.argb(),
                    spec,
                    TextAlign::Center,
                    false,
                    false,
                    true,
                );
            }
            BoxKind::Checkbox { checked, radio } => {
                let sx = sr.x + 2.0;
                let sy = sr.y + 2.0;
                let edge = if *checked { 0xff0b_57d0 } else { 0xff77_7780 };
                if *radio {
                    rec.fill_rounded_rect(sx, sy, 14.0, 14.0, [7.0; 4], 0xffff_ffff);
                    rec.stroke_rounded_rect(sx, sy, 14.0, 14.0, [7.0; 4], 1.0, edge);
                    if *checked {
                        rec.fill_rounded_rect(sx + 3.0, sy + 3.0, 8.0, 8.0, [4.0; 4], 0xff0b_57d0);
                    }
                } else {
                    rec.fill_rounded_rect(
                        sx,
                        sy,
                        14.0,
                        14.0,
                        [3.0; 4],
                        if *checked { 0xff0b_57d0 } else { 0xffff_ffff },
                    );
                    rec.stroke_rounded_rect(sx, sy, 14.0, 14.0, [3.0; 4], 1.0, edge);
                    if *checked {
                        let spec = build_font_spec(
                            &fonts.webfonts,
                            &[],
                            11.0,
                            700,
                            false,
                            false,
                            false,
                            false,
                            "✓",
                        );
                        rec.draw_text(
                            "✓",
                            sx,
                            sy,
                            14.0,
                            14.0,
                            Color::WHITE.argb(),
                            spec,
                            TextAlign::Center,
                            false,
                            false,
                            true,
                        );
                    }
                }
            }
            BoxKind::Select { selected_label } => {
                rec.fill_rounded_rect(sr.x, sr.y, sr.w, sr.h, [4.0; 4], 0xffff_ffff);
                rec.stroke_rounded_rect(sr.x, sr.y, sr.w, sr.h, [4.0; 4], 1.0, 0xff88_8892);
                let spec = build_font_spec(
                    &fonts.webfonts,
                    &b.style.font_family,
                    b.style.font_size,
                    b.style.font_weight,
                    b.style.font_italic,
                    b.style.font_mono,
                    false,
                    false,
                    selected_label,
                );
                let label_w = (sr.w - 30.0).max(0.0);
                let label_h = (sr.h - 4.0).max(0.0);
                if label_w > 0.0 && label_h > 0.0 {
                    rec.draw_text(
                        selected_label.as_str(),
                        sr.x + 8.0,
                        sr.y + 2.0,
                        label_w,
                        label_h,
                        Color::BLACK.argb(),
                        spec.clone(),
                        TextAlign::Left,
                        false,
                        true,
                        true,
                    );
                }
                let arrow_l = (sr.x + sr.w - 22.0).max(sr.x);
                let arrow_w = (sr.x + sr.w - 6.0 - arrow_l).max(0.0);
                if arrow_w > 0.0 && label_h > 0.0 {
                    rec.draw_text(
                        "▾",
                        arrow_l,
                        sr.y + 2.0,
                        arrow_w,
                        label_h,
                        Color { r: 70, g: 70, b: 80, a: 255 }.argb(),
                        spec,
                        TextAlign::Right,
                        false,
                        false,
                        true,
                    );
                }
            }
        }
    }

    let box_right = sr.x + sr.w;
    let next_ell_r = if depth > 0 && b.style.clips_overflow() && b.style.text_overflow_ellipsis {
        Some(ellipsis_right.map_or(box_right, |prev| prev.min(box_right)))
    } else {
        ellipsis_right
    };
    // CSS Overflow Level 3 §3.1: overflow on the root box (depth == 0) propagates to the viewport
    // and must never clip descendants against a zero-height normal-flow body box.
    let clip_state = if depth > 0 && b.style.clips_overflow() && !b.children.is_empty() {
        Some(push_box_clip(rec, sr.x, sr.y, sr.w, sr.h, radii))
    } else {
        None
    };

    let child_sx = eff_sx + b.scroll_x;
    let child_sy = eff_sy + b.scroll_y;
    let child_sp_top = if is_scrollable_style(&b.style) { b.rect.y + b.scroll_y } else { cur_sp_top };
    if as_sc {
        let layers = collect_stacking_layers(b);
        for path in &layers.neg {
            paint_stacking_path(
                rec,
                env,
                b,
                path,
                child_sx,
                child_sy,
                next_sticky,
                child_sp_top,
                has_transform_cb,
                next_ell_r,
                fonts,
                depth + 1,
            );
        }
        for ch in &b.children {
            if is_promoted_child(ch) {
                continue;
            }
            paint_box(
                rec,
                env,
                ch,
                child_sx,
                child_sy,
                next_sticky,
                child_sp_top,
                false,
                has_transform_cb,
                next_ell_r,
                fonts,
                depth + 1,
            );
        }
        for path in &layers.zero {
            paint_stacking_path(
                rec,
                env,
                b,
                path,
                child_sx,
                child_sy,
                next_sticky,
                child_sp_top,
                has_transform_cb,
                next_ell_r,
                fonts,
                depth + 1,
            );
        }
        for path in &layers.pos {
            paint_stacking_path(
                rec,
                env,
                b,
                path,
                child_sx,
                child_sy,
                next_sticky,
                child_sp_top,
                has_transform_cb,
                next_ell_r,
                fonts,
                depth + 1,
            );
        }
    } else {
        for ch in &b.children {
            if is_promoted_child(ch) {
                continue;
            }
            paint_box(
                rec,
                env,
                ch,
                child_sx,
                child_sy,
                next_sticky,
                child_sp_top,
                false,
                has_transform_cb,
                next_ell_r,
                fonts,
                depth + 1,
            );
        }
    }

    if self_visible && depth > 0 {
        let inner_w = sr.w;
        let inner_h = sr.h;
        let has_v = matches!(b.style.overflow_y, Overflow::Auto | Overflow::Scroll)
            && b.scroll_content_h > b.rect.h + 1.0
            && inner_h > 12.0
            && inner_w > 10.0;
        let has_h = matches!(b.style.overflow_x, Overflow::Auto | Overflow::Scroll)
            && b.scroll_content_w > b.rect.w + 1.0
            && inner_w > 12.0
            && inner_h > 10.0;
        if has_v {
            let track_h = if has_h { (inner_h - 8.0).max(12.0) } else { inner_h };
            let ratio = (b.rect.h / b.scroll_content_h).clamp(0.08, 1.0);
            let thumb_h = (track_h * ratio).max(14.0).min(track_h);
            let max_sy = (b.scroll_content_h - b.rect.h).max(1.0);
            let thumb_y = (b.scroll_y / max_sy).clamp(0.0, 1.0) * (track_h - thumb_h);
            let top = sr.y + thumb_y + 2.0;
            let bottom = (sr.y + thumb_y + thumb_h - 2.0).min(sr.y + track_h);
            if bottom > top {
                rec.fill_rounded_rect(box_right - 7.0, top, 5.0, bottom - top, [2.0; 4], 0x6688_8888);
            }
        }
        if has_h {
            let track_w = if has_v { (inner_w - 8.0).max(12.0) } else { inner_w };
            let ratio = (b.rect.w / b.scroll_content_w).clamp(0.08, 1.0);
            let thumb_w = (track_w * ratio).max(14.0).min(track_w);
            let max_sx = (b.scroll_content_w - b.rect.w).max(1.0);
            let thumb_x = (b.scroll_x / max_sx).clamp(0.0, 1.0) * (track_w - thumb_w);
            let left = sr.x + thumb_x + 2.0;
            let right = (sr.x + thumb_x + thumb_w - 2.0).min(sr.x + track_w);
            if right > left {
                rec.fill_rounded_rect(left, sr.y + sr.h - 7.0, right - left, 5.0, [2.0; 4], 0x6688_8888);
            }
        }
    }

    if let Some(is_round) = clip_state {
        pop_box_clip(rec, is_round);
    }
}

fn draw_find_bar(
    rec: &mut DisplayRecorder,
    fb: &FindOverlay<'_>,
    ime_preedit: Option<&str>,
    vw: i32,
    vh: i32,
    has_v: bool,
    fonts: &FontCache,
) {
    if vw < 120 || vh < 48 {
        return;
    }
    let bar_w = 280.min((vw - 24).max(120));
    let bar_h = 32;
    let right_pad = if has_v { 16 } else { 10 };
    let bar_l = vw - right_pad - bar_w;
    let bar_t = 10;
    let bar_r = vw - right_pad;
    let bar_b = bar_t + bar_h;

    rec.fill_rounded_rect(bar_l as f32, bar_t as f32, bar_w as f32, bar_h as f32, [6.0; 4], 0xf5ff_ffff);
    rec.stroke_rounded_rect(bar_l as f32, bar_t as f32, bar_w as f32, bar_h as f32, [6.0; 4], 1.0, 0xffd0_d7de);

    let pre = ime_preedit.filter(|s| !s.is_empty());
    let sample = if fb.query.is_empty() { pre.unwrap_or("") } else { fb.query };
    let font_spec = build_font_spec(&fonts.webfonts, &[], 13.0, 400, false, false, false, false, sample);
    let query_l = bar_l + 10;
    let query_r = (bar_r - 64).max(query_l);
    let fg_col = Color { r: 32, g: 33, b: 36, a: 255 }.argb();
    if let Some(pre_s) = pre {
        let pre_spec = build_font_spec(&fonts.webfonts, &[], 13.0, 400, false, false, false, false, pre_s);
        let qw = measure_text_wh(fonts, fb.query, &font_spec).0;
        let (pw, ph) = measure_text_wh(fonts, pre_s, &pre_spec);
        let avail = (query_r - query_l).max(0);
        let scroll_off = single_line_scroll_off(qw + pw, avail);
        rec.push_clip_rect(query_l as f32, bar_t as f32, avail as f32, bar_h as f32);
        let base_x = query_l - scroll_off;
        if !fb.query.is_empty() {
            rec.draw_text(
                fb.query,
                base_x as f32,
                bar_t as f32,
                0.0,
                bar_h as f32,
                fg_col,
                font_spec.clone(),
                TextAlign::Left,
                false,
                false,
                true,
            );
        }
        let pre_x = base_x + qw;
        rec.draw_text(
            pre_s,
            pre_x as f32,
            bar_t as f32,
            0.0,
            bar_h as f32,
            fg_col,
            pre_spec,
            TextAlign::Left,
            false,
            false,
            true,
        );
        if pw > 0 {
            let ul_y = ((bar_t + bar_b + ph) / 2).clamp(bar_t, bar_b - 2);
            rec.fill_rect(pre_x as f32, ul_y as f32, pw as f32, 1.0, 0xff0b_57d0);
        }
        rec.pop_clip_rect();
    } else if query_r > query_l {
        rec.draw_text(
            fb.query,
            query_l as f32,
            bar_t as f32,
            (query_r - query_l) as f32,
            bar_h as f32,
            fg_col,
            font_spec.clone(),
            TextAlign::Left,
            false,
            true,
            true,
        );
    }

    let count = if fb.total == 0 {
        "0/0".to_string()
    } else {
        format!("{}/{}", fb.active_idx.saturating_add(1).min(fb.total), fb.total)
    };
    let count_l = (bar_r - 62).max(bar_l);
    let count_r = bar_r - 10;
    if count_r > count_l {
        rec.draw_text(
            count,
            count_l as f32,
            bar_t as f32,
            (count_r - count_l) as f32,
            bar_h as f32,
            Color { r: 95, g: 99, b: 104, a: 255 }.argb(),
            font_spec,
            TextAlign::Right,
            false,
            false,
            true,
        );
    }
}

fn measure_wrapped_h(fc: &FontCache, text: &str, spec: &TextFontSpec, max_w: i32) -> (i32, i32) {
    if text.is_empty() || max_w <= 0 {
        return (0, 0);
    }
    if let Some((w, h)) =
        measure_text_dwrite(text, spec, Some(max_w as f32), Some(fc.webfonts.sfnt_blobs()))
    {
        return (w.ceil().max(0.0) as i32, h.ceil().max(12.0) as i32);
    }
    if fc.scratch_dc.is_invalid() {
        return (0, 12);
    }
    let key = (
        spec.family.clone(),
        spec.size.round().clamp(8.0, MAX_FONT_PX) as u16,
        spec.weight.clamp(100, 900),
        spec.italic,
    );
    let font = {
        let mut cache = fc.measure_fonts.borrow_mut();
        *cache.entry(key.clone()).or_insert_with(|| unsafe {
            make_font(&key.0, key.1 as f32, key.2, key.3, false, false)
        })
    };
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    let mut mrc = RECT { left: 0, top: 0, right: max_w, bottom: 0 };
    unsafe {
        let old = SelectObject(fc.scratch_dc, font.into());
        DrawTextW(fc.scratch_dc, &mut buf, &mut mrc, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
        SelectObject(fc.scratch_dc, old);
    }
    (mrc.right.max(0), mrc.bottom.max(12))
}

fn draw_quick_tip(
    rec: &mut DisplayRecorder,
    tip: &QuickTip<'_>,
    vw: i32,
    vh: i32,
    fonts: &FontCache,
) {
    if tip.text.trim().is_empty() || vw < 80 || vh < 48 {
        return;
    }
    let max_tw = 320.min((vw - 36).max(60));
    let head_spec = build_font_spec(&fonts.webfonts, &[], 11.0, 700, false, false, false, false, "");
    let main_spec =
        build_font_spec(&fonts.webfonts, &[], 13.5, 700, false, false, false, false, tip.text);
    let phon_spec =
        build_font_spec(&fonts.webfonts, &[], 11.5, 400, true, false, false, false, tip.phonetic);
    let pos_spec = build_font_spec(&fonts.webfonts, &[], 11.0, 700, true, false, false, false, "");
    let term_spec = build_font_spec(&fonts.webfonts, &[], 12.0, 400, false, false, false, false, "");

    let has_lang = !tip.src_lang.is_empty() || !tip.dst_lang.is_empty();
    let lang_line = if has_lang {
        format!("{} → {}", tip.src_lang.to_ascii_uppercase(), tip.dst_lang.to_ascii_uppercase())
    } else {
        String::new()
    };

    let (mw, mh) = measure_wrapped_h(fonts, tip.text, &main_spec, max_tw);
    let (lw, lh) = if has_lang {
        measure_wrapped_h(fonts, &lang_line, &head_spec, max_tw)
    } else {
        (0, 0)
    };
    let (pw, ph) = if !tip.phonetic.is_empty() {
        measure_wrapped_h(fonts, tip.phonetic, &phon_spec, max_tw)
    } else {
        (0, 0)
    };

    let mut content_w = mw.max(lw).max(pw).max(64);
    let mut dict_rows: Vec<(String, String, i32, i32)> = Vec::new();
    let mut dict_h = 0;
    for (pos, terms) in tip.dict.iter().take(4) {
        if terms.is_empty() {
            continue;
        }
        let joined = terms.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        let (_, pos_h) = measure_wrapped_h(fonts, pos, &pos_spec, max_tw);
        let (tw, th) = measure_wrapped_h(fonts, &joined, &term_spec, max_tw);
        content_w = content_w.max(tw);
        dict_h += pos_h + th + 4;
        dict_rows.push((pos.clone(), joined, pos_h, th));
    }

    let pad_x = 12;
    let pad_y = 10;
    let mut total_h = pad_y * 2 + mh;
    if has_lang {
        total_h += lh + 4;
    }
    if ph > 0 {
        total_h += ph + 2;
    }
    if !dict_rows.is_empty() {
        total_h += 9 + dict_h;
    }

    let bw = (content_w + pad_x * 2).min((vw - 12).max(80));
    let bh = total_h.min((vh - 12).max(40));
    let x = tip.x.clamp(6, (vw - bw - 6).max(6));
    let y = tip.y.clamp(6, (vh - bh - 6).max(6));

    let (bg, border, fg_main, fg_muted, fg_accent, div_col) = if tip.dark {
        let bdr = if tip.error { 0xffd9_534f } else { 0xff3d_414a };
        let acc = if tip.error { 0xffff_7b72 } else { 0xff7a_b4ff };
        (
            0xf51c_1e24,
            bdr,
            Color { r: 242, g: 244, b: 248, a: 255 }.argb(),
            Color { r: 168, g: 174, b: 186, a: 255 }.argb(),
            acc,
            0xff32_363f,
        )
    } else {
        let bdr = if tip.error { 0xffd9_3025 } else { 0xffd0_d7de };
        let acc = if tip.error { 0xffb4_2318 } else { 0xff0b_57d0 };
        (
            0xf8ff_ffff,
            bdr,
            Color { r: 28, g: 32, b: 38, a: 255 }.argb(),
            Color { r: 96, g: 102, b: 112, a: 255 }.argb(),
            acc,
            0xffe4_e7ec,
        )
    };

    rec.fill_rounded_rect(
        x as f32,
        (y + 3) as f32,
        bw as f32,
        bh as f32,
        [8.0; 4],
        if tip.dark { 0x6600_0000 } else { 0x2600_0000 },
    );
    rec.fill_rounded_rect(x as f32, y as f32, bw as f32, bh as f32, [8.0; 4], bg);
    rec.stroke_rounded_rect(x as f32, y as f32, bw as f32, bh as f32, [8.0; 4], 1.0, border);

    rec.push_clip_round_rect(x as f32, y as f32, bw as f32, bh as f32, [8.0; 4]);
    let mut cy = y + pad_y;
    let lx = x + pad_x;
    let text_w = (bw - pad_x * 2).max(0) as f32;
    let box_bot = y + bh;
    if has_lang {
        rec.draw_text(
            lang_line,
            lx as f32,
            cy as f32,
            text_w,
            lh as f32,
            fg_accent,
            head_spec,
            TextAlign::Left,
            false,
            false,
            false,
        );
        cy += lh + 4;
    }
    rec.draw_text(
        tip.text,
        lx as f32,
        cy as f32,
        text_w,
        mh as f32,
        fg_main,
        main_spec,
        TextAlign::Left,
        true,
        false,
        false,
    );
    cy += mh;
    if ph > 0 {
        cy += 2;
        rec.draw_text(
            tip.phonetic,
            lx as f32,
            cy as f32,
            text_w,
            ph as f32,
            fg_muted,
            phon_spec,
            TextAlign::Left,
            true,
            false,
            false,
        );
        cy += ph;
    }
    if !dict_rows.is_empty() {
        cy += 4;
        rec.fill_rect(lx as f32, cy as f32, text_w, 1.0, div_col);
        cy += 5;
        for (pos, joined, pos_h, th) in dict_rows {
            if cy + pos_h > box_bot - 4 {
                break;
            }
            rec.draw_text(
                pos,
                lx as f32,
                cy as f32,
                text_w,
                pos_h as f32,
                fg_accent,
                pos_spec.clone(),
                TextAlign::Left,
                false,
                false,
                false,
            );
            cy += pos_h;
            if cy + th > box_bot - 2 {
                break;
            }
            rec.draw_text(
                joined,
                lx as f32,
                cy as f32,
                text_w,
                th as f32,
                fg_main,
                term_spec.clone(),
                TextAlign::Left,
                true,
                false,
                false,
            );
            cy += th + 4;
        }
    }
    rec.pop_clip_round_rect();
}

pub fn record_inspector_overlay_with_ime(
    dl: &mut DisplayList,
    insp: &InspectorOverlay<'_>,
    ime_preedit: Option<&str>,
    vw: i32,
    vh: i32,
    fonts: &mut FontCache,
) {
    if vw < 160 || vh < 160 {
        return;
    }
    let mut rec = DisplayRecorder::new(vw, vh, 0);
    let dock_h = if insp.height > 0 { insp.height } else { 220 }.clamp(120, vh / 2);
    let top = (vh - dock_h).max(0);
    let vw_f = vw as f32;

    let (bg, header_bg, border, fg, fg_muted, fg_warn, fg_err, input_bg) = if insp.dark {
        (
            0xff18_1a20,
            0xff20_232b,
            0xff34_3944,
            Color { r: 228, g: 232, b: 240, a: 255 }.argb(),
            Color { r: 148, g: 156, b: 170, a: 255 }.argb(),
            Color { r: 245, g: 196, b: 81, a: 255 }.argb(),
            Color { r: 248, g: 113, b: 113, a: 255 }.argb(),
            0xff12_1419,
        )
    } else {
        (
            0xfff8_f9fb,
            0xffed_f0f4,
            0xffd0_d7de,
            Color { r: 30, g: 34, b: 40, a: 255 }.argb(),
            Color { r: 95, g: 102, b: 112, a: 255 }.argb(),
            Color { r: 176, g: 112, b: 0, a: 255 }.argb(),
            Color { r: 196, g: 43, b: 43, a: 255 }.argb(),
            0xffff_ffff,
        )
    };

    rec.fill_rect(0.0, top as f32, vw_f, (vh - top) as f32, bg);
    rec.fill_rect(0.0, top as f32, vw_f, 26.0, header_bg);
    rec.fill_rect(0.0, top as f32, vw_f, 1.0, border);
    rec.fill_rect(0.0, (top + 25) as f32, vw_f, 1.0, border);

    let ui_spec = build_font_spec(&fonts.webfonts, &[], 11.5, 400, false, false, false, false, "");
    let mono_spec = build_font_spec(&fonts.webfonts, &[], 11.5, 400, false, true, false, false, "");
    let net_label = format!("Network ({})", insp.network.len());
    let dom_r = (vw * 3 / 5).max(120);
    rec.draw_text(
        insp.dom_summary,
        10.0,
        top as f32,
        (dom_r - 10).max(0) as f32,
        25.0,
        fg,
        ui_spec.clone(),
        TextAlign::Left,
        false,
        true,
        true,
    );
    let net_l = vw * 3 / 5 + 10;
    let net_w = (vw - 10 - net_l).max(0);
    if net_w > 0 {
        rec.draw_text(
            net_label,
            net_l as f32,
            top as f32,
            net_w as f32,
            25.0,
            fg_muted,
            ui_spec,
            TextAlign::Left,
            false,
            true,
            true,
        );
    }

    let split_x = (vw * 3 / 5).max(100);
    let body_top = top + 26;
    let repl_h = 28;
    let body_bot = (vh - repl_h).max(body_top);
    rec.fill_rect(split_x as f32, top as f32, 1.0, (body_bot - top) as f32, border);

    let row_h = 18;
    let max_rows = ((body_bot - body_top - 4) / row_h).max(0) as usize;
    let console_start = insp.console.len().saturating_sub(max_rows);
    let console_w = (split_x - 18).max(0) as f32;
    for (i, (level, msg)) in insp.console.iter().skip(console_start).enumerate() {
        let ry = body_top + 2 + i as i32 * row_h;
        let col = match *level {
            1 => fg_warn,
            2 => fg_err,
            _ => fg,
        };
        if console_w > 0.0 {
            rec.draw_text(
                msg.as_str(),
                10.0,
                ry as f32,
                console_w,
                row_h as f32,
                col,
                mono_spec.clone(),
                TextAlign::Left,
                false,
                true,
                true,
            );
        }
    }

    let net_start = insp.network.len().saturating_sub(max_rows);
    let net_col_l = split_x + 10;
    let net_col_w = (vw - 10 - net_col_l).max(0) as f32;
    for (i, (status, url, bytes)) in insp.network.iter().skip(net_start).enumerate() {
        let ry = body_top + 2 + i as i32 * row_h;
        let scol = if *status >= 400 || *status == 0 {
            fg_err
        } else if *status >= 300 {
            fg_warn
        } else {
            fg_muted
        };
        let line = format!("{}  {}  {}B", status, url, bytes);
        if net_col_w > 0.0 {
            rec.draw_text(
                line,
                net_col_l as f32,
                ry as f32,
                net_col_w,
                row_h as f32,
                scol,
                mono_spec.clone(),
                TextAlign::Left,
                false,
                true,
                true,
            );
        }
    }

    let repl_band_h = (vh - body_bot).max(0);
    rec.fill_rect(0.0, body_bot as f32, vw_f, repl_band_h as f32, input_bg);
    rec.fill_rect(0.0, body_bot as f32, vw_f, 1.0, border);
    let prompt_col = if insp.dark {
        Color { r: 122, g: 180, b: 255, a: 255 }.argb()
    } else {
        Color { r: 11, g: 87, b: 208, a: 255 }.argb()
    };
    rec.draw_text(
        ">",
        10.0,
        body_bot as f32,
        14.0,
        repl_band_h as f32,
        prompt_col,
        mono_spec.clone(),
        TextAlign::Left,
        false,
        false,
        true,
    );
    let repl_l = 26;
    let repl_r = vw - 12;
    if let Some(pre_s) = ime_preedit.filter(|s| !s.is_empty()) {
        let pre_spec =
            build_font_spec(&fonts.webfonts, &[], 11.5, 400, false, true, false, false, pre_s);
        let rw = measure_text_wh(fonts, insp.repl_input, &mono_spec).0;
        let (pw, ph) = measure_text_wh(fonts, pre_s, &pre_spec);
        let avail = (repl_r - repl_l).max(0);
        let scroll_off = single_line_scroll_off(rw + pw, avail);
        rec.push_clip_rect(repl_l as f32, body_bot as f32, avail as f32, repl_band_h as f32);
        let base_x = repl_l - scroll_off;
        if !insp.repl_input.is_empty() {
            rec.draw_text(
                insp.repl_input,
                base_x as f32,
                body_bot as f32,
                0.0,
                repl_band_h as f32,
                fg,
                mono_spec,
                TextAlign::Left,
                false,
                false,
                true,
            );
        }
        let pre_x = base_x + rw;
        rec.draw_text(
            pre_s,
            pre_x as f32,
            body_bot as f32,
            0.0,
            repl_band_h as f32,
            fg,
            pre_spec,
            TextAlign::Left,
            false,
            false,
            true,
        );
        if pw > 0 {
            let ul_y = ((body_bot + vh + ph) / 2).clamp(body_bot, vh - 2);
            rec.fill_rect(pre_x as f32, ul_y as f32, pw as f32, 1.0, 0xff0b_57d0);
        }
        rec.pop_clip_rect();
    } else if repl_r > repl_l {
        rec.draw_text(
            insp.repl_input,
            repl_l as f32,
            body_bot as f32,
            (repl_r - repl_l) as f32,
            repl_band_h as f32,
            fg,
            mono_spec,
            TextAlign::Left,
            false,
            true,
            true,
        );
    }

    dl.cmds.extend(rec.finish().cmds);
}

fn char_prefix(s: &str, count: usize) -> &str {
    if count == 0 {
        return "";
    }
    match s.char_indices().nth(count) {
        Some((byte_idx, _)) => &s[..byte_idx],
        None => s,
    }
}

thread_local! {
    static HELPER_FONTS: RefCell<FontCache> = RefCell::new(FontCache::default());
}

fn measure_text_wh(fc: &FontCache, text: &str, spec: &TextFontSpec) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    if let Some((w, h)) =
        measure_text_dwrite(text, spec, None, Some(fc.webfonts.sfnt_blobs()))
    {
        return (w.ceil().max(0.0) as i32, h.ceil().max(0.0) as i32);
    }
    let (w, h) = measure_with_gdi_face(
        fc.scratch_dc,
        &fc.measure_fonts,
        &spec.family,
        text,
        spec.size,
        spec.weight,
        spec.italic,
    );
    (w.ceil().max(0.0) as i32, h.ceil().max(0.0) as i32)
}

#[inline]
fn input_line_h(fc: &FontCache, spec: &TextFontSpec, font_px: f32) -> i32 {
    measure_text_wh(fc, "Ag", spec)
        .1
        .max((font_px * 1.2).round() as i32)
}

#[inline]
fn single_line_scroll_off(caret_x: i32, inner_w: i32) -> i32 {
    if caret_x > inner_w - 6 {
        (caret_x - (inner_w - 10).max(0)).max(0)
    } else {
        0
    }
}

#[inline]
fn textarea_scroll_y(caret_line_idx: usize, line_h: i32, inner_h: i32) -> i32 {
    ((caret_line_idx as i32 + 1) * line_h - inner_h).max(0)
}

fn find_caret_visual_line(vis_lines: &[VisualLine], cpos: usize) -> usize {
    vis_lines
        .iter()
        .position(|vl| {
            if vl.is_soft_wrap {
                cpos >= vl.char_start && cpos < vl.char_end
            } else {
                cpos >= vl.char_start && cpos <= vl.hard_break_end
            }
        })
        .unwrap_or_else(|| vis_lines.len().saturating_sub(1))
}

fn nearest_char_in_line(
    fc: &FontCache,
    line_text: &str,
    spec: &TextFontSpec,
    target_x: i32,
) -> usize {
    if target_x <= 0 || line_text.is_empty() {
        return 0;
    }
    let mut offsets: Vec<usize> = line_text.char_indices().map(|(i, _)| i).collect();
    offsets.push(line_text.len());
    let n = offsets.len() - 1;
    let full_w = measure_text_wh(fc, line_text, spec).0;
    if target_x >= full_w {
        return n;
    }
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let mid = (lo + hi) / 2;
        let w = measure_text_wh(fc, &line_text[..offsets[mid]], spec).0;
        if w < target_x {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return 0;
    }
    let w_prev = measure_text_wh(fc, &line_text[..offsets[lo - 1]], spec).0;
    let w_cur = measure_text_wh(fc, &line_text[..offsets[lo]], spec).0;
    if (target_x - w_prev) <= (w_cur - target_x) {
        lo - 1
    } else {
        lo
    }
}

fn draw_caret_bar(rec: &mut DisplayRecorder, x: i32, top: i32, bottom: i32) {
    if bottom <= top {
        return;
    }
    let h = (bottom - top) as f32;
    rec.fill_rect(x as f32, top as f32, 1.0, h, 0xff11_1111);
    rec.fill_rect((x + 1) as f32, top as f32, 1.0, h, 0x8011_1111);
}

struct VisualLine {
    text: String,
    char_start: usize,
    char_end: usize,
    hard_break_end: usize,
    is_soft_wrap: bool,
}

fn wrap_textarea_lines(
    fc: &FontCache,
    text: &str,
    spec: &TextFontSpec,
    max_w: i32,
) -> Vec<VisualLine> {
    let mut out = Vec::new();
    let mut char_off = 0usize;
    for raw_line in text.split('\n') {
        let vis = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let raw_chars = raw_line.chars().count();
        let vis_chars = vis.chars().count();
        let para_hard_end = char_off + raw_chars;
        if vis.is_empty() || max_w <= 8 || measure_text_wh(fc, vis, spec).0 <= max_w {
            out.push(VisualLine {
                text: vis.to_string(),
                char_start: char_off,
                char_end: char_off + vis_chars,
                hard_break_end: para_hard_end,
                is_soft_wrap: false,
            });
        } else {
            let mut rem = vis;
            let mut rem_char_off = char_off;
            while !rem.is_empty() {
                if measure_text_wh(fc, rem, spec).0 <= max_w {
                    let rc = rem.chars().count();
                    out.push(VisualLine {
                        text: rem.to_string(),
                        char_start: rem_char_off,
                        char_end: rem_char_off + rc,
                        hard_break_end: para_hard_end,
                        is_soft_wrap: false,
                    });
                    break;
                }
                let mut offsets: Vec<usize> = rem.char_indices().map(|(i, _)| i).collect();
                offsets.push(rem.len());
                let n = offsets.len() - 1;
                let mut lo = 1usize;
                let mut hi = n;
                let mut fit = 1usize;
                while lo <= hi {
                    let mid = (lo + hi) / 2;
                    if measure_text_wh(fc, &rem[..offsets[mid]], spec).0 <= max_w {
                        fit = mid;
                        lo = mid + 1;
                    } else if mid == 1 {
                        break;
                    } else {
                        hi = mid - 1;
                    }
                }
                let mut take = fit.min(n);
                if take < n {
                    let prefix = &rem[..offsets[take]];
                    if let Some((ws_byte, ws_ch)) = prefix
                        .char_indices()
                        .rev()
                        .find(|&(_, ch)| ch == ' ' || ch == '\t')
                    {
                        let after_ws = ws_byte + ws_ch.len_utf8();
                        if let Ok(idx) = offsets.binary_search(&after_ws) {
                            if idx >= 1 && idx < n {
                                take = idx;
                            }
                        }
                    }
                }
                let take_bytes = offsets[take];
                let is_last = take >= n;
                out.push(VisualLine {
                    text: rem[..take_bytes].to_string(),
                    char_start: rem_char_off,
                    char_end: rem_char_off + take,
                    hard_break_end: if is_last { para_hard_end } else { rem_char_off + take },
                    is_soft_wrap: !is_last,
                });
                rem = &rem[take_bytes..];
                rem_char_off += take;
            }
        }
        char_off = para_hard_end + 1;
    }
    if out.is_empty() {
        out.push(VisualLine {
            text: String::new(),
            char_start: 0,
            char_end: 0,
            hard_break_end: 0,
            is_soft_wrap: false,
        });
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn measure_input_caret_for_click(
    text: &str,
    font_px: f32,
    bold: bool,
    italic: bool,
    mono: bool,
    families: &[String],
    box_w: f32,
    box_h: f32,
    multiline: bool,
    cur_caret: usize,
    rel_x: f32,
    rel_y: f32,
) -> usize {
    let total_chars = text.chars().count();
    let cpos = cur_caret.min(total_chars);
    let weight = if bold { 700 } else { 400 };
    HELPER_FONTS.with(|cell| {
        let fc = cell.borrow();
        let spec = build_font_spec(&fc.webfonts, families, font_px, weight, italic, mono, false, false, text);
        let inner_w = (box_w.round() as i32 - 16).max(0);
        if !multiline {
            let caret_x = measure_text_wh(&fc, char_prefix(text, cpos), &spec).0;
            let scroll_off = single_line_scroll_off(caret_x, inner_w);
            let target_x = (rel_x.round() as i32 - 8) + scroll_off;
            return nearest_char_in_line(&fc, text, &spec, target_x).min(total_chars);
        }
        let inner_h = (box_h.round() as i32 - 12).max(0);
        let line_h = input_line_h(&fc, &spec, font_px).max(1);
        let vis_lines = wrap_textarea_lines(&fc, text, &spec, inner_w);
        let cur_li = find_caret_visual_line(&vis_lines, cpos);
        let scroll_y = textarea_scroll_y(cur_li, line_h, inner_h);
        let content_y = (rel_y.round() as i32 - 6) + scroll_y;
        let target_li = if content_y < 0 {
            0
        } else {
            ((content_y / line_h) as usize).min(vis_lines.len().saturating_sub(1))
        };
        let vl = &vis_lines[target_li];
        let target_x = rel_x.round() as i32 - 8;
        let mut col = nearest_char_in_line(&fc, &vl.text, &spec, target_x);
        let vlen = vl.text.chars().count();
        if vl.is_soft_wrap && col >= vlen && vlen > 0 {
            col = vlen - 1;
        }
        (vl.char_start + col).min(total_chars)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn textarea_visual_move_vert(
    text: &str,
    font_px: f32,
    bold: bool,
    italic: bool,
    mono: bool,
    families: &[String],
    box_w: f32,
    caret: usize,
    delta: i32,
) -> usize {
    let total_chars = text.chars().count();
    let cpos = caret.min(total_chars);
    if delta == 0 {
        return cpos;
    }
    let weight = if bold { 700 } else { 400 };
    HELPER_FONTS.with(|cell| {
        let fc = cell.borrow();
        let spec = build_font_spec(&fc.webfonts, families, font_px, weight, italic, mono, false, false, text);
        let inner_w = (box_w.round() as i32 - 16).max(0);
        let vis_lines = wrap_textarea_lines(&fc, text, &spec, inner_w);
        let cur_li = find_caret_visual_line(&vis_lines, cpos);
        if delta < 0 && cur_li == 0 {
            return 0;
        }
        if delta > 0 && cur_li + 1 >= vis_lines.len() {
            return total_chars;
        }
        let target_li = (cur_li as isize + delta as isize)
            .clamp(0, vis_lines.len().saturating_sub(1) as isize) as usize;
        let cur_vl = &vis_lines[cur_li];
        let cur_col = cpos.saturating_sub(cur_vl.char_start).min(cur_vl.text.chars().count());
        let cur_x = measure_text_wh(&fc, char_prefix(&cur_vl.text, cur_col), &spec).0;
        let dst_vl = &vis_lines[target_li];
        let mut dst_col = nearest_char_in_line(&fc, &dst_vl.text, &spec, cur_x);
        let dst_len = dst_vl.text.chars().count();
        if dst_vl.is_soft_wrap && dst_col >= dst_len && dst_len > 0 {
            dst_col = dst_len - 1;
        }
        (dst_vl.char_start + dst_col).min(total_chars)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn textarea_visual_line_bounds(
    text: &str,
    font_px: f32,
    bold: bool,
    italic: bool,
    mono: bool,
    families: &[String],
    box_w: f32,
    caret: usize,
) -> (usize, usize) {
    let total_chars = text.chars().count();
    let cpos = caret.min(total_chars);
    let weight = if bold { 700 } else { 400 };
    HELPER_FONTS.with(|cell| {
        let fc = cell.borrow();
        let spec = build_font_spec(&fc.webfonts, families, font_px, weight, italic, mono, false, false, text);
        let inner_w = (box_w.round() as i32 - 16).max(0);
        let vis_lines = wrap_textarea_lines(&fc, text, &spec, inner_w);
        let li = find_caret_visual_line(&vis_lines, cpos);
        let vl = &vis_lines[li];
        let end = if vl.is_soft_wrap {
            vl.char_end.saturating_sub(1).max(vl.char_start)
        } else {
            vl.char_end
        };
        (vl.char_start.min(total_chars), end.min(total_chars))
    })
}

#[allow(clippy::too_many_arguments)]
pub fn compute_input_caret_xy(
    text: &str,
    font_px: f32,
    bold: bool,
    italic: bool,
    mono: bool,
    families: &[String],
    box_w: f32,
    box_h: f32,
    multiline: bool,
    caret: usize,
) -> (f32, f32) {
    let total_chars = text.chars().count();
    let cpos = caret.min(total_chars);
    let weight = if bold { 700 } else { 400 };
    HELPER_FONTS.with(|cell| {
        let fc = cell.borrow();
        let spec = build_font_spec(&fc.webfonts, families, font_px, weight, italic, mono, false, false, text);
        let line_h = input_line_h(&fc, &spec, font_px);
        if multiline {
            let inner_left = 8;
            let inner_top = 6;
            let inner_w = (box_w.round() as i32 - 16).max(0);
            let inner_h = (box_h.round() as i32 - 12).max(0);
            let vis_lines = wrap_textarea_lines(&fc, text, &spec, inner_w);
            let li = find_caret_visual_line(&vis_lines, cpos);
            let scroll_y = textarea_scroll_y(li, line_h, inner_h);
            let vl = &vis_lines[li];
            let col = cpos.saturating_sub(vl.char_start).min(vl.text.chars().count());
            let cx = (inner_left + measure_text_wh(&fc, char_prefix(&vl.text, col), &spec).0)
                .clamp(inner_left, (inner_left + inner_w - 2).max(inner_left));
            let ly = inner_top + li as i32 * line_h - scroll_y;
            let lb = (ly + line_h).clamp(inner_top, inner_top + inner_h);
            (cx as f32, lb as f32)
        } else {
            let inner_left = 8;
            let inner_top = 2;
            let inner_w = (box_w.round() as i32 - 16).max(0);
            let inner_h = (box_h.round() as i32 - 4).max(0);
            let ch_h = line_h.min(inner_h.max(4));
            let cy_top = inner_top + ((inner_h - ch_h) / 2).max(0);
            let cy_bot = (cy_top + ch_h).min(inner_top + inner_h);
            let caret_x = measure_text_wh(&fc, char_prefix(text, cpos), &spec).0;
            let scroll_off = single_line_scroll_off(caret_x, inner_w);
            let cx = (inner_left + caret_x - scroll_off)
                .clamp(inner_left, (inner_left + inner_w - 2).max(inner_left));
            (cx as f32, cy_bot as f32)
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn draw_input_box(
    rec: &mut DisplayRecorder,
    env: &PaintEnv<'_>,
    b: &LayoutBox,
    value: &str,
    placeholder: &str,
    password: bool,
    focused: bool,
    multiline: bool,
    input_kind: u8,
    sr: RectF,
    radii: [f32; 4],
    fonts: &FontCache,
) {
    let r_left = sr.x.round() as i32;
    let r_top = sr.y.round() as i32;
    let r_right = (sr.x + sr.w).round() as i32;
    let r_bottom = (sr.y + sr.h).round() as i32;
    let r_w = (r_right - r_left).max(0);
    let r_h = (r_bottom - r_top).max(0);

    if input_kind == 1 {
        let (min_v, max_v) = placeholder
            .split_once(':')
            .and_then(|(a, bm)| Some((a.trim().parse::<f32>().ok()?, bm.trim().parse::<f32>().ok()?)))
            .filter(|(a, bm)| a.is_finite() && bm.is_finite() && bm > a)
            .unwrap_or((0.0, 100.0));
        let cur_v = value
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .unwrap_or((min_v + max_v) * 0.5);
        let ratio = ((cur_v - min_v) / (max_v - min_v)).clamp(0.0, 1.0);
        let thumb_d = (r_h - 8).clamp(12, 18);
        let thumb_r = thumb_d / 2;
        let cy = (r_top + r_bottom) / 2;
        let track_l = r_left + thumb_r;
        let track_r = (r_right - thumb_r).max(track_l + 4);
        rec.fill_rounded_rect(
            track_l as f32,
            (cy - 3) as f32,
            (track_r - track_l) as f32,
            6.0,
            [3.0; 4],
            0xffd0_d7de,
        );
        let thumb_cx = track_l + ((track_r - track_l) as f32 * ratio).round() as i32;
        if thumb_cx > track_l {
            let fill_r = thumb_cx.min(track_r);
            rec.fill_rounded_rect(
                track_l as f32,
                (cy - 3) as f32,
                (fill_r - track_l) as f32,
                6.0,
                [3.0; 4],
                0xff0b_57d0,
            );
        }
        let knob_l = thumb_cx - thumb_r;
        let knob_t = cy - thumb_r;
        if focused {
            rec.fill_rounded_rect(
                (knob_l - 2) as f32,
                (knob_t - 2) as f32,
                (thumb_d + 4) as f32,
                (thumb_d + 4) as f32,
                [(thumb_r + 2) as f32; 4],
                0x330b_57d0,
            );
        }
        rec.fill_rounded_rect(
            knob_l as f32,
            knob_t as f32,
            thumb_d as f32,
            thumb_d as f32,
            [thumb_r as f32; 4],
            0xff0b_57d0,
        );
        rec.stroke_rounded_rect(
            knob_l as f32,
            knob_t as f32,
            thumb_d as f32,
            thumb_d as f32,
            [thumb_r as f32; 4],
            1.0,
            0xffff_ffff,
        );
        return;
    }

    if input_kind == 2 {
        let cr = if any_radius(radii) { radii } else { [4.0; 4] };
        let bw = &b.style.border_width;
        let has_border = bw.top > 0.0 || bw.right > 0.0 || bw.bottom > 0.0 || bw.left > 0.0;
        if focused && has_border {
            rec.stroke_rounded_rect(sr.x, sr.y, sr.w, sr.h, cr, 2.0, 0xff0b_57d0);
        }
        let inset = 4.0;
        let sw = (sr.w - inset * 2.0).max(2.0);
        let sh = (sr.h - inset * 2.0).max(2.0);
        let col = parse_color(value.trim()).unwrap_or(Color::BLACK);
        let s_rad = cr.map(|r| (r - 2.0).max(2.0));
        rec.fill_rounded_rect(sr.x + inset, sr.y + inset, sw, sh, s_rad, col.argb());
        rec.stroke_rounded_rect(sr.x + inset, sr.y + inset, sw, sh, s_rad, 1.0, 0x2200_0000);
        return;
    }

    if input_kind == 3 {
        let cr = if any_radius(radii) { radii } else { [4.0; 4] };
        let bw = &b.style.border_width;
        let has_border = bw.top > 0.0 || bw.right > 0.0 || bw.bottom > 0.0 || bw.left > 0.0;
        if focused && has_border {
            rec.stroke_rounded_rect(sr.x, sr.y, sr.w, sr.h, cr, 2.0, 0xff0b_57d0);
        }
        rec.push_clip_rect(
            (r_left + 1) as f32,
            (r_top + 1) as f32,
            (r_w - 2).max(0) as f32,
            (r_h - 2).max(0) as f32,
        );
        let btn_label = "Choose File";
        let font_size = (b.style.font_size * 0.92).clamp(10.0, 18.0);
        let btn_spec = build_font_spec(
            &fonts.webfonts,
            &b.style.font_family,
            font_size,
            500,
            false,
            false,
            false,
            false,
            btn_label,
        );
        let (btw, _) = measure_text_wh(fonts, btn_label, &btn_spec);
        let pad_v = 3;
        let btn_w = (btw + 16).min((r_w - 10).max(40));
        let btn_l = r_left + 3;
        let btn_t = r_top + pad_v;
        let btn_r = (btn_l + btn_w).min(r_right - 3);
        let btn_b = (r_bottom - pad_v).max(btn_t + 4);
        let pill_rad = ((btn_b - btn_t) / 2).clamp(3, 12) as f32;
        rec.fill_rounded_rect(
            btn_l as f32,
            btn_t as f32,
            (btn_r - btn_l) as f32,
            (btn_b - btn_t) as f32,
            [pill_rad; 4],
            0xffef_f1f5,
        );
        rec.stroke_rounded_rect(
            btn_l as f32,
            btn_t as f32,
            (btn_r - btn_l) as f32,
            (btn_b - btn_t) as f32,
            [pill_rad; 4],
            1.0,
            0xffb8_bec8,
        );
        rec.draw_text(
            btn_label,
            btn_l as f32,
            btn_t as f32,
            (btn_r - btn_l).max(0) as f32,
            (btn_b - btn_t).max(0) as f32,
            Color { r: 30, g: 34, b: 42, a: 255 }.argb(),
            btn_spec,
            TextAlign::Center,
            false,
            false,
            true,
        );

        let fname = value
            .strip_prefix("Choose File · ")
            .filter(|s| !s.is_empty());
        let (name_text, name_col) = match fname {
            Some(f) => (f, b.style.color.argb()),
            None => ("No file chosen", Color { r: 120, g: 124, b: 134, a: 255 }.argb()),
        };
        let name_l = btn_r + 8;
        let name_r = (r_right - 6).max(name_l);
        if name_r > name_l {
            let name_spec = build_font_spec(
                &fonts.webfonts,
                &b.style.font_family,
                font_size,
                400,
                false,
                false,
                false,
                false,
                name_text,
            );
            rec.draw_text(
                name_text,
                name_l as f32,
                (r_top + 2) as f32,
                (name_r - name_l) as f32,
                (r_h - 4).max(0) as f32,
                name_col,
                name_spec,
                TextAlign::Left,
                false,
                true,
                true,
            );
        }
        rec.pop_clip_rect();
        return;
    }

    // Background, border, and per-corner border-radius are already painted by paint_box_contents
    // from the element's computed CSS (with UA defaults in css.rs). Only add a focus ring when focused.
    let bw = &b.style.border_width;
    let has_border = bw.top > 0.0 || bw.right > 0.0 || bw.bottom > 0.0 || bw.left > 0.0;
    if focused && has_border {
        rec.stroke_rounded_rect(sr.x, sr.y, sr.w, sr.h, radii, 2.0, 0xff0b_57d0);
    }

    let masked = if password && !value.is_empty() {
        Some("•".repeat(value.chars().count()))
    } else {
        None
    };
    let disp = masked.as_deref().unwrap_or(value);
    let active_caret = if focused {
        env.caret.filter(|ic| ic.node == b.node)
    } else {
        None
    };
    let ime_pre = active_caret
        .and(env.ime_preedit)
        .filter(|s| !s.is_empty());
    let showing_placeholder = value.is_empty() && ime_pre.is_none();
    let base_ph_col = b
        .style
        .placeholder_color
        .unwrap_or(Color { r: 130, g: 130, b: 140, a: 255 });
    let ph_alpha = ((base_ph_col.a as f32) * b.style.placeholder_opacity.clamp(0.0, 1.0))
        .round()
        .clamp(0.0, 255.0) as u8;
    let ph_col = Color { a: ph_alpha, ..base_ph_col };
    let skip_placeholder_text = showing_placeholder
        && (b.style.placeholder_visibility != Visibility::Visible || ph_col.a == 0);
    let fg = if showing_placeholder {
        ph_col.argb()
    } else {
        b.style.color.argb()
    };
    let font_sample = if let Some(pre) = ime_pre {
        if disp.is_empty() { pre } else { disp }
    } else if value.is_empty() {
        placeholder
    } else {
        disp
    };
    let spec = build_font_spec(
        &fonts.webfonts,
        &b.style.font_family,
        b.style.font_size,
        b.style.font_weight,
        b.style.font_italic,
        b.style.font_mono,
        false,
        false,
        font_sample,
    );
    let has_padding = b.style.padding.left > 0.0
        || b.style.padding.right > 0.0
        || b.style.padding.top > 0.0
        || b.style.padding.bottom > 0.0;
    let (inner_l, inner_t, inner_r, inner_b) = if has_padding {
        let mut pl = b.style.padding.left.round().max(0.0) as i32;
        let mut pr = b.style.padding.right.round().max(0.0) as i32;
        let mut pt = b.style.padding.top.round().max(0.0) as i32;
        let mut pb = b.style.padding.bottom.round().max(0.0) as i32;
        if pl + pr >= r_w && r_w > 4 {
            pl = pl.min(2);
            pr = pr.min(2);
        }
        if pt + pb >= r_h && r_h > 4 {
            pt = pt.min(2);
            pb = pb.min(2);
        }
        (r_left + pl, r_top + pt, r_right - pr, r_bottom - pb)
    } else if multiline {
        (r_left + 8, r_top + 6, r_right - 8, r_bottom - 6)
    } else {
        (r_left + 8, r_top + 2, r_right - 8, r_bottom - 2)
    };
    let inner_w = inner_r - inner_l;
    let inner_h = inner_b - inner_t;
    if inner_w <= 0 || inner_h <= 0 {
        return;
    }
    let line_h = input_line_h(fonts, &spec, b.style.font_size);
    rec.push_clip_rect(inner_l as f32, inner_t as f32, inner_w as f32, inner_h as f32);
    let mut caret_pos: Option<(i32, i32, i32)> = None;

    if multiline {
        let (composed_buf, pre_range, eff_cpos, sel) = if let Some(ic) = active_caret {
            let total_chars = disp.chars().count();
            let cpos = ic.caret.min(total_chars);
            if let Some(pre) = ime_pre {
                let split_byte = disp.char_indices().nth(cpos).map_or(disp.len(), |(i, _)| i);
                let mut buf = String::with_capacity(disp.len() + pre.len());
                buf.push_str(&disp[..split_byte]);
                buf.push_str(pre);
                buf.push_str(&disp[split_byte..]);
                let pre_chars = pre.chars().count();
                (Some(buf), Some((cpos, cpos + pre_chars)), cpos + pre_chars, None)
            } else {
                let s = ic.sel_anchor.and_then(|a| {
                    let a = a.min(total_chars);
                    (a != cpos).then_some((a.min(cpos), a.max(cpos)))
                });
                (None, None, cpos, s)
            }
        } else {
            (None, None, 0, None)
        };

        let render_text = if showing_placeholder {
            placeholder
        } else {
            composed_buf.as_deref().unwrap_or(disp)
        };
        let render_spec = if ime_pre.is_some() {
            build_font_spec(
                &fonts.webfonts,
                &b.style.font_family,
                b.style.font_size,
                b.style.font_weight,
                b.style.font_italic,
                b.style.font_mono,
                false,
                false,
                render_text,
            )
        } else {
            spec
        };
        let vis_lines = wrap_textarea_lines(fonts, render_text, &render_spec, inner_w);

        let caret_line_idx = if active_caret.is_some() {
            if showing_placeholder {
                Some(0usize)
            } else {
                Some(find_caret_visual_line(&vis_lines, eff_cpos))
            }
        } else {
            None
        };

        let scroll_y = caret_line_idx
            .map(|li| textarea_scroll_y(li, line_h, inner_h))
            .unwrap_or(0);

        for (li, vl) in vis_lines.iter().enumerate() {
            let ly = inner_t + li as i32 * line_h - scroll_y;
            let lb = ly + line_h;
            if lb <= inner_t || ly >= inner_b {
                continue;
            }
            let vis_len = vl.text.chars().count();
            let clip_top = ly.max(inner_t);
            let clip_bot = lb.min(inner_b);
            if !showing_placeholder {
                if let Some((lo, hi)) = sel {
                    if lo <= vl.hard_break_end && hi >= vl.char_start {
                        let s_lo = lo.saturating_sub(vl.char_start).min(vis_len);
                        let s_hi = hi.saturating_sub(vl.char_start).min(vis_len);
                        let sx1 = (inner_l + measure_text_wh(fonts, char_prefix(&vl.text, s_lo), &render_spec).0)
                            .clamp(inner_l, inner_r);
                        let mut sx2 = (inner_l + measure_text_wh(fonts, char_prefix(&vl.text, s_hi), &render_spec).0)
                            .clamp(inner_l, inner_r);
                        if !vl.is_soft_wrap && hi > vl.hard_break_end && sx2 == sx1 {
                            sx2 = (sx1 + 6).min(inner_r);
                        }
                        if sx2 > sx1 {
                            rec.fill_rect(
                                sx1 as f32,
                                clip_top as f32,
                                (sx2 - sx1) as f32,
                                (clip_bot - clip_top) as f32,
                                0x4d33_99ff,
                            );
                        }
                    }
                }
            }
            if !vl.text.is_empty() && !skip_placeholder_text {
                rec.draw_text(
                    vl.text.as_str(),
                    inner_l as f32,
                    ly as f32,
                    0.0,
                    line_h as f32,
                    fg,
                    render_spec.clone(),
                    TextAlign::Left,
                    false,
                    false,
                    false,
                );
            }
            if let Some((p_lo, p_hi)) = pre_range {
                let u_lo = p_lo.saturating_sub(vl.char_start).min(vis_len);
                let u_hi = p_hi.saturating_sub(vl.char_start).min(vis_len);
                if u_hi > u_lo {
                    let ux1 = inner_l + measure_text_wh(fonts, char_prefix(&vl.text, u_lo), &render_spec).0;
                    let ux2 = inner_l + measure_text_wh(fonts, char_prefix(&vl.text, u_hi), &render_spec).0;
                    let ul_y = (lb - 2).clamp(inner_t, inner_b - 1);
                    if ux2 > ux1 {
                        rec.fill_rect(ux1 as f32, ul_y as f32, (ux2 - ux1) as f32, 1.0, 0xff0b_57d0);
                    }
                }
            }
            if caret_line_idx == Some(li) {
                let col = if showing_placeholder {
                    0
                } else {
                    eff_cpos.saturating_sub(vl.char_start).min(vis_len)
                };
                let cx = (inner_l + measure_text_wh(fonts, char_prefix(&vl.text, col), &render_spec).0)
                    .clamp(inner_l, (inner_r - 2).max(inner_l));
                caret_pos = Some((cx, clip_top, clip_bot));
            }
        }
    } else {
        let ch_h = line_h.min(inner_h.max(4));
        let cy_top = inner_t + ((inner_h - ch_h) / 2).max(0);
        let cy_bot = (cy_top + ch_h).min(inner_b);

        if let Some(ic) = active_caret {
            let total_chars = disp.chars().count();
            let cpos = ic.caret.min(total_chars);
            if let Some(pre) = ime_pre {
                let split_byte = disp.char_indices().nth(cpos).map_or(disp.len(), |(i, _)| i);
                let before = &disp[..split_byte];
                let after = &disp[split_byte..];
                let pre_spec = build_font_spec(
                    &fonts.webfonts,
                    &b.style.font_family,
                    b.style.font_size,
                    b.style.font_weight,
                    b.style.font_italic,
                    b.style.font_mono,
                    false,
                    false,
                    pre,
                );
                let before_w = measure_text_wh(fonts, before, &spec).0;
                let pre_w = measure_text_wh(fonts, pre, &pre_spec).0;
                let caret_x = before_w + pre_w;
                let scroll_off = single_line_scroll_off(caret_x, inner_w);
                let base_x = inner_l - scroll_off;
                if !before.is_empty() {
                    rec.draw_text(
                        before,
                        base_x as f32,
                        inner_t as f32,
                        0.0,
                        inner_h as f32,
                        Color::BLACK.argb(),
                        spec.clone(),
                        TextAlign::Left,
                        false,
                        false,
                        true,
                    );
                }
                let pre_x = base_x + before_w;
                rec.draw_text(
                    pre,
                    pre_x as f32,
                    inner_t as f32,
                    0.0,
                    inner_h as f32,
                    Color::BLACK.argb(),
                    pre_spec,
                    TextAlign::Left,
                    false,
                    false,
                    true,
                );
                if pre_w > 0 {
                    let ul_y = (cy_bot - 1).clamp(inner_t, inner_b - 1);
                    rec.fill_rect(pre_x as f32, ul_y as f32, pre_w as f32, 1.0, 0xff0b_57d0);
                }
                if !after.is_empty() {
                    rec.draw_text(
                        after,
                        (pre_x + pre_w) as f32,
                        inner_t as f32,
                        0.0,
                        inner_h as f32,
                        Color::BLACK.argb(),
                        spec,
                        TextAlign::Left,
                        false,
                        false,
                        true,
                    );
                }
                let cx = (inner_l + caret_x - scroll_off)
                    .clamp(inner_l, (inner_r - 2).max(inner_l));
                caret_pos = Some((cx, cy_top, cy_bot));
            } else {
                let caret_x = measure_text_wh(fonts, char_prefix(disp, cpos), &spec).0;
                let scroll_off = single_line_scroll_off(caret_x, inner_w);
                if let Some(anchor) = ic.sel_anchor {
                    let a = anchor.min(total_chars);
                    if a != cpos {
                        let (lo, hi) = (a.min(cpos), a.max(cpos));
                        let x1 = (inner_l + measure_text_wh(fonts, char_prefix(disp, lo), &spec).0 - scroll_off)
                            .clamp(inner_l, inner_r);
                        let x2 = (inner_l + measure_text_wh(fonts, char_prefix(disp, hi), &spec).0 - scroll_off)
                            .clamp(inner_l, inner_r);
                        if x2 > x1 {
                            rec.fill_rect(
                                x1 as f32,
                                cy_top as f32,
                                (x2 - x1) as f32,
                                (cy_bot - cy_top) as f32,
                                0x4d33_99ff,
                            );
                        }
                    }
                }
                let shown = if value.is_empty() { placeholder } else { disp };
                if !shown.is_empty() && !skip_placeholder_text {
                    rec.draw_text(
                        shown,
                        (inner_l - scroll_off) as f32,
                        inner_t as f32,
                        0.0,
                        inner_h as f32,
                        fg,
                        spec,
                        TextAlign::Left,
                        false,
                        false,
                        true,
                    );
                }
                let cx = (inner_l + caret_x - scroll_off)
                    .clamp(inner_l, (inner_r - 2).max(inner_l));
                caret_pos = Some((cx, cy_top, cy_bot));
            }
        } else {
            let shown = if value.is_empty() { placeholder } else { disp };
            if !shown.is_empty() && !skip_placeholder_text {
                rec.draw_text(
                    shown,
                    inner_l as f32,
                    inner_t as f32,
                    0.0,
                    inner_h as f32,
                    fg,
                    spec,
                    TextAlign::Left,
                    false,
                    false,
                    true,
                );
            }
        }
    }
    if let Some((cx, ct, cb)) = caret_pos {
        draw_caret_bar(rec, cx, ct, cb);
    }
    rec.pop_clip_rect();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::display_list::DisplayCmd;

    #[test]
    fn pass4_wave1b_input_caret_wrap_scroll_and_radius_pct() {
        use crate::web::css::{ComputedStyle, CssCornerRadius};
        let mut st = ComputedStyle::default();
        st.border_radii = [CssCornerRadius::Pct(50.0); 4];
        assert!((st.resolve_border_radii(80.0, 40.0)[0] - 20.0).abs() < 0.01);
        st.border_radii = [CssCornerRadius::Px(12.0); 4];
        assert!((st.resolve_border_radii(80.0, 40.0)[0] - 12.0).abs() < 0.01);

        let long = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let end_idx = long.chars().count();
        let (cx_end, cy_end) = compute_input_caret_xy(long, 14.0, false, false, false, &[], 120.0, 28.0, false, end_idx);
        assert!(cx_end >= 8.0 && cx_end <= 112.0 && cy_end > 4.0 && cy_end <= 26.0);
        let clicked_end = measure_input_caret_for_click(long, 14.0, false, false, false, &[], 120.0, 28.0, false, end_idx, cx_end, 14.0);
        assert!((clicked_end as isize - end_idx as isize).abs() <= 1, "clicked={clicked_end}, end={end_idx}");

        let para = "alpha beta gamma delta epsilon zeta eta theta iota kappa";
        let (s0, e0) = textarea_visual_line_bounds(para, 14.0, false, false, false, &[], 120.0, 0);
        assert_eq!(s0, 0);
        assert!(e0 > 0 && e0 < para.chars().count());
        let moved_down = textarea_visual_move_vert(para, 14.0, false, false, false, &[], 120.0, 2, 1);
        assert!(moved_down > e0, "moved_down={moved_down}, e0={e0}");
        let moved_back = textarea_visual_move_vert(para, 14.0, false, false, false, &[], 120.0, moved_down, -1);
        assert!(moved_back <= e0, "moved_back={moved_back}, e0={e0}");

        let (tx, ty) = compute_input_caret_xy(para, 14.0, false, false, false, &[], 120.0, 60.0, true, moved_down);
        let clicked_ta = measure_input_caret_for_click(para, 14.0, false, false, false, &[], 120.0, 60.0, true, moved_down, tx, ty - 4.0);
        assert!((clicked_ta as isize - moved_down as isize).abs() <= 1, "clicked_ta={clicked_ta}, moved_down={moved_down}");

        let doc = crate::web::html::parse_html(
            r##"<html><body>
                <svg style="display:none">
                    <symbol id="star" viewBox="0 0 24 24"><path fill="currentColor" d="M0 0h24v24H0z"/></symbol>
                </svg>
                <div style="color:#f8fafc; fill:currentColor;">
                    <svg id="u" viewBox="0 0 24 24"><use href="#star"/></svg>
                </div>
            </body></html>"##,
        );
        let styles = crate::web::css::compute_styles(&doc, &[], true, 800.0, 600.0, None, None);
        let xml = doc.serialize_svg_xml_styled(doc.get_element_by_id("u").unwrap(), &styles);
        let (_, _, px) = crate::web::os_d2d::rasterize_svg(&xml, 16, 16).expect("d2d rasterize cross-svg use");
        assert!(px.iter().any(|&p| p != 0), "expected rendered sprite pixels, xml={xml}");
    }

    #[test]
    fn pass11_normalize_gradient_stops_ignores_nan_and_out_of_range() {
        let stops = vec![
            GradientStop { color: Color { r: 255, g: 0, b: 0, a: 255 }, pos: Some(f32::NAN) },
            GradientStop { color: Color { r: 0, g: 255, b: 0, a: 255 }, pos: Some(f32::INFINITY) },
            GradientStop { color: Color { r: 0, g: 0, b: 255, a: 255 }, pos: Some(f32::NEG_INFINITY) },
        ];
        let norm = normalize_gradient_stops(&stops);
        assert_eq!(norm.len(), 3);
        assert!(norm.iter().all(|(p, _, _)| p.is_finite() && (0.0..=1.0).contains(p)));
        assert!(norm.windows(2).all(|w| w[0].0 <= w[1].0));
        assert!((norm[0].0 - 0.0).abs() < 1e-6);
        assert!((norm[1].0 - 0.5).abs() < 1e-6);
        assert!((norm[2].0 - 1.0).abs() < 1e-6);

        let mixed = vec![
            GradientStop { color: Color::WHITE, pos: Some(0.8) },
            GradientStop { color: Color::BLACK, pos: Some(f32::NAN) },
            GradientStop { color: Color::WHITE, pos: Some(-0.5) },
            GradientStop { color: Color::BLACK, pos: Some(2.5) },
        ];
        let norm_mixed = normalize_gradient_stops(&mixed);
        assert_eq!(norm_mixed.len(), 4);
        assert!(norm_mixed.iter().all(|(p, _, _)| p.is_finite() && (0.0..=1.0).contains(p)));
        assert!(norm_mixed.windows(2).all(|w| w[0].0 <= w[1].0));
        assert!((norm_mixed[0].0 - 0.8).abs() < 1e-6);
        assert!((norm_mixed[1].0 - 0.8).abs() < 1e-6);
        assert!((norm_mixed[2].0 - 0.8).abs() < 1e-6);
        assert!((norm_mixed[3].0 - 1.0).abs() < 1e-6);

        let single_nan = vec![GradientStop { color: Color::WHITE, pos: Some(f32::NAN) }];
        let norm_single = normalize_gradient_stops(&single_nan);
        assert_eq!(norm_single.len(), 2);
        assert_eq!(norm_single[0].0, 0.0);
        assert_eq!(norm_single[1].0, 1.0);
    }

    #[test]
    fn wave3a_bounded_raster_cache_fifo_eviction() {
        assert_eq!(MAX_RASTER_CACHE, 256);
        let mut cache: BoundedRasterCache<u32> = BoundedRasterCache::new(MAX_RASTER_CACHE, MAX_RASTER_CACHE_BYTES);
        for i in 0..MAX_RASTER_CACHE as u64 {
            cache.insert((i, 16, 16), i as u32);
        }
        assert_eq!(cache.len(), MAX_RASTER_CACHE);
        cache.insert((999, 16, 16), 999);
        assert_eq!(cache.len(), MAX_RASTER_CACHE);
        assert!(cache.get(&(0, 16, 16)).is_none());
        assert_eq!(cache.get(&(1, 16, 16)), Some(&1));
        assert_eq!(cache.get(&(999, 16, 16)), Some(&999));
        cache.insert((999, 16, 16), 1000);
        assert_eq!(cache.len(), MAX_RASTER_CACHE);
        assert_eq!(cache.get(&(999, 16, 16)), Some(&1000));
        cache.clear();
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.total_bytes(), 0);
    }

    #[test]
    fn bounded_raster_cache_byte_budget_eviction() {
        let mut grad: BoundedRasterCache<Vec<u32>> = BoundedRasterCache::new(MAX_RASTER_CACHE, 1024);
        grad.insert((1, 10, 10), vec![0u32; 100]);
        grad.insert((2, 10, 10), vec![0u32; 100]);
        assert_eq!(grad.len(), 2);
        assert_eq!(grad.total_bytes(), 800);

        grad.insert((3, 10, 10), vec![0u32; 100]);
        assert!(grad.len() < MAX_RASTER_CACHE);
        assert_eq!(grad.len(), 2);
        assert_eq!(grad.total_bytes(), 800);
        assert!(grad.get(&(1, 10, 10)).is_none());
        assert!(grad.get(&(2, 10, 10)).is_some());
        assert!(grad.get(&(3, 10, 10)).is_some());

        grad.insert((4, 30, 10), vec![0u32; 300]);
        assert!(grad.get(&(4, 30, 10)).is_none());
        assert_eq!(grad.len(), 2);
        assert_eq!(grad.total_bytes(), 800);

        grad.clear();
        assert_eq!(grad.len(), 0);
        assert_eq!(grad.total_bytes(), 0);

        let mut svg: BoundedRasterCache<(u32, u32, Vec<u32>)> =
            BoundedRasterCache::new(MAX_RASTER_CACHE, 8192);
        svg.insert((10, 32, 32), (32, 32, vec![0u32; 1024]));
        svg.insert((11, 32, 32), (32, 32, vec![0u32; 1024]));
        assert_eq!(svg.len(), 2);
        assert_eq!(svg.total_bytes(), 8192);
        svg.insert((12, 32, 32), (32, 32, vec![0u32; 1024]));
        assert_eq!(svg.len(), 2);
        assert_eq!(svg.total_bytes(), 8192);
        assert!(svg.get(&(10, 32, 32)).is_none());
        assert!(svg.get(&(11, 32, 32)).is_some());
        assert!(svg.get(&(12, 32, 32)).is_some());
    }

    #[test]
    fn record_page_v2_emits_gpu_display_list_and_renders_offscreen() {
        let html = r##"<!doctype html>
        <html>
        <body style="margin:0;padding:8px;background:#f8fafc;">
            <div style="width:200px;height:28px;background:#2563eb;border-radius:6px;box-shadow:4px 4px 8px rgba(0, 0, 0, 0.45);"></div>
            <div style="width:200px;height:28px;margin-top:8px;background:linear-gradient(90deg, #ef4444 0%, #3b82f6 100%);border-radius:4px;"></div>
            <svg width="32" height="32" viewBox="0 0 32 32"><rect width="32" height="32" fill="#22c55e"/></svg>
            <p style="color:#0f172a;font-size:16px;">Xin chào Việt Nam</p>
            <div style="width:120px;height:24px;background:#9333ea;opacity:0.5;"></div>
            <iframe id="subframe" width="120" height="48" style="border:0;padding:0;"></iframe>
        </body>
        </html>"##;

        let doc = crate::web::html::parse_html(html);
        let vw = 320i32;
        let vh = 280i32;
        let styles =
            crate::web::css::compute_styles(&doc, &[], false, vw as f32, vh as f32, None, None);
        let mut fonts = FontCache::default();
        let img_sizes = HashMap::new();
        let (root, total_h) = {
            let metrics = fonts.metrics();
            crate::web::layout::build_layout(
                &doc,
                &styles,
                vw as f32,
                vh as f32,
                1.0,
                None,
                &metrics,
                &img_sizes,
            )
        };

        let iframe_node = doc.get_element_by_id("subframe").expect("iframe node");
        let mut sub_rec = DisplayRecorder::new(60, 24, argb_from_rgb(0x00_2244));
        sub_rec.fill_rect(4.0, 4.0, 52.0, 16.0, 0xFFFF_AA00);
        let sub_dl = Arc::new(sub_rec.finish());

        let mut iframes = HashMap::new();
        iframes.insert(iframe_node, (sub_dl, 60, 24));

        let images = HashMap::new();
        let overlay = PaintOverlay {
            selection_2d: None,
            find_matches: &[],
            find_cur: 0,
            caret: None,
            ime_preedit: None,
            iframes: &iframes,
        };

        let dl = record_page_v2(
            &root,
            &images,
            vw,
            vh,
            0.0,
            0.0,
            vw as f32,
            total_h,
            &overlay,
            None,
            None,
            0x00ff_ffff,
            &mut fonts,
            None,
            None,
        );

        assert_eq!(dl.width, vw);
        assert_eq!(dl.height, vh);
        assert_eq!(dl.clear_color, argb_from_rgb(0x00f8_fafc));

        let has_solid = dl.cmds.iter().any(|cmd| {
            matches!(
                cmd,
                DisplayCmd::FillRect { color: 0xFF25_63EB, .. }
                    | DisplayCmd::FillRoundedRect { color: 0xFF25_63EB, .. }
            )
        });
        let has_grad = dl.cmds.iter().any(|cmd| {
            matches!(cmd, DisplayCmd::LinearGradient { stops, .. } if stops.len() >= 2)
        });
        let has_shadow = dl
            .cmds
            .iter()
            .any(|cmd| matches!(cmd, DisplayCmd::BoxShadow { inset: false, .. }));
        let has_svg = dl
            .cmds
            .iter()
            .any(|cmd| matches!(cmd, DisplayCmd::DrawSvg { xml, .. } if xml.contains("<svg")));
        let all_text: String = dl
            .cmds
            .iter()
            .filter_map(|cmd| match cmd {
                DisplayCmd::DrawText { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        let push_opacity_count = dl
            .cmds
            .iter()
            .filter(|cmd| {
                matches!(cmd, DisplayCmd::PushOpacity { alpha, .. } if (*alpha - 0.5).abs() < 0.02)
            })
            .count();
        let pop_opacity_count = dl
            .cmds
            .iter()
            .filter(|cmd| matches!(cmd, DisplayCmd::PopOpacity))
            .count();
        let has_sublist = dl.cmds.iter().any(|cmd| {
            matches!(
                cmd,
                DisplayCmd::SubList { scale_x, scale_y, list, .. }
                    if (*scale_x - 2.0).abs() < 0.05
                        && (*scale_y - 2.0).abs() < 0.05
                        && !list.is_empty()
            )
        });

        assert!(has_solid, "expected solid bg FillRect/FillRoundedRect in DisplayList");
        assert!(has_grad, "expected LinearGradient in DisplayList");
        assert!(has_shadow, "expected BoxShadow in DisplayList");
        assert!(has_svg, "expected DrawSvg in DisplayList");
        assert!(
            all_text.contains("Xin") && all_text.contains("Việt") && all_text.contains("Nam"),
            "expected Vietnamese text in DrawText cmds, got: {all_text:?}"
        );
        assert!(push_opacity_count >= 1, "expected PushOpacity(0.5) in DisplayList");
        assert_eq!(push_opacity_count, pop_opacity_count, "PushOpacity/PopOpacity must be balanced");
        assert!(has_sublist, "expected iframe SubList with 2x scale in DisplayList");

        let (rw, rh, pixels) = crate::web::gpu::render_display_list_to_pbgra(
            &dl,
            Some(fonts.webfonts.sfnt_blobs()),
        )
        .expect("render_display_list_to_pbgra");
        assert_eq!((rw, rh), (vw as u32, vh as u32));
        assert_eq!(pixels.len(), (vw as usize) * (vh as usize) * 4);

        let non_clear = pixels
            .chunks_exact(4)
            .filter(|&p| p != [0xfc, 0xfa, 0xf8, 0xff])
            .count();
        assert!(non_clear > 1000, "expected substantial painted pixels, got {non_clear}");
    }

    #[test]
    fn phase6c_mask_image_suppresses_unmasked_solid_background() {
        let html = r##"<!doctype html>
        <html>
        <body style="margin:0;padding:0;background:#ffffff;">
            <div style="width:24px;height:24px;background-color:#123456;mask-image:url(/static/ssr/icon.svg);"></div>
            <div style="width:24px;height:24px;background-color:#654321;"></div>
        </body>
        </html>"##;
        let doc = crate::web::html::parse_html(html);
        let vw = 100i32;
        let vh = 100i32;
        let styles = crate::web::css::compute_styles(&doc, &[], false, vw as f32, vh as f32, None, None);
        let mut fonts = FontCache::default();
        let img_sizes = HashMap::new();
        let (root, total_h) = {
            let metrics = fonts.metrics();
            crate::web::layout::build_layout(&doc, &styles, vw as f32, vh as f32, 1.0, None, &metrics, &img_sizes)
        };
        let iframes = HashMap::new();
        let images = HashMap::new();
        let overlay = PaintOverlay {
            selection_2d: None,
            find_matches: &[],
            find_cur: 0,
            caret: None,
            ime_preedit: None,
            iframes: &iframes,
        };
        let dl = record_page_v2(
            &root,
            &images,
            vw,
            vh,
            0.0,
            0.0,
            vw as f32,
            total_h,
            &overlay,
            None,
            None,
            0x00ff_ffff,
            &mut fonts,
            None,
            None,
        );
        let painted_masked = dl.cmds.iter().any(|cmd| {
            matches!(
                cmd,
                DisplayCmd::FillRect { color: 0xFF12_3456, .. }
                    | DisplayCmd::FillRoundedRect { color: 0xFF12_3456, .. }
            )
        });
        let painted_plain = dl.cmds.iter().any(|cmd| {
            matches!(
                cmd,
                DisplayCmd::FillRect { color: 0xFF65_4321, .. }
                    | DisplayCmd::FillRoundedRect { color: 0xFF65_4321, .. }
            )
        });
        assert!(!painted_masked, "masked box must not emit solid unmasked background fill");
        assert!(painted_plain, "unmasked box must still emit solid background fill");
    }

    #[test]
    fn phase7b_placeholder_opacity_zero_skips_placeholder_paint() {
        let html = r##"<!doctype html>
        <html>
        <body style="margin:0;padding:0;background:#ffffff;">
            <input id="q" type="text" placeholder="Search...">
        </body>
        </html>"##;
        let css_src = r##"
            #q { width: 200px; height: 32px; padding: 4px 20px 4px 16px; }
            #q::placeholder { color: #112233; opacity: 1; }
            #q:focus::placeholder { opacity: 0; }
        "##;
        let doc = crate::web::html::parse_html(html);
        let sheet = crate::web::css::parse_css(css_src);
        let q_id = doc.get_element_by_id("q").unwrap();
        let vw = 300i32;
        let vh = 100i32;
        let mut fonts = FontCache::default();
        let img_sizes = HashMap::new();
        let iframes = HashMap::new();
        let images = HashMap::new();

        let styles_unfocused =
            crate::web::css::compute_styles(&doc, &[sheet.clone()], false, vw as f32, vh as f32, None, None);
        let (root_unfocused, total_h_unfocused) = {
            let metrics = fonts.metrics();
            crate::web::layout::build_layout(
                &doc,
                &styles_unfocused,
                vw as f32,
                vh as f32,
                1.0,
                None,
                &metrics,
                &img_sizes,
            )
        };
        let overlay_unfocused = PaintOverlay {
            selection_2d: None,
            find_matches: &[],
            find_cur: 0,
            caret: None,
            ime_preedit: None,
            iframes: &iframes,
        };
        let dl_unfocused = record_page_v2(
            &root_unfocused,
            &images,
            vw,
            vh,
            0.0,
            0.0,
            vw as f32,
            total_h_unfocused,
            &overlay_unfocused,
            None,
            None,
            0x00ff_ffff,
            &mut fonts,
            None,
            None,
        );
        let ph_cmd = dl_unfocused.cmds.iter().find_map(|cmd| match cmd {
            DisplayCmd::DrawText { text, x, color, .. } if text == "Search..." => Some((*x, *color)),
            _ => None,
        });
        let (ph_x, ph_color) = ph_cmd.expect("unfocused input must draw placeholder text");
        assert_eq!(ph_color, 0xFF11_2233, "placeholder color must use ::placeholder rule");
        assert!((ph_x - 16.0).abs() <= 1.0, "placeholder x must respect padding-left 16px, got {ph_x}");

        let styles_focused =
            crate::web::css::compute_styles(&doc, &[sheet], false, vw as f32, vh as f32, None, Some(q_id));
        let (root_focused, total_h_focused) = {
            let metrics = fonts.metrics();
            crate::web::layout::build_layout(
                &doc,
                &styles_focused,
                vw as f32,
                vh as f32,
                1.0,
                Some(q_id),
                &metrics,
                &img_sizes,
            )
        };
        let overlay_focused = PaintOverlay {
            selection_2d: None,
            find_matches: &[],
            find_cur: 0,
            caret: Some(InputCaret { node: q_id, caret: 0, sel_anchor: None }),
            ime_preedit: None,
            iframes: &iframes,
        };
        let dl_focused = record_page_v2(
            &root_focused,
            &images,
            vw,
            vh,
            0.0,
            0.0,
            vw as f32,
            total_h_focused,
            &overlay_focused,
            None,
            None,
            0x00ff_ffff,
            &mut fonts,
            None,
            None,
        );
        let drew_ph_when_focused = dl_focused.cmds.iter().any(|cmd| {
            matches!(cmd, DisplayCmd::DrawText { text, .. } if text == "Search...")
        });
        assert!(
            !drew_ph_when_focused,
            "focus::placeholder with opacity: 0 must suppress placeholder DrawText"
        );
        let drew_caret = dl_focused.cmds.iter().any(|cmd| {
            matches!(cmd, DisplayCmd::FillRect { color: 0xff11_1111, w, .. } if (*w - 1.0).abs() < 0.01)
        });
        assert!(drew_caret, "focus caret must still be drawn when placeholder is hidden");
    }

    #[test]
    fn phase7d_root_body_overflow_scroll_with_abs_only_child_never_clips_to_zero() {
        let doc = crate::web::html::parse_html(
            r#"<!doctype html><html><head><style>
                body { margin: 0; overflow-y: scroll; }
                #app { position: absolute; top: 0; left: 0; right: 0; min-height: 900px; }
                #hdr { position: fixed; top: 0; left: 0; right: 0; height: 56px; z-index: 100; }
            </style></head><body><div id="app"><div id="hdr">Header Visible</div></div></body></html>"#,
        );
        let sheets: Vec<crate::web::css::CssSheet> = doc
            .inline_styles()
            .into_iter()
            .map(|s| crate::web::css::parse_css(&s))
            .collect();
        let styles = crate::web::css::compute_styles(&doc, &sheets, false, 1280.0, 800.0, None, None);
        let mut fonts = FontCache::default();
        let img_sizes = HashMap::new();
        let (root, total_h) = {
            let metrics = fonts.metrics();
            crate::web::layout::build_layout(
                &doc,
                &styles,
                1280.0,
                800.0,
                1.0,
                None,
                &metrics,
                &img_sizes,
            )
        };
        assert!(
            total_h >= 900.0,
            "total_h must include absolute-positioned descendants when body normal-flow height is 0, got {total_h}"
        );
        let images = HashMap::new();
        let iframes = HashMap::new();
        let overlay = PaintOverlay {
            selection_2d: None,
            find_matches: &[],
            find_cur: 0,
            caret: None,
            ime_preedit: None,
            iframes: &iframes,
        };
        let dl = record_page_v2(
            &root,
            &images,
            1280,
            800,
            0.0,
            0.0,
            1280.0,
            total_h,
            &overlay,
            None,
            None,
            0x00ff_ffff,
            &mut fonts,
            None,
            None,
        );
        let has_zero_clip = dl.cmds.iter().any(|cmd| {
            matches!(cmd, DisplayCmd::PushClipRect { h, .. } | DisplayCmd::PushClipRoundRect { h, .. } if *h <= 0.5)
        });
        assert!(!has_zero_clip, "root body overflow-y:scroll must never emit a 0-height PushClipRect");
        let drew_hdr = dl.cmds.iter().any(|cmd| {
            matches!(cmd, DisplayCmd::DrawText { text, .. } if text.contains("Header"))
        });
        assert!(drew_hdr, "fixed header inside abs-only body must be recorded unclipped");
    }

    #[test]
    fn phase8_mask_image_tints_alpha_by_background_color() {
        let html = r##"<!doctype html>
        <html>
        <body style="margin:0;padding:0;background:#ffffff;">
            <div style="width:24px;height:24px;background-color:#ff3300;mask-image:url(/static/ssr/chevron.svg);"></div>
        </body>
        </html>"##;
        let doc = crate::web::html::parse_html(html);
        let vw = 100i32;
        let vh = 100i32;
        let styles =
            crate::web::css::compute_styles(&doc, &[], false, vw as f32, vh as f32, None, None);
        let mut fonts = FontCache::default();
        let img_sizes = HashMap::new();
        let (root, total_h) = {
            let metrics = fonts.metrics();
            crate::web::layout::build_layout(
                &doc,
                &styles,
                vw as f32,
                vh as f32,
                1.0,
                None,
                &metrics,
                &img_sizes,
            )
        };

        let mask_pixels = vec![
            0x00, 0x00, 0x00, 0xFF,
            0x00, 0x00, 0x00, 0x80,
            0x00, 0x00, 0x00, 0x00,
            0xFF, 0xFF, 0xFF, 0xFF,
        ];
        let mask_img = Rc::new(Image::from_pbgra_owned(2, 2, mask_pixels).expect("mask image"));
        let orig_id = mask_img.id();
        let mut images = HashMap::new();
        images.insert("/static/ssr/chevron.svg".to_string(), mask_img);

        let iframes = HashMap::new();
        let overlay = PaintOverlay {
            selection_2d: None,
            find_matches: &[],
            find_cur: 0,
            caret: None,
            ime_preedit: None,
            iframes: &iframes,
        };
        let dl = record_page_v2(
            &root,
            &images,
            vw,
            vh,
            0.0,
            0.0,
            vw as f32,
            total_h,
            &overlay,
            None,
            None,
            0x00ff_ffff,
            &mut fonts,
            None,
            None,
        );

        let emitted_solid_bg = dl.cmds.iter().any(|cmd| {
            matches!(
                cmd,
                DisplayCmd::FillRect { color: 0xFFFF_3300, .. }
                    | DisplayCmd::FillRoundedRect { color: 0xFFFF_3300, .. }
            )
        });
        assert!(!emitted_solid_bg, "masked element must not emit unmasked solid background");

        let tinted = dl
            .cmds
            .iter()
            .find_map(|cmd| match cmd {
                DisplayCmd::DrawImage { image, .. } => Some(Arc::clone(image)),
                _ => None,
            })
            .expect("expected DrawImage command for alpha-tinted mask");

        assert_ne!(tinted.id, 0);
        assert_ne!(tinted.id, orig_id);
        assert_eq!((tinted.w, tinted.h), (2, 2));
        assert_eq!(
            tinted.pixels,
            vec![
                0x00, 0x33, 0xFF, 0xFF,
                0x00, 26, 128, 128,
                0x00, 0x00, 0x00, 0x00,
                0x00, 0x33, 0xFF, 0xFF,
            ]
        );

        let dl2 = record_page_v2(
            &root,
            &images,
            vw,
            vh,
            0.0,
            0.0,
            vw as f32,
            total_h,
            &overlay,
            None,
            None,
            0x00ff_ffff,
            &mut fonts,
            None,
            None,
        );
        let tinted2 = dl2
            .cmds
            .iter()
            .find_map(|cmd| match cmd {
                DisplayCmd::DrawImage { image, .. } => Some(Arc::clone(image)),
                _ => None,
            })
            .expect("expected cached DrawImage on second paint");
        assert!(Arc::ptr_eq(&tinted, &tinted2), "tinted mask bitmap should hit bounded cache");
    }

    #[test]
    fn phase10_video_hole_asymmetric_border_and_input_author_styles() {
        let html = r##"<!doctype html>
        <html><body style="margin:0;padding:0;background:#ffffff;">
            <video id="vid" style="display:block;width:200px;height:100px;border-radius:16px 0 0 16px;"></video>
            <div id="pill" style="width:120px;height:40px;border-radius:20px 0 0 20px;border-top:2px solid #ff0000;border-bottom:2px solid #ff0000;border-left:2px solid #ff0000;border-right:0;"></div>
            <input id="inp" type="text" value="Hello" style="width:160px;height:32px;background:transparent;border:none;color:#12ab34;">
        </body></html>"##;
        let doc = crate::web::html::parse_html(html);
        let vid = doc.get_element_by_id("vid").unwrap();
        let styles = crate::web::css::compute_styles(&doc, &[], false, 400.0, 300.0, None, None);
        let imgs = HashMap::new();
        let scrolls = HashMap::new();
        let mut fonts = FontCache::default();
        let (root, total_h) = {
            let metrics = fonts.metrics();
            crate::web::layout::build_layout_ng(
                &doc, &styles, 400.0, 300.0, 1.0, None, &metrics, &imgs, &scrolls, None, None, None,
            )
        };
        let mut active_videos = HashSet::new();
        active_videos.insert(vid);
        let iframes = HashMap::new();
        let overlay = PaintOverlay {
            selection_2d: None,
            find_matches: &[],
            find_cur: 0,
            caret: None,
            ime_preedit: None,
            iframes: &iframes,
        };
        let dl = record_page_v2_with_videos(
            &root, &HashMap::new(), 400, 300, 0.0, 0.0, 400.0, total_h,
            &overlay, None, None, 0xffffff, &mut fonts, None, None, Some(&active_videos),
        );

        let has_hole = dl.cmds.iter().any(|c| matches!(
            c,
            DisplayCmd::PunchVideoHole { w, h, radii, .. }
                if (*w - 200.0).abs() < 1.0 && (*h - 100.0).abs() < 1.0 && (radii[0] - 16.0).abs() < 0.5 && radii[1] == 0.0
        ));
        assert!(has_hole, "active video must emit PunchVideoHole with per-corner radii");

        let has_border_sides = dl.cmds.iter().any(|c| matches!(
            c,
            DisplayCmd::StrokeBorderSides { widths, radii, .. }
                if widths[1] == 0.0 && widths[3] > 0.0 && (radii[0] - 20.0).abs() < 0.5 && radii[1] == 0.0
        ));
        assert!(has_border_sides, "asymmetric rounded border with border-right:0 must emit StrokeBorderSides");

        let has_hardcoded_input_white = dl.cmds.iter().any(|c| matches!(
            c,
            DisplayCmd::FillRoundedRect { y, w, h, color: 0xffff_ffff, .. }
                if *y >= 139.0 && (*w - 160.0).abs() < 1.0 && (*h - 32.0).abs() < 1.0
        ));
        assert!(!has_hardcoded_input_white, "input with background:transparent must not be overwritten white");

        let has_author_input_text_col = dl.cmds.iter().any(|c| matches!(
            c,
            DisplayCmd::DrawText { text, color, .. }
                if text == "Hello" && *color == 0xff12_ab34
        ));
        assert!(has_author_input_text_col, "input text must use author computed color");
    }

    #[test]
    fn phase9_paint_filter_recording_opacity_folding_and_weight_metrics() {
        fn set_filters_for_node(b: &mut LayoutBox, target: NodeId, filters: Vec<FilterOp>) -> bool {
            if b.node == target {
                Rc::make_mut(&mut b.style).rare_mut().filters = filters;
                return true;
            }
            for ch in &mut b.children {
                if set_filters_for_node(ch, target, filters.clone()) {
                    return true;
                }
            }
            false
        }

        let html = r##"<!doctype html>
        <html>
        <body style="margin:0;padding:0;background:#ffffff;">
            <div id="op-only" style="width:60px;height:30px;background:#ef4444;"></div>
            <div id="filtered" style="width:80px;height:40px;background:#2563eb;"></div>
        </body>
        </html>"##;
        let doc = crate::web::html::parse_html(html);
        let op_node = doc.get_element_by_id("op-only").expect("op-only node");
        let filt_node = doc.get_element_by_id("filtered").expect("filtered node");
        let vw = 240i32;
        let vh = 160i32;
        let styles =
            crate::web::css::compute_styles(&doc, &[], false, vw as f32, vh as f32, None, None);
        let mut fonts = FontCache::default();
        let img_sizes = HashMap::new();
        let (mut root, total_h) = {
            let metrics = fonts.metrics();
            let (w400, _) = metrics.measure("MMMMMMMM", 18.0, 400, false, false, &[]);
            let (w700, _) = metrics.measure("MMMMMMMM", 18.0, 700, false, false, &[]);
            assert!(w400 > 0.0 && w700 >= w400, "w400={w400}, w700={w700}");
            crate::web::layout::build_layout(
                &doc,
                &styles,
                vw as f32,
                vh as f32,
                1.0,
                None,
                &metrics,
                &img_sizes,
            )
        };

        assert!(set_filters_for_node(
            &mut root,
            op_node,
            vec![FilterOp::Opacity(0.5)]
        ));
        assert!(set_filters_for_node(
            &mut root,
            filt_node,
            vec![
                FilterOp::Blur(4.0),
                FilterOp::DropShadow {
                    dx: 6.0,
                    dy: 8.0,
                    blur: 4.0,
                    color: Color::BLACK,
                },
            ],
        ));

        let iframes = HashMap::new();
        let images = HashMap::new();
        let overlay = PaintOverlay {
            selection_2d: None,
            find_matches: &[],
            find_cur: 0,
            caret: None,
            ime_preedit: None,
            iframes: &iframes,
        };
        let dl = record_page_v2(
            &root,
            &images,
            vw,
            vh,
            0.0,
            0.0,
            vw as f32,
            total_h,
            &overlay,
            None,
            None,
            0x00ff_ffff,
            &mut fonts,
            None,
            None,
        );

        let push_op = dl
            .cmds
            .iter()
            .filter(|c| matches!(c, DisplayCmd::PushOpacity { alpha, .. } if (*alpha - 0.5).abs() < 0.01))
            .count();
        let pop_op = dl
            .cmds
            .iter()
            .filter(|c| matches!(c, DisplayCmd::PopOpacity))
            .count();
        assert_eq!(push_op, 1, "standalone FilterOp::Opacity must fold into PushOpacity");
        assert_eq!(pop_op, 1);

        let mut push_filters = Vec::new();
        let mut pop_filters = 0usize;
        for cmd in &dl.cmds {
            match cmd {
                DisplayCmd::PushFilter { x, y, w, h, filters } => {
                    push_filters.push((*x, *y, *w, *h, filters.len()));
                }
                DisplayCmd::PopFilter => pop_filters += 1,
                _ => {}
            }
        }
        assert_eq!(push_filters.len(), 1, "only non-opacity filter box should emit PushFilter");
        assert_eq!(pop_filters, 1, "PushFilter/PopFilter must be balanced");
        let (fx, fy, fw, fh, n) = push_filters[0];
        assert_eq!(n, 2);
        // Blur(4.0) adds 12px on all sides; DropShadow(6, 8, 4) adds 0/0 left/top and 12/14 right/bottom.
        assert!(fx <= -11.5 && fy <= 18.5, "filter bounds should expand outward: ({fx},{fy})");
        assert!(fw >= 80.0 + 36.0 - 0.5 && fh >= 40.0 + 38.0 - 0.5, "expanded size=({fw},{fh})");

        let html2 = r##"<!doctype html>
        <html>
        <body style="margin:0;padding:0;background:#ffffff;">
            <div style="height:40px;"></div>
            <div id="flt-cb" style="position:relative;width:200px;height:80px;filter:blur(2px);">
                <div id="flt-fixed" style="position:fixed;top:10px;left:15px;width:30px;height:20px;background:#ef4444;"></div>
            </div>
            <div id="flt-nf" style="width:80px;height:40px;filter:blur(2px);">
                <div style="width:150px;height:60px;background:#10b981;"></div>
            </div>
            <div id="flt-tf" style="width:80px;height:40px;filter:blur(2px);">
                <div style="width:30px;height:20px;transform:translate(160px, 50px);background:#f59e0b;"></div>
            </div>
        </body>
        </html>"##;
        let doc2 = crate::web::html::parse_html(html2);
        let vw2 = 320i32;
        let vh2 = 320i32;
        let styles2 =
            crate::web::css::compute_styles(&doc2, &[], false, vw2 as f32, vh2 as f32, None, None);
        let (root2, total_h2) = {
            let metrics = fonts.metrics();
            crate::web::layout::build_layout(
                &doc2,
                &styles2,
                vw2 as f32,
                vh2 as f32,
                1.0,
                None,
                &metrics,
                &img_sizes,
            )
        };
        let dl2 = record_page_v2(
            &root2,
            &images,
            vw2,
            vh2,
            0.0,
            20.0,
            vw2 as f32,
            total_h2,
            &overlay,
            None,
            None,
            0x00ff_ffff,
            &mut fonts,
            None,
            None,
        );
        let fixed_rect = dl2
            .cmds
            .iter()
            .find_map(|c| match c {
                DisplayCmd::FillRect { x, y, color: 0xFFEF_4444, .. } => Some((*x, *y)),
                _ => None,
            })
            .expect("expected FillRect for fixed child inside filtered CB");
        assert!(
            (fixed_rect.0 - 15.0).abs() < 0.5 && (fixed_rect.1 - 30.0).abs() < 0.5,
            "fixed child inside filtered CB must scroll with CB at (15,30), got {:?}",
            fixed_rect
        );
        let pf2: Vec<(f32, f32, f32, f32)> = dl2
            .cmds
            .iter()
            .filter_map(|c| match c {
                DisplayCmd::PushFilter { x, y, w, h, .. } => Some((*x, *y, *w, *h)),
                _ => None,
            })
            .collect();
        assert_eq!(pf2.len(), 3, "expected 3 PushFilter boxes, got {:?}", pf2);
        assert!(
            pf2[1].2 >= 150.0 + 12.0 - 0.5 && pf2[1].3 >= 60.0 + 12.0 - 0.5,
            "unclipped normal-flow child must expand filter bounds, got {:?}",
            pf2[1]
        );
        assert!(
            pf2[2].2 >= 190.0 + 12.0 - 0.5 && pf2[2].3 >= 70.0 + 12.0 - 0.5,
            "translated child must expand filter bounds, got {:?}",
            pf2[2]
        );
    }
}
